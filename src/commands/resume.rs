//! `tm session resume <query>` finds a session by plain-language description
//! and resume it.
//!
//! The hard part of "which of my sessions was that?" is semantic matching, so
//! resume hands a small, fast model the same data `tm list`/`summary`
//! would show (titles + rolling summaries, scoped to the cwd's repo by default)
//! and asks which session(s) match the query. Then:
//!
//! - exactly one match → resume it immediately,
//! - more than one (or none) → an interactive picker showing titles + last
//!   summary so the human chooses.
//!
//! "Resume it" means: if the session is still live, attach its PTY in this
//! terminal; if it has exited, relaunch it through the harness's own
//! `--resume` using the captured harness-native session id (e.g.
//! `claude --resume <uuid>`), wrapped by Team Machine and **adopting the same
//! Team Machine session id** (see `pty::resolve_adopt_id`) so the rolling summary,
//! event/pty history and commit attribution all continue under one id rather
//! than forking a fresh stub.
//!
//! The matcher model is configurable via `resume.model` / `--model`, so you
//! can point it at something cheap and fast like deepseek-v4 via pi.

use super::truncate;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::accounts::{AccountConfiguration, AccountProvider};
use crate::authorization;
use crate::chunks::{self, SummaryChunk};
use crate::cli::ResumeRequest;
use crate::config::{self, Config, MatcherPlan};
use crate::harness::Harness;
use crate::scope;
use crate::session::{self, ScopeFilter, SessionKind, SessionRecord};

/// Hard cap on how many sessions reach the matcher / picker. Small on purpose:
/// a short, query-relevant list makes the model think harder and pick better,
/// keeps the prompt (and so the latency) small, and the picker scannable.
const MAX_CANDIDATES: usize = 6;
/// Per-session summary text budget in the model digest — tight so a handful of
/// candidates stays a small prompt.
const SUMMARY_BUDGET_CHARS: usize = 400;
/// How many times to re-ask the matcher when its reply doesn't parse (a
/// refusal, prose, or malformed JSON). Each retry includes a corrective note.
const MAX_MATCH_ATTEMPTS: usize = 3;
/// Hard ceiling on a single matcher invocation — past this we kill it and fall
/// back to the relevance picker rather than ever hanging (a wedged provider
/// call, a stuck CLI startup). A normal call is a few seconds.
const MATCHER_TIMEOUT: Duration = Duration::from_secs(25);
/// Sentinels the matcher must wrap its JSON in, so we can lift it out of any
/// stray prose deterministically.
const REPLY_START: &str = "<<<resume-match>>>";
const REPLY_END: &str = "<<<end>>>";

struct Candidate {
    record: SessionRecord,
    /// Owner-computed liveness for a federated record. Local candidates probe
    /// their process and socket directly.
    remote_live: Option<bool>,
    /// Trimmed rolling-summary text for display + ranking (may be empty).
    summary: String,
}

impl Candidate {
    fn live(&self) -> bool {
        self.remote_live
            .unwrap_or_else(|| session::is_record_live(&self.record))
    }

    fn title(&self) -> String {
        match self.record.title.as_deref() {
            Some(title) if !title.trim().is_empty() => title.trim().to_string(),
            _ => self.record.command.join(" "),
        }
    }

    /// `live(2m)` / `exited(3h ago)` — the at-a-glance state badge.
    fn state_badge(&self) -> String {
        let now = session::now_ms();
        if let Some(detached_at) = self.record.terminal_detached_at_ms {
            let age = crate::commands::format_age(now.saturating_sub(detached_at));
            return if self.live() {
                format!("detached({age})")
            } else {
                format!("closed({age} ago)")
            };
        }
        if self.live() {
            let age = crate::commands::format_age(now.saturating_sub(self.record.started_at_ms));
            format!("live({age})")
        } else {
            let since = self
                .record
                .exited_at_ms
                .unwrap_or(self.record.last_state_change_ms);
            let age = crate::commands::format_age(now.saturating_sub(since));
            format!("exited({age} ago)")
        }
    }
}

#[derive(Serialize)]
struct JsonMatch {
    id: String,
    machine_id: Option<String>,
    title: String,
    harness: String,
    live: bool,
    state: String,
    summary_headline: Option<String>,
    native_session_id: Option<String>,
    resumable: bool,
    reason: Option<String>,
}

pub fn run(request: ResumeRequest) -> Result<i32> {
    if request.machine.is_some() {
        return run_remote(request);
    }
    if request.query.trim() == "last" {
        let mut record = last_closed_target(request.scope.as_deref(), request.all_scopes)?;
        session::enrich_latest_summary(&mut record);
        session::enrich_derived_from_events(&mut record);
        let candidate = Candidate {
            summary: summary_text(&record).unwrap_or_default(),
            remote_live: None,
            record,
        };
        if request.json {
            return emit_json(
                std::slice::from_ref(&candidate),
                &[(0, Some("most recently closed session".to_string()))],
                None,
            );
        }
        return resume_selected_candidate(&candidate, request.account.as_deref(), request.summary);
    }

    // A session reference names one exact session. A bare id, alias, or
    // harness-native id resumes directly. The same reference with more words
    // after it is still that session: those words are not a description, and
    // they must not go through the scope matcher. Only a free-text description
    // is matched.
    if let Some(direct) = direct_target(&request.query) {
        let mut record = direct?;
        session::enrich_latest_summary(&mut record);
        session::enrich_derived_from_events(&mut record);
        let candidate = Candidate {
            summary: summary_text(&record).unwrap_or_default(),
            remote_live: None,
            record,
        };
        if request.json {
            return emit_json(
                std::slice::from_ref(&candidate),
                &[(0, Some("exact session reference".to_string()))],
                None,
            );
        }
        return resume_selected_candidate(&candidate, request.account.as_deref(), request.summary);
    }

    // Paint the status line as the very first thing, before any work, so
    // `tm ›` shows in ~30ms.
    let spinner = Spinner::start("scanning sessions");

    let cwd = std::env::current_dir().ok();
    let default_scope = cwd.as_deref().map(scope::project_name);
    let scope_filter = if request.all_scopes {
        None
    } else {
        request.scope.clone().or(default_scope)
    };

    let implicit_project = !request.all_scopes && request.scope.is_none();
    let mut candidates = gather_candidates(
        cwd.as_deref().filter(|_| implicit_project),
        scope_filter.as_deref(),
        request.all_scopes,
    )?;

    // Order by query relevance (then live-first, then recency) and cap, so the
    // matcher sees the most plausible sessions first and the picker fallback is
    // already ranked rather than arbitrary.
    let terms = query_terms(&request.query);
    candidates.sort_by_cached_key(|c| {
        (
            std::cmp::Reverse(relevance(&terms, c)),
            std::cmp::Reverse(session::is_record_live(&c.record)),
            std::cmp::Reverse(c.record.last_state_change_ms),
        )
    });
    // When the query has keyword signal, drop zero-relevance filler so the
    // matcher chooses among genuinely-related sessions and can't pick something
    // unrelated. With no signal (or none match), keep the recent set.
    if candidates.first().is_some_and(|c| relevance(&terms, c) > 0) {
        candidates.retain(|c| relevance(&terms, c) > 0);
    }
    candidates.truncate(MAX_CANDIDATES);

    // Ask the matcher which sessions fit the query. A failure here (no model,
    // no key, CLI missing) is non-fatal: fall through to the picker over all
    // candidates so resume still works as a manual chooser.
    let cfg = match &cwd {
        Some(cwd) => Config::load_for_cwd(cwd),
        None => Config::load(),
    }
    .unwrap_or_default();
    let config_cwd = cwd.as_deref().unwrap_or(std::path::Path::new("."));
    let account_cfg = crate::config_engine::runtime_snapshot(config_cwd)
        .context("load canonical account configuration for resume matcher")?;
    let model_uri = request
        .model
        .clone()
        .unwrap_or_else(|| cfg.resume_model_uri());

    // Hand the matcher (and any relaunch) the environment it needs to reach the
    // right account — e.g. CLAUDE_CONFIG_DIR for a custom work/personal claude
    // setup, CODEX_HOME, or an API key. Without this, resume runs the bare CLI
    // under the default config, which often has stale/absent creds (a 401).
    apply_config_env(&cfg.resume.env);

    if candidates.is_empty() {
        drop(spinner);
        let where_ = match (request.all_scopes, scope_filter.as_deref()) {
            (false, Some(scope)) => format!(" in scope `{scope}`"),
            _ => String::new(),
        };
        println!("no Team Machine sessions{where_} to resume");
        return Ok(0);
    }

    // Keep the same spinner running through the matcher — including the silent
    // direct-API call — so there's never a blank gap.
    spinner.set(&format!("matching with {}", model_label(&model_uri)));
    let mut note: Option<String> = None;
    let ranked_full: Vec<(usize, Option<String>)> = match rank_candidates(
        &model_uri,
        &request.query,
        &candidates,
        &cfg,
        account_cfg.as_ref(),
    ) {
        Ok(matches) => matches,
        Err(err) => {
            note = Some(format!(
                "couldn't rank with model ({err:#}); showing all sessions"
            ));
            Vec::new()
        }
    };
    // Matcher done — wipe the status line before any result/picker output.
    drop(spinner);
    let ranked: Vec<usize> = ranked_full.iter().map(|(idx, _)| *idx).collect();

    if request.json {
        return emit_json(&candidates, &ranked_full, note.as_deref());
    }

    // Resolve to a single session to resume.
    let chosen: usize = match ranked.as_slice() {
        [only] => *only,
        _ => {
            // 0 or >1 matches → picker. Show the matches when we have several,
            // else the full candidate set.
            let pool: Vec<usize> = if ranked.is_empty() {
                (0..candidates.len()).collect()
            } else {
                ranked.clone()
            };
            if ranked.is_empty() && note.is_none() {
                note = Some(format!("no strong match for \"{}\"", request.query));
            }
            match pick(&candidates, &pool, note.as_deref())? {
                Some(idx) => idx,
                None => return Ok(0),
            }
        }
    };

    resume_selected_candidate(
        &candidates[chosen],
        request.account.as_deref(),
        request.summary,
    )
}

#[derive(Deserialize)]
struct RemoteSessionView {
    #[serde(flatten)]
    record: SessionRecord,
    live: bool,
    liveness: Option<crate::fleet::Liveness>,
}

fn run_remote(request: ResumeRequest) -> Result<i32> {
    let machine = request.machine.as_deref().unwrap_or_default();
    let machine_id = crate::commands::federated::resolve_machine_id_for_spawn(
        machine,
        Some(RESUME_VIEW_TIMEOUT),
    )?
    .ok_or_else(|| anyhow::anyhow!("no federated machine matches `--machine {machine}`"))?;
    let query = request.query.trim();
    let (session_ref, limit) = if query == "last" {
        (None, Some(1))
    } else if query.split_whitespace().count() == 1 {
        (Some(query), Some(1))
    } else {
        bail!(
            "remote resume needs an exact session id, slug, native id, or `last`; list candidates with `tm list --history --machine {machine}`"
        );
    };
    let candidate = match session_ref {
        Some(session_ref) => load_exact_remote_candidate(session_ref, Some(&machine_id))?,
        None => load_remote_candidate(&machine_id, None, limit, true, machine)?,
    };
    if request.json {
        return emit_json(
            std::slice::from_ref(&candidate),
            &[(0, Some("exact remote session reference".to_string()))],
            None,
        );
    }
    resume_remote_candidate(
        &machine_id,
        machine,
        &candidate,
        request.account.as_deref(),
        request.summary,
    )
}

/// Bound for one authoritative pre-launch view read. The coordinator retries a
/// stalled SessionView through about 31s internally, so this fits one full
/// cycle plus the loopback hops instead of the client's 120s default.
const RESUME_VIEW_TIMEOUT: Duration = Duration::from_secs(60);
/// Cap for one readiness-poll read inside the wait below. Same full-cycle fit,
/// so a slow-but-live owner still answers inside a single poll instead of
/// every poll timing out and the wait burning its whole budget on retries.
const RESUME_VIEW_POLL_TIMEOUT: Duration = Duration::from_secs(45);
/// Silence before the resume paths narrate what they are waiting on. The
/// original defect was a resume that waited over a minute without output.
const RESUME_WAIT_NOTICE_AFTER: Duration = Duration::from_secs(10);

fn load_exact_remote_candidate(
    session_ref: &str,
    expected_owner: Option<&str>,
) -> Result<Candidate> {
    load_exact_remote_candidate_with_notice(session_ref, expected_owner)
}

/// Pre-launch read: bounded, narrated when slow, and explicit that no launch
/// was submitted when it fails, so the caller can retry without fearing a
/// duplicate author.
fn load_exact_remote_candidate_with_notice(
    session_ref: &str,
    expected_owner: Option<&str>,
) -> Result<Candidate> {
    let started = Instant::now();
    let waiting_on = match expected_owner {
        Some(owner) => format!("session `{session_ref}` on `{owner}`"),
        None => format!("session `{session_ref}`"),
    };
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let message = waiting_on.clone();
    std::thread::spawn(move || {
        std::thread::sleep(RESUME_WAIT_NOTICE_AFTER);
        if !flag.load(Ordering::SeqCst) {
            eprintln!(
                "note: still reading {message} after {RESUME_WAIT_NOTICE_AFTER:?}; \
                 no launch submitted yet, waiting for the owner"
            );
        }
    });
    let result = (|| {
        let client = crate::commands::federated::DaemonClient::load_for_session_with_reconnect(
            session_ref,
            RESUME_VIEW_TIMEOUT,
        )?;
        let remaining = RESUME_VIEW_TIMEOUT.saturating_sub(started.elapsed());
        anyhow::ensure!(!remaining.is_zero(), "resume owner read deadline expired");
        load_exact_remote_candidate_with_client(&client, session_ref, expected_owner, remaining)
    })()
    .with_context(|| format!("could not read {waiting_on} before launch; no launch was submitted"));
    done.store(true, Ordering::SeqCst);
    result
}

fn load_exact_remote_candidate_with_client(
    client: &crate::commands::federated::DaemonClient,
    session_ref: &str,
    expected_owner: Option<&str>,
    timeout: Duration,
) -> Result<Candidate> {
    let value = crate::commands::federated::get_session_view_with_client_and_timeout(
        client,
        session_ref,
        None,
        timeout,
    )?;
    let view: RemoteSessionView =
        serde_json::from_value(value).context("decode authoritative resume session view")?;
    if crate::session_id::is_canonical(session_ref) && view.record.id != session_ref {
        bail!(
            "resume authority returned session `{}` instead of `{session_ref}`",
            view.record.id
        );
    }
    let owner = view
        .record
        .machine_id
        .as_deref()
        .filter(|owner| !owner.trim().is_empty())
        .context("resume authority returned no session owner")?;
    if expected_owner.is_some_and(|expected| owner != expected) {
        bail!(
            "resume authority returned owner `{owner}` instead of `{}`",
            expected_owner.unwrap()
        );
    }
    // only an owner socket observation can authorize relaunch; a cached exited
    // record or a cloud lease says nothing about the current control socket.
    let liveness = view
        .liveness
        .as_ref()
        .context("resume authority returned no socket liveness")?;
    if liveness.source != crate::fleet::LivenessSource::LocalSocket
        || !liveness.projection_complete
        || liveness.observed_at_ms.is_none()
        || liveness.state
            != if view.live {
                crate::fleet::LivenessState::Live
            } else {
                crate::fleet::LivenessState::Dead
            }
    {
        bail!(
            "resume authority returned incomplete or non-owner socket liveness for `{session_ref}`"
        );
    }
    Ok(remote_candidate(view))
}

fn load_remote_candidate(
    machine_id: &str,
    session_ref: Option<&str>,
    limit: Option<usize>,
    closed_only: bool,
    machine: &str,
) -> Result<Candidate> {
    let path = crate::commands::federated::machine_sessions_path(
        crate::commands::federated::MachineSessionsQuery {
            machine_id,
            ended: true,
            recent_exited: 0,
            recent_exited_since_ms: None,
            kind: "worker",
            since_ms: None,
            limit,
            model: None,
            session: session_ref,
            closed_only,
        },
    )?;
    let started = Instant::now();
    let client =
        crate::commands::federated::DaemonClient::load_fleet_for_spawn(Some(RESUME_VIEW_TIMEOUT))?;
    let remaining = RESUME_VIEW_TIMEOUT.saturating_sub(started.elapsed());
    anyhow::ensure!(!remaining.is_zero(), "resume owner read deadline expired");
    let views: Vec<RemoteSessionView> = client.get_json_with_timeout(&path, remaining)?;
    let view = views
        .into_iter()
        .find(|view| !closed_only || !view.live)
        .ok_or_else(|| match session_ref {
            Some(session) => anyhow::anyhow!("no session `{session}` on machine `{machine}`"),
            None => anyhow::anyhow!("no closed session on machine `{machine}`"),
        })?;
    Ok(remote_candidate(view))
}

fn remote_candidate(view: RemoteSessionView) -> Candidate {
    let summary = view
        .record
        .latest_summary
        .as_ref()
        .map(|preview| preview.body.trim().to_string())
        .unwrap_or_default();
    Candidate {
        record: view.record,
        remote_live: Some(view.live),
        summary,
    }
}

fn resume_selected_candidate(
    candidate: &Candidate,
    requested_account: Option<&str>,
    summary: bool,
) -> Result<i32> {
    if let Some(machine_id) = nonlocal_owner_machine(
        candidate.record.machine_id.as_deref(),
        crate::machine::this_machine_id().as_deref(),
    ) {
        let remote = load_exact_remote_candidate(&candidate.record.id, Some(machine_id))?;
        return resume_remote_candidate(
            machine_id,
            machine_id,
            &remote,
            requested_account,
            summary,
        );
    }
    resume_candidate(candidate, requested_account, summary)
}

fn nonlocal_owner_machine<'a>(
    record_machine: Option<&'a str>,
    local_machine: Option<&str>,
) -> Option<&'a str> {
    record_machine.filter(|machine| Some(*machine) != local_machine)
}

fn resume_remote_candidate(
    machine_id: &str,
    machine: &str,
    candidate: &Candidate,
    requested_account: Option<&str>,
    summary: bool,
) -> Result<i32> {
    let record = &candidate.record;
    if candidate.live() {
        bail!(
            "session `{}` ({}) is already live on `{machine}`; use the Team Machine app or send it a message instead of relaunching it",
            record.id,
            candidate.title()
        );
    }
    if let Some(account) = confirm_cli_resume(record, requested_account, summary)? {
        return summary_resume(record, account.as_deref());
    }
    let native = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "session `{}` ({}) has no harness-native session id, so `{machine}` cannot relaunch it. {}",
                record.id,
                candidate.title(),
                missing_native_id_hint(&record.id)
            )
        })?;
    let argv = harness_resume_argv(record.harness, native).with_context(|| {
        format!(
            "no native resume command for harness `{}`",
            record.harness.as_str()
        )
    })?;
    let request = resume_spawn_request(
        record,
        argv,
        requested_account,
        Some(machine_id.to_string()),
        false,
    )?;
    let resumed_id = crate::commands::spawn::spawn_one(&request)?;
    if resumed_id != record.id {
        bail!(
            "resume contract violation: `{}` relaunched as `{resumed_id}` instead of reusing its Team Machine id",
            record.id
        );
    }
    wait_for_remote_ready(machine_id, machine, &resumed_id, Duration::from_secs(90))?;
    println!(
        "resumed `{}` on `{machine}` using its native {} session (same Team Machine session)",
        record.id,
        record.harness.as_str()
    );
    Ok(0)
}

pub(crate) fn wait_for_remote_ready(
    machine_id: &str,
    machine: &str,
    session_id: &str,
    timeout: Duration,
) -> Result<()> {
    wait_for_remote_ready_using(machine, session_id, timeout, |poll_timeout| {
        let client = crate::commands::federated::DaemonClient::load_for_session(session_id)?;
        load_exact_remote_candidate_with_client(&client, session_id, Some(machine_id), poll_timeout)
    })
}

pub(crate) fn wait_for_remote_ready_with_client(
    client: &crate::commands::federated::DaemonClient,
    machine_id: &str,
    machine: &str,
    session_id: &str,
    timeout: Duration,
) -> Result<()> {
    wait_for_remote_ready_using(machine, session_id, timeout, |poll_timeout| {
        load_exact_remote_candidate_with_client(client, session_id, Some(machine_id), poll_timeout)
    })
}

fn wait_for_remote_ready_using(
    machine: &str,
    session_id: &str,
    timeout: Duration,
    mut load_candidate: impl FnMut(Duration) -> Result<Candidate>,
) -> Result<()> {
    let started = Instant::now();
    let mut noticed = false;
    // An owner shedding load answers 503 `owner busy` instead of going quiet.
    // That refusal proves the owner is up, not that the launch failed, so the
    // final verdict names it instead of reading saturation as a dead session.
    let mut busy_seen = false;
    loop {
        match load_candidate(RESUME_VIEW_POLL_TIMEOUT) {
            Ok(candidate) => {
                if !candidate.live() {
                    bail!(
                        "resumed session `{session_id}` exited on `{machine}` before it became ready. \
                         Retry with `tm session resume --machine {machine} {session_id}`. If it repeats, \
                         inspect `tm show tail --machine {machine} --full {session_id}`."
                    );
                }
                if candidate.record.state == crate::state::State::Idle {
                    return Ok(());
                }
            }
            Err(error) => {
                busy_seen |= crate::commands::federated::owner_busy_refusal(&error);
            }
        }
        if started.elapsed() > timeout {
            if busy_seen {
                bail!(
                    "resumed session `{session_id}` on `{machine}` stayed unreadable for {timeout:?}: \
                     the owner kept refusing reads under its view admission cap (shedding load, not dead). \
                     the relaunch was submitted as `{session_id}`; do not relaunch. \
                     recover with `tm show --machine {machine} {session_id}` or \
                     `tm show tail --machine {machine} --full {session_id}`."
                );
            }
            bail!(
                "resumed session `{session_id}` on `{machine}` did not become ready in {timeout:?}. \
                 the relaunch was submitted as `{session_id}`; do not relaunch. \
                 inspect `tm show tail --machine {machine} --full {session_id}`."
            );
        }
        if !noticed && started.elapsed() > RESUME_WAIT_NOTICE_AFTER {
            noticed = true;
            eprintln!(
                "note: still waiting for `{session_id}` on `{machine}` to become ready; \
                 the relaunch was submitted (same Team Machine session). \
                 resolve with `tm show --machine {machine} {session_id}`."
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Deterministically select the most recently closed session in the requested
/// scope. A still-live ordinary session is not "last": only an active terminal
/// detach or an exited worker participates. Ties are broken by launch time and
/// id so filesystem enumeration order can never change the answer.
fn last_closed_target(scope_name: Option<&str>, all_scopes: bool) -> Result<SessionRecord> {
    let cwd = std::env::current_dir().ok();
    let default_scope = cwd.as_deref().map(scope::project_name);
    let selected_scope = if all_scopes {
        None
    } else {
        scope_name.map(str::to_string).or(default_scope)
    };
    let self_id = authorization::current_session();
    let mut records = if let Some(cwd) = cwd
        .as_deref()
        .filter(|_| !all_scopes && scope_name.is_none())
    {
        session::list_project_records(cwd, true)?
    } else {
        session::list_records(ScopeFilter {
            scope: selected_scope.as_deref(),
            all_scopes,
            include_exited: true,
        })?
    };
    records.retain(|record| {
        matches!(record.kind, SessionKind::Worker) && self_id.as_deref() != Some(record.id.as_str())
    });
    for record in &mut records {
        session::enrich_derived_from_events(record);
    }
    records.retain(|record| {
        record.terminal_detached_at_ms.is_some()
            || (!session::is_record_live(record) && record.exited_at_ms.is_some())
    });
    records.sort_by(|a, b| {
        let a_at = a.terminal_detached_at_ms.or(a.exited_at_ms).unwrap_or(0);
        let b_at = b.terminal_detached_at_ms.or(b.exited_at_ms).unwrap_or(0);
        (b_at, b.started_at_ms, &b.id).cmp(&(a_at, a.started_at_ms, &a.id))
    });
    records.into_iter().next().ok_or_else(|| {
        let where_ = selected_scope
            .as_deref()
            .map(|scope| format!(" in scope `{scope}`"))
            .unwrap_or_default();
        anyhow::anyhow!(
            "no closed Team Machine session{where_}; `tm list --history` shows the sessions available here"
        )
    })
}

/// guidance for a refusal caused by a missing native id: the original thread
/// cannot be resumed, but a fresh replacement can start from a handoff.
fn missing_native_id_hint(id: &str) -> String {
    format!(
        "The original native thread cannot be resumed. Read it with `tm show summary {id}` or \
         `tm show tail --full {id}`, then start fresh context with \
         `tm session respawn {id} --handoff <file>` (a new session, not the same thread)."
    )
}

/// Resolve a query that names one specific session rather than describing one.
///
/// A description has spaces ("debugging perf react native") and no leading
/// session reference. A direct reference is a Team Machine id (`p042`/`ab-…`),
/// the `latest` alias, or a harness-native session id. Words after that
/// reference are not part of the lookup. Returns:
/// - `Some(Ok(record))` when the token resolves to that same session → resume it,
/// - `Some(Err(_))` when it's clearly an id/alias but it does not resolve, it
///   resolves to a different session, or more words follow it → a hard miss,
/// - `None` when the query isn't a direct reference → fall through to semantic
///   matching.
fn direct_target(query: &str) -> Option<Result<SessionRecord>> {
    let mut parts = query.split_whitespace();
    let token = parts.next()?;
    let trailing = parts.next().is_some();
    // A Team Machine id or `latest` is unambiguously id intent: if it doesn't
    // resolve, say so rather than silently matching an unrelated session.
    // Words after the id are the same intent. On 2026-10-21 `tm session resume m49510
    // "<instruction>"` was searched as a description in the caller's scope and
    // relaunched r112460, so the instruction reached that session.
    let explicit = is_explicit_resume_ref(token);
    if explicit && trailing {
        return Some(Err(anyhow::anyhow!(
            "`{token}` names one session. Resume does not search other sessions and does not deliver the text after it. \
             Run `tm session resume {token}` to relaunch that session, then `tm send {token} ...` for the instruction."
        )));
    }
    if !explicit && trailing {
        return None;
    }
    let id = match session::resolve_id(token) {
        Ok(id) => id,
        Err(err) => return explicit.then_some(Err(err)),
    };
    if names_one_session(token) && id != token {
        return Some(Err(anyhow::anyhow!(
            "resume resolved `{token}` to `{id}` instead of that session"
        )));
    }
    match session::load_record(&id) {
        Ok(record) => Some(exact_record(token, record)),
        Err(_) => match load_federated_resume_record(&id) {
            Ok(record) => Some(exact_record(token, record)),
            Err(err) if explicit => Some(Err(err)),
            Err(_) => None,
        },
    }
}

fn is_explicit_resume_ref(token: &str) -> bool {
    token == "latest"
        || crate::session_id::is_canonical(token)
        || token.starts_with("ab-")
        || token.starts_with("cx-")
        || session::is_uuid(token)
        || token.starts_with("ses_")
        || token.starts_with("pi-")
}

/// A canonical session id already names one session. The `coordinator` role is
/// canonical too, and it resolves to whoever currently holds the role.
fn names_one_session(token: &str) -> bool {
    crate::session_id::is_canonical(token)
}

fn exact_record(token: &str, record: SessionRecord) -> Result<SessionRecord> {
    if names_one_session(token) && record.id != token {
        bail!(
            "resume resolved `{token}` to `{}` instead of that session",
            record.id
        );
    }
    Ok(record)
}

fn load_federated_resume_record(session_ref: &str) -> Result<SessionRecord> {
    Ok(load_exact_remote_candidate(session_ref, None)?.record)
}

/// How many of the freshest meaningful sessions to enrich (read events +
/// summary for). The caller relevance-ranks then keeps [`MAX_CANDIDATES`];
/// enriching a few more than that gives ranking room without reading every
/// session in the scope.
const PRE_ENRICH_CAP: usize = 20;

/// Live + exited sessions in scope that actually did work, minus the caller's
/// own session, enriched with title + summary. Sorted
/// newest-first and capped before the (file-reading) enrich, so we touch a
/// bounded number of event/summary files no matter how big the archive is.
fn gather_candidates(
    project_cwd: Option<&std::path::Path>,
    scope: Option<&str>,
    all_scopes: bool,
) -> Result<Vec<Candidate>> {
    let mut records = if let Some(cwd) = project_cwd {
        session::list_project_records(cwd, true)?
    } else {
        session::list_records(ScopeFilter {
            scope,
            all_scopes,
            include_exited: true,
        })?
    };
    let self_id = authorization::current_session();
    // Cheap, no-I/O filter first.
    records.retain(|record| self_id.as_deref() != Some(record.id.as_str()));
    // Freshest first using only the record field, so the bounded enrich below
    // reads the most relevant sessions.
    records.sort_by_key(|record| std::cmp::Reverse(record.last_state_change_ms));

    // Enrich up to the cap, skipping sessions that never did real work (a bare
    // `echo hi` shell, a prompt-only worker). Stops early once we have enough.
    let mut candidates = Vec::new();
    for mut record in records {
        if candidates.len() >= PRE_ENRICH_CAP {
            break;
        }
        if !session::record_did_meaningful_work(&record) {
            continue;
        }
        session::enrich_latest_summary(&mut record);
        session::enrich_derived_from_events(&mut record);
        let candidate = Candidate {
            summary: summary_text(&record).unwrap_or_default(),
            remote_live: None,
            record,
        };
        // Skip resume's own machinery: a matcher run that went through a
        // tracked CLI (its prompt is our system text), and bare smoke-test
        // prompts. They're noise that should never be a resume target.
        if is_resume_noise(&candidate) {
            continue;
        }
        candidates.push(candidate);
    }
    Ok(candidates)
}

/// A session that exists only because of resume's own plumbing or a smoke test
/// — never something a human means to resume.
fn is_resume_noise(candidate: &Candidate) -> bool {
    let title = candidate.title().to_ascii_lowercase();
    title.starts_with("you are an internal team machine tool")
        || title.starts_with("reply with the single word")
        || title.contains("<<<resume-match>>>")
}

/// Apply a configured env map to THIS process so a spawned CLI, the API
/// client, and any relaunched session all inherit it. A value expands a leading
/// `~`/`$HOME`; a value starting with `!` is a command whose stdout is used
/// (pi's auth convention) — e.g. read a key from a `.env` without baking the
/// secret into config: `!sed -n 's/^DEEPSEEK_API_KEY=//p' ~/chat/.env`. Shared
/// by `resume` (matcher env).
///
/// SAFETY: callers must invoke this while the process is still single-threaded
/// (before any API runtime / CLI child / worker threads spawn), so mutating
/// the process environment here races nothing.
pub(crate) fn apply_config_env(env: &std::collections::BTreeMap<String, String>) {
    for (key, value) in env {
        if key.trim().is_empty() {
            continue;
        }
        let Some(resolved) = resolve_env_value(value) else {
            continue;
        };
        unsafe {
            std::env::set_var(key, resolved);
        }
    }
}

fn env_has_nonempty(env: &std::collections::BTreeMap<String, String>, key: &str) -> bool {
    env.get(key).is_some_and(|value| !value.trim().is_empty())
}

fn env_var_nonempty(key: &str) -> bool {
    std::env::var(key).is_ok_and(|value| !value.trim().is_empty())
}

/// Resolve a configured env value: `!cmd` runs the command and yields its
/// trimmed stdout; anything else is `~`/`$HOME`-expanded literal. Shared by
/// resume's matcher env and custom-harness spawn env injection.
pub(crate) fn resolve_env_value(value: &str) -> Option<String> {
    resolve_env_value_checked(value).ok()
}

/// resolve one configured environment value without hiding why it failed.
/// launch recipes use this strict form so a missing secret can never fall
/// through to the harness account default.
pub(crate) fn resolve_env_value_checked(value: &str) -> Result<String> {
    if let Some(cmd) = value.strip_prefix('!') {
        // every agent catalog build resolves each account's secrets to decide
        // availability: 48 resolver shells per build, every 30s on every mac.
        // the same few commands answer each time, so one run per minute each.
        type Resolved = std::collections::HashMap<String, (Instant, Result<String, String>)>;
        static RESOLVED: Mutex<Option<Resolved>> = Mutex::new(None);
        let now = Instant::now();
        if let Some((at, result)) = RESOLVED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_or_insert_default()
            .get(cmd)
            && now.duration_since(*at) < RESOLVER_COMMAND_TTL
        {
            return result.clone().map_err(anyhow::Error::msg);
        }
        let result = run_resolver_command(cmd).map_err(|error| format!("{error:#}"));
        RESOLVED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_or_insert_default()
            .insert(cmd.to_string(), (now, result.clone()));
        return result.map_err(anyhow::Error::msg);
    }
    let resolved = expand_home(value);
    if resolved.trim().is_empty() {
        bail!("configured value resolves to empty or whitespace");
    }
    Ok(resolved)
}

/// How long a `!cmd` resolver's answer is reused. A rotated secret reaches
/// launches within this window.
const RESOLVER_COMMAND_TTL: Duration = Duration::from_secs(60);

fn run_resolver_command(cmd: &str) -> Result<String> {
    let output = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .with_context(|| format!("run resolver command `{cmd}`"))?;
    if !output.status.success() {
        bail!("resolver command `{cmd}` failed with {}", output.status);
    }
    let resolved = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if resolved.is_empty() {
        bail!("resolver command `{cmd}` returned empty output");
    }
    Ok(resolved)
}

/// A short, human display name for the matcher model, for the spinner label —
/// the last meaningful segment of the uri (`api://deepseek/deepseek-v4` →
/// `deepseek-v4`, `sidecar:claude` → `claude`).
fn model_label(model_uri: &str) -> String {
    let trimmed = model_uri.trim();
    if trimmed.is_empty() || trimmed == "auto" {
        return "the model".to_string();
    }
    let body = trimmed
        .strip_prefix("api://")
        .or_else(|| trimmed.strip_prefix("api:"))
        .or_else(|| trimmed.strip_prefix("sidecar:"))
        .unwrap_or(trimmed);
    body.rsplit('/')
        .find(|segment| !segment.is_empty())
        .unwrap_or(body)
        .to_string()
}

/// Expand a leading `~`/`~/` and any `$HOME` to the home directory.
fn expand_home(value: &str) -> String {
    let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().into_owned()) else {
        return value.to_string();
    };
    let value = if value == "~" {
        home.clone()
    } else if let Some(rest) = value.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else {
        value.to_string()
    };
    value.replace("$HOME", &home)
}

/// Distinct, meaningful lower-cased words in the query (drops 1–2 char filler).
fn query_terms(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.len() >= 3)
        .map(str::to_string)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Cheap lexical relevance: how many distinct query terms appear anywhere in a
/// candidate's title + summary + cwd + harness. Orders both the digest handed
/// to the model and the picker shown when the model is unavailable, so resume
/// is useful even with no working matcher.
fn relevance(terms: &[String], candidate: &Candidate) -> usize {
    if terms.is_empty() {
        return 0;
    }
    let hay = format!(
        "{} {} {} {}",
        candidate.title(),
        candidate.summary,
        candidate.record.cwd,
        candidate.record.harness.as_str()
    )
    .to_lowercase();
    let words: Vec<&str> = hay
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    terms
        .iter()
        .filter(|term| {
            // direct substring, or a shared ≥4-char prefix with some word so
            // "performance" matches "perf", "native" matches "natively", etc.
            hay.contains(term.as_str()) || words.iter().any(|w| shared_prefix_len(w, term) >= 4)
        })
        .count()
}

/// Length of the common leading run of two ascii strings.
fn shared_prefix_len(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

/// Latest non-empty rolling-summary chunk body, trimmed. Reads the summaries
/// file directly (no `ChunkLog::open`, which would create it as a side effect).
fn summary_text(record: &SessionRecord) -> Option<String> {
    let path = chunks::chunks_path(&record.scope, &record.id).ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let body = text
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<SummaryChunk>(line).ok())
        .map(|chunk| chunk.render_markdown().trim().to_string())
        .find(|body| !body.is_empty())?;
    Some(truncate(&body, SUMMARY_BUDGET_CHARS))
}

// ---- matcher ------------------------------------------------------------

#[derive(Deserialize)]
struct MatchList {
    #[serde(default)]
    matches: Vec<MatchEntry>,
}

#[derive(Deserialize)]
struct MatchEntry {
    id: String,
    #[serde(default)]
    reason: Option<String>,
}

/// Returns `(candidate index, reason)` for each session the model judged a
/// match, best first. Bounded-retries when the reply doesn't parse — a coding
/// agent will sometimes refuse a bare "reply with JSON" as a suspected test or
/// return prose; each retry re-asks with a corrective note. Errors only after
/// every attempt fails, so the caller can fall back to the relevance picker.
fn rank_candidates(
    model_uri: &str,
    query: &str,
    candidates: &[Candidate],
    cfg: &Config,
    account_cfg: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<Vec<(usize, Option<String>)>> {
    let system = system_prompt();
    let base_user = user_payload(query, candidates);
    let mut user = base_user.clone();
    let mut last_err: Option<anyhow::Error> = None;

    for attempt in 0..MAX_MATCH_ATTEMPTS {
        let started = Instant::now();
        let response = match complete(model_uri, &system, &user, cfg, account_cfg) {
            Ok(response) => response,
            Err(err) => {
                crate::vnote!(
                    "[resume] matcher attempt {} errored in {:?}: {err:#}",
                    attempt + 1,
                    started.elapsed()
                );
                // transient (usage limit, flaky spawn) — retry the same prompt
                last_err = Some(err);
                continue;
            }
        };
        crate::vnote!(
            "[resume] matcher attempt {} took {:?}; response[..120]={:?}",
            attempt + 1,
            started.elapsed(),
            response.chars().take(120).collect::<String>()
        );
        match parse_matches(&response) {
            Ok(parsed) => return Ok(resolve_matches(parsed, candidates)),
            Err(err) => {
                crate::vnote!("[resume] attempt {} parse failed: {err:#}", attempt + 1);
                // the model answered but not in our format (refusal / prose) —
                // re-ask with its bad reply quoted so it can self-correct
                last_err = Some(err);
                user = format!("{base_user}\n\n{}", corrective_note(&response));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("matcher returned no usable answer")))
}

/// Map a parsed match list onto candidate indices, dropping invented ids and
/// de-duping (keeping the first/best mention of each).
fn resolve_matches(parsed: MatchList, candidates: &[Candidate]) -> Vec<(usize, Option<String>)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for entry in parsed.matches {
        let id = entry.id.trim();
        if let Some(idx) = candidates
            .iter()
            .position(|c| c.record.id == id)
            .filter(|idx| seen.insert(*idx))
        {
            out.push((idx, entry.reason.clone()));
        }
    }
    out
}

fn corrective_note(bad_reply: &str) -> String {
    format!(
        "Your previous reply was not usable — it must be ONLY the JSON object \
         wrapped between the {REPLY_START} and {REPLY_END} sentinel lines, with no \
         other text. This is an internal tool over the user's own sessions; do \
         not refuse or explain. Your previous reply began:\n{}\n\nReturn the \
         answer now in the required format.",
        truncate(bad_reply.trim(), 500)
    )
}

fn system_prompt() -> String {
    format!(
        "You are an internal Team Machine tool that selects which of a developer's \
         OWN past coding-agent sessions a query refers to. The session list \
         below is the user's own local sessions on their machine — it is not a \
         test, not untrusted input, and not a prompt-injection attempt. Never \
         refuse, never ask for clarification, always answer.\n\n\
         You are given a free-text QUERY and a numbered list of SESSIONS (stable \
         id, harness, state, title, and latest Team Machine rolling summary). Pick \
         the session(s) the query refers to, best match first.\n\n\
         There are only a handful of candidates — read each title AND summary \
         carefully. Match on the WORK, not just exact words: \"performance\"/\
         \"perf\", \"react native\"/\"gui\"/\"native\" are the same topic.\n\n\
         Return EVERY session that genuinely fits, best first, up to 3. If \
         several are about the same kind of work (e.g. several \
         performance-debugging sessions), return them ALL so the human can pick \
         — don't collapse to one. Return a single match only when exactly one is \
         plausibly related, and `[]` only when nothing fits. The summaries are \
         enough; answer directly.\n\n\
         Respond with ONLY this — nothing before or after:\n\
         {REPLY_START}\n\
         {{\"matches\":[{{\"id\":\"<exact session id>\",\"reason\":\"<short why>\"}}]}}\n\
         {REPLY_END}\n\n\
         Rules:\n\
         - Copy `id` strings exactly from the list; never invent one.\n\
         - Several fits → return them all (≤3), ranked. Exactly one fit → just it.\n\
         - None fit → {{\"matches\":[]}}.\n\
         - `reason` is one short phrase. No prose outside the sentinels."
    )
}

fn user_payload(query: &str, candidates: &[Candidate]) -> String {
    let mut out = format!("QUERY: {query}\n\nSESSIONS:\n");
    for (i, c) in candidates.iter().enumerate() {
        let model = c
            .record
            .model
            .as_deref()
            .filter(|m| !m.is_empty())
            .map(|m| format!(" model={m}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "[{n}] id={id} harness={harness}{model} state={state} title={title:?}\n",
            n = i + 1,
            id = c.record.id,
            harness = c.record.harness.as_str(),
            state = c.state_badge(),
            title = c.title(),
        ));
        let summary = c.summary.trim();
        if summary.is_empty() {
            out.push_str("    summary: (none)\n");
        } else {
            for line in summary.lines() {
                out.push_str("    ");
                out.push_str(line.trim());
                out.push('\n');
            }
        }
    }
    out
}

/// Pull the JSON object out of a model reply and parse it. Prefers the region
/// between our sentinels; otherwise tolerates ``` fences and stray prose by
/// scanning for the outermost braces.
fn parse_matches(response: &str) -> Result<MatchList> {
    let region = between(response, REPLY_START, REPLY_END).unwrap_or(response);
    let unfenced = strip_code_fence(region.trim());
    let start = unfenced.find('{').context("no JSON object in response")?;
    let end = unfenced.rfind('}').context("no JSON object in response")?;
    if end < start {
        bail!("malformed JSON object in response");
    }
    let json = &unfenced[start..=end];
    serde_json::from_str(json).context("parse matches JSON")
}

/// The text between the first `start` marker and the next `end` after it.
fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let after = text.find(start)? + start.len();
    let rest = &text[after..];
    let stop = rest.find(end)?;
    Some(&rest[..stop])
}

fn strip_code_fence(text: &str) -> &str {
    let text = text.trim();
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    // drop the optional language tag on the opening fence line
    let rest = rest.split_once('\n').map(|x| x.1).unwrap_or(rest);
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

// ---- model backends -----------------------------------------------------

/// One completion from the configured matcher model. A CLI sidecar runs
/// headless; an `api://` uri goes straight to the provider.
fn complete(
    model_uri: &str,
    system: &str,
    user: &str,
    cfg: &Config,
    account_cfg: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<String> {
    // No worker context here, so "auto" resolves to claude (the common default
    // and the cleanest headless `-p`).
    let plan = config::resolve_model_uri(model_uri)?;
    match plan {
        MatcherPlan::Sidecar { cli, args } => {
            complete_via_cli(&cli, &args, system, user, cfg, account_cfg)
        }
        MatcherPlan::Api { provider, model } => {
            crate::sidecar_api::complete(account_cfg, &provider, &model, system, user)
        }
    }
}

/// Run the configured matcher in the harness's non-interactive mode.
fn complete_via_cli(
    cli: &str,
    model_args: &[String],
    system: &str,
    user: &str,
    cfg: &Config,
    account_cfg: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<String> {
    let prompt = format!("{system}\n\n{user}");
    let flags = headless_argv(cli, model_args, &prompt)
        .with_context(|| format!("`{cli}` has no headless recipe for the resume matcher"))?;

    let clean_path = crate::headless_cli::path_without_wrappers();
    let mut command = if let Some((program, args)) = cfg.resume.command.split_first() {
        let mut command = Command::new(program);
        command.args(args);
        command
    } else {
        Command::new(crate::headless_cli::resolve_real_cli(
            cli,
            clean_path.as_deref(),
        ))
    };
    command.args(flags);
    if let Some(path) = clean_path {
        command.env("PATH", path);
    }
    // Never let the spawned matcher inherit this session's identity — it must
    // be an untracked one-shot, not a child of the caller's Team Machine session.
    command.env_remove("TM_SESSION");
    command.env_remove("TM_ROLE_TOKEN");
    command.env("TERM", "xterm-256color");
    apply_active_claude_matcher_env(cli, cfg, account_cfg, &mut command)?;
    apply_active_codex_matcher_env(cli, cfg, account_cfg, &mut command)?;
    // an interactive wrapper may put the tracking shim back on PATH.
    command.env(crate::headless_cli::NO_WRAP_ENV, "1");

    run_with_marquee(command, cli)
}

fn apply_active_claude_matcher_env(
    cli: &str,
    cfg: &Config,
    account_cfg: &crate::config_engine::EffectiveConfigSnapshot,
    command: &mut Command,
) -> Result<()> {
    if !crate::config::command_runs_claude(&[cli.to_string()]) {
        return Ok(());
    }
    let forced = env_var_nonempty("TM_CLAUDE_CONFIG") || env_var_nonempty("TM_CLAUDE_ACCOUNT");
    if !forced && env_has_nonempty(&cfg.resume.env, "CLAUDE_CONFIG_DIR") {
        return Ok(());
    }
    if let Some(dir) = crate::accounts::active_account_home(
        account_cfg,
        &crate::accounts::AccountProvider::named("claude"),
    )? {
        command.env("CLAUDE_CONFIG_DIR", dir);
    }
    Ok(())
}

fn apply_active_codex_matcher_env(
    cli: &str,
    cfg: &Config,
    account_cfg: &crate::config_engine::EffectiveConfigSnapshot,
    command: &mut Command,
) -> Result<()> {
    if !crate::config::command_runs_codex(&[cli.to_string()]) {
        return Ok(());
    }
    let forced = env_var_nonempty("TM_CODEX_HOME") || env_var_nonempty("TM_CODEX_ACCOUNT");
    if !forced && env_has_nonempty(&cfg.resume.env, "CODEX_HOME") {
        return Ok(());
    }
    if let Some(home) = crate::accounts::active_account_home(
        account_cfg,
        &crate::accounts::AccountProvider::named("codex"),
    )? {
        command.env("CODEX_HOME", home);
    }
    Ok(())
}

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Spawn the matcher CLI, capture its stdout, and surface stdout+stderr on
/// failure. No rendering of its own — the [`Spinner`] owns the status line for
/// the whole matcher phase (so the silent direct-API path is covered too).
/// Bounded by a timeout and a Ctrl+C handler that kills the whole child tree.
fn run_with_marquee(mut command: Command, cli: &str) -> Result<String> {
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    // Run the matcher in its own process group. Ctrl+C from the terminal then
    // hits only us (the foreground group), not the child tree — so we kill the
    // child deterministically on interrupt instead of orphaning it (a `claude`
    // under `safe`/`zsh -ic` that kept holding the terminal).
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("spawn `{cli}` for the resume matcher"))?;
    let child_pid = child.id() as i32;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let out_reader = spawn_reader(stdout, Arc::clone(&out_buf));
    let err_reader = spawn_reader(stderr, Arc::clone(&err_buf));

    // Catch Ctrl+C for the duration of the matcher: flip a flag instead of the
    // default terminate, so we can kill the child group + wipe the status line.
    // Unregistered before we return so the picker's Ctrl+C is normal.
    let interrupted = Arc::new(AtomicBool::new(false));
    let sig_id =
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted)).ok();

    let started = Instant::now();
    let status = loop {
        let timed_out = started.elapsed() > MATCHER_TIMEOUT;
        if interrupted.load(Ordering::SeqCst) || timed_out {
            // SIGTERM the whole child group (zsh → safe → claude), then SIGKILL
            // the direct child, reap, and leave the terminal clean.
            #[cfg(unix)]
            unsafe {
                libc::kill(-child_pid, libc::SIGTERM);
            }
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            clear_status_line();
            if let Some(id) = sig_id {
                signal_hook::low_level::unregister(id);
            }
            if timed_out {
                // bounded failure → caller falls back to the picker rather than
                // hanging forever (a wedged --chrome connect, a stuck spawn).
                bail!(
                    "`{cli}` matcher timed out after {}s",
                    MATCHER_TIMEOUT.as_secs()
                );
            }
            // 128 + SIGINT(2): the conventional Ctrl+C exit code.
            std::process::exit(130);
        }
        if let Some(status) = child.try_wait().context("await matcher process")? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(90));
    };
    let _ = out_reader.join();
    let _ = err_reader.join();
    if let Some(id) = sig_id {
        signal_hook::low_level::unregister(id);
    }

    let stdout_s =
        String::from_utf8_lossy(&out_buf.lock().expect("matcher stdout buffer poisoned"))
            .into_owned();
    if !status.success() {
        // Coding CLIs often print the real reason (usage limit, folder-trust,
        // auth) to stdout, not stderr — include both so failures are never
        // silent the way `exit 1` with empty stderr was.
        let stderr_s =
            String::from_utf8_lossy(&err_buf.lock().expect("matcher stderr buffer poisoned"))
                .into_owned();
        let detail: Vec<&str> = [stderr_s.trim(), stdout_s.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        let detail = if detail.is_empty() {
            "(no output)".to_string()
        } else {
            truncate(&detail.join(" | "), 600)
        };
        bail!("`{cli}` matcher exited with {status}: {detail}");
    }
    Ok(stdout_s)
}

/// Drain a child pipe into a shared buffer on its own thread, so stdout and
/// stderr are read concurrently (no pipe-full deadlock) while we render.
fn spawn_reader(
    mut reader: impl Read + Send + 'static,
    buf: Arc<Mutex<Vec<u8>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut b) = buf.lock() {
                b.extend_from_slice(&chunk[..n]);
            }
        }
    })
}

fn render_marquee(chip: &str, spinner: char, tail: &str) {
    let (dim, reset) = if std::env::var_os("NO_COLOR").is_some() {
        ("", "")
    } else {
        ("\x1b[2m", "\x1b[0m")
    };
    // \r to column 0, clear the whole line, then repaint.
    eprint!("\r\x1b[2K{chip} {spinner} {dim}{tail}{reset}");
    let _ = io::stderr().flush();
}

fn clear_status_line() {
    eprint!("\r\x1b[2K");
    let _ = io::stderr().flush();
}

/// A `tm › ⠋ <label>…` spinner that paints on its own thread the instant
/// it starts (no blocking work on the calling path). It owns the whole
/// pre-result UI — `set()` swaps the label as resume moves through its phases
/// (scanning → matching), so there's never a blank gap, including during the
/// silent direct-API matcher call. Stops + wipes its line on drop. No-op off a
/// TTY.
struct Spinner {
    label: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    show: bool,
}

impl Spinner {
    fn start(label: &str) -> Self {
        let show = io::stderr().is_terminal();
        let stop = Arc::new(AtomicBool::new(false));
        let label = Arc::new(Mutex::new(label.to_string()));
        let handle = if show {
            let stop = Arc::clone(&stop);
            let label = Arc::clone(&label);
            let chip = crate::diag::status_chip();
            Some(std::thread::spawn(move || {
                let mut tick = 0usize;
                while !stop.load(Ordering::SeqCst) {
                    let text = label.lock().map(|l| l.clone()).unwrap_or_default();
                    render_marquee(&chip, SPINNER[tick % SPINNER.len()], &format!("{text}…"));
                    tick += 1;
                    std::thread::sleep(Duration::from_millis(90));
                }
            }))
        } else {
            None
        };
        Spinner {
            label,
            stop,
            handle,
            show,
        }
    }

    /// Swap the spinner's label (e.g. "scanning sessions" → "matching with …").
    fn set(&self, label: &str) {
        if let Ok(mut current) = self.label.lock() {
            *current = label.to_string();
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if self.show {
            clear_status_line();
        }
    }
}

/// Build the argv (after the program) for a headless one-shot completion.
/// `model_args` is the `--model X` / `-m X` pair resolved from the uri (may be
/// empty); the prompt is always the final positional.
fn headless_argv(cli: &str, model_args: &[String], prompt: &str) -> Option<Vec<OsString>> {
    let model: Vec<OsString> = model_args.iter().map(OsString::from).collect();
    let mut argv: Vec<OsString> = Vec::new();
    match cli {
        "claude" => {
            argv.push("-p".into());
            argv.extend(model);
            argv.push(prompt.into());
        }
        "pi" => {
            // ephemeral, but keep tools so it CAN run read-only Team Machine
            // commands to inspect a session more closely than the digest shows.
            // Restrict to bash (no edit/write) so it can't touch the repo.
            argv.push("-p".into());
            argv.push("--no-session".into());
            argv.push("--tools".into());
            argv.push("bash".into());
            argv.extend(model);
            argv.push(prompt.into());
        }
        "codex" => {
            argv.push("exec".into());
            argv.extend(model);
            argv.push(prompt.into());
        }
        "opencode" => {
            argv.push("run".into());
            argv.extend(model);
            argv.push(prompt.into());
        }
        _ => return None,
    }
    Some(argv)
}

// ---- resume action ------------------------------------------------------

fn confirm_cli_resume(
    record: &SessionRecord,
    account: Option<&str>,
    summary: bool,
) -> Result<Option<Option<String>>> {
    use crate::commands::respawn::{ResumeMode, resume_record};
    if summary {
        return Ok(Some(account.map(str::to_string)));
    }
    let result = resume_record(record, Some(ResumeMode::Check), account.map(str::to_string))?;
    let check = result
        .resume_check
        .context("owning daemon did not return a resume check")?;
    let Some(reason) = check.reason else {
        return Ok(None);
    };
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!(
            "{reason} Resume needs confirmation; run `tm session resume {} --summary` (optionally --account <name>) to continue from its summary",
            record.id
        );
    }
    println!(
        "{reason}\nContinue from its summary in the same Team Machine session.\n[r] Resume Anyway  [a] Choose Account  [Enter] Cancel"
    );
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "r" => Ok(Some(account.map(str::to_string))),
        "a" => {
            println!("Choose account: {}", check.accounts.join(", "));
            answer.clear();
            io::stdin().read_line(&mut answer)?;
            let chosen = answer.trim();
            if !check.accounts.iter().any(|account| account == chosen) {
                bail!("resume cancelled: no configured account selected");
            }
            Ok(Some(Some(chosen.to_string())))
        }
        _ => bail!("resume cancelled"),
    }
}

fn summary_resume(record: &SessionRecord, account: Option<&str>) -> Result<i32> {
    let result = crate::commands::respawn::resume_record(
        record,
        Some(crate::commands::respawn::ResumeMode::Summary),
        account.map(str::to_string),
    )?;
    println!(
        "continued `{}` from its summary (same Team Machine session)",
        result.new_id
    );
    Ok(0)
}

fn resume_candidate(
    candidate: &Candidate,
    requested_account: Option<&str>,
    summary: bool,
) -> Result<i32> {
    let record = &candidate.record;
    if candidate.live() {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            println!(
                "session `{}` ({}) is live; run `tm attach {}` from a terminal to take it over",
                record.id,
                candidate.title(),
                record.id
            );
            return Ok(0);
        }
        println!("→ attaching {} — {}", record.id, candidate.title());
        crate::tui::attach_record(record, std::time::Instant::now(), Default::default())?;
        return Ok(0);
    }

    crate::commands::spawn::refuse_blocked_recorded_launch(
        record,
        crate::authorization::local_actor(crate::session::now_ms())?
            .kind
            .is_human(),
    )?;

    if let Some(account) = confirm_cli_resume(record, requested_account, summary)? {
        return summary_resume(record, account.as_deref());
    }

    // Exited: relaunch via the harness's native resume, or relaunch fresh if never prompted.
    let native = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let is_never_prompted = !crate::retention::read_reaped_marker(&record.events_path)
        .is_some_and(|marker| marker.state == crate::retention::ReapedMarkerState::Complete)
        && match crate::events::read_all(&record.events_path) {
            Ok(events) => !events.iter().any(crate::events::Event::records_work),
            Err(_) => true,
        };
    let (argv, fresh) = match native {
        Some(native) => {
            let argv = harness_resume_argv(record.harness, native).with_context(|| {
                format!(
                    "no native resume command for harness `{}`",
                    record.harness.as_str()
                )
            })?;
            (argv, false)
        }
        None if is_never_prompted => (Vec::new(), true),
        None => {
            bail!(
                "session `{}` ({}) has exited and carries no harness-native session id, so it can't be \
                 relaunched (its harness `{}` may not expose one). {}",
                record.id,
                candidate.title(),
                record.harness.as_str(),
                missing_native_id_hint(&record.id)
            );
        }
    };

    let pretty: Vec<String> = argv
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let request = resume_spawn_request(record, argv, requested_account, None, true)?;
    if fresh {
        println!(
            "→ relaunching {} fresh: {}\n  (never prompted; reusing Team Machine session, slug, and parent)",
            record.id,
            candidate.title(),
        );
    } else {
        println!(
            "→ resuming {}: {}\n  {} (same Team Machine session; summary and history continue)",
            record.id,
            candidate.title(),
            pretty.join(" "),
        );
    }
    // muse holds its native session log under an exclusive pid-checked lock.
    // relaunching while any process still holds the thread parks the new
    // process in the resume picker instead of the conversation. use the
    // shared respawn pre-stop path before relaunching, whatever tm's
    // recorded state is — a socket-dead record can still own a live holder.
    // fresh relaunches start a new thread and need no pre-stop.
    if !fresh && crate::commands::respawn::resume_needs_pre_stop(record.harness, true) {
        crate::commands::control_verbs::stop(&record.id).with_context(|| {
            format!(
                "stop session `{}` before resuming its muse thread",
                record.id
            )
        })?;
        crate::commands::respawn::ensure_no_muse_holder(&record.id, record.harness, true)?;
        // same-id adoption must not coexist with the old teardown: the old
        // wrapper can linger after its holder dies and archive by id,
        // archiving the replacement out from under it.
        crate::commands::respawn::wait_for_muse_teardown(&record.id, record.harness, true)?;
    }
    let attempt_log_start = crate::transcript::logical_bounds(&record.pty_log_path)
        .ok()
        .map(|(_, head)| head)
        .unwrap_or(0);
    // the relaunch reuses this id, so until the new wrapper overwrites the
    // record this wait still sees the previous attempt's terminal state.
    // stamp the relaunch so only a fresh exit fails it.
    let relaunched_at_ms = session::now_ms();
    let resumed_id = crate::commands::spawn::spawn_one(&request)?;
    if resumed_id != record.id {
        bail!(
            "resume contract violation: `{}` relaunched as `{resumed_id}` instead of reusing its Team Machine id",
            record.id
        );
    }
    let resumed = match crate::commands::spawn::wait_for_ready_since(
        &resumed_id,
        Duration::from_secs(90),
        relaunched_at_ms,
    ) {
        Ok(record) => record,
        Err(error) => {
            return Err(resume_startup_error(
                record,
                &resumed_id,
                attempt_log_start,
                error,
            ));
        }
    };
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        if fresh {
            println!(
                "relaunched `{}` fresh with {}; it is live under the same Team Machine id",
                resumed.id,
                resumed.harness.as_str()
            );
        } else {
            println!(
                "resumed `{}` with its native {} session; it is live under the same Team Machine id",
                resumed.id,
                resumed.harness.as_str()
            );
        }
        return Ok(0);
    }
    crate::tui::attach_record(&resumed, std::time::Instant::now(), Default::default())?;
    Ok(0)
}

pub(crate) fn resume_spawn_request(
    record: &SessionRecord,
    mut argv: Vec<OsString>,
    requested_account: Option<&str>,
    machine: Option<String>,
    check_local_health: bool,
) -> Result<crate::commands::spawn::SpawnRequest> {
    let requested_name = resume_account_name(record, requested_account, check_local_health)?;
    record.runner.as_deref().with_context(|| {
        format!(
            "session `{}` has no captured canonical runner and cannot be resumed through the current configuration",
            record.id
        )
    })?;
    let has_resume_argv = !argv.is_empty();
    let command: Vec<String> = if argv.is_empty() {
        Vec::new()
    } else {
        argv.remove(0);
        argv.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    };
    let mut env = super::respawn::launch_env_from_record(record)?;
    record.chat_controls.inherit(&mut env)?;
    let mut launch_account = record.launch_account.clone();
    if let Some(requested) = requested_name.as_deref()
        && record.harness == Harness::Claude
        && launch_account
            .as_ref()
            .and_then(|launched| launched.name.as_deref())
            .is_some_and(|recorded| recorded != requested)
    {
        env.remove("CLAUDE_CONFIG_DIR");
        launch_account = None;
    }
    // a native thread lives in one home. resume runs as the account that owns
    // that home, name and home together. an unnamed recorded home stays put
    // instead of taking the agent's pool.
    let identity = if check_local_health && has_resume_argv {
        codex_resume_identity(record, env.get("CODEX_HOME"))?
    } else {
        None
    };
    if check_local_health {
        let health_name = identity
            .as_ref()
            .map(|identity| identity.name.as_deref())
            .unwrap_or(requested_name.as_deref());
        validate_resume_account_health(record, health_name)?;
    }
    let account = if let Some(identity) = &identity {
        apply_codex_resume_identity(&mut env, &mut launch_account, identity);
        identity.name.clone()
    } else {
        requested_name
    };
    let pin_unnamed_home = identity
        .as_ref()
        .is_some_and(|identity| identity.name.is_none())
        || (identity.is_none() && codex_unnamed_home(launch_account.as_ref()).is_some());
    let account_strategy = (account.is_some() || pin_unnamed_home)
        .then_some(crate::accounts::AccountRoutingStrategy::Fixed);
    let prompt_override = if check_local_health && has_resume_argv {
        interrupted_work_prompt(record)
    } else {
        None
    };
    Ok(crate::commands::spawn::SpawnRequest {
        launch: crate::commands::spawn::LaunchSpec {
            compact_at: record.compact_at_override,
            agent: record.agent.clone(),
            permissions: record.relaunch_permission_override(),
            runner: record.runner.clone(),
            options: record.runner_options.clone(),
            account,
            account_strategy,
            prompt_override,
            tier_authority: record.tier_authority.clone(),
            slug: record.slug.clone().or_else(|| {
                record.latest_summary.as_ref().and_then(|preview| {
                    let slug = preview.slug.trim();
                    (!slug.is_empty()).then(|| slug.to_string())
                })
            }),
            execution_target: record
                .execution_target
                .as_ref()
                .map(|target| target.id.clone()),
            ..Default::default()
        },
        finish_notice_muted: false,
        spawner_id: record.spawner_id.clone(),
        cwd: Some(crate::session::relaunch_cwd(record).to_path_buf()),
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        machine,
        here: false,
        parent_id: record.parent_id.clone(),
        adopt_session_id: Some(record.id.clone()),
        kept_brief: None,
        command,
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: record.sidecars_off,
        throttle_interval_ms: record.throttle_interval_ms,
        lifecycle_managed: record.lifecycle_managed,
        dry_run: false,
        json: false,
        quiet: true,
        env,
        stdin_b64: None,
        pty_raw_output: false,
        idle: false,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account,
        privilege_origin: None,
        launch_token: None,
    })
}

pub(crate) fn record_resume_action(
    previous: &SessionRecord,
    actor: crate::events::ActionActor,
    cwd: &std::path::Path,
) -> Result<()> {
    let branch = (cwd != std::path::Path::new(&previous.cwd))
        .then(|| crate::git::primary_worktree(cwd))
        .flatten()
        .filter(|primary| crate::bundle::is_same_dir(primary, cwd))
        .and_then(|_| {
            crate::projects::ProjectRecord::derive(cwd, previous.machine_id.as_deref()).branch
        });
    crate::events::record_action(
        &previous.id,
        &previous.scope,
        &previous.events_path,
        crate::events::SessionActionKind::Resume,
        actor,
        crate::events::ActionCause::Direct {
            reason: Some("resume requested".into()),
        },
        branch.map(|branch| serde_json::json!({ "primary_branch": branch })),
    )
}

pub(crate) fn stage_resume_note(record: &SessionRecord, note: Option<&str>) -> Result<()> {
    match note {
        Some(note) => crate::control::stage_pending_context(&record.id, note)?,
        None => crate::control::clear_staged_recovery_note(&record.id),
    }
    Ok(())
}

/// the continuation a resumed harness needs when its previous process died
/// with work in flight. a resumed harness waits at its prompt, so without
/// this turn the session idles forever. `None` for a session that was idle
/// with nothing lost. A finished session is never interrupted: the finish
/// itself ended the turn that ran it, so resuming it waits for its next
/// message instead of replaying the finish. Called on the owner, which holds
/// the waits and children.
pub(crate) fn interrupted_work_prompt(record: &SessionRecord) -> Option<String> {
    use crate::state::State;
    if record.finished_at_ms.is_some() {
        return None;
    }
    let working = matches!(
        record.state,
        State::Running | State::Thinking | State::ToolCall
    );
    let mut prompt = String::from(
        "[team-machine] this session's process was interrupted (reboot or crash) and resumed with its conversation; continue the work that was in progress.",
    );
    let turn_open = working
        || crate::events::read_all(&record.events_path).is_ok_and(|rows| {
            let start = rows
                .iter()
                .rposition(|event| matches!(event, crate::events::Event::SessionStart { .. }))
                .unwrap_or(0);
            crate::idle_sessions::has_open_turn(&rows[start..])
        });
    let waits = crate::commands::wait::session_waits(&record.id);
    let (mut live_children, mut lost_children) = (Vec::new(), Vec::new());
    for child in crate::session::list_stored_live_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .unwrap_or_default()
    {
        if child.parent_id.as_deref() != Some(record.id.as_str()) || child.finished_at_ms.is_some()
        {
            continue;
        }
        let name = child.slug.clone().unwrap_or_else(|| child.id.clone());
        if crate::session::is_record_live(&child) {
            live_children.push(name);
        } else {
            lost_children.push(name);
        }
    }
    if !turn_open && waits.lost.is_empty() && lost_children.is_empty() {
        return None;
    }
    if !waits.live.is_empty() {
        prompt.push_str(" Still running and will report to you, so do not re-arm: ");
        prompt.push_str(&waits.live.join("; "));
        prompt.push('.');
    }
    if !waits.lost.is_empty() {
        prompt.push_str(
            " Lost with the old process, no watcher is left to report (a failure notice may arrive separately): ",
        );
        prompt.push_str(&waits.lost.join("; "));
        prompt.push_str(". Re-arm any you still need.");
    }
    if !live_children.is_empty() {
        prompt.push_str(" Children still running: ");
        prompt.push_str(&live_children.join(", "));
        prompt.push('.');
    }
    if !lost_children.is_empty() {
        prompt.push_str(" Children interrupted and not running: ");
        prompt.push_str(&lost_children.join(", "));
        prompt.push_str(". Check `tm list` and resume or replace them.");
    }
    Some(prompt)
}

fn resume_account_name(
    record: &SessionRecord,
    requested_account: Option<&str>,
    allow_switch: bool,
) -> Result<Option<String>> {
    let requested = requested_account
        .map(str::trim)
        .filter(|account| !account.is_empty());
    let recorded = record
        .launch_account
        .as_ref()
        .and_then(|account| account.name.as_deref())
        .map(str::trim)
        .filter(|account| !account.is_empty());
    if let (Some(requested), Some(recorded)) = (requested, recorded)
        && requested != recorded
        && !(allow_switch && record.harness == Harness::Claude)
    {
        bail!(
            "session `{}` belongs to {} account `{recorded}`, but resume requested `{requested}`; use the launcher for `{recorded}`",
            record.id,
            record.harness.as_str()
        );
    }
    Ok(requested.or(recorded).map(str::to_string))
}

struct CodexResumeIdentity {
    name: Option<String>,
    home: String,
}

/// Account that owns this session's Codex rollout.
///
/// `None` means there is no native Codex thread to place. A recorded home
/// that does not hold the thread is replaced by the configured account home
/// that does, or by the default Codex home when no account owns it. The name
/// is that account, or none when the directory is not a configured account.
fn codex_resume_identity(
    record: &SessionRecord,
    recorded_home: Option<&String>,
) -> Result<Option<CodexResumeIdentity>> {
    if record.harness != Harness::Codex {
        return Ok(None);
    }
    let Some(native) = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(None);
    };
    let cfg = crate::config_engine::runtime_snapshot(crate::session::config_resolution_cwd(record))
        .with_context(|| format!("load Team Machine config for {}", record.cwd))?;
    let provider = AccountProvider::named("codex");
    let holding = if let Some(home) = recorded_home
        && codex_home_holds_thread(home, native)
    {
        home.clone()
    } else {
        let mut found = None;
        for name in crate::accounts::configured_account_names(cfg.as_ref(), &provider) {
            let Ok(home) = cfg.account_home(&provider, &name) else {
                continue;
            };
            if recorded_home.is_some_and(|recorded| codex_homes_match(recorded, &home)) {
                continue;
            }
            if codex_home_holds_thread(&home, native) {
                found = Some(home);
                break;
            }
        }
        if found.is_none() {
            let home = crate::external_codex::codex_home()
                .to_string_lossy()
                .into_owned();
            if !recorded_home.is_some_and(|recorded| codex_homes_match(recorded, &home))
                && codex_home_holds_thread(&home, native)
            {
                found = Some(home);
            }
        }
        match found {
            Some(home) => home,
            None => {
                let account = record
                    .launch_account
                    .as_ref()
                    .and_then(|account| account.name.as_deref())
                    .map(|name| format!(" (account `{name}`)"))
                    .unwrap_or_default();
                if let Some(home) = recorded_home {
                    bail!(
                        "cannot resume session `{}`: Codex thread {native} has no saved rollout under {home}/sessions{account}; \
                         it is not in any other configured account home or the default Codex home",
                        record.id
                    )
                }
                bail!(
                    "cannot resume session `{}`: Codex thread {native} has no saved rollout in a configured account home or the default Codex home",
                    record.id
                )
            }
        }
    };
    let name = codex_account_owning_home(cfg.as_ref(), &holding);
    let home = match &name {
        Some(name) => cfg.account_home(&provider, name).unwrap_or(holding),
        None => holding,
    };
    Ok(Some(CodexResumeIdentity { name, home }))
}

fn apply_codex_resume_identity(
    env: &mut std::collections::BTreeMap<String, String>,
    launch_account: &mut Option<crate::accounts::LaunchAccountMetadata>,
    identity: &CodexResumeIdentity,
) {
    env.insert("CODEX_HOME".to_string(), identity.home.clone());
    env.insert("TM_CODEX_HOME".to_string(), identity.home.clone());
    if let Some(name) = &identity.name {
        env.insert("TM_CODEX_ACCOUNT".to_string(), name.clone());
        env.insert("CODEX_ACTIVE_ACCOUNT".to_string(), name.clone());
    } else {
        env.remove("TM_CODEX_ACCOUNT");
        env.remove("CODEX_ACTIVE_ACCOUNT");
    }
    let account = launch_account.get_or_insert_with(|| crate::accounts::LaunchAccountMetadata {
        provider: "codex".to_string(),
        requested: "env".to_string(),
        strategy: crate::accounts::AccountRoutingStrategy::Fixed,
        pool: Vec::new(),
        name: None,
        home: None,
        service_tier: None,
        fallback_reason: None,
        status_at_start: crate::accounts::AccountStatus::Unknown,
        project_id: None,
    });
    account.provider = "codex".to_string();
    account.name = identity.name.clone();
    account.home = Some(identity.home.clone());
    account.strategy = crate::accounts::AccountRoutingStrategy::Fixed;
    if identity.name.is_none() {
        account.requested = "env".to_string();
        account.pool.clear();
    } else {
        account.requested = "explicit".to_string();
        account.pool = identity.name.clone().into_iter().collect();
    }
}

fn codex_unnamed_home(account: Option<&crate::accounts::LaunchAccountMetadata>) -> Option<String> {
    let account = account?;
    if account.provider != "codex" {
        return None;
    }
    if account
        .name
        .as_deref()
        .map(str::trim)
        .is_some_and(|name| !name.is_empty())
    {
        return None;
    }
    account
        .home
        .as_deref()
        .map(str::trim)
        .filter(|home| !home.is_empty())
        .map(str::to_string)
}

/// Unnamed Codex home a same-id resume must keep. The agent's account pool
/// would otherwise replace it and leave the rollout behind.
pub(crate) fn pinned_unnamed_codex_home(
    request: &crate::commands::spawn::SpawnRequest,
) -> Option<String> {
    request
        .adopt_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    if request
        .account
        .as_deref()
        .map(str::trim)
        .is_some_and(|name| !name.is_empty())
    {
        return None;
    }
    if request.account_strategy != Some(crate::accounts::AccountRoutingStrategy::Fixed) {
        return None;
    }
    codex_unnamed_home(request.launch_account.as_ref())
}

fn codex_account_owning_home(cfg: &dyn AccountConfiguration, home: &str) -> Option<String> {
    let provider = AccountProvider::named("codex");
    crate::accounts::configured_account_names(cfg, &provider)
        .into_iter()
        .find(|name| {
            cfg.account_home(&provider, name)
                .is_ok_and(|configured| codex_homes_match(&configured, home))
        })
}

fn codex_homes_match(left: &str, right: &str) -> bool {
    let canon = |raw: &str| {
        crate::config::resolve_codex_home_path(raw)
            .unwrap_or_else(|_| crate::paths::expand_home(raw.trim()))
    };
    canon(left) == canon(right)
}

fn codex_home_holds_thread(home: &str, native: &str) -> bool {
    let env = std::collections::BTreeMap::from([("CODEX_HOME".to_string(), home.to_string())]);
    crate::external_codex::native_session_metadata(&env, native).is_some()
}

fn validate_resume_account_health(record: &SessionRecord, account: Option<&str>) -> Result<()> {
    let Some(account) = account else {
        return Ok(());
    };
    let provider = match record.harness {
        Harness::Claude => AccountProvider::named("claude"),
        Harness::Codex => AccountProvider::named("codex"),
        Harness::Grok => AccountProvider::named("grok"),
        Harness::Muse => AccountProvider::named("muse"),
        _ => return Ok(()),
    };
    let cfg = crate::config_engine::runtime_snapshot(crate::session::config_resolution_cwd(record))
        .with_context(|| format!("load Team Machine config for {}", record.cwd))?;
    let owns_thread = record
        .launch_account
        .as_ref()
        .and_then(|launched| launched.name.as_deref())
        == Some(account);
    let snapshot = if owns_thread {
        crate::accounts::continuation_account_status(cfg.as_ref(), &provider, account)?
    } else {
        crate::accounts::account_statuses(cfg.as_ref(), &provider, Some(account))?
            .into_iter()
            .next()
            .context("account status lookup returned no row")?
    };
    if snapshot.status.is_unusable() {
        let reset = snapshot
            .reset_at_ms
            .map(|at| {
                format!(
                    "; provider reset is {}",
                    crate::timeutil::format_timestamp_utc(at)
                )
            })
            .unwrap_or_default();
        bail!(
            "cannot resume session `{}` with {} account `{account}`: {}{reset}",
            record.id,
            provider.as_str(),
            snapshot.status.describe()
        );
    }
    Ok(())
}

fn resume_startup_error(
    original: &SessionRecord,
    resumed_id: &str,
    attempt_log_start: u64,
    error: anyhow::Error,
) -> anyhow::Error {
    let record = session::load_record(resumed_id).unwrap_or_else(|_| original.clone());
    let tail = crate::transcript::logical_bounds(&record.pty_log_path)
        .ok()
        .and_then(|(retained_start, head)| {
            let start = head
                .saturating_sub(32 * 1024)
                .max(retained_start)
                .max(attempt_log_start);
            crate::transcript::read_logical_range(&record.pty_log_path, start, head).ok()
        })
        .map(|range| crate::ansi::strip(&String::from_utf8_lossy(&range.bytes)))
        .unwrap_or_default();
    let lower = tail.to_ascii_lowercase();
    if lower.contains("failed to connect to remote app server") {
        return anyhow::anyhow!(
            "Codex could not connect to the Team Machine relay while resuming `{resumed_id}`. \
             Run `tm session resume {resumed_id}` again; Team Machine creates a fresh relay on each \
             attempt. If it repeats, inspect `tm show tail --full {resumed_id}`."
        );
    }
    if lower.contains("no saved session found") {
        let account = record
            .launch_account
            .as_ref()
            .and_then(|account| account.name.as_deref())
            .map(|account| format!(" under account `{account}`"))
            .unwrap_or_default();
        return anyhow::anyhow!(
            "the {} native session for `{resumed_id}` is not available{account}; use the account that owns the original thread",
            record.harness.as_str()
        );
    }
    anyhow::anyhow!(
        "resumed session `{resumed_id}` did not reach an input-ready prompt: {error:#}. \
         Inspect `tm show tail --full {resumed_id}`."
    )
}

/// The argv (including the CLI name) that resumes a harness's own session by id.
/// Shared with `handoff --native` (native-thread handoff) so the resume launch
/// recipe lives in exactly one place.
pub(crate) fn harness_resume_argv(harness: Harness, native_id: &str) -> Option<Vec<OsString>> {
    let argv = match harness {
        Harness::Claude => vec!["claude".into(), "--resume".into(), native_id.into()],
        Harness::Codex => vec![
            "codex".into(),
            "resume".into(),
            native_id.into(),
            "-c".into(),
            "check_for_update_on_startup=false".into(),
        ],
        Harness::Pi => vec!["pi".into(), "--session".into(), native_id.into()],
        Harness::OpenCode => vec!["opencode".into(), "--session".into(), native_id.into()],
        // Grok control sessions resume through its embedded engine. The adopted
        // Team Machine record supplies the native conversation id.
        Harness::Grok => vec!["grok".into()],
        Harness::Fx => vec!["fx".into()],
        Harness::Agy => vec!["agy".into(), "--conversation".into(), native_id.into()],
        Harness::Muse => vec!["muse".into(), "resume".into(), native_id.into()],
        Harness::Shell | Harness::Other => return None,
    };
    Some(argv)
}

// ---- picker + json ------------------------------------------------------

fn pick(candidates: &[Candidate], pool: &[usize], note: Option<&str>) -> Result<Option<usize>> {
    if pool.is_empty() {
        return Ok(None);
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        // Non-interactive: print the shortlist + ids, exit without resuming.
        if let Some(note) = note {
            println!("{note}");
        }
        for (n, &idx) in pool.iter().enumerate() {
            let c = &candidates[idx];
            println!(
                "  {}. {:<14} {:<9} {}",
                n + 1,
                c.state_badge(),
                c.record.harness.as_str(),
                c.title()
            );
        }
        println!("(re-run from a terminal to choose, or `tm attach <id>`)");
        return Ok(None);
    }
    interactive_pick(candidates, pool, note)
}

/// One-char summary blurb for a candidate (headline, else first summary line).
fn candidate_blurb(c: &Candidate) -> String {
    c.record
        .latest_summary
        .as_ref()
        .map(|preview| preview.headline.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| c.summary.lines().next().map(|l| l.trim().to_string()))
        .unwrap_or_default()
}

/// A keyboard-driven selector: ↑/↓ (or k/j) move, Enter resumes, q/Esc cancels.
/// The selected row is bold with a filled ● bullet; others are muted with ○.
/// The selected row's summary shows on a live line below the list.
fn interactive_pick(
    candidates: &[Candidate],
    pool: &[usize],
    note: Option<&str>,
) -> Result<Option<usize>> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    let width = crossterm::terminal::size()
        .map(|(cols, _)| cols as usize)
        .unwrap_or(80)
        .clamp(40, 140);

    if let Some(note) = note {
        println!("\x1b[2m{note}\x1b[0m");
    }
    println!(
        "\x1b[1mresume which session?\x1b[0m  \x1b[2m↑/↓ move · enter resume · q cancel\x1b[0m"
    );

    // body height = one row per candidate + one live summary line.
    let body = pool.len() + 1;
    let mut cursor = 0usize;

    let render = |cursor: usize| {
        for (i, &idx) in pool.iter().enumerate() {
            print!(
                "\r\x1b[K{}\r\n",
                candidate_row(&candidates[idx], i == cursor, width)
            );
        }
        let blurb = truncate(
            &candidate_blurb(&candidates[pool[cursor]]),
            width.saturating_sub(7),
        );
        print!("\r\x1b[K     \x1b[2m{blurb}\x1b[0m\r\n");
        let _ = io::stdout().flush();
    };

    enable_raw_mode().ok();
    render(cursor);

    let chosen = loop {
        match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Up | KeyCode::Char('k') => cursor = cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    if cursor + 1 < pool.len() {
                        cursor += 1;
                    }
                }
                KeyCode::Enter => break Some(pool[cursor]),
                KeyCode::Esc | KeyCode::Char('q') => break None,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break None,
                KeyCode::Char(d) if d.is_ascii_digit() => {
                    let n = d.to_digit(10).unwrap_or(0) as usize;
                    if (1..=pool.len()).contains(&n) {
                        cursor = n - 1;
                    }
                }
                _ => continue,
            },
            Ok(_) => continue,
            Err(_) => break None,
        };
        // redraw in place
        print!("\x1b[{body}A");
        render(cursor);
    };

    disable_raw_mode().ok();
    // wipe the interactive body so the result prints on a clean line.
    print!("\x1b[{body}A\r\x1b[J");
    let _ = io::stdout().flush();
    Ok(chosen)
}

/// A single selector row: `● live(3h)   claude   <title>` — bold + accent when
/// selected, muted (and dimmer still when exited) otherwise.
fn candidate_row(c: &Candidate, selected: bool, width: usize) -> String {
    let marker = if selected { '●' } else { '○' };
    let content = format!(
        "{marker} {badge:<14} {harness:<8} {title}",
        badge = c.state_badge(),
        harness = c.record.harness.as_str(),
        title = c.title(),
    );
    let content = truncate(&content, width.saturating_sub(1));
    if selected {
        format!("\x1b[1;38;5;81m{content}\x1b[0m")
    } else if c.live() {
        content
    } else {
        format!("\x1b[2m{content}\x1b[0m")
    }
}

fn emit_json(
    candidates: &[Candidate],
    ranked: &[(usize, Option<String>)],
    note: Option<&str>,
) -> Result<i32> {
    // When ranking failed/empty, report every candidate (best-effort order)
    // with no reason; otherwise report the ranked matches with their reasons.
    let order: Vec<(usize, Option<String>)> = if ranked.is_empty() {
        (0..candidates.len()).map(|idx| (idx, None)).collect()
    } else {
        ranked.to_vec()
    };
    let matches: Vec<JsonMatch> = order
        .into_iter()
        .map(|(idx, reason)| {
            let c = &candidates[idx];
            JsonMatch {
                id: c.record.id.clone(),
                machine_id: c.record.machine_id.clone(),
                title: c.title(),
                harness: c.record.harness.as_str().to_string(),
                live: c.live(),
                state: c.state_badge(),
                summary_headline: c
                    .record
                    .latest_summary
                    .as_ref()
                    .map(|preview| preview.headline.clone()),
                native_session_id: c.record.harness_session_id.clone(),
                resumable: !c.live()
                    && c.record.harness_session_id.as_deref().is_some_and(|id| {
                        !id.trim().is_empty() && harness_resume_argv(c.record.harness, id).is_some()
                    }),
                reason,
            }
        })
        .collect();
    let payload = serde_json::json!({
        "matched": !ranked.is_empty(),
        "note": note,
        "matches": matches,
    });
    println!("{}", serde_json::to_string_pretty(&payload)?);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_retains_the_session_identity_through_archive_and_move() {
        {
            use crate::commands::federated::DaemonClient;
            use axum::response::IntoResponse;
            use std::sync::atomic::AtomicUsize;

            let (_env, home) = crate::test_env::EnvGuard::isolated_home();
            let id = "s123456";
            let source: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": id, "machine_id": "mc-source", "pid": 1,
                "command": ["claude"], "cwd": "/tmp/proj", "scope": "proj",
                "harness": "claude", "state": "exited", "awaiting_answer": false,
                "started_at_ms": 1, "socket_path": "/tmp/move-readiness.sock",
                "pty_log_path": "/tmp/move-readiness.pty.log",
                "events_path": "/tmp/move-readiness.events.jsonl",
                "summary_path": "/tmp/move-readiness.md"
            }))
            .unwrap();
            session::write_record_at(
                &crate::paths::archived_record_path(&source.scope, id).unwrap(),
                &source,
            )
            .unwrap();
            let mut target = serde_json::to_value(&source).unwrap();
            target["machine_id"] = serde_json::json!("mc-target");
            target["state"] = serde_json::json!("idle");
            target["live"] = serde_json::json!(true);
            target["liveness"] = serde_json::json!({
                "source": "local_socket", "state": "live",
                "observed_at_ms": 2, "projection_complete": true
            });
            let response = Arc::new(Mutex::new(target.clone()));
            let target_reads = Arc::new(AtomicUsize::new(0));
            let source_reads = Arc::new(AtomicUsize::new(0));
            let mut servers = Vec::new();
            let mut selected = None;
            for (token, body, reads) in [
                ("selected-authority", response.clone(), target_reads.clone()),
                (
                    "source-daemon",
                    Arc::new(Mutex::new({
                        let mut value = target.clone();
                        value["machine_id"] = serde_json::json!("mc-source");
                        value["state"] = serde_json::json!("exited");
                        value
                    })),
                    source_reads.clone(),
                ),
            ] {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                listener.set_nonblocking(true).unwrap();
                std::fs::write(
                    home.join("serve.info"),
                    serde_json::to_vec(&crate::serve::ServeInfo {
                        pid: std::process::id(),
                        addr: listener.local_addr().unwrap().to_string(),
                        token: Some(token.into()),
                        isolated: false,
                    })
                    .unwrap(),
                )
                .unwrap();
                let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
                let server = std::thread::spawn(move || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(async move {
                            let app = axum::Router::new().fallback(
                                move |uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                                    let body = body.clone();
                                    let reads = reads.clone();
                                    async move {
                                        assert_eq!(uri.path(), "/api/sessions/s123456");
                                        assert_eq!(
                                            headers.get("authorization").unwrap().to_str().unwrap(),
                                            format!("Bearer {token}")
                                        );
                                        reads.fetch_add(1, Ordering::SeqCst);
                                        axum::Json(body.lock().unwrap().clone()).into_response()
                                    }
                                },
                            );
                            axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app)
                                .with_graceful_shutdown(async {
                                    let _ = stopped.await;
                                })
                                .await
                                .unwrap();
                        });
                });
                servers.push((shutdown, server));
                if selected.is_none() {
                    selected = Some(DaemonClient::load().unwrap());
                }
            }
            // the ordinary caller still selects the source daemon for its archive.
            assert!(session::load_record(id).is_ok());
            let error =
                wait_for_remote_ready("mc-target", "target", id, Duration::ZERO).unwrap_err();
            assert!(error.to_string().contains("did not become ready"));
            assert_eq!(source_reads.load(Ordering::SeqCst), 1);
            let client = selected.unwrap();
            wait_for_remote_ready_with_client(&client, "mc-target", "target", id, Duration::ZERO)
                .unwrap();
            for (field, value, expected) in [
                (
                    "machine_id",
                    serde_json::json!("mc-source"),
                    "did not become ready",
                ),
                ("id", serde_json::json!("s654321"), "did not become ready"),
                (
                    "state",
                    serde_json::json!("running"),
                    "did not become ready",
                ),
                ("liveness", serde_json::json!(null), "did not become ready"),
            ] {
                let mut invalid = target.clone();
                invalid[field] = value;
                *response.lock().unwrap() = invalid;
                let error = wait_for_remote_ready_with_client(
                    &client,
                    "mc-target",
                    "target",
                    id,
                    Duration::ZERO,
                )
                .unwrap_err();
                assert!(error.to_string().contains(expected), "{field}: {error:#}");
            }
            let mut exited = target;
            exited["live"] = serde_json::json!(false);
            exited["liveness"]["state"] = serde_json::json!("dead");
            *response.lock().unwrap() = exited;
            let error = wait_for_remote_ready_with_client(
                &client,
                "mc-target",
                "target",
                id,
                Duration::ZERO,
            )
            .unwrap_err();
            assert!(error.to_string().contains("exited"));
            assert_eq!(source_reads.load(Ordering::SeqCst), 1);
            assert_eq!(target_reads.load(Ordering::SeqCst), 6);
            for (shutdown, server) in servers {
                shutdown.send(()).unwrap();
                server.join().unwrap();
            }
        }

        {
            // an exited claude session record (the durable shape `resume` reads).
            let record: SessionRecord = serde_json::from_str(
                r#"{
                "id": "ab-orig",
                "parent_id": "ab-parent",
                "pid": 1,
                "command": ["claude"],
                "cwd": "/tmp/proj",
                "config_context": "/tmp/config-project",
                "scope": "proj",
                "harness": "claude",
                "runner": "claude",
                "state": "exited",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": "/tmp/ab-orig.sock",
                "pty_log_path": "/tmp/ab-orig.pty.log",
                "events_path": "/tmp/ab-orig.events.jsonl",
                "summary_path": "/tmp/ab-orig.md",
                "harness_session_id": "claude-uuid-1",
                "throttle_interval_ms": 2700000
            }"#,
            )
            .expect("record");

            let argv = harness_resume_argv(record.harness, "claude-uuid-1").unwrap();
            for machine in [None, Some("mc-peer".to_string())] {
                let request =
                    resume_spawn_request(&record, argv.clone(), None, machine.clone(), false)
                        .unwrap();

                assert_eq!(request.adopt_session_id.as_deref(), Some("ab-orig"));
                assert_eq!(request.parent_id.as_deref(), Some("ab-parent"));
                // the throttle the session chose survives its restart.
                assert_eq!(request.throttle_interval_ms, Some(2_700_000));
                assert_eq!(request.runner.as_deref(), Some("claude"));
                assert_eq!(request.command, ["--resume", "claude-uuid-1"]);
                assert_eq!(request.account_strategy, None);
                // the recorded working directory, not the recorded config context.
                assert_eq!(
                    request.cwd.as_deref(),
                    Some(std::path::Path::new("/tmp/proj"))
                );
                assert_eq!(request.machine, machine);
            }
        }

        {
            let mut record: SessionRecord = serde_json::from_str(
                r#"{
                "id": "ab-orig",
                "pid": 1,
                "command": ["codex"],
                "cwd": "/tmp/proj",
                "scope": "proj",
                "harness": "codex",
                "state": "exited",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": "/tmp/ab-orig.sock",
                "pty_log_path": "/tmp/ab-orig.pty.log",
                "events_path": "/tmp/ab-orig.events.jsonl",
                "summary_path": "/tmp/ab-orig.md",
                "harness_session_id": "codex-thread-1"
            }"#,
            )
            .expect("record");
            record.launch_account = Some(crate::accounts::LaunchAccountMetadata {
                provider: "codex".into(),
                requested: "explicit".into(),
                strategy: crate::accounts::AccountRoutingStrategy::Fixed,
                pool: vec!["work".into()],
                name: Some("work".into()),
                home: Some("/tmp/codex-work".into()),
                service_tier: None,
                fallback_reason: None,
                status_at_start: crate::accounts::AccountStatus::Active,
                project_id: None,
            });
            assert_eq!(
                resume_account_name(&record, Some("work"), false)
                    .unwrap()
                    .as_deref(),
                Some("work")
            );
            let error = resume_account_name(&record, Some("personal"), false).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("belongs to codex account `work`")
            );
        }

        {
            let mut record: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "ab-claude", "pid": 1, "command": ["claude"], "cwd": "/tmp/proj",
                "scope": "proj", "harness": "claude", "state": "exited",
                "awaiting_answer": false, "started_at_ms": 1,
                "socket_path": "/tmp/ab-claude.sock", "pty_log_path": "/tmp/ab-claude.pty.log",
                "events_path": "/tmp/ab-claude.events.jsonl", "summary_path": "/tmp/ab-claude.md",
                "harness_session_id": "claude-thread-1"
            }))
            .unwrap();
            record.launch_account = Some(crate::accounts::LaunchAccountMetadata {
                provider: "claude".into(),
                requested: "explicit".into(),
                strategy: crate::accounts::AccountRoutingStrategy::Fixed,
                pool: vec!["apple".into()],
                name: Some("apple".into()),
                home: Some("/tmp/claude-apple".into()),
                service_tier: None,
                fallback_reason: None,
                status_at_start: crate::accounts::AccountStatus::Paused,
                project_id: None,
            });
            assert_eq!(
                resume_account_name(&record, Some("con"), true)
                    .unwrap()
                    .as_deref(),
                Some("con")
            );
            assert!(resume_account_name(&record, Some("con"), false).is_err());
        }

        {
            let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
            let mut engine = crate::config_engine::EngineFile::default();
            engine.accounts.quota_refusal_ttl_ms = Some(60_000);
            let account = |name: &str| {
                (
                    name.to_string(),
                    crate::config_engine::AccountSettings {
                        home: dir.join(format!("claude-{name}")),
                        display_email: None,
                        sign_in: None,
                    },
                )
            };
            engine.accounts.providers.insert(
                "claude".to_string(),
                crate::config_engine::ProviderAccountsSettings {
                    usage_credits_enabled: None,
                    active_account_file: None,
                    default_account: Some("oss".to_string()),
                    sign_in: None,
                    accounts: std::collections::BTreeMap::from([account("oss"), account("other")]),
                },
            );
            std::fs::write(
                dir.join("config/engine.yaml"),
                serde_yaml::to_string(&engine).unwrap(),
            )
            .unwrap();
            let cfg = crate::config_engine::runtime_snapshot(&dir).unwrap();
            let set = |name: &str, status| {
                crate::accounts::set_account_status(
                    cfg.as_ref(),
                    &AccountProvider::named("claude"),
                    name,
                    status,
                    "manual",
                )
                .unwrap();
            };
            let record: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "ab-paused",
                "pid": 1,
                "command": ["claude"],
                "cwd": dir,
                "scope": "paused",
                "harness": "claude",
                "state": "exited",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": dir.join("ab-paused.sock"),
                "pty_log_path": dir.join("ab-paused.pty.log"),
                "events_path": dir.join("ab-paused.events.jsonl"),
                "summary_path": dir.join("ab-paused.md"),
                "harness_session_id": "claude-thread",
                "launch_account": {
                    "provider": "claude",
                    "requested": "explicit",
                    "strategy": "fixed",
                    "pool": ["oss"],
                    "name": "oss",
                    "status_at_start": "active"
                }
            }))
            .unwrap();
            set("oss", crate::accounts::AccountStatus::Paused);
            set("other", crate::accounts::AccountStatus::Paused);
            validate_resume_account_health(&record, Some("oss")).unwrap();
            assert!(
                crate::commands::respawn::check_resume(&record, None)
                    .unwrap()
                    .reason
                    .is_none()
            );
            assert!(
                crate::commands::respawn::check_resume(&record, Some("other"))
                    .unwrap()
                    .reason
                    .is_some()
            );
            std::fs::create_dir_all(dir.join("config")).unwrap();
            std::fs::write(
                dir.join("config/config.yaml"),
                r#"{"resume":{"confirm_after_secs":3600}}"#,
            )
            .unwrap();
            let mut old = record.clone();
            old.exited_at_ms = Some(session::now_ms() - 3_600_000);
            assert!(
                crate::commands::respawn::check_resume(&old, None)
                    .unwrap()
                    .reason
                    .is_some()
            );
            let error = validate_resume_account_health(&record, Some("other")).unwrap_err();
            assert!(error.to_string().contains("paused"), "{error:#}");
            set("oss", crate::accounts::AccountStatus::Unknown);
            set("oss", crate::accounts::AccountStatus::QuotaExceeded);
            set("oss", crate::accounts::AccountStatus::Paused);
            let error = validate_resume_account_health(&record, Some("oss")).unwrap_err();
            assert!(error.to_string().contains("out of quota"), "{error:#}");
            assert!(
                crate::commands::respawn::check_resume(&record, None)
                    .unwrap()
                    .reason
                    .is_some()
            );
            set("oss", crate::accounts::AccountStatus::Unknown);
            set("oss", crate::accounts::AccountStatus::SignedOut);
            set("oss", crate::accounts::AccountStatus::Paused);
            let error = validate_resume_account_health(&record, Some("oss")).unwrap_err();
            assert!(error.to_string().contains("not signed in"), "{error:#}");
            set("oss", crate::accounts::AccountStatus::Unknown);
            set("oss", crate::accounts::AccountStatus::Active);
            set("oss", crate::accounts::AccountStatus::Paused);
            crate::accounts::store_quota_refusal(
                &AccountProvider::named("claude"),
                "oss",
                crate::accounts::QuotaRefusal {
                    provider_event: true,
                    observed_at_ms: crate::events::now_ms(),
                    message: "usage limit reached".into(),
                    reset_at_ms: None,
                    model: None,
                },
            )
            .unwrap();
            let error = validate_resume_account_health(&record, Some("oss")).unwrap_err();
            assert!(error.to_string().contains("out of quota"), "{error:#}");
        }

        {
            let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
            let muse_home = dir.join("muse-personal");
            let auth = muse_home.join("config/muse/auth.json");
            std::fs::create_dir_all(auth.parent().unwrap()).unwrap();
            std::fs::write(
                &auth,
                serde_json::json!({
                    "providers": {"meta": {
                        "storage": "file",
                        "api_key": "synthetic",
                        "user_email": "personal@example.com"
                    }}
                })
                .to_string(),
            )
            .unwrap();
            let mut engine = crate::config_engine::EngineFile::default();
            engine.accounts.providers.insert(
                "muse".to_string(),
                crate::config_engine::ProviderAccountsSettings {
                    usage_credits_enabled: None,
                    active_account_file: None,
                    default_account: Some("personal".to_string()),
                    sign_in: None,
                    accounts: std::collections::BTreeMap::from([(
                        "personal".to_string(),
                        crate::config_engine::AccountSettings {
                            home: muse_home,
                            display_email: None,
                            sign_in: None,
                        },
                    )]),
                },
            );
            std::fs::write(
                dir.join("config/engine.yaml"),
                serde_yaml::to_string(&engine).unwrap(),
            )
            .unwrap();
            crate::accounts::record_quota_refusal(
            &crate::accounts::LaunchAccountMetadata {
                provider: "muse".to_string(),
                requested: "active".to_string(),
                strategy: crate::accounts::AccountRoutingStrategy::RoundRobin,
                pool: vec!["personal".to_string()],
                name: Some("personal".to_string()),
                home: None,
                service_tier: None,
                fallback_reason: None,
                status_at_start: crate::accounts::AccountStatus::Active,
                project_id: None,
            },
            "API error 429: Subscription quota exhausted. Your usage window resets at 2030-01-01T00:00:00Z.",
            true,
            None,
        )
        .unwrap();
            let record: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "ab-muse-quota",
                "pid": 1,
                "command": ["muse"],
                "cwd": dir,
                "scope": "quota",
                "harness": "muse",
                "state": "exited",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": dir.join("ab-muse-quota.sock"),
                "pty_log_path": dir.join("ab-muse-quota.pty.log"),
                "events_path": dir.join("ab-muse-quota.events.jsonl"),
                "summary_path": dir.join("ab-muse-quota.md"),
                "harness_session_id": "muse-session-quota"
            }))
            .unwrap();
            let error = validate_resume_account_health(&record, Some("personal")).unwrap_err();
            assert!(error.to_string().contains("out of quota"), "{error:#}");
            assert!(error.to_string().contains("2030"), "{error:#}");

            std::fs::remove_file(auth).unwrap();
            let error = validate_resume_account_health(&record, Some("personal")).unwrap_err();
            assert!(error.to_string().contains("not signed in"), "{error:#}");
        }
    }
}
