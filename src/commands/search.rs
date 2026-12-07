use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::Result;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

pub(crate) mod archive;

use crate::cli::SearchRequest;
use crate::relevance::Relevance;
use crate::scope;
use crate::session::{self, ScopeFilter, SessionRecord};
use crate::timeutil;

pub(crate) const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one machine's corpus walk may run. It stays well under
/// [`SEARCH_TIMEOUT`], the transport timeout every caller (CLI, peer, cloud)
/// waits with: a walk that used the whole transport window lost the race and
/// its partial hits read as "machine unreachable".
const SEARCH_SCAN_BUDGET: Duration = Duration::from_secs(20);
/// How long the daemon waits on the fleet's owners: a scan plus transport,
/// and still under [`SEARCH_TIMEOUT`], so the caller gets every answer that
/// arrived and a named error for each owner that did not.
pub(crate) const FLEET_SEARCH_BUDGET: Duration = Duration::from_secs(25);
const _: () = assert!(
    SEARCH_SCAN_BUDGET.as_secs() < FLEET_SEARCH_BUDGET.as_secs()
        && FLEET_SEARCH_BUDGET.as_secs() < SEARCH_TIMEOUT.as_secs()
);
/// most hits one machine returns for a search; the CLI refuses a larger
/// `--limit` and the daemon clamps API requests to it.
pub(crate) const MAX_LIMIT: usize = 5_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SearchHit {
    machine_id: String,
    session_id: String,
    source: String,
    harness: String,
    scope: String,
    cwd: String,
    title: Option<String>,
    ts_ms: u64,
    ts: String,
    kind: String,
    seq: Option<u64>,
    text: String,
    /// Relevance+kind rank; higher sorts first. Recency breaks ties.
    score: u32,
    /// True for human-origin turns (user prompts, send/answer/command control
    /// turns, mail-relayed instructions). Ranking only: the `--human` lens is
    /// narrower (see [`SearchHit::is_relayed`]).
    is_human: bool,
    /// For a mail-relayed instruction, the session that relayed it (the
    /// envelope is stripped from `text`). `None` otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
}

impl SearchHit {
    /// A mail-relayed instruction: a user_message carrying another session's
    /// relay in `origin`. Agent-authored even when it quotes the user, so the
    /// `--human` lens excludes it. (send/command/answer origins are actor
    /// attribution like `cli:…`, not relays, and stay.)
    pub(crate) fn is_relayed(&self) -> bool {
        self.kind == "user_message" && self.origin.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct MachineSearchError {
    pub machine_id: String,
    pub label: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SearchCorpusIssue {
    pub machine_id: String,
    pub session_id: String,
    pub corpus: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_start: Option<u64>,
}

/// One session file the repair pass could not read, excluded from results.
/// Carried through federation so the coverage report names the file on the
/// machine that owns it instead of pointing at a daemon log.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SearchQuarantine {
    pub machine_id: String,
    pub session_id: String,
    pub corpus: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct LocalSearchResult {
    pub hits: Vec<SearchHit>,
    pub corpus_issue_count: usize,
    pub corpus_issues: Vec<SearchCorpusIssue>,
    #[serde(default)]
    pub quarantined_sessions: Vec<SearchQuarantine>,
    pub expected_absent_pty_count: usize,
    /// Sessions whose raw PTY corpus was reap/rotation-trimmed by retention. A
    /// benign, expected absence (summaries + events are still searched), so it
    /// collapses into ONE trailing line instead of a per-session
    /// `[SEARCH:INCOMPLETE]` wall — a large reclaim otherwise prints thousands.
    #[serde(default)]
    pub pty_reaped_count: usize,
    /// Session files the repair pass could not read (corrupt or truncated),
    /// excluded from results. Counted, not walling: one trailing coverage
    /// line names the gap instead of holding the index "still rebuilding".
    #[serde(default)]
    pub quarantined_session_count: usize,
    /// Ranked hits this machine dropped at `--limit`. Nonzero means the
    /// result is a prefix of the matches, not all of them.
    #[serde(default)]
    pub dropped_at_limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct NetworkSearchResponse {
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default)]
    pub all_scopes: bool,
    pub queried_machines: Vec<String>,
    pub errors: Vec<MachineSearchError>,
    #[serde(default)]
    pub corpus_issue_count: usize,
    #[serde(default)]
    pub corpus_issues: Vec<SearchCorpusIssue>,
    #[serde(default)]
    pub expected_absent_pty_count: usize,
    #[serde(default)]
    pub pty_reaped_count: usize,
    #[serde(default)]
    pub quarantined_session_count: usize,
    #[serde(default)]
    pub quarantined_sessions: Vec<SearchQuarantine>,
    /// More hits matched than `--limit` returned. A reader that sees exactly
    /// `limit` hits cannot otherwise tell a full answer from a truncated one.
    #[serde(default)]
    pub capped: bool,
    /// Ranked hits dropped at `--limit`, summed over every owner and the
    /// fleet merge.
    #[serde(default)]
    pub dropped_at_limit: usize,
    pub hits: Vec<SearchHit>,
}

/// Fleet-wide unless the caller narrowed it: an explicit `--machine` keeps its
/// single target, `--local` skips the daemon, and everything else fans out to
/// every connected machine. Work lives across the fleet, so a local-only
/// default silently misses most of it.
pub(crate) fn should_federate(request: &SearchRequest) -> bool {
    !request.local_only
}

pub fn run(mut request: SearchRequest) -> Result<i32> {
    if request.archive {
        return archive::run(&request);
    }
    if should_federate(&request) {
        // Preserve ordinary local-search scope semantics across federation.
        // The daemon's cwd is not the invoking CLI's cwd, so resolve the
        // caller's implicit repo scope before sending the owner projection.
        if !request.all_scopes && request.scope.is_none() {
            request.scope = std::env::current_dir()
                .ok()
                .as_deref()
                .map(scope::project_name);
        }
        if request.machine.is_none() {
            request.all_machines = true;
        }
        if !request.include_self && request.exclude_session.is_none() {
            request.exclude_session = crate::authorization::current_session();
        }
        match federated_search(&request) {
            Ok(response) => return render_network_response(response, request.json),
            Err(error) => return render_local_fallback(request, error),
        }
    }
    let index = prepare_local_index(&request)?;
    let local = execute_local(&request, index.as_ref())?;
    let machine_id = crate::machine::Machine::load_or_init()?.id().to_string();
    render_network_response(
        NetworkSearchResponse {
            complete: local.corpus_issue_count == 0,
            scope: effective_scope(&request),
            all_scopes: request.all_scopes,
            queried_machines: vec![machine_id],
            errors: Vec::new(),
            corpus_issue_count: local.corpus_issue_count,
            corpus_issues: local.corpus_issues,
            expected_absent_pty_count: local.expected_absent_pty_count,
            pty_reaped_count: local.pty_reaped_count,
            quarantined_session_count: local.quarantined_session_count,
            quarantined_sessions: local.quarantined_sessions,
            capped: local.dropped_at_limit > 0,
            dropped_at_limit: local.dropped_at_limit,
            hits: local.hits,
        },
        request.json,
    )
}

fn federated_search(request: &SearchRequest) -> Result<NetworkSearchResponse> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    client.post_json_with_timeout("/api/search", request, SEARCH_TIMEOUT)
}

/// The daemon (or the fleet call) failed: search the local index instead of
/// failing outright, and say so — one honest error line, still useful hits.
fn render_local_fallback(request: SearchRequest, error: anyhow::Error) -> Result<i32> {
    let index = prepare_local_index(&request)?;
    let local = execute_local(&request, index.as_ref())?;
    let machine = crate::machine::Machine::load_or_init()?;
    render_network_response(
        NetworkSearchResponse {
            complete: false,
            scope: effective_scope(&request),
            all_scopes: request.all_scopes,
            queried_machines: vec![machine.id().to_string()],
            errors: vec![MachineSearchError {
                machine_id: machine.id().to_string(),
                label: machine.current_label(),
                error: format!("fleet unreachable ({error:#}); showing this machine only"),
            }],
            corpus_issue_count: local.corpus_issue_count,
            corpus_issues: local.corpus_issues,
            expected_absent_pty_count: local.expected_absent_pty_count,
            pty_reaped_count: local.pty_reaped_count,
            quarantined_session_count: local.quarantined_session_count,
            quarantined_sessions: local.quarantined_sessions,
            capped: local.dropped_at_limit > 0,
            dropped_at_limit: local.dropped_at_limit,
            hits: local.hits,
        },
        request.json,
    )
}

/// the daemon normally repairs the persistent index on startup. a local CLI
/// search has no daemon to do that work, so a fresh index must be filled before
/// querying it. existing complete indexes keep the fast query path.
fn prepare_local_index(
    request: &SearchRequest,
) -> Result<Option<crate::search_index::SearchIndex>> {
    if !request.kinds.is_empty() && request.kinds.iter().all(|kind| kind == "pty") {
        return Ok(None);
    }
    let index = crate::search_index::SearchIndex::open_default()?;
    if !index.team_machine_complete()? {
        index.rebuild_team_machine(Some(Instant::now() + SEARCH_SCAN_BUDGET))?;
    }
    if !request.tracked_only && !index.external_complete()? {
        index.refresh_external_codex(Instant::now() + SEARCH_SCAN_BUDGET)?;
    }
    Ok(Some(index))
}

pub(crate) fn execute_local(
    request: &SearchRequest,
    index: Option<&crate::search_index::SearchIndex>,
) -> Result<LocalSearchResult> {
    let deadline = Instant::now() + SEARCH_SCAN_BUDGET;
    let scope_filter = effective_scope(request);
    let implicit_project = !request.all_scopes && request.scope.is_none();
    let cwd = std::env::current_dir().ok();
    let project_root = implicit_project
        .then(|| cwd.as_deref().map(scope::project_root))
        .flatten();
    let cutoff = request
        .since
        .as_deref()
        .map(|since| timeutil::parse_since_cutoff_ms(since, session::now_ms()))
        .transpose()?;
    let matcher = Matcher::new(&request.query);
    let relevance = Relevance::new(&request.query);
    let self_id = if request.include_self {
        None
    } else {
        request
            .exclude_session
            .clone()
            .or_else(crate::authorization::current_session)
    };
    let machine_id = crate::machine::Machine::load_or_init()?.id().to_string();
    // retained PTY logs are a large binary corpus, not a reasonable implicit
    // companion to every text query. search them only when the caller asks for
    // `--kind pty`; the normal path stays on structured turns and summaries.
    let search_pty_corpus = !request.human && request.kinds.iter().any(|kind| kind == "pty");
    let search_structured_corpus =
        request.kinds.is_empty() || request.kinds.iter().any(|kind| kind != "pty");

    // Topic scope: when `--tag`/`--waiting-on` is given, only sessions the
    // summarizer tagged accordingly reach the text matcher. Folds synonyms
    // (`ios`->`mobile`) via the same helper `list` uses.
    let want_tags = crate::chunks::normalize_tag_filter(&request.tags);
    let want_waiting = crate::chunks::normalize_waiting_filter(request.waiting_on.as_deref());
    let tag_scoped = !want_tags.is_empty() || want_waiting.is_some();
    let tracked_only = request.tracked_only || tag_scoped;

    let mut hits = Vec::new();
    let mut corpus_issues = Vec::new();
    let mut expected_absent_pty_count = 0usize;
    let mut pty_reaped_count = 0usize;
    let mut quarantined_session_count = 0usize;
    let mut quarantined_sessions = Vec::new();
    let mut timed_out = false;
    if search_structured_corpus {
        const INDEX_ROW_LIMIT: usize = 20_000;
        /// Below this many AND hits, a multi-term query also runs an OR pass
        /// so partial matches (2 of 3 terms) still surface — ranked below full
        /// matches by the relevance scorer, never ahead of them.
        const OR_FALLBACK_MIN_HITS: usize = 5;
        let owned;
        let index = match index {
            Some(index) => index,
            None => {
                owned = crate::search_index::SearchIndex::open_default()?;
                &owned
            }
        };
        // (session, kind, seq, ts) keys of documents already surfaced, so the
        // OR fallback pass supplements the AND pass instead of repeating it.
        let mut seen: std::collections::HashSet<(String, String, Option<u64>, u64)> =
            std::collections::HashSet::new();
        let consider = |document: &crate::search_index::IndexedDocument,
                        require_all_terms: bool|
         -> Option<SearchHit> {
            let matched = if require_all_terms {
                matcher.is_match(&document.text)
            } else {
                matcher.is_partial_match(&document.text)
            };
            if self_id.as_deref() == Some(document.session_id.as_str())
                || (!request.kinds.is_empty()
                    && !request.kinds.iter().any(|kind| kind == &document.kind))
                || (tracked_only && document.source != "team-machine")
                || (!want_tags.is_empty()
                    && !want_tags.iter().any(|tag| document.tags.contains(tag)))
                || want_waiting
                    .as_deref()
                    .is_some_and(|waiting| document.waiting_on != waiting)
                || project_root.as_ref().is_some_and(|root| {
                    let document_cwd = std::path::Path::new(&document.cwd);
                    document_cwd.exists() && scope::project_root(document_cwd) != *root
                })
                || !matched
            {
                return None;
            }
            let score =
                relevance.score(&document.text) + rank_weight(&document.kind, document.is_human);
            Some(SearchHit {
                machine_id: document
                    .machine_id
                    .clone()
                    .unwrap_or_else(|| machine_id.clone()),
                session_id: document.session_id.clone(),
                source: document.source.clone(),
                harness: document.harness.clone(),
                scope: document.scope.clone(),
                cwd: document.cwd.clone(),
                title: document.title.clone(),
                ts_ms: document.ts_ms,
                ts: timeutil::format_timestamp_utc(document.ts_ms),
                kind: document.kind.clone(),
                seq: document.seq,
                text: snippet(&document.text, &matcher),
                score,
                is_human: document.is_human,
                origin: document.origin.clone(),
            })
        };
        let candidate = fts_candidate(&request.query);
        let indexed = index.query(crate::search_index::SearchQuery {
            session: request.session.as_deref(),
            candidate: candidate.as_deref(),
            scope: scope_filter.as_deref(),
            since_ms: cutoff,
            human_only: request.human,
            tracked_only,
            tags: &want_tags,
            waiting_on: want_waiting.as_deref(),
            row_limit: INDEX_ROW_LIMIT,
            deadline,
        })?;
        timed_out = indexed.timed_out;
        quarantined_session_count = indexed.team_machine_quarantine_count;
        quarantined_sessions = indexed
            .team_machine_quarantine
            .iter()
            .map(|entry| SearchQuarantine {
                machine_id: machine_id.clone(),
                session_id: entry.session_id.clone(),
                corpus: entry.corpus.clone(),
                path: entry.path.clone(),
                error: entry.error.clone(),
            })
            .collect();
        if !indexed.team_machine_index_complete {
            corpus_issues.push(SearchCorpusIssue {
                machine_id: machine_id.clone(),
                session_id: "*".to_string(),
                corpus: "index".to_string(),
                error: "structured session index is still rebuilding".to_string(),
                retained_start: None,
            });
        }
        if !tracked_only && !indexed.external_index_complete {
            corpus_issues.push(SearchCorpusIssue {
                machine_id: machine_id.clone(),
                session_id: "*".to_string(),
                corpus: "index".to_string(),
                error: "native Codex index is still refreshing".to_string(),
                retained_start: None,
            });
        }
        if indexed.truncated {
            corpus_issues.push(SearchCorpusIssue {
                machine_id: machine_id.clone(),
                session_id: "*".to_string(),
                corpus: "index".to_string(),
                error: format!("query matched more than {INDEX_ROW_LIMIT} indexed documents"),
                retained_start: None,
            });
        }
        for document in &indexed.documents {
            if Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            if let Some(hit) = consider(document, true) {
                seen.insert((
                    document.session_id.clone(),
                    document.kind.clone(),
                    document.seq,
                    document.ts_ms,
                ));
                hits.push(hit);
            }
        }
        // AND is precise but brittle: one missing term in a document hides an
        // otherwise perfect session. When it yields almost nothing, spend the
        // remaining row budget on an OR pass over the same filters.
        let or_budget = INDEX_ROW_LIMIT.saturating_sub(indexed.documents.len());
        if hits.len() < OR_FALLBACK_MIN_HITS
            && !timed_out
            && or_budget > 0
            && let Some(or_candidate) = fts_candidate_or(&request.query)
        {
            let or_indexed = index.query(crate::search_index::SearchQuery {
                session: request.session.as_deref(),
                candidate: Some(or_candidate.as_str()),
                scope: scope_filter.as_deref(),
                since_ms: cutoff,
                human_only: request.human,
                tracked_only,
                tags: &want_tags,
                waiting_on: want_waiting.as_deref(),
                row_limit: or_budget,
                deadline,
            })?;
            timed_out = or_indexed.timed_out;
            if or_indexed.truncated {
                corpus_issues.push(SearchCorpusIssue {
                    machine_id: machine_id.clone(),
                    session_id: "*".to_string(),
                    corpus: "index".to_string(),
                    error: "partial-term fallback matched more than its indexed-document budget"
                        .to_string(),
                    retained_start: None,
                });
            }
            for document in &or_indexed.documents {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                let key = (
                    document.session_id.clone(),
                    document.kind.clone(),
                    document.seq,
                    document.ts_ms,
                );
                if seen.contains(&key) {
                    continue;
                }
                if let Some(hit) = consider(document, false) {
                    seen.insert(key);
                    hits.push(hit);
                }
            }
        }
    }

    if search_pty_corpus && !timed_out {
        // false once the budget is spent, which ends the walk.
        let mut scan = |mut record: SessionRecord| -> bool {
            if Instant::now() >= deadline {
                timed_out = true;
                return false;
            }
            if self_id.as_deref() == Some(record.id.as_str())
                || cutoff.is_some_and(|cutoff| record_window_end(&record) < cutoff)
            {
                return true;
            }
            session::enrich_latest_summary_read_only(&mut record);
            if tag_scoped
                && !crate::chunks::preview_matches_filter(
                    record.latest_summary.as_ref(),
                    &want_tags,
                    want_waiting.as_deref(),
                )
            {
                return true;
            }
            session::enrich_derived_from_events(&mut record);
            session::enrich_pty_retention(&mut record);
            match collect_pty_hit(
                &record,
                &machine_id,
                &matcher,
                &relevance,
                cutoff,
                deadline,
                &mut hits,
                &mut corpus_issues,
                &mut pty_reaped_count,
            ) {
                PtyHitOutcome::Complete => true,
                PtyHitOutcome::ExpectedAbsent => {
                    expected_absent_pty_count = expected_absent_pty_count.saturating_add(1);
                    true
                }
                PtyHitOutcome::TimedOut => {
                    timed_out = true;
                    false
                }
            }
        };
        if let Some(cwd) = cwd.as_deref().filter(|_| implicit_project) {
            for record in session::list_project_records(cwd, true)? {
                if !scan(record) {
                    break;
                }
            }
        } else {
            // live sessions, then archives newest first, each scanned as it
            // is read: a long-lived machine holds tens of thousands of
            // archives, and parsing them all before scanning any spent the
            // whole budget (and outran the daemon request timeout) without
            // searching a single transcript.
            let filter = || ScopeFilter {
                scope: scope_filter.as_deref(),
                all_scopes: request.all_scopes,
                include_exited: false,
            };
            let mut walking = true;
            for record in session::list_records(filter())? {
                if !scan(record) {
                    walking = false;
                    break;
                }
            }
            if walking {
                session::visit_exited_records(filter(), cutoff, &mut scan)?;
            }
        }
    }

    if timed_out {
        corpus_issues.push(SearchCorpusIssue {
            machine_id,
            session_id: "*".to_string(),
            corpus: "deadline".to_string(),
            error: format!(
                "search stopped at the {}-second limit",
                SEARCH_SCAN_BUDGET.as_secs()
            ),
            retained_start: None,
        });
    }

    let dropped_at_limit = finalize_hits(request, &mut hits);
    let corpus_issue_count = corpus_issues.len();
    corpus_issues.truncate(100);
    Ok(LocalSearchResult {
        hits,
        corpus_issue_count,
        corpus_issues,
        quarantined_sessions,
        expected_absent_pty_count,
        pty_reaped_count,
        quarantined_session_count,
        dropped_at_limit,
    })
}

fn effective_scope(request: &SearchRequest) -> Option<String> {
    if request.all_scopes {
        None
    } else {
        request.scope.clone().or_else(|| {
            std::env::current_dir()
                .ok()
                .as_deref()
                .map(scope::project_name)
        })
    }
}

/// Filter, rank, and cap `hits`; returns how many ranked hits fell past
/// `--limit` so the response can say it was cut.
pub(crate) fn finalize_hits(request: &SearchRequest, hits: &mut Vec<SearchHit>) -> usize {
    if request.human {
        // directly-human turns only: a relayed instruction is agent mail even
        // when it quotes the user, and a daemon action (spawn/stop) is
        // machinery even when a human CLI triggered it. the index prefilter already excludes these,
        // but the fleet merge also sees hits from older peers, so filter here.
        hits.retain(|hit| {
            hit.is_human
                && hit.kind != "action"
                && !hit.is_relayed()
                && !(hit.source == "codex_native"
                    && hit.kind == "user_message"
                    && crate::title::is_injected_system_text(&hit.text))
        });
    }
    if !request.kinds.is_empty() {
        hits.retain(|hit| request.kinds.iter().any(|k| k == &hit.kind));
    }

    // Rank by relevance+kind, recency only as a tiebreak — so the *oldest*
    // relevant turn (an original goal is by definition old) is no longer the
    // first thing dropped. Then cap per session before the global truncate so a
    // single chatty session can't consume the whole limit.
    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(b.ts_ms.cmp(&a.ts_ms))
            .then(a.session_id.cmp(&b.session_id))
    });
    dedup_session_echoes(hits);
    if request.per_session > 0 {
        cap_per_session(hits, request.per_session);
    }
    let dropped = hits.len().saturating_sub(request.limit);
    hits.truncate(request.limit);
    dropped
}

/// Drop same-session hits with byte-identical text, keeping the best-ranked.
/// Mail delivery is logged twice (the `send` event and the delivered
/// `user_message`), and tool calls log start/finish rows with the same
/// preview — without this, one instruction consumes two of the session's
/// three per-session slots. Runs after ranking so the surviving hit is the
/// highest-scored telling (usually the `user_message`, which also carries the
/// more precise `←mail from` origin).
fn dedup_session_echoes(hits: &mut Vec<SearchHit>) {
    use std::collections::HashSet;
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut keep = Vec::with_capacity(hits.len());
    for hit in hits.iter() {
        keep.push(seen.insert((hit.session_id.as_str(), hit.text.as_str())));
    }
    let mut iter = keep.into_iter();
    hits.retain(|_| iter.next().unwrap_or(false));
}

fn write_hits(hits: &[SearchHit], out: &mut impl Write) -> std::io::Result<()> {
    if hits.is_empty() {
        writeln!(out, "no matches")?;
        return Ok(());
    }
    for hit in hits {
        let origin = hit
            .origin
            .as_deref()
            .map(|from| format!("  ←mail from {from}"))
            .unwrap_or_default();
        writeln!(
            out,
            "{}  {}  {}  {}  {}  {}{}",
            hit.ts,
            hit.machine_id,
            hit.session_id,
            hit.harness,
            hit.kind,
            one_line(&hit.text, 180),
            origin
        )?;
    }
    Ok(())
}

fn render_network_response(response: NetworkSearchResponse, json: bool) -> Result<i32> {
    if json {
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Ok(0);
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    write_network_response(&response, &mut out)?;
    Ok(0)
}

fn write_network_response(
    response: &NetworkSearchResponse,
    out: &mut impl Write,
) -> std::io::Result<()> {
    if response.all_scopes {
        writeln!(out, "search scope: all scopes")?;
    } else {
        writeln!(
            out,
            "search scope: {} (use --all to search all scopes)",
            response.scope.as_deref().unwrap_or("unknown")
        )?;
    }
    for error in &response.errors {
        writeln!(
            out,
            "[SEARCH:INCOMPLETE] {} ({}): {}",
            error.label, error.machine_id, error.error
        )?;
    }
    for issue in &response.corpus_issues {
        writeln!(
            out,
            "[SEARCH:INCOMPLETE] {} {} {}: {}",
            issue.machine_id, issue.session_id, issue.corpus, issue.error
        )?;
    }
    if response.corpus_issue_count > response.corpus_issues.len() {
        writeln!(
            out,
            "[SEARCH:INCOMPLETE] {} additional corpus issue(s) omitted from this bounded response",
            response.corpus_issue_count - response.corpus_issues.len()
        )?;
    }
    if response.expected_absent_pty_count > 0 {
        writeln!(
            out,
            "[SEARCH:COVERAGE] {} archived session(s) without PTY corpus were skipped",
            response.expected_absent_pty_count
        )?;
    }
    if response.pty_reaped_count > 0 {
        writeln!(
            out,
            "[SEARCH:COVERAGE] {} session(s): pre-reclaim PTY history unavailable (summaries + events still searched)",
            response.pty_reaped_count
        )?;
    }
    if response.quarantined_session_count > 0 {
        writeln!(
            out,
            "[SEARCH:COVERAGE] {} session file(s) unreadable, excluded from results:",
            response.quarantined_session_count
        )?;
        // the quarantine list is persisted in the owner's search index, so the
        // report names the files instead of pointing at a daemon log the
        // reader may never see (startup repair logs there once; the current
        // log usually does not have the paths).
        const QUARANTINE_RENDER_LIMIT: usize = 10;
        for entry in response
            .quarantined_sessions
            .iter()
            .take(QUARANTINE_RENDER_LIMIT)
        {
            let reason = entry.error.trim();
            if reason.is_empty() {
                writeln!(
                    out,
                    "  {} {} {}: {}",
                    entry.machine_id, entry.session_id, entry.corpus, entry.path
                )?;
            } else {
                writeln!(
                    out,
                    "  {} {} {}: {} ({})",
                    entry.machine_id,
                    entry.session_id,
                    entry.corpus,
                    entry.path,
                    reason.lines().next().unwrap_or(reason)
                )?;
            }
        }
        let shown = response
            .quarantined_sessions
            .len()
            .min(QUARANTINE_RENDER_LIMIT);
        let omitted = response
            .quarantined_session_count
            .saturating_sub(shown)
            .max(response.quarantined_sessions.len().saturating_sub(shown));
        if omitted > 0 {
            writeln!(
                out,
                "  ... and {omitted} more unreadable file(s) (see `tm search --json` for the full list)"
            )?;
        }
    }
    if response.hits.is_empty() {
        if !response.complete {
            writeln!(
                out,
                "[SEARCH:INCOMPLETE] no matches in readable corpora; result is incomplete"
            )?;
        } else {
            writeln!(out, "no matches")?;
        }
        write_zero_hit_hint(response, out)?;
        return Ok(());
    }
    write_hits(&response.hits, out)?;
    if response.capped {
        writeln!(
            out,
            "[SEARCH:CAPPED] showing {} hits; {} more matched past --limit (max {MAX_LIMIT}). narrow with --since, --kind, --human, --machine, --scope, or a more specific query",
            response.hits.len(),
            response.dropped_at_limit
        )?;
    }
    Ok(())
}

/// A zero-hit search is usually a too-narrow query, not an absent topic: name
/// what was actually covered and the cheapest widenings.
fn write_zero_hit_hint(
    response: &NetworkSearchResponse,
    out: &mut impl Write,
) -> std::io::Result<()> {
    let machines = response.queried_machines.len();
    if response.all_scopes {
        writeln!(
            out,
            "hint: covered every scope across {machines} machine(s); try re:a|b (OR), a longer --since, or --kind pty for raw transcripts"
        )
    } else {
        writeln!(
            out,
            "hint: covered scope {} across {machines} machine(s); widen with --all, re:a|b (OR), a longer --since, or --kind pty",
            response.scope.as_deref().unwrap_or("unknown")
        )
    }
}

/// Keep at most `cap` hits per session, preserving the (already ranked) order.
/// Surfaces each session's best matches instead of letting one verbose session
/// fill the limit and evict every other session's top hit.
fn cap_per_session(hits: &mut Vec<SearchHit>, cap: usize) {
    use std::collections::HashMap;
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut keep = Vec::with_capacity(hits.len());
    for hit in hits.iter() {
        let count = seen.entry(hit.session_id.as_str()).or_insert(0);
        keep.push(*count < cap);
        *count += 1;
    }
    let mut iter = keep.into_iter();
    hits.retain(|_| iter.next().unwrap_or(false));
}

/// Relevance+kind score and whether a hit is a human-origin turn. Human turns
/// (and exact-phrase hits) outrank tool/assistant chatter at equal text match.
fn rank_weight(kind: &str, is_human: bool) -> u32 {
    if is_human {
        return 30;
    }
    match kind {
        "question" => 25,
        "summary" | "session_title" => 12,
        "assistant_message" => 5,
        _ => 0,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PtyHitOutcome {
    Complete,
    ExpectedAbsent,
    TimedOut,
}

#[allow(clippy::too_many_arguments)]
fn collect_pty_hit(
    record: &SessionRecord,
    owner_machine_id: &str,
    matcher: &Matcher,
    relevance: &Relevance,
    cutoff: Option<u64>,
    deadline: Instant,
    hits: &mut Vec<SearchHit>,
    corpus_issues: &mut Vec<SearchCorpusIssue>,
    reaped_count: &mut usize,
) -> PtyHitOutcome {
    if record.pty_history_reaped.is_some() {
        // Fully-reaped PTY corpus: a benign, expected absence (retention policy
        // removed it). The session's summaries + events were already searched
        // above, so it is NOT dropped from results. Count it for one trailing
        // summary line instead of a per-session [SEARCH:INCOMPLETE] wall.
        *reaped_count += 1;
        return PtyHitOutcome::Complete;
    }
    if !record.pty_log_path.exists() {
        if record.exited_at_ms.is_some() || matches!(record.state, crate::state::State::Exited) {
            return PtyHitOutcome::ExpectedAbsent;
        }
        corpus_issues.push(SearchCorpusIssue {
            machine_id: owner_machine_id.to_string(),
            session_id: record.id.clone(),
            corpus: "pty".to_string(),
            error: "PTY corpus is missing".to_string(),
            retained_start: None,
        });
        return PtyHitOutcome::Complete;
    }

    match search_pty(&record.pty_log_path, matcher, deadline) {
        Ok(scan) => {
            if scan.timed_out {
                return PtyHitOutcome::TimedOut;
            }
            if scan.retained_start > 0 {
                // Older PTY history was reap/rotation-trimmed; the retained tail
                // is still searched (and may hit below). Fold into the same
                // trailing summary line rather than a per-session noise line.
                *reaped_count += 1;
            }
            let Some(text) = scan.match_line else {
                return PtyHitOutcome::Complete;
            };
            let ts_ms = record.last_state_change_ms.max(record.started_at_ms);
            if cutoff.is_some_and(|cutoff| ts_ms < cutoff) {
                return PtyHitOutcome::Complete;
            }
            let score = relevance.score(&text) + rank_weight("pty", false);
            hits.push(SearchHit {
                machine_id: record
                    .machine_id
                    .clone()
                    .unwrap_or_else(|| owner_machine_id.to_string()),
                session_id: record.id.clone(),
                source: "team-machine".to_string(),
                harness: record.harness.as_str().to_string(),
                scope: record.scope.clone(),
                cwd: record.cwd.clone(),
                title: record.title.clone(),
                ts_ms,
                ts: timeutil::format_timestamp_utc(ts_ms),
                kind: "pty".to_string(),
                seq: None,
                text,
                score,
                is_human: false,
                origin: None,
            });
        }
        Err(error) => corpus_issues.push(SearchCorpusIssue {
            machine_id: owner_machine_id.to_string(),
            session_id: record.id.clone(),
            corpus: "pty".to_string(),
            error: format!("cannot read logical PTY corpus: {error:#}"),
            retained_start: None,
        }),
    }
    PtyHitOutcome::Complete
}

struct PtySearchScan {
    retained_start: u64,
    match_line: Option<String>,
    timed_out: bool,
}

/// Search retained PTY bytes through the same logical range reader used by
/// tail/context/history. Physical segment names and rotation generations stay
/// encapsulated in `transcript`; search cannot accidentally inspect only the
/// current file or reinterpret a rotated offset.
fn search_pty(
    path: &std::path::Path,
    matcher: &Matcher,
    deadline: Instant,
) -> Result<PtySearchScan> {
    // Large enough to amortize the generation-stability checks and file opens
    // performed by each logical-range read, while staying far below the 64 MiB
    // per-session retention cap. Search holds only one chunk at a time.
    const CHUNK_BYTES: u64 = 8 * 1024 * 1024;
    // Query text is capped at 1,024 chars by the daemon. Four KiB preserves a
    // literal/term split across adjacent logical reads without retaining the
    // full corpus in memory.
    const OVERLAP_BYTES: usize = 4096;

    let (retained_start, head) = crate::transcript::logical_bounds(path)?;
    let mut offset = retained_start;
    let mut overlap = Vec::new();
    while offset < head {
        if Instant::now() >= deadline {
            return Ok(PtySearchScan {
                retained_start,
                match_line: None,
                timed_out: true,
            });
        }
        let requested_end = offset.saturating_add(CHUNK_BYTES).min(head);
        let range = crate::transcript::read_logical_range(path, offset, requested_end)?;
        if range.end <= offset {
            anyhow::bail!("logical PTY reader made no progress at offset {offset}");
        }
        let mut candidate = Vec::with_capacity(overlap.len() + range.bytes.len());
        candidate.extend_from_slice(&overlap);
        candidate.extend_from_slice(&range.bytes);
        let decoded = String::from_utf8_lossy(&candidate);
        if matcher.is_match(&decoded) {
            let clean = crate::ansi::strip(&decoded);
            return Ok(PtySearchScan {
                retained_start,
                match_line: Some(snippet(&clean, matcher)),
                timed_out: false,
            });
        }
        let keep = candidate.len().min(OVERLAP_BYTES);
        overlap.clear();
        overlap.extend_from_slice(&candidate[candidate.len() - keep..]);
        offset = range.end;
    }
    Ok(PtySearchScan {
        retained_start,
        match_line: None,
        timed_out: false,
    })
}

fn record_window_end(record: &SessionRecord) -> u64 {
    record
        .exited_at_ms
        .unwrap_or(record.last_state_change_ms.max(record.started_at_ms))
}

enum Matcher {
    Regex(regex::Regex),
    Terms(Vec<regex::Regex>),
}

/// Split a `re:` pattern on unescaped `|` only. An escaped `\|` is a
/// literal pipe inside one alternative, not alternation. Returns `None` on a
/// dangling escape, which also fails `Matcher` regex compilation and falls
/// back to `Terms`, so the OR shape below would be wrong.
fn split_unescaped_pipes(pattern: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = pattern.char_indices();
    while let Some((index, ch)) = chars.next() {
        if ch == '\\' {
            chars.next()?;
            continue;
        }
        if ch == '|' {
            parts.push(&pattern[start..index]);
            start = index + ch.len_utf8();
        }
    }
    parts.push(&pattern[start..]);
    Some(parts)
}

/// Unescape one `re:` alternative into its literal text, or `None` when it
/// uses any regex operator, class, or assertion. Only unescaped
/// alphanumerics/whitespace/`_-/:` plus `\` + space/ASCII-punctuation
/// qualify, which Rust always compiles as literals, so `Matcher` stays a
/// `Regex` and the OR candidate below keeps its meaning. Anything else
/// (including `\` + alphanumeric like `\d`, dangling escapes, and unescaped
/// `.` `*` `+` `?` `(` `[` `{` `^` `$`) falls back to an unfiltered scan.
fn unescape_literal_alternative(alternative: &str) -> Option<String> {
    let mut literal = String::with_capacity(alternative.len());
    let mut chars = alternative.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let escaped = chars.next()?;
            if escaped == ' ' || escaped.is_ascii_punctuation() {
                literal.push(escaped);
            } else {
                return None;
            }
            continue;
        }
        if ch.is_alphanumeric() || ch.is_whitespace() || matches!(ch, '_' | '-' | '/' | ':') {
            literal.push(ch);
        } else {
            return None;
        }
    }
    Some(literal)
}

/// Derive an FTS5 phrase substring that any text containing `literal` must
/// also match as tokens, or `None` when no such ASCII substring exists.
///
/// Safety (superset proof): the returned suffix starts at a definite FTS5
/// separator boundary inside the literal (`/` `.` `:` `-` whitespace `\` or
/// other ASCII punctuation, never `_` whose tokenization is uncertain), so
/// in any occurrence of the literal the suffix tokens start where FTS5
/// splits. FTS5 tokenizes the quoted phrase the same way it tokenized the
/// indexed text, middle tokens match exactly at separator boundaries, and
/// only the last token uses the `*` prefix, which covers a longer indexed
/// token when the literal ends mid-token. The suffix is ASCII (identical
/// case folding in FTS5 and the case-insensitive `Matcher`), carries no
/// `*`/`"`/control chars (no FTS5 syntax shape), and ends with an
/// alphanumeric run of at least 2 chars (a valid prefix length under
/// `prefix='2 3'`). Relative paths with no separator have no safe suffix and
/// return `None`, preserving the unfiltered scan and its honest truncation.
fn fts_safe_path_suffix(literal: &str) -> Option<&str> {
    let first = literal.chars().next()?;
    let suffix = if first == '_' || first.is_alphanumeric() {
        let separator = literal.char_indices().find_map(|(index, ch)| {
            (ch.is_ascii() && !ch.is_alphanumeric() && ch != '_').then_some(index)
        })?;
        literal
            .get(separator + 1..)
            .filter(|suffix| !suffix.is_empty())?
    } else if first.is_ascii() {
        literal
    } else {
        return None;
    };
    if !suffix.is_ascii()
        || suffix.contains('*')
        || suffix.contains('"')
        || suffix.chars().any(|ch| ch.is_control())
    {
        return None;
    }
    // conservative last-token check: split on everything except ASCII
    // alphanumerics (treating `_` as a separator here) so the `*` prefix
    // covers at least 2 chars however FTS5 tokenizes `_`.
    let last_run = suffix
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .next_back()
        .unwrap_or_default();
    if last_run.len() < 2 {
        return None;
    }
    Some(suffix)
}

/// Drop the word boundaries around one `re:` alternative that starts with `\b`.
/// The leading `\b` forces the literal to begin a token, so the bare literal's
/// prefix candidate stays a superset of the regex's matches and the `Matcher`
/// still enforces both boundaries. An alternative with no leading `\b` keeps
/// its `\b`: `Nora\b` also matches `superNora`, which a token-prefix candidate
/// would drop, so it stays an unfiltered scan.
fn strip_word_boundaries(alternative: &str) -> &str {
    let Some(start) = alternative.strip_prefix("\\b") else {
        return alternative;
    };
    match start.strip_suffix("\\b") {
        // an even run of backslashes before the `b` means the last one is
        // itself escaped, so the suffix is a literal backslash then `b`.
        Some(head) if head.chars().rev().take_while(|ch| *ch == '\\').count() % 2 == 0 => head,
        _ => start,
    }
}

fn fts_candidate(query: &str) -> Option<String> {
    fn quoted(value: &str) -> String {
        format!("\"{}\"", value.replace('"', "\"\""))
    }

    if let Some(pattern) = query.strip_prefix("re:") {
        let alternatives = split_unescaped_pipes(pattern)?;
        if alternatives.is_empty() {
            return None;
        }
        let mut phrases = Vec::with_capacity(alternatives.len());
        for raw in alternatives {
            let raw = raw.trim();
            let alternative = strip_word_boundaries(raw);
            if alternative.chars().count() < 2 {
                return None;
            }
            // only a leading `\b` pins the literal to a token start; any other
            // literal can begin mid-token (`superNora`), so it takes the
            // separator-anchored suffix or no candidate at all.
            if !alternative.contains('\\') && raw.starts_with("\\b") {
                if alternative.chars().any(|ch| {
                    !ch.is_alphanumeric()
                        && !ch.is_whitespace()
                        && !matches!(ch, '_' | '-' | '/' | ':')
                }) {
                    return None;
                }
                phrases.push(format!("{}*", quoted(alternative)));
            } else {
                let literal = unescape_literal_alternative(alternative)?;
                let suffix = fts_safe_path_suffix(&literal)?;
                phrases.push(format!("{}*", quoted(suffix)));
            }
        }
        return Some(phrases.join(" OR "));
    }

    let terms = fts_plain_terms(query)?;
    Some(
        terms
            .into_iter()
            .map(|term| format!("{}*", quoted(term)))
            .collect::<Vec<_>>()
            .join(" AND "),
    )
}

/// Plain (non-`re:`) query terms valid for an FTS prefix query, or `None` when
/// the query is a regex or carries a too-short term.
fn fts_plain_terms(query: &str) -> Option<Vec<&str>> {
    if query.starts_with("re:") {
        return None;
    }
    let terms = query
        .split_whitespace()
        .filter(|term| !term.is_empty())
        .collect::<Vec<_>>();
    if terms.is_empty() || terms.iter().any(|term| term.chars().count() < 2) {
        return None;
    }
    Some(terms)
}

/// OR variant of [`fts_candidate`] for the partial-match fallback pass. Only
/// plain queries with at least three terms qualify: a partial hit must contain
/// at least two terms, and a regex is already as expressive as its author made it.
fn fts_candidate_or(query: &str) -> Option<String> {
    fn quoted(value: &str) -> String {
        format!("\"{}\"", value.replace('"', "\"\""))
    }

    let terms = fts_plain_terms(query)?;
    if terms.len() < 3 {
        return None;
    }
    Some(
        terms
            .into_iter()
            .map(|term| format!("{}*", quoted(term)))
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

impl Matcher {
    fn new(query: &str) -> Self {
        if let Some(pattern) = query.strip_prefix("re:")
            && let Ok(regex) = RegexBuilder::new(pattern).case_insensitive(true).build()
        {
            return Matcher::Regex(regex);
        }
        Matcher::Terms(
            query
                .split_whitespace()
                .filter(|term| !term.is_empty())
                .map(regex::escape)
                .map(|term| {
                    RegexBuilder::new(&term)
                        .case_insensitive(true)
                        .build()
                        .expect("an escaped search term is always a valid regex")
                })
                .collect(),
        )
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Matcher::Regex(regex) => regex.is_match(text),
            Matcher::Terms(terms) => terms.iter().all(|term| term.is_match(text)),
        }
    }

    fn is_partial_match(&self, text: &str) -> bool {
        match self {
            Matcher::Regex(regex) => regex.is_match(text),
            Matcher::Terms(terms) => {
                terms
                    .iter()
                    .filter(|term| term.is_match(text))
                    .take(2)
                    .count()
                    == 2
            }
        }
    }

    fn first_match_start(&self, text: &str) -> Option<usize> {
        match self {
            Matcher::Regex(regex) => regex.find(text).map(|found| found.start()),
            Matcher::Terms(terms) => terms
                .iter()
                .filter_map(|term| term.find(text))
                .map(|found| found.start())
                .min(),
        }
    }
}

fn snippet(text: &str, matcher: &Matcher) -> String {
    let matched = text
        .lines()
        .map(str::trim)
        .find(|line| matcher.is_match(line))
        .or_else(|| {
            let start = matcher.first_match_start(text)?;
            let line_start = text[..start].rfind('\n').map_or(0, |index| index + 1);
            let line_end = text[start..]
                .find('\n')
                .map_or(text.len(), |index| start + index);
            Some(text[line_start..line_end].trim())
        })
        .unwrap_or_else(|| text.trim())
        .to_string();
    if matched.chars().count() <= 1_000 {
        return matched;
    }
    let mut bounded = matched.chars().take(999).collect::<String>();
    bounded.push('…');
    bounded
}

fn one_line(text: &str, max_chars: usize) -> String {
    let mut out = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_with_pty(path: std::path::PathBuf) -> SessionRecord {
        let dir = path.parent().expect("PTY parent").to_path_buf();
        SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            id: "ab-pty-search".to_string(),
            machine_id: Some("mc-owner".to_string()),
            project_id: None,
            worktree_id: None,
            wrapper_pid: None,
            pid: 42,
            command: vec!["codex".to_string()],
            cwd: dir.display().to_string(),
            scope: "team-machine".to_string(),
            harness: crate::harness::Harness::Codex,
            kind: crate::session::SessionKind::Worker,
            headless: false,
            wrapper_protocol_version: Some(crate::session::WRAPPER_PROTOCOL_CURRENT),
            build_sha_short: Some("test-build".to_string()),
            build_dirty: false,
            agent: None,
            permissions: Some("global:test".to_string()),
            permission_override: None,
            authorization_token_hash: None,
            runner: None,
            runner_mode: None,
            runner_options: std::collections::BTreeMap::new(),
            runner_schema: None,
            agent_commands: Vec::new(),
            config_revision: None,
            launch_receipt: None,
            config_context: None,
            lifecycle_managed: false,
            roster_hidden: Some(false),
            team_run_id: None,
            parent_id: None,
            spawner_id: None,
            has_launched_worker: false,
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: crate::state::State::Exited,
            input_ready_at_ms: None,
            awaiting_answer: false,
            pending_question: None,
            provider_limit_wedge: None,
            awaiting_since_ms: None,
            latest_summary: None,
            activity_status: None,
            last_action: None,
            last_action_ts_ms: None,
            last_agent_message_ts_ms: None,
            title: Some("rotated PTY fixture".to_string()),
            slug: None,
            slug_pinned: false,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: Some("gpt-test".to_string()),
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 1,
            last_state_change_ms: 2,
            socket_path: dir.join("session.sock"),
            pty_log_path: path,
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: dir.join("session.events.jsonl"),
            summary_path: dir.join("session.summaries.jsonl"),
            exited_at_ms: Some(2),
            terminal_detached_at_ms: None,
            exit_code: Some(0),
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: Default::default(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_notice_muted: false,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        }
    }

    fn request(limit: usize, per_session: usize) -> SearchRequest {
        SearchRequest {
            query: "needle".to_string(),
            scope: None,
            all_scopes: true,
            since: None,
            limit,
            json: false,
            local_only: false,
            tracked_only: false,
            kinds: Vec::new(),
            human: false,
            include_self: true,
            exclude_session: None,
            per_session,
            machine: None,
            all_machines: true,
            tags: Vec::new(),
            waiting_on: None,
            archive: false,
            session: None,
        }
    }

    fn hit(machine: &str, session: &str, score: u32, ts_ms: u64) -> SearchHit {
        SearchHit {
            machine_id: machine.to_string(),
            session_id: session.to_string(),
            source: "team-machine".to_string(),
            harness: "codex".to_string(),
            scope: "team-machine".to_string(),
            cwd: "/tmp".to_string(),
            title: None,
            ts_ms,
            ts: ts_ms.to_string(),
            kind: "summary".to_string(),
            seq: Some(ts_ms),
            text: "needle".to_string(),
            score,
            is_human: false,
            origin: None,
        }
    }

    #[test]
    fn search_preserves_query_meaning_and_deduplicates_results() {
        {
            assert_eq!(
                fts_candidate("dark smoke").as_deref(),
                Some("\"dark\"* AND \"smoke\"*")
            );
            // a bare literal can match mid-token (`superNora`), so no token-prefix candidate
            assert_eq!(fts_candidate("re:smoke|glass"), None);
            assert_eq!(fts_candidate("re:Nora"), None);
            assert_eq!(
                fts_candidate(r"re:\bsmoke|\bglass").as_deref(),
                Some("\"smoke\"* OR \"glass\"*")
            );
            // the suffix after a separator starts a token wherever the literal sits
            assert_eq!(
                fts_candidate("re:foo-barbaz").as_deref(),
                Some("\"barbaz\"*")
            );
            assert_eq!(fts_candidate("re:swipe.*side"), None);
            // word boundaries narrow matches, so they keep the bare literal's candidate
            assert_eq!(
                fts_candidate(r"re:\bNora\b|\bglass").as_deref(),
                Some("\"Nora\"* OR \"glass\"*")
            );
            // without a leading boundary the literal can sit mid-token (`superNora`)
            assert_eq!(fts_candidate(r"re:Nora\b"), None);
            assert_eq!(fts_candidate("tm").as_deref(), Some("\"tm\"*"));
            assert_eq!(fts_candidate("x"), None);
        }

        {
            let mut user_message = hit("mc-pro", "ab-echo", 63, 2);
            user_message.kind = "user_message".to_string();
            user_message.text = "take the formSheet lane".to_string();
            let mut send_echo = hit("mc-pro", "ab-echo", 33, 1);
            send_echo.kind = "send".to_string();
            send_echo.text = "take the formSheet lane".to_string();
            let mut other_session = hit("mc-pro", "ab-other", 10, 3);
            other_session.text = "take the formSheet lane".to_string();

            let mut hits = vec![send_echo, user_message, other_session];
            finalize_hits(&request(50, 3), &mut hits);

            assert_eq!(hits.len(), 2, "the echo goes, nothing else: {hits:?}");
            let survivor = hits
                .iter()
                .find(|hit| hit.session_id == "ab-echo")
                .expect("one ab-echo telling survives");
            assert_eq!(survivor.kind, "user_message");
            assert_eq!(survivor.score, 63);
        }

        {
            let response = NetworkSearchResponse {
                complete: false,
                scope: None,
                all_scopes: true,
                queried_machines: vec!["mc-pro".to_string(), "mc-air".to_string()],
                errors: vec![MachineSearchError {
                    machine_id: "mc-air".to_string(),
                    label: "alpha-24".to_string(),
                    error: "peer is offline".to_string(),
                }],
                corpus_issue_count: 1,
                corpus_issues: vec![SearchCorpusIssue {
                    machine_id: "mc-pro".to_string(),
                    session_id: "ab-missing".to_string(),
                    corpus: "pty".to_string(),
                    error: "PTY corpus is missing".to_string(),
                    retained_start: None,
                }],
                expected_absent_pty_count: 12,
                pty_reaped_count: 0,
                quarantined_session_count: 2,
                capped: false,
                dropped_at_limit: 0,
                quarantined_sessions: vec![
                    SearchQuarantine {
                        machine_id: "mc-pro".to_string(),
                        session_id: "dead0000".to_string(),
                        corpus: "record".to_string(),
                        path: "/tmp/dead0000.json".to_string(),
                        error: "EOF while parsing a value at line 1 column 0".to_string(),
                    },
                    SearchQuarantine {
                        machine_id: "mc-pro".to_string(),
                        session_id: "ab-one".to_string(),
                        corpus: "events".to_string(),
                        path: "/tmp/ab-one.events.jsonl".to_string(),
                        error: String::new(),
                    },
                ],
                hits: vec![hit("mc-pro", "ab-one", 10, 1)],
            };

            let value = serde_json::to_value(&response).expect("serialize network search");
            assert_eq!(value["complete"], false);
            assert_eq!(value["errors"][0]["machine_id"], "mc-air");
            assert_eq!(value["corpus_issue_count"], 1);
            assert_eq!(value["corpus_issues"][0]["session_id"], "ab-missing");
            assert_eq!(value["expected_absent_pty_count"], 12);
            assert_eq!(value["quarantined_session_count"], 2);
            assert_eq!(
                value["quarantined_sessions"][0]["path"],
                "/tmp/dead0000.json"
            );
            assert_eq!(value["quarantined_sessions"][0]["machine_id"], "mc-pro");
            assert_eq!(value["hits"][0]["machine_id"], "mc-pro");
        }
    }

    #[test]
    fn pty_search_reads_complete_rows_across_appends_and_rotation() {
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("ab-test.pty.log");
            let transcript =
                crate::transcript::Transcript::create_with_max_bytes(path.clone(), 128)
                    .expect("create transcript");
            let first = format!("{}headlessRuntimeEnabled\n", "x".repeat(60));
            transcript.write(first.as_bytes());
            transcript.write(b"current segment bytes\n");

            let mut record = record_with_pty(path);
            crate::session::enrich_pty_retention(&mut record);
            assert!(record.pty_history_truncated, "fixture must rotate");

            let mut hits = Vec::new();
            let mut issues = Vec::new();
            let mut reaped = 0usize;
            collect_pty_hit(
                &record,
                "mc-owner",
                &Matcher::new("headlessRuntimeEnabled"),
                &Relevance::new("headlessRuntimeEnabled"),
                None,
                Instant::now() + SEARCH_TIMEOUT,
                &mut hits,
                &mut issues,
                &mut reaped,
            );

            assert_eq!(hits.len(), 1, "session search skipped the retained segment");
            assert_eq!(hits[0].session_id, "ab-pty-search");
            assert_eq!(hits[0].kind, "pty");
            assert!(hits[0].text.contains("headlessRuntimeEnabled"));
            // Rotation-trimmed older history collapses into the reaped count (one
            // trailing summary line), NOT a per-session issue; the retained tail
            // was still searched and hit above.
            assert!(
                issues.is_empty(),
                "trimmed history is summarized, not a per-session wall"
            );
            assert_eq!(reaped, 1, "the trimmed session is counted once");
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("ab-live.pty.log");
            let transcript = crate::transcript::Transcript::create_with_max_bytes(
                path.clone(),
                64 * 1024 * 1024,
            )
            .expect("create live transcript");
            transcript.write(b"cancelRequestedAt\n");
            let active_writer = transcript.clone();
            let writer = std::thread::spawn(move || {
                for _ in 0..1_000 {
                    active_writer.write(b"live append bytes\n");
                    std::thread::yield_now();
                }
            });

            let record = record_with_pty(path);
            let mut hits = Vec::new();
            let mut issues = Vec::new();
            let mut reaped = 0usize;
            collect_pty_hit(
                &record,
                "mc-owner",
                &Matcher::new("cancelRequestedAt"),
                &Relevance::new("cancelRequestedAt"),
                None,
                Instant::now() + SEARCH_TIMEOUT,
                &mut hits,
                &mut issues,
                &mut reaped,
            );
            writer.join().expect("active writer");

            assert_eq!(hits.len(), 1, "search skipped the live current segment");
            assert_eq!(hits[0].session_id, "ab-pty-search");
            assert!(hits[0].text.contains("cancelRequestedAt"));
            assert!(issues.is_empty(), "unrotated live PTY must be complete");
        }
    }
}
