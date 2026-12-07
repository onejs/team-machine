//! M2 attribution: `tm git why <commit>` and `explain <path:line>`.
//!
//! Computed on-demand from hard evidence, no LLM (design rule #2): a
//! commit's diff + trailers + timing (via [`crate::git`]) scored against
//! the file changes, prompts, and time window of the Team Machine sessions in
//! that repo's scope. The output is honest — when evidence is thin it says
//! so and shows what *was* found, never a fabricated link.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::activity::Activity;
use crate::events::{Event, read_all};
use crate::git::{self, CommitInfo};
use crate::session::{self, ScopeFilter, SessionRecord};

/// The Team Machine trailer a new commit carries to name its session exactly.
const SESSION_TRAILER: &str = "Team-Machine-Session";
const LEGACY_SESSION_TRAILER: &str = "Agentbus-Session";
const WORKFLOW_RUN_TRAILER: &str = "Team-Machine-Workflow-Run";
const COMMIT_TIME_GRACE_MS: u64 = 5 * 60 * 1000;

/// One session scored against a commit, with the evidence behind the score.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionLink {
    pub session_id: String,
    /// 0.0–1.0. 1.0 only from an exact trailer match.
    pub confidence: f64,
    pub reasons: Vec<String>,
    /// True for an exact trailer match or a session that touched at least
    /// [`STRONG_OVERLAP_FRACTION`] of the commit's files. A weaker file overlap
    /// (a mass rename touching thousands of files overlaps many unrelated
    /// sessions by one file each) is a candidate, not a cause.
    #[serde(default = "default_strong")]
    pub strong: bool,
    /// User prompts captured in the session — the "why". Carried only for a
    /// strong link; a weak link reports `prompt_count` and leaves the text to
    /// `tm show prompts <session>`.
    pub prompts: Vec<String>,
    /// Substantive prompts the session holds, whether or not `prompts` carries them.
    #[serde(default)]
    pub prompt_count: usize,
}

/// A session must touch at least this share of a commit's files to be a
/// strong heuristic link.
const STRONG_OVERLAP_FRACTION: f64 = 0.5;

/// Links written before the tier existed carried their prompts, so they read as strong.
fn default_strong() -> bool {
    true
}

/// What a landing rewrite did to the attributed commit: the stable authored
/// id and the newest landed copy, in whichever direction the lookup ran.
/// Informational only; session links still derive from the commit's own
/// trailers and notes (plus the mapped counterpart's note), never from the
/// mapping alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommittedIdentity {
    /// the commit the caller asked about.
    pub requested: String,
    /// authored commits the answer resolves to or through.
    pub originals: Vec<String>,
    /// newest landed copy.
    pub landed: String,
    /// how the newest landing carries the authored work.
    pub kind: String,
    /// owning lander ticket, when the chain names one.
    pub ticket: String,
    /// intermediate rewrites between the original and the newest landing.
    pub aliases: Vec<String>,
    /// the identity publication that recorded the mapping.
    pub record: String,
}

/// The result of attributing a commit to sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhyResult {
    pub sha: String,
    pub subject: String,
    pub repo_root: String,
    /// Ranked desc; only sessions with non-zero evidence are included.
    pub links: Vec<SessionLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowCommitProvenance>,
    /// Set when the commit is an authored original with a landed rewrite, or
    /// a landed rewrite (or alias) of a mapped original. Absent when no
    /// authoritative identity maps the commit. Boxed so the sidecar does not
    /// grow every `WhyResult` (and the `Explained` enum holding it) by a
    /// commit's worth of strings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Box<CommittedIdentity>>,
}

/// Workflow execution that prepared a commit owned by its source session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowCommitProvenance {
    pub run_id: String,
    pub workflow_id: String,
    pub source_session_id: String,
    pub worker_session_ids: Vec<String>,
}

impl WhyResult {
    /// True when no session links with usable confidence and strong evidence.
    pub fn is_unknown(&self) -> bool {
        !self
            .links
            .iter()
            .any(|link| link.strong && link.confidence >= 0.1)
    }
}

/// Attribute `rev` (a commit-ish) in `repo_root` to the sessions that
/// produced it.
pub fn why(repo_root: &Path, rev: &str) -> Result<WhyResult> {
    if !git::commit_exists(repo_root, rev) {
        anyhow::bail!(
            "{rev} is not a commit in {} (a hallucinated or unreachable sha)",
            repo_root.display()
        );
    }
    let mut commit =
        git::commit_info(repo_root, rev).with_context(|| format!("reading commit {rev}"))?;
    // follow the authoritative identity in either direction, so an authored
    // original and its landed rewrite explain each other. the mapping only
    // selects the counterpart note; session links still come from trailers
    // and notes, never from the mapping alone, and a forged message trailer
    // cannot redirect this lookup.
    let identity = committed_identity(repo_root, &commit.sha);
    if let Some(resolved) = &identity {
        // an original reads its newest landing's note; a landed rewrite or
        // alias reads its authored original's note. same commit: no counterpart.
        let counterpart = if resolved.originals.len() == 1 && resolved.originals[0] == commit.sha {
            Some(resolved.landed.clone())
        } else {
            resolved.originals.first().cloned()
        };
        if let Some(other) = counterpart.filter(|sha| sha != &commit.sha) {
            for (key, value) in git::commit_note_trailers(repo_root, &other) {
                commit.trailers.entry(key).or_insert(value);
            }
        }
    }
    let mut links = Vec::new();
    for record in candidate_sessions(repo_root)? {
        let events = read_all(&record.events_path).unwrap_or_default();
        if let Some(link) = score_session(&commit, &record, &events, repo_root) {
            links.push(link);
        }
    }
    links.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    let workflow = commit
        .trailers
        .get(WORKFLOW_RUN_TRAILER)
        .zip(commit.trailers.get(SESSION_TRAILER))
        .and_then(|(run_id, source_session_id)| {
            crate::commands::workflow::load_workflow_run(source_session_id, run_id).ok()
        })
        .filter(|run| run.commit_shas.iter().any(|sha| sha == &commit.sha))
        .map(|run| WorkflowCommitProvenance {
            run_id: run.run_id,
            workflow_id: run.workflow_id,
            source_session_id: run.source_session_id,
            worker_session_ids: run.worker_session_ids,
        });
    Ok(WhyResult {
        sha: commit.sha,
        subject: commit.subject,
        repo_root: repo_root.display().to_string(),
        links,
        workflow,
        identity,
    })
}

/// The authoritative identity for `sha` in `repo_root`, original direction
/// first (the commit is authored and rewritten), then landed direction (the
/// commit carries authored work). `None` keeps the plain answer.
fn committed_identity(repo_root: &Path, sha: &str) -> Option<Box<CommittedIdentity>> {
    if let Some(resolved) = crate::source_identity::resolve_original(repo_root, sha) {
        return Some(Box::new(CommittedIdentity {
            requested: sha.to_string(),
            originals: vec![sha.to_string()],
            landed: resolved.landed.clone(),
            kind: resolved.kind.clone(),
            ticket: resolved.ticket.clone(),
            aliases: resolved.aliases.clone(),
            record: resolved.record.clone(),
        }));
    }
    let landed = crate::source_identity::resolve_landed(repo_root, sha);
    let first = landed.first()?;
    Some(Box::new(CommittedIdentity {
        requested: sha.to_string(),
        originals: landed
            .iter()
            .map(|identity| identity.original.clone())
            .collect(),
        landed: sha.to_string(),
        kind: first.kind.clone(),
        ticket: first.ticket.clone(),
        aliases: first.aliases.clone(),
        record: first.record.clone(),
    }))
}

/// Outcome of `explain <path>:<line>` — attributing a single source line.
/// Working-tree aware: a plain `git blame` maps the line number to the file
/// *as it stands in the working tree*, so an uncommitted line has no commit
/// to attribute, and a committed line in an otherwise-dirty file may not be
/// the line the caller currently sees. We surface both rather than silently
/// blaming a pre-edit commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Explained {
    /// The line traces to a committed sha, with its attribution. `dirty_file`
    /// warns that the file has *other* uncommitted edits, so the blamed line
    /// may not match the current line at that number.
    Committed {
        sha: String,
        dirty_file: bool,
        why: WhyResult,
    },
    /// The line itself is changed in the working tree (not yet committed), so
    /// there is no commit to attribute.
    Uncommitted { path: String, line: usize },
}

/// Attribute a single source line: blame it to the commit that introduced
/// it, then attribute that commit — unless the line is uncommitted, in which
/// case there is nothing to blame yet.
pub fn explain(path: &Path, line: usize) -> Result<Explained> {
    let abs =
        std::fs::canonicalize(path).with_context(|| format!("no such file: {}", path.display()))?;
    // `git -C` needs a directory; resolve the repo from the file's parent.
    let dir = abs.parent().unwrap_or(&abs);
    let repo_root = git::toplevel(dir)
        .with_context(|| format!("{} is not inside a git repository", abs.display()))?;
    // blame wants a repo-relative path.
    let rel = abs
        .strip_prefix(&repo_root)
        .unwrap_or(&abs)
        .to_string_lossy()
        .to_string();
    let dirty_file = git::working_tree_dirty(&repo_root, &rel)?;
    match git::blame_line(&repo_root, &rel, line)? {
        Some(sha) => {
            let why = why(&repo_root, &sha)?;
            Ok(Explained::Committed {
                sha,
                dirty_file,
                why,
            })
        }
        None => Ok(Explained::Uncommitted { path: rel, line }),
    }
}

/// Up to `limit` commits attributed to a session, newest first.
pub fn commits_for_session(session_id: &str, limit: usize) -> Result<Vec<CommitLink>> {
    let record = session::load_record(session_id)?;
    commits_for_record(&record, limit)
}

/// Find attributed commits in local repositories for an already-resolved
/// session, including archived records owned by other machines.
pub fn commits_for_record(record: &SessionRecord, limit: usize) -> Result<Vec<CommitLink>> {
    Ok(attributed_commits(std::iter::once(record), limit)?
        .into_iter()
        .map(|commit| {
            let link = commit.links.into_iter().next().expect("attributed commit");
            CommitLink {
                sha: commit.sha,
                subject: commit.subject,
                confidence: link.confidence,
                reasons: link.reasons,
            }
        })
        .collect())
}

/// A commit scored against one session (the `commits` inverse view).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct CommitLink {
    pub sha: String,
    pub subject: String,
    pub confidence: f64,
    pub reasons: Vec<String>,
}

/// One session's live uncommitted files inside a parent/child agent tree: the
/// checkout it works in, minus files already claimed by an ancestor sharing
/// that checkout, so the tree sums without double-counting.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionGitChanges {
    pub session_id: String,
    pub parent_id: Option<String>,
    pub depth: usize,
    pub project_id: Option<String>,
    pub files: Vec<crate::turns::ChangeSetFile>,
}

/// One session linked to a commit in a parent/child agent tree.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionGitCommitLink {
    pub session_id: String,
    pub confidence: f64,
    pub reasons: Vec<String>,
}

/// A recent commit attributed to at least one session in an agent tree.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionGitCommit {
    pub sha: String,
    pub subject: String,
    pub committed_at_ms: u64,
    pub project_id: Option<String>,
    pub links: Vec<SessionGitCommitLink>,
}

fn attributed_commits<'a>(
    records: impl IntoIterator<Item = &'a SessionRecord>,
    limit: usize,
) -> Result<Vec<SessionGitCommit>> {
    if limit == 0 {
        return Ok(Vec::new());
    }

    #[derive(Default)]
    struct Repo {
        project_id: Option<String>,
        detached_heads: BTreeSet<String>,
    }

    // a session can commit in another configured repository, or its own
    // worktree can be gone by the time someone opens the chat.
    let machine = crate::machine::this_machine_id();
    let mut repos: BTreeMap<PathBuf, Repo> =
        crate::projects::configured_projects(machine.as_deref())
            .into_iter()
            .filter_map(|project| {
                Some((
                    PathBuf::from(project.git_root?),
                    Repo {
                        project_id: Some(project.project_id),
                        ..Repo::default()
                    },
                ))
            })
            .collect();
    let mut checkouts = BTreeSet::new();
    let mut session_ids = Vec::new();
    let mut since_ms = u64::MAX;
    for record in records {
        session_ids.push(record.id.as_str());
        since_ms = since_ms.min(record.started_at_ms);
        if let Some(checkout) = crate::scope::git_toplevel(Path::new(&record.cwd))
            && checkouts.insert(checkout.clone())
        {
            let root = crate::scope::project_root(&checkout);
            let repo = repos.entry(root).or_insert_with(|| Repo {
                project_id: record.project_id.clone(),
                ..Repo::default()
            });
            repo.detached_heads.extend(git::detached_head(&checkout));
        }
    }

    let mut commits = Vec::new();
    for (root, repo) in repos {
        for commit in git::attributed_commit_infos(
            &root,
            repo.detached_heads,
            &session_ids,
            since_ms.saturating_sub(COMMIT_TIME_GRACE_MS),
        )
        .with_context(|| format!("reading commit attribution in {}", root.display()))?
        {
            let Some((key, id)) = session_trailer(&commit) else {
                continue;
            };
            if session_ids.contains(&id) {
                let link = SessionGitCommitLink {
                    session_id: id.to_string(),
                    confidence: 1.0,
                    reasons: vec![format!("commit trailer {key}={id}")],
                };
                commits.push(SessionGitCommit {
                    sha: commit.sha,
                    subject: commit.subject,
                    committed_at_ms: commit.committer_time_ms,
                    project_id: repo.project_id.clone(),
                    links: vec![link],
                });
            }
        }
    }
    commits.sort_by(|a, b| {
        b.committed_at_ms
            .cmp(&a.committed_at_ms)
            .then_with(|| a.sha.cmp(&b.sha))
    });
    commits.truncate(limit);
    Ok(commits)
}

/// Live uncommitted changes plus attributed commits for one session and every
/// worker it spawned. `file_count` is the number of files uncommitted right
/// now across the distinct checkouts the tree works in — never committed
/// files, never files outside a repo. The endpoint builds this once so the
/// mobile client does not fan out one expensive Git-history scan per child.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionGitActivity {
    pub root_session_id: String,
    pub file_count: usize,
    pub sessions: Vec<SessionGitChanges>,
    pub commits: Vec<SessionGitCommit>,
}

/// Build Git activity from descendant ids already resolved by the daemon's
/// session projection. This keeps the request path proportional to the agent
/// tree instead of the machine's complete archived session history.
pub fn git_activity_for_descendants(
    session_id: &str,
    limit: usize,
    descendants: Vec<(String, usize)>,
) -> Result<SessionGitActivity> {
    let root = session::load_record(session_id)?;
    let mut ordered = vec![(root, 0_usize)];
    for (id, depth) in descendants {
        if let Ok(record) = session::load_record(&id) {
            ordered.push((record, depth));
        }
    }
    git_activity_for_records(session_id, limit, ordered)
}

fn git_activity_for_records(
    session_id: &str,
    limit: usize,
    ordered: Vec<(SessionRecord, usize)>,
) -> Result<SessionGitActivity> {
    let mut sessions = Vec::with_capacity(ordered.len());
    // Live view: one `git status` per distinct checkout in the tree (the
    // status list itself is shared across requests by checkout path), and each
    // (checkout, path) pair is claimed exactly once so the rows sum to the
    // union instead of repeating a shared checkout's dirt under every
    // contributor. A checkout this tree OWNS (its own worktree) counts every
    // uncommitted file; a SHARED checkout (the primary checkout, or one another
    // live tree also works in) counts only files this tree touched, so a
    // co-tenant's work is never reported as this session's. A session outside
    // any repo contributes nothing — scratch files outside a checkout never
    // count.
    let tree_ids: BTreeSet<String> = ordered
        .iter()
        .map(|(record, _)| record.id.clone())
        .collect();
    let mut shared_by_checkout = BTreeMap::<PathBuf, bool>::new();
    let mut claimed = BTreeSet::<(PathBuf, String)>::new();
    let mut file_count = 0_usize;
    for (record, depth) in &ordered {
        let repo_root = git::toplevel(Path::new(&record.cwd));
        let files = match repo_root.as_deref() {
            Some(repo) => {
                let shared = *shared_by_checkout
                    .entry(repo.to_path_buf())
                    .or_insert_with(|| checkout_is_shared(repo, &tree_ids));
                let live: Vec<crate::turns::ChangeSetFile> = if shared {
                    let changed_paths = cached_changed_paths(&record.events_path, repo);
                    let mut files = crate::turns::live_status_files_for_paths(repo, &changed_paths)
                        .unwrap_or_default();
                    files.retain(|file| changed_paths.contains(&file.path));
                    files
                } else {
                    crate::turns::live_status_files(repo)
                        .map(|files| files.as_ref().clone())
                        .unwrap_or_default()
                };
                let mut mine = Vec::new();
                for file in live {
                    let key = (repo.to_path_buf(), file.path.clone());
                    if claimed.insert(key) {
                        file_count += 1;
                        mine.push(file);
                    }
                }
                mine
            }
            None => Vec::new(),
        };
        sessions.push(SessionGitChanges {
            session_id: record.id.clone(),
            parent_id: record.parent_id.clone(),
            depth: *depth,
            project_id: record.project_id.clone(),
            files,
        });
    }
    let commits = attributed_commits(ordered.iter().map(|(record, _)| record), limit)?;

    Ok(SessionGitActivity {
        root_session_id: session_id.to_string(),
        file_count,
        sessions,
        commits,
    })
}

const EVENT_SUMMARY_CACHE_MAX: usize = 512;

#[derive(Clone)]
struct CachedEventSummary {
    file_len: u64,
    modified_nanos: u128,
    repo_root: PathBuf,
    changed_paths: BTreeSet<String>,
    last_used: u64,
}

#[derive(Default)]
struct EventSummaryCache {
    entries: HashMap<PathBuf, CachedEventSummary>,
    tick: u64,
}

fn event_summary_cache() -> &'static Mutex<EventSummaryCache> {
    static CACHE: OnceLock<Mutex<EventSummaryCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(EventSummaryCache::default()))
}

fn cached_changed_paths(events_path: &Path, repo_root: &Path) -> BTreeSet<String> {
    let Ok(meta) = std::fs::metadata(events_path) else {
        return BTreeSet::new();
    };
    let file_len = meta.len();
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());

    {
        let mut cache = event_summary_cache()
            .lock()
            .expect("event summary cache poisoned");
        if let Some(entry) = cache.entries.get(events_path)
            && entry.file_len == file_len
            && entry.modified_nanos == modified_nanos
            && entry.repo_root == repo_root
        {
            let changed_paths = entry.changed_paths.clone();
            cache.tick = cache.tick.wrapping_add(1);
            let tick = cache.tick;
            if let Some(entry) = cache.entries.get_mut(events_path) {
                entry.last_used = tick;
            }
            return changed_paths;
        }
    }

    let Ok(rows) = crate::events::read_all_indexed(events_path) else {
        return BTreeSet::new();
    };
    let changed_paths = session_changed_paths(rows.iter().map(|(_, event)| event), repo_root);

    let mut cache = event_summary_cache()
        .lock()
        .expect("event summary cache poisoned");
    cache.tick = cache.tick.wrapping_add(1);
    let tick = cache.tick;
    if !cache.entries.contains_key(events_path)
        && cache.entries.len() >= EVENT_SUMMARY_CACHE_MAX
        && let Some(oldest_key) = cache
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(path, _)| path.clone())
    {
        cache.entries.remove(&oldest_key);
    }
    cache.entries.insert(
        events_path.to_path_buf(),
        CachedEventSummary {
            file_len,
            modified_nanos,
            repo_root: repo_root.to_path_buf(),
            changed_paths: changed_paths.clone(),
            last_used: tick,
        },
    );
    changed_paths
}

/// A checkout is shared when it is the repository's primary checkout, or
/// another live session tree also works in it. Shared checkouts count only the
/// uncommitted files this tree touched, so a co-tenant's dirt is never
/// reported as this session's changes. A checkout the tree runs in alone (its
/// own worktree) is owned and counts every uncommitted file.
fn checkout_is_shared(repo_root: &Path, tree_ids: &BTreeSet<String>) -> bool {
    if checkout_is_primary(repo_root) {
        return true;
    }
    // `list_stored_live_records` reads stored records without probing sockets
    // or archiving anything: a git-activity read must not run session
    // lifecycle. Liveness is then a read-only socket probe, scoped to the
    // checkout so an unrelated stale socket cannot stall this read.
    let Ok(records) = session::list_stored_live_records(ScopeFilter {
        scope: Some(&crate::scope::resolve(repo_root)),
        all_scopes: false,
        include_exited: false,
    }) else {
        return false;
    };
    records.iter().any(|record| {
        if tree_ids.contains(&record.id) {
            return false;
        }
        let cwd = Path::new(&record.cwd);
        if cwd == repo_root {
            return session::is_record_live(record);
        }
        if cwd.starts_with(repo_root) {
            return session::is_record_live(record)
                && git::toplevel(cwd).as_deref() == Some(repo_root);
        }
        let Ok(canon) = std::fs::canonicalize(cwd) else {
            return false;
        };
        if canon == repo_root {
            return session::is_record_live(record);
        }
        canon.starts_with(repo_root)
            && session::is_record_live(record)
            && git::toplevel(cwd).as_deref() == Some(repo_root)
    })
}

/// Whether `repo_root` is the repository's primary (non-linked) checkout — the
/// one independent lanes conventionally share.
fn checkout_is_primary(repo_root: &Path) -> bool {
    git::primary_worktree(repo_root).is_some_and(|primary| same_path(&primary, repo_root))
}

fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Local sessions whose scope and cwd place them in `repo_root`.
fn candidate_sessions(repo_root: &Path) -> Result<Vec<SessionRecord>> {
    let scope = crate::scope::resolve(repo_root);
    let records = session::list_records(ScopeFilter {
        scope: Some(&scope),
        all_scopes: false,
        include_exited: true,
    })?;
    Ok(records
        .into_iter()
        // guard against scope-name collisions: the session's cwd must
        // actually live under this repo.
        .filter(|r| Path::new(&r.cwd).starts_with(repo_root))
        .collect())
}

/// Score one session against a commit. Returns `None` when there is no
/// evidence at all linking them.
fn score_session(
    commit: &CommitInfo,
    record: &SessionRecord,
    events: &[Event],
    repo_root: &Path,
) -> Option<SessionLink> {
    let session_paths = session_changed_paths(events, repo_root);
    let score = score_evidence(commit, record, &session_paths, last_activity_ms(events))?;
    let prompts = session_prompts(events);
    let prompt_count = prompts.len();
    Some(SessionLink {
        session_id: record.id.clone(),
        confidence: score.confidence,
        reasons: score.reasons,
        strong: score.strong,
        prompts: if score.strong { prompts } else { Vec::new() },
        prompt_count,
    })
}

struct EvidenceScore {
    confidence: f64,
    reasons: Vec<String>,
    strong: bool,
}

fn session_trailer(commit: &CommitInfo) -> Option<(&'static str, &str)> {
    [SESSION_TRAILER, LEGACY_SESSION_TRAILER]
        .into_iter()
        .find_map(|key| commit.trailers.get(key).map(|value| (key, value.as_str())))
}

fn score_evidence(
    commit: &CommitInfo,
    record: &SessionRecord,
    session_paths: &BTreeSet<String>,
    last_activity_ms: Option<u64>,
) -> Option<EvidenceScore> {
    let mut confidence = 0.0_f64;
    let mut reasons = Vec::new();
    let mut strong = false;

    // 1. exact trailer — definitive. Existing commits keep their original
    // trailer because rewriting them would change their identities.
    if let Some((key, id)) = session_trailer(commit)
        && id == record.id
    {
        confidence = 1.0;
        strong = true;
        reasons.push(format!("commit trailer {key}={id}"));
    } else {
        // 2. file-path overlap — the primary evidence, up to 0.8 by fraction
        //    of the commit's files the session also touched. This is the only
        //    thing that *establishes* a heuristic link: timing alone is not
        //    evidence (a session merely alive when an unrelated commit lands
        //    isn't the author), so without overlap we say nothing.
        let commit_paths: BTreeSet<&str> = commit.files.iter().map(String::as_str).collect();
        let overlap = if commit_paths.is_empty() {
            0
        } else {
            commit_paths
                .iter()
                .filter(|p| session_paths.contains(**p))
                .count()
        };
        if overlap > 0 {
            let frac = overlap as f64 / commit_paths.len() as f64;
            strong = frac >= STRONG_OVERLAP_FRACTION;
            confidence += 0.8 * frac;
            reasons.push(format!(
                "{overlap}/{} commit file(s) overlap session edits",
                commit_paths.len()
            ));

            // 3. committer time inside the session window — corroboration that
            //    only counts once overlap has established the link.
            if commit_in_window(commit.committer_time_ms, record, last_activity_ms) {
                confidence += 0.15;
                reasons.push("commit time within session window".to_string());
            }
        }
        // never claim certainty without the trailer.
        confidence = confidence.min(0.95);
    }

    if reasons.is_empty() {
        return None;
    }
    Some(EvidenceScore {
        confidence,
        reasons,
        strong,
    })
}

/// Repo-relative paths a session touched: per-tool `file_change` rows plus
/// file-editing `tool_call` arguments, normalized to the repo.
pub(crate) fn session_changed_paths<'a>(
    events: impl IntoIterator<Item = &'a Event>,
    repo_root: &Path,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for event in events {
        let Event::Activity { activity, .. } = event else {
            continue;
        };
        let raw = match activity {
            Activity::FileChange { path, .. } => Some(path.as_str()),
            Activity::ToolCall {
                tool, args_preview, ..
            } if is_edit_tool(tool) => Some(args_preview.as_str()),
            _ => None,
        };
        if let Some(raw) = raw
            && let Some(rel) = normalize_under(raw, repo_root)
        {
            out.insert(rel);
        }
    }
    out
}

/// Substantive user prompts captured in a session, in order — the "why".
/// Filtered through [`crate::title::is_substantive_for_retrieval`] (the
/// retrieval gate, not the titling one) so `<task-notification>` harness blobs,
/// non-instruction `[team-machine]` digests, and one-word "continue"/"yes" nudges
/// are dropped, but a `/goal …` relayed to this session via `tm send`,
/// which is exactly the rationale behind its commits, is **kept** (envelope
/// stripped to the payload). Otherwise a relay-driven worker's `why` shows no
/// prompts at all.
fn session_prompts(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Activity {
                activity: Activity::UserMessage { text, .. },
                ..
            } if crate::title::is_substantive_for_retrieval(text) => {
                Some(match crate::title::strip_relay_envelope(text) {
                    Some(mail) => mail.payload.to_string(),
                    None => text.clone(),
                })
            }
            _ => None,
        })
        .collect()
}

/// The timestamp of a session's last recorded event, used to bound the window
/// of a session that never wrote a clean exit.
fn last_activity_ms<'a>(events: impl IntoIterator<Item = &'a Event>) -> Option<u64> {
    events.into_iter().map(Event::ts_ms).max()
}

/// A tool whose argument is a file path it mutated (across harness naming).
fn is_edit_tool(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "edit" | "multiedit" | "write" | "notebookedit"
    )
}

/// Normalize a tool/file-change path to repo-relative, or `None` if it is
/// an absolute path outside `repo_root`.
fn normalize_under(path: &str, repo_root: &Path) -> Option<String> {
    let p = Path::new(path);
    if p.is_absolute() {
        if let Ok(relative) = p.strip_prefix(repo_root) {
            return Some(relative.to_string_lossy().into_owned());
        }
        let normalized_repo = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.into());
        let normalized_path = std::fs::canonicalize(p).unwrap_or_else(|_| {
            p.parent()
                .and_then(|parent| std::fs::canonicalize(parent).ok())
                .and_then(|parent| p.file_name().map(|name| parent.join(name)))
                .unwrap_or_else(|| p.to_path_buf())
        });
        normalized_path
            .strip_prefix(normalized_repo)
            .ok()
            .map(|rel| rel.to_string_lossy().into_owned())
    } else {
        Some(path.to_string())
    }
}

/// True if `commit_time_ms` falls within the session's active window (start
/// → exit, with a short grace for a commit made right after the session).
///
/// A session that never recorded a clean exit must **not** get an open-ended
/// `[start, ∞)` window — that would match every commit ever made after it
/// started (70% of real sessions have no exit timestamp). Bound it by the
/// session's last recorded activity instead, falling back to `start` when the
/// log is empty.
fn commit_in_window(
    commit_time_ms: u64,
    record: &SessionRecord,
    last_activity_ms: Option<u64>,
) -> bool {
    let start = record.started_at_ms;
    let end = record
        .exited_at_ms
        .or(last_activity_ms)
        .unwrap_or(start)
        .saturating_add(COMMIT_TIME_GRACE_MS);
    commit_time_ms >= start && commit_time_ms <= end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::FileChangeKind;
    use crate::events::Confidence;

    fn file_change_event(path: &str) -> Event {
        Event::Activity {
            ts_ms: 1,
            turn_id: Some("turn-1".into()),
            source: "claude_tool".into(),
            confidence: Confidence::Exact,
            activity: Activity::FileChange {
                path: path.into(),
                change: FileChangeKind::Modified,
                diff: None,
                additions: None,
                deletions: None,
                tool_call_id: None,
                session_id: None,
            },
        }
    }

    // end-to-end against a real git repo and Team Machine session

    use crate::events::EventLog;
    use crate::harness::Harness;
    use crate::session::SessionKind;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::process::Command;

    fn git_in(repo: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git")
            .status
            .success();
        assert!(ok, "git {args:?} failed");
    }

    /// Build a repo with a seed commit, register a Team Machine session whose
    /// event log records the prompt + the files it edited, then return the
    /// pieces a `why` test needs. Caller commits the edits.
    fn setup_session_repo(home: &Path) -> (PathBuf, String) {
        let repo = home.join("work");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/math.js"), "export const add = (a,b)=>a+b\n").unwrap();
        git_in(&repo, &["init", "-q"]);
        crate::test_env::isolate_git_hooks(&repo);
        git_in(&repo, &["config", "user.email", "t@t.test"]);
        git_in(&repo, &["config", "user.name", "T"]);
        git_in(&repo, &["config", "commit.gpgsign", "false"]);
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "seed"]);
        // linked worktrees resolve their project through a configured primary
        // checkout (61e1aaf81).
        std::fs::write(
            home.join("engine.yaml"),
            format!(
                "schema: 1\nprojects:\n  roots: {}\n",
                serde_json::to_string(&[&repo]).unwrap()
            ),
        )
        .unwrap();

        let scope = crate::scope::resolve(&repo);
        let id = "ab-attr-test".to_string();
        let (mut record, guard) = session::create_record_full(
            id.clone(),
            std::process::id(),
            &[OsString::from("claude")],
            repo.clone(),
            scope,
            Harness::Claude,
            SessionKind::Worker,
            session::SessionBinding {
                permissions: Some("global:test".to_string()),
                ..session::SessionBinding::default()
            },
            None,
        )
        .expect("create record");
        // backdate the start so a commit made now is comfortably inside the
        // session window.
        record.started_at_ms = crate::session::now_ms().saturating_sub(600_000);
        session::write_record(&record).expect("rewrite record");
        guard.finalize(0).expect("finalize");

        // the session edited math.js and created subtract.js, after a prompt.
        let log = EventLog::create(record.events_path.clone()).expect("event log");
        log.write(&Event::Activity {
            ts_ms: 1,
            turn_id: Some("turn-1".into()),
            source: "claude_hook".into(),
            confidence: Confidence::Exact,
            activity: Activity::UserMessage {
                text: "coerce add inputs and add a subtract function".into(),
                session_id: None,
                message_id: None,
            },
        })
        .unwrap();
        for path in ["src/math.js", "src/subtract.js"] {
            log.write(&Event::Activity {
                ts_ms: 2,
                turn_id: Some("turn-1".into()),
                source: "claude_tool".into(),
                confidence: Confidence::Exact,
                activity: Activity::FileChange {
                    path: repo.join(path).to_string_lossy().into_owned(),
                    change: FileChangeKind::Modified,
                    diff: None,
                    additions: None,
                    deletions: None,
                    tool_call_id: None,
                    session_id: None,
                },
            })
            .unwrap();
        }

        // apply the same edits on disk so the commit's diff matches.
        std::fs::write(
            repo.join("src/math.js"),
            "export const add = (a,b)=>Number(a)+Number(b)\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/subtract.js"),
            "export const subtract = (a,b)=>Number(a)-Number(b)\n",
        )
        .unwrap();

        (repo, id)
    }

    #[test]
    fn why_links_session_by_path_overlap_and_window() {
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();

        let (repo, id) = setup_session_repo(&home);
        git_in(&repo, &["add", "."]);
        git_in(
            &repo,
            &["commit", "-q", "-m", "coerce inputs; add subtract"],
        );

        let result = why(&repo, "HEAD").expect("why");
        assert!(!result.is_unknown(), "expected a link: {result:?}");
        let link = &result.links[0];
        assert_eq!(link.session_id, id);
        // full overlap (2/2 files) → 0.8, plus the in-window bonus.
        assert!(link.confidence >= 0.8, "confidence {}", link.confidence);
        assert!(
            link.reasons.iter().any(|r| r.contains("overlap")),
            "reasons: {:?}",
            link.reasons
        );
        assert!(
            link.prompts.iter().any(|p| p.contains("subtract")),
            "prompts: {:?}",
            link.prompts
        );
    }

    #[test]
    fn session_git_activity_is_a_live_uncommitted_view() {
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();

        let (repo, parent_id) = setup_session_repo(&home);
        git_in(&repo, &["add", "."]);
        git_in(
            &repo,
            &[
                "commit",
                "-q",
                "-m",
                &format!("parent work\n\nTeam-Machine-Session: {parent_id}"),
            ],
        );

        let child_id = "ab-attr-child".to_string();
        let (child, child_guard) = session::create_record_full(
            child_id.clone(),
            std::process::id(),
            &[OsString::from("codex")],
            repo.clone(),
            "child-scope".to_string(),
            Harness::Codex,
            SessionKind::Worker,
            session::SessionBinding {
                permissions: Some("global:test".to_string()),
                ..session::SessionBinding::default()
            },
            Some(parent_id.clone()),
        )
        .expect("create child record");
        child_guard.finalize(0).expect("finalize child");
        let child_log = EventLog::create(child.events_path.clone()).expect("child event log");
        child_log
            .write(&file_change_event("src/child.js"))
            .expect("write child change");
        git_in(&repo, &["switch", "-q", "--detach", "HEAD"]);
        std::fs::write(repo.join("src/child.js"), "export const child = true\n").unwrap();
        git_in(&repo, &["add", "src/child.js"]);
        git_in(&repo, &["commit", "-q", "-m", "child work"]);
        git_in(
            &repo,
            &[
                "notes",
                "--ref=team-machine",
                "add",
                "-m",
                &format!("Team-Machine-Session: {child_id}"),
            ],
        );
        git_in(
            &repo,
            &["update-ref", "refs/remotes/origin/landing", "HEAD"],
        );
        git_in(&repo, &["switch", "-q", "-"]);

        // everything the tree ever touched is committed: the live view is
        // empty even though the event log still names three files.
        let clean = git_activity_for_descendants(&parent_id, 50, vec![(child_id.clone(), 1)])
            .expect("session git activity");
        assert_eq!(clean.sessions.len(), 2);
        assert_eq!(clean.file_count, 0);
        assert!(
            clean
                .sessions
                .iter()
                .all(|session| session.files.is_empty())
        );
        assert!(
            clean
                .commits
                .iter()
                .any(|commit| commit.subject == "parent work")
        );
        assert!(
            clean
                .commits
                .iter()
                .any(|commit| commit.subject == "child work")
        );
        assert_eq!(clean.sessions[0].session_id, parent_id);
        assert_eq!(clean.sessions[1].session_id, child_id);
        assert_eq!(clean.sessions[1].depth, 1);
        assert!(clean.commits.iter().any(|commit| {
            commit
                .links
                .iter()
                .any(|link| link.session_id == child_id && link.confidence == 1.0)
        }));

        // two uncommitted edits read as two, claimed once under the shared
        // checkout's first session; an ignored scratch file never counts.
        std::fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        git_in(&repo, &["add", ".gitignore"]);
        git_in(&repo, &["commit", "-q", "-m", "ignore logs"]);
        // a shared (primary) checkout counts a file only when this tree
        // touched it: math.js is already in the parent's log, so name
        // live-new.js there too. debug.log stays unnamed and must not count.
        EventLog::create(
            session::load_record(&parent_id)
                .expect("parent record")
                .events_path,
        )
        .expect("parent event log")
        .write(&file_change_event(
            &repo.join("src/live-new.js").to_string_lossy(),
        ))
        .expect("write parent change");
        std::fs::write(
            repo.join("src/math.js"),
            "export const add = (a,b)=>Number(a)+Number(b)+0\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/live-new.js"), "export const live = true\n").unwrap();
        std::fs::write(repo.join("debug.log"), "noise\n").unwrap();
        crate::turns::clear_live_status_cache();
        let dirty = git_activity_for_descendants(&parent_id, 50, vec![(child_id.clone(), 1)])
            .expect("session git activity");
        assert_eq!(dirty.file_count, 2);
        let listed: Vec<&str> = dirty
            .sessions
            .iter()
            .flat_map(|session| session.files.iter().map(|file| file.path.as_str()))
            .collect();
        assert_eq!(listed.len(), 2, "the file list sums to the count");
        assert!(listed.contains(&"src/math.js"));
        assert!(listed.contains(&"src/live-new.js"));
        assert!(
            dirty.sessions[1].files.is_empty(),
            "shared-checkout dirt is claimed once, under the tree root"
        );

        // committing one of the two drops the count to one.
        git_in(&repo, &["add", "src/live-new.js"]);
        git_in(&repo, &["commit", "-q", "-m", "keep the live file"]);
        crate::turns::clear_live_status_cache();
        let one = git_activity_for_descendants(&parent_id, 50, vec![(child_id.clone(), 1)])
            .expect("session git activity");
        assert_eq!(one.file_count, 1);
        assert_eq!(one.sessions[0].files.len(), 1);
        assert_eq!(one.sessions[0].files[0].path, "src/math.js");

        // a session outside any repo contributes nothing, and a scratch file
        // outside every checkout never counts.
        let outside_dir = home.path().join("scratch-dir");
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::write(outside_dir.join("notes.txt"), "scratch\n").unwrap();
        let outside_id = "ab-attr-outside".to_string();
        let (_outside, outside_guard) = session::create_record_full(
            outside_id.clone(),
            std::process::id(),
            &[OsString::from("codex")],
            outside_dir.clone(),
            "outside-scope".to_string(),
            Harness::Codex,
            SessionKind::Worker,
            session::SessionBinding {
                permissions: Some("global:test".to_string()),
                ..session::SessionBinding::default()
            },
            Some(parent_id.clone()),
        )
        .expect("create outside record");
        outside_guard.finalize(0).expect("finalize outside");
        let with_outside = git_activity_for_descendants(
            &parent_id,
            50,
            vec![(child_id.clone(), 1), (outside_id.clone(), 1)],
        )
        .expect("session git activity");
        assert_eq!(with_outside.sessions.len(), 3);
        assert_eq!(with_outside.file_count, 1);
        assert!(
            with_outside
                .sessions
                .iter()
                .find(|session| session.session_id == outside_id)
                .is_some_and(|session| session.files.is_empty())
        );

        let projected = git_activity_for_descendants(
            &parent_id,
            50,
            vec![(child_id.clone(), 1), ("missing-child".to_string(), 1)],
        )
        .expect("a stale child projection does not hide available work");
        assert_eq!(projected.sessions.len(), 2);
        assert_eq!(projected.sessions[0].session_id, parent_id);
        assert_eq!(projected.sessions[1].session_id, child_id);
    }
}
