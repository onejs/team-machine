//! Read-only Git drift inventory.
//!
//! Every expensive Git projection is computed on the machine that owns the
//! checkout. Federation carries only this bounded metadata; it never carries a
//! diff, file body, or working-tree corpus.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::projects::ProjectRecord;
use crate::session::{ScopeFilter, SessionKind, SessionRecord};
use crate::state::State;
use crate::worktrees::{GIT_LOG_FORMAT, GitCommitSummary, WorktreeRecord, parse_git_log};

const RECENT_SESSIONS_FOR_OWNERSHIP: usize = 5_000;
const MAX_SCAN_CONCURRENCY: usize = 4;
const SCAN_CACHE_TTL: Duration = Duration::from_secs(60);
/// The scan cache mutex is held across a whole scan, so an unresponsive remote
/// must never be able to wedge it. Generous because concurrent GitHub SSH
/// handshakes queue behind one another: a scan's remotes all start together
/// and the last can take several times one handshake.
const REMOTE_VERIFY_TIMEOUT: Duration = Duration::from_secs(30);
// local reads can run checkout-configured helpers too (for example fsmonitor).
// bound their entire group, including a helper retaining an output pipe.
const LOCAL_INSPECTION_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_PATH_LIMIT: usize = 50;
pub const DEFAULT_COMMIT_LIMIT: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriftFileStatus {
    pub path: String,
    pub index_status: char,
    pub worktree_status: char,
    pub conflicted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriftDirtySummary {
    pub total: usize,
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
}

impl DriftDirtySummary {
    pub fn is_dirty(&self) -> bool {
        self.total > 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeDrift {
    pub machine_id: String,
    pub project_id: String,
    pub project_name: String,
    pub worktree_id: String,
    pub path: String,
    pub branch: Option<String>,
    pub detached_head: bool,
    pub head: String,
    pub upstream: Option<String>,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub diverged: bool,
    /// Commits reachable from HEAD but from no ref a reachable remote actually
    /// has, established against live remote SHAs rather than `refs/remotes/*`.
    ///
    /// `0` is proof of publication: every commit was reachable from a ref some
    /// real remote confirmed it holds. A non-zero count is reported only when
    /// every remote answered and all advertised tips exist locally, making the
    /// count exact.
    ///
    /// `None` when a positive count cannot be established from the local object
    /// database and every configured remote. Nothing was proved, so there is no
    /// honest count to report.
    pub unpublished_local_commits: Option<u32>,
    pub unpublished_commits: Vec<GitCommitSummary>,
    pub unpublished_commits_truncated: bool,
    /// How current this checkout's local objects are, and nothing more. It is
    /// FETCH_HEAD's mtime, so it cannot vouch for the counts above: a plain
    /// `git fetch` bumps it while keeping a deleted branch's tracking ref
    /// (only `--prune` drops it). Freshness was the mitigation that let the
    /// stale-ref false-safe survive; publication is proven live instead.
    pub remote_refs_fetched_at_ms: Option<u64>,
    pub dirty: DriftDirtySummary,
    pub files: Vec<DriftFileStatus>,
    pub paths_truncated: bool,
    pub live_owner_session_ids: Vec<String>,
    pub last_owner_session_id: Option<String>,
    pub last_owner_at_ms: Option<u64>,
    pub orphaned: bool,
    pub shared: bool,
}

impl WorktreeDrift {
    /// Whether publication was established well enough to report a count.
    pub fn publication_verified(&self) -> bool {
        self.unpublished_local_commits.is_some()
    }

    pub fn has_drift(&self) -> bool {
        self.dirty.is_dirty()
            // Unproven publication surfaces as drift: this listing gates
            // deletion, so "cannot vouch for it" belongs in front of a human.
            || self.unpublished_local_commits.is_none_or(|count| count > 0)
            || self.ahead.unwrap_or(0) > 0
            || self.behind.unwrap_or(0) > 0
            || self.upstream.is_none()
            || self.detached_head
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriftScanError {
    pub machine_id: String,
    pub project_id: Option<String>,
    pub worktree_id: Option<String>,
    pub path: String,
    pub error: String,
    #[serde(skip)]
    pub(crate) repository_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriftSnapshot {
    pub scan_id: String,
    pub machine_id: String,
    pub machine_label: String,
    pub computed_at_ms: u64,
    pub complete: bool,
    pub project_count: usize,
    pub worktree_count: usize,
    pub drifted_count: usize,
    pub orphaned_count: usize,
    pub shared_count: usize,
    pub paths_truncated_count: usize,
    pub rows: Vec<WorktreeDrift>,
    pub errors: Vec<DriftScanError>,
}

#[derive(Debug, Clone)]
struct CachedScan {
    paths: Vec<PathBuf>,
    path_limit: usize,
    expires_at: Instant,
    snapshot: DriftSnapshot,
}

fn scan_cache() -> &'static Mutex<Option<CachedScan>> {
    static CACHE: OnceLock<Mutex<Option<CachedScan>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Single-flight owner-local scan. The mutex deliberately remains held during
/// the scan: a second caller receives the same bounded answer instead of
/// launching another `git status` wave across hundreds of worktrees.
pub fn scan_local_cached(
    explicit_paths: &[PathBuf],
    path_limit: usize,
    refresh: bool,
) -> Result<DriftSnapshot> {
    crate::worktree_lifecycle::phase("waiting for the local drift scan");
    let mut key_paths = explicit_paths.to_vec();
    if let Ok(cwd) = std::env::current_dir() {
        key_paths.push(cwd);
    }
    key_paths.sort();
    key_paths.dedup();
    let path_limit = path_limit.clamp(1, 500);
    let mut cache = scan_cache().lock().expect("drift scan cache");
    if !refresh
        && let Some(cached) = cache.as_ref()
        && cached.paths == key_paths
        && cached.path_limit == path_limit
        && cached.expires_at > Instant::now()
    {
        return Ok(cached.snapshot.clone());
    }
    let snapshot = scan_local(explicit_paths, path_limit)?;
    *cache = Some(CachedScan {
        paths: key_paths,
        path_limit,
        expires_at: Instant::now() + SCAN_CACHE_TTL,
        snapshot: snapshot.clone(),
    });
    Ok(snapshot)
}

/// Discover owner-local Git projects from live/recent sessions, or scan only
/// the worktrees holding explicit paths. Without paths the current directory
/// joins the inventory, so a clean checkout with no live session does not
/// disappear from a local drift command.
pub fn scan_local(explicit_paths: &[PathBuf], path_limit: usize) -> Result<DriftSnapshot> {
    crate::worktree_lifecycle::phase("reading local sessions for worktree discovery");
    let machine = crate::machine::Machine::load_or_init()?;
    let machine_id = machine.id().to_string();
    let machine_label = machine.current_label();
    let sessions = local_sessions(&machine_id)?;

    // a path question is about the trees holding it; scanning every tree on
    // the machine to answer it ran past 20 seconds and buried the answer.
    let within = explicit_paths
        .iter()
        .map(|path| resolve_scope_path(path))
        .collect::<Vec<_>>();
    crate::worktree_lifecycle::phase("discovering local Git projects");
    let mut projects = if within.is_empty() {
        crate::projects::inventory(&sessions, Some(&machine_id))
    } else {
        Vec::new()
    };
    let mut paths = within.clone();
    if paths.is_empty()
        && let Ok(cwd) = std::env::current_dir()
    {
        paths.push(cwd);
    }
    for path in paths {
        let project = ProjectRecord::derive(&discovery_dir(&path), Some(&machine_id));
        if project.git_root.is_some()
            && !projects
                .iter()
                .any(|existing| existing.project_id == project.project_id)
        {
            projects.push(project);
        }
    }
    projects.retain(|project| project.git_root.is_some());
    projects.sort_by(|a, b| a.project_id.cmp(&b.project_id));
    projects.dedup_by(|a, b| a.project_id == b.project_id);

    scan_projects(
        &machine_id,
        &machine_label,
        &projects,
        &sessions,
        path_limit,
        &within,
    )
}

pub(crate) fn local_sessions(machine_id: &str) -> Result<Vec<SessionRecord>> {
    let mut sessions = crate::session::list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    sessions.retain(|record| matches!(record.kind, SessionKind::Worker));
    crate::worktree_lifecycle::phase("reading recent sessions for worktree ownership");
    let recent = crate::session::list_recent_exited_records(
        ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: true,
        },
        RECENT_SESSIONS_FOR_OWNERSHIP,
        None,
    )?;
    sessions.extend(
        recent
            .into_iter()
            .filter(|record| matches!(record.kind, SessionKind::Worker)),
    );
    for record in &mut sessions {
        record.machine_id = Some(machine_id.to_owned());
    }

    Ok(sessions)
}

/// An explicit path as the worktree list spells it: canonical, through its
/// parent when the file itself is gone (a deleted file is drift too).
fn resolve_scope_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|error| {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(error);
            };
            std::fs::canonicalize(parent).map(|parent| parent.join(name))
        })
        .unwrap_or_else(|_| path.to_path_buf())
}

/// The directory project and Git discovery runs from for a scope path: a file
/// scope, existing or deleted, is discovered through its containing directory
/// because `git -C` rejects anything that is not a directory.
fn discovery_dir(path: &Path) -> PathBuf {
    if path.is_dir() {
        return path.to_path_buf();
    }
    path.parent()
        .map_or_else(|| path.to_path_buf(), Path::to_path_buf)
}

/// Scan every worktree of `projects`, or only those containing a `within`
/// path when any are given.
pub fn scan_projects(
    machine_id: &str,
    machine_label: &str,
    projects: &[ProjectRecord],
    sessions: &[SessionRecord],
    path_limit: usize,
    within: &[PathBuf],
) -> Result<DriftSnapshot> {
    let computed_at_ms = crate::session::now_ms();
    let path_limit = path_limit.clamp(1, 500);
    let mut jobs = Vec::new();
    let mut seen_paths = HashSet::new();
    for project in projects {
        crate::worktree_lifecycle::phase(&format!("listing worktrees for {}", project.name));
        for worktree in crate::worktrees::list_for_project_including_inactive(project, sessions) {
            let holds_scope = within.is_empty()
                || within
                    .iter()
                    .any(|path| path.starts_with(Path::new(&worktree.path)));
            if holds_scope && seen_paths.insert(worktree.path.clone()) {
                jobs.push((project.clone(), worktree));
            }
        }
    }
    jobs.sort_by(|left, right| left.1.path.cmp(&right.1.path));
    crate::worktree_lifecycle::phase(&format!("scanning {} worktrees", jobs.len()));

    let mut rows = Vec::new();
    let mut errors = Vec::new();
    // One verification round per remote for this scan, shared across every
    // worktree in it and discarded with it.
    let remotes = RemoteRefs::default();
    let results = std::thread::scope(|scope| {
        // the remote round trips run in their own bounded pool beside the
        // local pass, so the publication pass rarely waits on the network.
        // a thread per checkout ran every checkout's git pipes at once and
        // hit the open-file limit on a machine with 60+ trees.
        let publications = scope.spawn(|| {
            pool_map(jobs.iter().collect(), |(_, worktree)| {
                remote_publication(Path::new(&worktree.path), &remotes)
            })
        });
        let local = pool_map(jobs.iter().collect(), |(project, worktree)| {
            scan_worktree(machine_id, project, worktree, sessions, path_limit)
        });
        let publications = publications
            .join()
            .unwrap_or_else(|_| (0..jobs.len()).map(|_| None).collect());
        pool_map(
            local.into_iter().zip(publications).collect(),
            |(row, publication)| {
                let row =
                    row.unwrap_or_else(|| Err(anyhow::anyhow!("drift scan worker panicked")))?;
                with_publication(row, publication.flatten(), &remotes)
            },
        )
    });
    for ((project, worktree), result) in jobs.iter().zip(results) {
        match result.unwrap_or_else(|| Err(anyhow::anyhow!("drift scan worker panicked"))) {
            Ok(row) => rows.push(row),
            Err(error) => errors.push(DriftScanError {
                machine_id: machine_id.to_string(),
                project_id: Some(project.project_id.clone()),
                worktree_id: Some(worktree.worktree_id.clone()),
                path: worktree.path.clone(),
                error: format!("{error:#}"),
                repository_root: project.git_root.clone(),
            }),
        }
    }
    rows.sort_by(|a, b| {
        a.project_name
            .cmp(&b.project_name)
            .then(a.path.cmp(&b.path))
    });
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    let drifted_count = rows.iter().filter(|row| row.has_drift()).count();
    let orphaned_count = rows.iter().filter(|row| row.orphaned).count();
    let shared_count = rows.iter().filter(|row| row.shared).count();
    let paths_truncated_count = rows.iter().filter(|row| row.paths_truncated).count();
    let digest = serde_json::to_vec(&(machine_id, &rows, &errors))?;
    Ok(DriftSnapshot {
        scan_id: crate::federation::sha256_hex(&digest),
        machine_id: machine_id.to_string(),
        machine_label: machine_label.to_string(),
        computed_at_ms,
        complete: errors.is_empty(),
        project_count: projects.len(),
        worktree_count: rows.len().saturating_add(errors.len()),
        drifted_count,
        orphaned_count,
        shared_count,
        paths_truncated_count,
        rows,
        errors,
    })
}

/// Publication is established against the live remote. `--remotes` would read
/// a branch deleted there as published, which is the false-safe answer that
/// gets unpushed work deleted.
fn with_publication(
    mut row: WorktreeDrift,
    publication: Option<RemotePublication>,
    remotes: &RemoteRefs,
) -> Result<WorktreeDrift> {
    let path = Path::new(&row.path);
    (
        row.unpublished_local_commits,
        row.unpublished_commits,
        row.unpublished_commits_truncated,
    ) = match publication {
        Some(mut publication) => {
            match unpublished_count(path, remotes, &mut publication, "HEAD")? {
                Some(0) => (Some(0), Vec::new(), false),
                Some(count) => {
                    // A positive count answered fully, so every tip is present
                    // and the proof root lists exactly what the tip list would,
                    // for one lookup instead of thousands. Without a root the
                    // tip list answers the same question the slower way.
                    let (exclusions, alternate) = match publication.proof.as_ref() {
                        Some(proof) => (
                            std::slice::from_ref(&proof.sha),
                            Some(Path::new(&proof.store)),
                        ),
                        None => (publication.shas.as_slice(), None),
                    };
                    let log = git_excluding(
                        path,
                        &[
                            "log",
                            "--no-decorate",
                            &format!("-n{}", DEFAULT_COMMIT_LIMIT),
                            GIT_LOG_FORMAT,
                            "--stdin",
                            "HEAD",
                        ],
                        exclusions,
                        alternate,
                    )?;
                    let commits = parse_git_log(&log);
                    let truncated = count as usize > commits.len();
                    (Some(count), commits, truncated)
                }
                None => (None, Vec::new(), false),
            }
        }
        None => (None, Vec::new(), false),
    };
    // Unprovable publication counts as work at risk: an unowned
    // worktree we cannot vouch for is exactly the one not to quietly
    // write off.
    let work_at_risk =
        row.dirty.is_dirty() || row.unpublished_local_commits.is_none_or(|count| count > 0);
    row.orphaned = work_at_risk && row.live_owner_session_ids.is_empty();
    Ok(row)
}

pub(crate) fn scan_one(path: &Path) -> Result<DriftSnapshot> {
    let machine = crate::machine::Machine::load_or_init()?;
    let project = ProjectRecord::derive_for_inventory(path, Some(machine.id()));
    anyhow::ensure!(project.git_root.is_some(), "repository unavailable");
    let mut sessions = local_sessions(machine.id())?;
    let path = resolve_scope_path(path);
    sessions.retain(|record| {
        record.kind == crate::session::SessionKind::Worker
            && Path::new(&record.cwd).starts_with(&path)
    });
    let mut worktree = WorktreeRecord::derive_primary(&project, &sessions);
    worktree.path = path.to_string_lossy().into_owned();
    worktree.worktree_id = crate::worktrees::worktree_id_for_cwd(&project, &path);
    if project.git_root.as_deref() != Some(worktree.path.as_str()) {
        worktree.kind = crate::worktrees::WorktreeKind::Task;
    }
    let row = scan_worktree(
        machine.id(),
        &project,
        &worktree,
        &sessions,
        DEFAULT_PATH_LIMIT,
    )?;
    let remotes = RemoteRefs::default();
    let row = with_publication(
        row,
        remote_publication(Path::new(&worktree.path), &remotes),
        &remotes,
    )?;
    Ok(DriftSnapshot {
        scan_id: String::new(),
        machine_id: machine.id().to_owned(),
        machine_label: machine.current_label(),
        computed_at_ms: crate::session::now_ms(),
        complete: true,
        project_count: 1,
        worktree_count: 1,
        drifted_count: usize::from(row.has_drift()),
        orphaned_count: usize::from(row.orphaned),
        shared_count: usize::from(row.shared),
        paths_truncated_count: usize::from(row.paths_truncated),
        rows: vec![row],
        errors: Vec::new(),
    })
}

/// Run `work` over `items` on at most `MAX_SCAN_CONCURRENCY` threads, keeping
/// order. Each thread takes the next item as it frees up, so one slow checkout
/// never holds the rest. A slot is `None` only when its worker panicked.
fn pool_map<T: Send, R: Send>(items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<Option<R>> {
    let len = items.len();
    let queue = Mutex::new(items.into_iter().enumerate());
    let mut out = (0..len).map(|_| None).collect::<Vec<_>>();
    std::thread::scope(|scope| {
        let workers = (0..MAX_SCAN_CONCURRENCY.min(len))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let Some((index, item)) = queue.lock().expect("drift scan queue").next()
                        else {
                            break done;
                        };
                        done.push((index, work(item)));
                    }
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            for (index, result) in worker.join().unwrap_or_default() {
                out[index] = Some(result);
            }
        }
    });
    out
}

fn scan_worktree(
    machine_id: &str,
    project: &ProjectRecord,
    worktree: &WorktreeRecord,
    sessions: &[SessionRecord],
    path_limit: usize,
) -> Result<WorktreeDrift> {
    let path = Path::new(&worktree.path);
    crate::worktree_lifecycle::phase(&format!("reading Git state for {}", path.display()));
    let head = git_checked(path, &["rev-parse", "HEAD"])?;
    let branch = git_optional(path, &["branch", "--show-current"]);
    let detached_head = branch.is_none();
    let upstream = git_optional(
        path,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    );
    let (ahead, behind) = match upstream {
        Some(_) => {
            let counts = git_checked(
                path,
                &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
            )?;
            let mut parts = counts.split_whitespace();
            let ahead = parts
                .next()
                .context("git ahead count missing")?
                .parse::<u32>()
                .context("parse git ahead count")?;
            let behind = parts
                .next()
                .context("git behind count missing")?
                .parse::<u32>()
                .context("parse git behind count")?;
            (Some(ahead), Some(behind))
        }
        None => (None, None),
    };
    crate::worktree_lifecycle::phase(&format!("checking working files in {}", path.display()));
    let status = git_bytes_checked(
        path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let (dirty, files) = parse_status_z(&status, path_limit);
    crate::worktree_lifecycle::phase(&format!("working files checked in {}", path.display()));
    let paths_truncated = dirty.total > files.len();
    let mut owners = sessions
        .iter()
        .filter(|record| crate::worktrees::session_matches_worktree(record, project, worktree))
        .collect::<Vec<_>>();
    owners.sort_by_key(|record| {
        std::cmp::Reverse(record.last_state_change_ms.max(record.started_at_ms))
    });
    let live_owner_session_ids = owners
        .iter()
        .filter(|record| record.exited_at_ms.is_none() && !matches!(record.state, State::Exited))
        .map(|record| record.id.clone())
        .collect::<Vec<_>>();
    let last_owner_session_id = owners.first().map(|record| record.id.clone());
    let last_owner_at_ms = owners
        .first()
        .map(|record| record.last_state_change_ms.max(record.started_at_ms));

    Ok(WorktreeDrift {
        machine_id: machine_id.to_string(),
        project_id: project.project_id.clone(),
        project_name: project.name.clone(),
        worktree_id: worktree.worktree_id.clone(),
        path: worktree.path.clone(),
        branch,
        detached_head,
        head,
        upstream,
        ahead,
        behind,
        diverged: ahead.unwrap_or(0) > 0 && behind.unwrap_or(0) > 0,
        // the publication pass fills these, and `orphaned`, once the remotes answer
        unpublished_local_commits: None,
        unpublished_commits: Vec::new(),
        unpublished_commits_truncated: false,
        remote_refs_fetched_at_ms: remote_refs_fetched_at_ms(path),
        dirty,
        files,
        paths_truncated,
        orphaned: false,
        shared: live_owner_session_ids.len() > 1,
        live_owner_session_ids,
        last_owner_session_id,
        last_owner_at_ms,
    })
}

/// Live remote refs, resolved at most once per remote URL per scan.
///
/// The lifetime is deliberately the scan and no longer: the worktrees of a
/// project share one round trip, while a "published" answer never outlives the
/// exchange that proved it. A TTL here would just rebuild, in miniature, the
/// stale-evidence bug this type exists to kill.
type RemoteShas = Option<Arc<RemoteAdvertisement>>;
type RemoteTagShas = Option<Arc<RemoteTagAdvertisement>>;

/// One live remote's advertised tips, plus the SHA its HEAD names.
///
/// The default-branch tip is carried separately because it is the cheapest
/// proof that matters: a tree behind its remote's default branch is published,
/// and one exclusion answers that without walking the whole advertised set.
/// `tips` are the advertised SHAs usable as commit parents: heads, HEAD, and
/// peeled tag commits. Unpeeled annotated-tag lines name tag objects, which a
/// revision walk peels on its own but which cannot parent a commit.
struct RemoteAdvertisement {
    shas: Vec<String>,
    tips: Vec<String>,
    head: Option<String>,
    queue: Vec<(String, String)>,
}

struct RemoteTagAdvertisement {
    shas: Vec<String>,
    tips: Vec<String>,
}

/// The synthetic exclusion root for one scan's advertised tips, plus the
/// object store holding it. Excluding the root excludes every tip for the
/// price of one object lookup instead of one per tip: a busy remote
/// advertises thousands of refs, and excluding every one of them cost a
/// revision walk whose object lookups dominated a drift scan past the
/// per-command timeout.
struct ProofRoot {
    sha: String,
    store: PathBuf,
}

#[derive(Default)]
pub(crate) struct RemoteRefs {
    /// `None` records a remote that failed this scan, so an unreachable host
    /// costs one timeout for the whole scan instead of one per worktree. The
    /// cell is single-flight: concurrent askers wait on the first round trip
    /// rather than each starting their own.
    by_url: Mutex<HashMap<String, Arc<OnceLock<RemoteShas>>>>,
    /// Tag advertisements are fetched lazily only when heads and queue refs
    /// leave a checkout unproven; querying thousands of tags up front dominated
    /// every worktree removal and exit release.
    tags_by_url: Mutex<HashMap<String, Arc<OnceLock<RemoteTagShas>>>>,
    /// Object store for this scan's proof roots. Proof commits live outside
    /// every scanned repository so the scan never writes user-visible objects,
    /// and the directory is removed when the scan's `RemoteRefs` drops.
    /// `None` remembers a creation failure so it costs one attempt per scan.
    proof_store: OnceLock<Option<tempfile::TempDir>>,
}

impl RemoteRefs {
    fn shas(&self, path: &Path, remote: &str, url: &str) -> RemoteShas {
        let cell = self
            .by_url
            .lock()
            .expect("drift remote refs")
            .entry(url.to_string())
            .or_default()
            .clone();
        cell.get_or_init(|| {
            // network git runs from the shared git dir, never the tree: a
            // probe outliving its tm parent (killed cli, daemon restart)
            // escapes the timeout, and from inside the tree it pinned it
            // against `tm git worktree remove`.
            let repo = crate::worktree_lifecycle::git_common_dir(path)?;
            // the url can carry credentials, so the phase never names it.
            crate::worktree_lifecycle::phase("asking the remote which commits it holds");
            let advertisement = ls_remote_shas(&repo, url).ok()?;
            fetch_default_branch_if_behind(&repo, remote, url, advertisement.head.as_slice());
            Some(Arc::new(advertisement))
        })
        .clone()
    }

    fn tag_shas(&self, path: &Path, url: &str) -> RemoteTagShas {
        let cell = self
            .tags_by_url
            .lock()
            .expect("drift remote tag refs")
            .entry(url.to_string())
            .or_default()
            .clone();
        cell.get_or_init(|| {
            let repo = crate::worktree_lifecycle::git_common_dir(path)?;
            crate::worktree_lifecycle::phase("asking the remote which tags it holds");
            let tags = ls_remote_tag_shas(&repo, url).ok()?;
            Some(Arc::new(tags))
        })
        .clone()
    }

    /// One commit whose parents are every advertised commit tip, written to
    /// this scan's proof store. Excluding it excludes every tip for the price
    /// of one object lookup. The content is fully determined by the sorted
    /// tips, so identical advertisements share one root and concurrent writers
    /// replace the same file with the same bytes. The far-future date is
    /// load-bearing: rev-list pops its pending queue newest-first, and an
    /// old-dated root pops after HEAD's commits are already counted.
    fn proof_root(&self, tips: &[String]) -> Result<ProofRoot> {
        let store = self
            .proof_store
            .get_or_init(|| tempfile::TempDir::new().ok());
        let store = store.as_ref().context("scan proof object store")?;
        let objects = store.path().join("objects");
        std::fs::create_dir_all(&objects).context("scan proof object store")?;
        let mut content = String::from("tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n");
        for tip in tips {
            content.push_str("parent ");
            content.push_str(tip);
            content.push('\n');
        }
        content.push_str(
            "author tm-proof <drift@test.invalid> 4102444800 +0000\n\
             committer tm-proof <drift@test.invalid> 4102444800 +0000\n\
             \n\
             advertised tips\n",
        );
        let mut command = tm_machine::git::command("git");
        command
            .args(["hash-object", "-t", "commit", "-w", "--stdin"])
            // set after the routing strip above, which clears ambient GIT_OBJECT_DIRECTORY.
            .env("GIT_OBJECT_DIRECTORY", &objects)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, deadline) = crate::session_resources::spawn_with_kill_deadline(
            &mut command,
            LOCAL_INSPECTION_TIMEOUT,
        )
        .context("spawn git hash-object for proof root")?;
        let fed = child
            .stdin
            .take()
            .context("proof root stdin")?
            .write_all(content.as_bytes())
            .is_ok();
        let output = child
            .wait_with_output()
            .context("run git hash-object for proof root")?;
        if deadline.disarm() {
            bail!("git hash-object for proof root timed out after {LOCAL_INSPECTION_TIMEOUT:?}");
        }
        if !fed || !output.status.success() {
            bail!(
                "git hash-object for proof root failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(ProofRoot {
            sha: String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_string(),
            store: objects,
        })
    }
}

/// Ask the remote itself which SHAs it currently has.
///
/// `refs/remotes/*` cannot answer this. A branch deleted or force-moved on the
/// remote leaves its remote-tracking ref untouched, nothing local invalidates
/// it, and a plain `git fetch` keeps it — only `--prune` drops it. So local
/// refs go stale in the direction that reads unpublished work as safe.
fn ls_remote_shas(path: &Path, url: &str) -> Result<RemoteAdvertisement> {
    // query heads, HEAD, and land-queue refs first; tags are fetched lazily
    // only when a checkout stays unproven, because tag-heavy repos add tens of
    // seconds to every worktree removal.
    let output = run_remote_git(
        path,
        &[
            "ls-remote",
            "--symref",
            url,
            "HEAD",
            "refs/heads/*",
            "refs/land-queue/tickets/*",
            "refs/land-queue/results/*",
        ],
        url,
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut shas = Vec::new();
    let mut refs = Vec::new();
    let mut head = None;
    let mut queue = Vec::new();
    for line in stdout.lines() {
        // "ref: refs/heads/main\tHEAD" names the symref target; its SHA is
        // reported on its own line, which is the one collected here.
        if line.starts_with("ref: ") {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(sha), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        if name.starts_with("refs/land-queue/") {
            queue.push((sha.to_string(), name.to_string()));
            continue;
        }
        if name == "HEAD" {
            head = Some(sha.to_string());
        }
        shas.push(sha.to_string());
        refs.push((sha.to_string(), name.to_string()));
    }
    Ok(RemoteAdvertisement {
        shas,
        tips: proof_tips(&refs),
        head,
        queue,
    })
}

fn ls_remote_tag_shas(path: &Path, url: &str) -> Result<RemoteTagAdvertisement> {
    let output = run_remote_git(path, &["ls-remote", url, "refs/tags/*"], url)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut shas = Vec::new();
    let mut refs = Vec::new();
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        let (Some(sha), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        shas.push(sha.to_string());
        refs.push((sha.to_string(), name.to_string()));
    }
    Ok(RemoteTagAdvertisement {
        shas,
        tips: proof_tips(&refs),
    })
}

/// The advertised SHAs usable as commit parents for the proof root: heads,
/// HEAD, and peeled tag commits. A `refs/tags/v1^{}` line proves v1 is
/// annotated: its unpeeled line names a tag object, which cannot parent a
/// commit, while the peeled commit covers the identical history. An unpeeled
/// tag line with no peeled sibling is a lightweight tag naming a commit
/// directly, so it stays.
fn proof_tips(refs: &[(String, String)]) -> Vec<String> {
    let peeled: HashSet<&str> = refs
        .iter()
        .filter_map(|(_, name)| name.strip_suffix("^{}"))
        .collect();
    let mut tips = Vec::new();
    for (sha, name) in refs {
        let lightweight = name.starts_with("refs/tags/") && !peeled.contains(name.as_str());
        if name == "HEAD" || name.starts_with("refs/heads/") || name.ends_with("^{}") || lightweight
        {
            tips.push(sha.clone());
        }
    }
    tips
}

/// A checkout behind its remote lacks the advertised tips, and a HEAD that is
/// only reachable from a tip it has never seen cannot be proven published: a
/// clean tree on an old main read as unpublished and was kept forever in a
/// busy repo whose main moves every few minutes. Fetch the remote's default
/// branch objects (no ref is written) so the walk can see the tip. Runs once
/// per remote per scan, inside the single-flight cell, and only when the
/// advertised HEAD, the one tip this fetch can supply, is missing. A
/// failure leaves the old answer: unproven.
fn fetch_default_branch_if_behind(path: &Path, remote: &str, url: &str, shas: &[String]) {
    let Ok(missing) = has_missing_remote_tip(path, shas) else {
        return;
    };
    if !missing {
        return;
    }
    crate::worktree_lifecycle::phase("fetching the remote default branch to prove publication");
    // fetch through the remote's name, not its url: only a named fetch applies
    // a partial clone's filter and marks the pack promisor. a url fetch wrote
    // main's whole history since HEAD, blobs included, as a non-promisor pack
    // on every scan, and those copies made each later promisor fetch re-pack
    // the same history again. negotiate from the remote-tracking default
    // branch, which other fetches keep current, and this checkout's HEAD;
    // walking every local ref of a repository with tens of thousands of them
    // takes minutes.
    let tracking = format!("refs/remotes/{remote}/HEAD");
    let tracked = git_checked(path, &["rev-parse", "--verify", "--quiet", &tracking]).is_ok();
    let tracking_tip = format!("--negotiation-tip={tracking}");
    let mut args = vec![
        "-c",
        "fetch.hideRefs=refs/",
        "fetch",
        "--negotiation-tip=HEAD",
    ];
    if tracked {
        args.push(&tracking_tip);
    }
    args.extend([
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        remote,
        "HEAD",
    ]);
    let _ = run_remote_git(path, &args, url);
}

/// probe one tip at a time and stop at the first miss. missing-object lookups
/// in a partial clone can retain large allocations inside git;
/// feeding every advertised ref keeps paying for misses we already know about.
fn has_missing_remote_tip(path: &Path, shas: &[String]) -> Result<bool> {
    let (mut child, deadline) = crate::session_resources::spawn_with_kill_deadline(
        tm_machine::git::command("git")
            .arg("-C")
            .arg(path)
            .args(["cat-file", "--batch-check"])
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
        REMOTE_VERIFY_TIMEOUT,
    )?;
    let result = (|| -> Result<bool> {
        let mut stdin = child.stdin.take().context("git tip-check stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().context("git tip-check stdout")?);
        let mut seen = HashSet::new();
        for sha in shas {
            if !seen.insert(sha) {
                continue;
            }
            writeln!(stdin, "{sha}")?;
            let mut line = String::new();
            if stdout.read_line(&mut line)? == 0 {
                bail!("git tip check ended before answering {sha}");
            }
            if line.trim_end() == format!("{sha} missing") {
                return Ok(true);
            }
            let mut fields = line.split_whitespace();
            if fields.next() != Some(sha.as_str())
                || !matches!(fields.next(), Some("blob" | "tree" | "commit" | "tag"))
                || fields
                    .next()
                    .and_then(|size| size.parse::<u64>().ok())
                    .is_none()
                || fields.next().is_some()
            {
                bail!("invalid git tip-check response: {}", line.trim_end());
            }
        }
        Ok(false)
    })();
    // after a miss or a protocol error no more answers are needed. reap git
    // before returning so a stopped scan cannot leave a growing child behind.
    if !matches!(result, Ok(false)) {
        let _ = child.kill();
    }
    let status = child.wait()?;
    if deadline.disarm() {
        bail!("git remote tip check timed out after {REMOTE_VERIFY_TIMEOUT:?}");
    }
    if matches!(result, Ok(false)) && !status.success() {
        bail!("git remote tip check exited with {status}");
    }
    result
}

/// One git command against a remote: never prompts, bounded by the verify
/// timeout, and a failure carries git's own words.
pub(crate) fn run_remote_git(
    path: &Path,
    args: &[&str],
    url: &str,
) -> Result<std::process::Output> {
    // output goes to unlinked files, not pipes: git never blocks in write(2) on
    // a full pipe nobody drains, which kept its ssh connection open for hours
    // after the caller exited.
    let mut stdout = tempfile::tempfile().context("create git stdout capture")?;
    let mut stderr = tempfile::tempfile().context("create git stderr capture")?;
    let mut child = tm_machine::git::command("git")
        .arg("-C")
        .arg(path)
        .args(args)
        // A credential or host-key prompt would block until the timeout fires;
        // refusing to ask turns those into a prompt failure we report instead.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            crate::git_operations::noninteractive_git_ssh(&["-C".as_ref(), path.as_os_str()]),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?))
        // its own group, so a timeout ends git's ssh transport too: a killed git
        // left ssh orphaned with its cwd in the tree, and that orphan pinned
        // the tree against `tm git worktree remove` on every attempt.
        .process_group(0)
        .spawn()
        .with_context(|| format!("spawn git {} {url}", args[0]))?;
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    let status = match rx.recv_timeout(REMOTE_VERIFY_TIMEOUT) {
        Ok(result) => result.with_context(|| format!("run git {} {url}", args[0]))?,
        Err(_) => {
            // The reader thread owns the handle, so signal the group to end its
            // wait and let the thread reap the child.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
            bail!(
                "git {} timed out after {REMOTE_VERIFY_TIMEOUT:?}: {url}",
                args[0]
            );
        }
    };
    let read = |file: &mut std::fs::File| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let output = std::process::Output {
        status,
        stdout: read(&mut stdout)?,
        stderr: read(&mut stderr)?,
    };
    if !output.status.success() {
        bail!(
            "git {} failed for {url}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

struct RemotePublication {
    shas: Vec<String>,
    tips: Vec<String>,
    queue: Vec<(String, String, String, String)>,
    /// Each remote's default-branch tip. A subset of `shas`, kept apart for the
    /// cheap publication proof in `unpublished_count`.
    default_heads: Vec<String>,
    remote_urls: Vec<String>,
    tags_loaded: bool,
    /// The exclusion root for the full walk, if the scan could write one. A
    /// missing root leaves the tree's publication unknown, never published.
    proof: Option<ProofRoot>,
    has_remotes: bool,
    complete: bool,
}

impl RemotePublication {
    fn load_tags(&mut self, path: &Path, remotes: &RemoteRefs) -> bool {
        if self.tags_loaded || self.remote_urls.is_empty() {
            return false;
        }
        self.tags_loaded = true;
        let mut added = false;
        let was_complete = self.complete;
        for url in &self.remote_urls {
            if let Some(tags) = remotes.tag_shas(path, url) {
                if !tags.shas.is_empty() {
                    self.shas.extend(tags.shas.iter().cloned());
                    self.tips.extend(tags.tips.iter().cloned());
                    added = true;
                }
            } else {
                self.complete = false;
            }
        }
        if added {
            self.shas.sort();
            self.shas.dedup();
            self.tips.sort();
            self.tips.dedup();
            self.proof = match remotes.proof_root(&self.tips) {
                Ok(proof) => Some(proof),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "scan tag proof root unwritable");
                    None
                }
            };
        }
        added || (was_complete && !self.complete)
    }
}

/// Every SHA the configured remotes currently advertise, plus whether every
/// remote answered. A positive unpublished count is exact only when the answer
/// is complete and every advertised SHA exists in the local object database.
fn remote_publication(path: &Path, remotes: &RemoteRefs) -> Option<RemotePublication> {
    let configured = git_checked(path, &["remote"]).ok()?;
    let configured = configured
        .lines()
        .map(str::trim)
        .filter(|remote| !remote.is_empty())
        .collect::<Vec<_>>();
    let mut shas = Vec::new();
    let mut tips = Vec::new();
    let mut queue = Vec::new();
    let mut default_heads = Vec::new();
    let mut remote_urls = Vec::new();
    let mut complete = true;
    for remote in &configured {
        let Ok(url) = git_checked(path, &["remote", "get-url", remote]) else {
            complete = false;
            continue;
        };
        let url = url.trim();
        remote_urls.push(url.to_string());
        if let Some(advertisement) = remotes.shas(path, remote, url) {
            shas.extend(advertisement.shas.iter().cloned());
            tips.extend(advertisement.tips.iter().cloned());
            queue.extend(advertisement.queue.iter().map(|(sha, name)| {
                (
                    remote.to_string(),
                    url.to_string(),
                    sha.clone(),
                    name.clone(),
                )
            }));
            default_heads.extend(advertisement.head.iter().cloned());
        } else {
            complete = false;
        }
    }
    shas.sort();
    shas.dedup();
    tips.sort();
    tips.dedup();
    default_heads.sort();
    default_heads.dedup();
    remote_urls.sort();
    remote_urls.dedup();
    // A remote advertising no refs yields a parentless root, and the walks
    // below count the whole history against it, exactly as they would with an
    // empty exclusion list. Only a store failure leaves no proof, and that
    // tree then reads unknown, never published.
    let proof = match remotes.proof_root(&tips) {
        Ok(proof) => Some(proof),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "scan proof root unwritable");
            None
        }
    };
    Some(RemotePublication {
        shas,
        tips,
        queue,
        default_heads,
        remote_urls,
        tags_loaded: false,
        proof,
        has_remotes: !configured.is_empty(),
        complete,
    })
}

fn unpublished_count(
    path: &Path,
    remotes: &RemoteRefs,
    publication: &mut RemotePublication,
    head: &str,
) -> Result<Option<u32>> {
    let by_sha = unpublished_by_sha(path, publication, head)?;
    if by_sha == Some(0) {
        return Ok(by_sha);
    }
    let commit = format!("{head}^{{commit}}");
    let Ok(source) = git_checked(path, &["rev-parse", "--verify", &commit]) else {
        return Ok(by_sha);
    };
    let mut patch_tips = publication.default_heads.clone();
    // Queue refs name commits containing metadata, not the source itself.
    // The short SHA in the ref only narrows the fetch; the body must match
    // the full source SHA, and a result must report a successful landing.
    // A queued ticket further retains its source's whole history, so an
    // ancestor of a queued carrier (the usual adopt/prescreen commit sitting
    // above the worker's HEAD) is published without waiting for main.
    if source.len() == 40 && source.bytes().all(|b| b.is_ascii_hexdigit()) {
        let hint = format!("-{}-", &source[..7]);
        // A ticket whose result is advertised was consumed: the queue has
        // spoken, and a lingering ticket ref must not publish what its
        // verdict rejected. Only an undecided ticket carries custody.
        let decided: HashSet<String> = publication
            .queue
            .iter()
            .filter_map(|(_, _, _, name)| {
                name.strip_prefix("refs/land-queue/results/")
                    .map(|short| format!("refs/land-queue/tickets/{short}"))
            })
            .collect();
        let mut fetched = HashSet::new();
        for (remote, url, tip, name) in &publication.queue {
            if !name.contains(&hint)
                || tip.len() != 40
                || !tip.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let result = name.starts_with("refs/land-queue/results/");
            if !result && decided.contains(name) {
                continue;
            }
            if run_remote_git(
                path,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    remote,
                    name,
                ],
                url,
            )
            .is_err()
            {
                continue;
            }
            fetched.insert(tip.clone());
            let Some(record) = queue_record(path, tip, result) else {
                continue;
            };
            if record.get("source").and_then(|v| v.as_str()) == Some(source.as_str())
                && (!result || record.get("status").and_then(|v| v.as_str()) == Some("landed"))
            {
                return Ok(Some(0));
            }
        }
        patch_tips.extend(queued_carrier_tips(path, publication, &fetched, &decided));
    }
    let landed = patches_published(path, &patch_tips, &source, publication.proof.as_ref());
    if landed {
        return Ok(Some(0));
    }
    if publication.load_tags(path, remotes) {
        return unpublished_by_sha(path, publication, head);
    }
    Ok(by_sha)
}

pub(crate) fn cherry_landed(path: &Path, tip: &str, head: &str) -> bool {
    patches_published(path, &[tip.to_owned()], head, None)
}

// the lander may rewrite a patch on replay; its trailers still name the source.
const PUBLICATION_FORMAT: &str = "--format=%H %at %(trailers:key=Team-Machine-Session,valueonly,separator=%x2C) %(trailers:key=Original-Commit,valueonly,separator=%x2C) %s";

struct PublishedCommit<'a> {
    sha: &'a str,
    at: &'a str,
    sessions: Vec<&'a str>,
    originals: Vec<&'a str>,
    subject: &'a str,
}

fn published_commits(text: &str) -> Vec<PublishedCommit<'_>> {
    fn list(field: &str) -> Vec<&str> {
        field
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect()
    }
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(5, ' ');
            Some(PublishedCommit {
                sha: fields.next()?,
                at: fields.next()?,
                sessions: list(fields.next()?),
                originals: list(fields.next()?),
                subject: fields.next().unwrap_or(""),
            })
        })
        .collect()
}

fn patches_published(path: &Path, tips: &[String], head: &str, proof: Option<&ProofRoot>) -> bool {
    if tips.is_empty() {
        return false;
    }
    let mut exclusions = tips.to_vec();
    exclusions.extend(proof.map(|proof| proof.sha.clone()));
    let Ok(ahead) = git_excluding(
        path,
        &[
            "rev-list",
            "--no-commit-header",
            PUBLICATION_FORMAT,
            "--max-count=65",
            "--ignore-missing",
            "--stdin",
            head,
        ],
        &exclusions,
        proof.map(|proof| proof.store.as_path()),
    ) else {
        return false;
    };
    let ahead = published_commits(&ahead);
    if ahead.is_empty() {
        return true;
    }
    if ahead.len() > 64 {
        return false;
    }
    let exclude_head = format!("^{head}");
    let mut args = vec![
        "rev-list",
        "--no-merges",
        "--no-commit-header",
        PUBLICATION_FORMAT,
        "--ignore-missing",
        &exclude_head,
    ];
    args.extend(tips.iter().map(String::as_str));
    let Ok(behind) = git_checked(path, &args) else {
        return false;
    };
    let behind = published_commits(&behind);
    let rewritten = |commit: &PublishedCommit| {
        behind.iter().any(|landed| {
            landed.originals.contains(&commit.sha)
                || (landed.subject == commit.subject
                    && commit
                        .sessions
                        .iter()
                        .any(|id| landed.sessions.contains(id)))
        })
    };
    let ahead: Vec<_> = ahead
        .into_iter()
        .filter(|commit| !rewritten(commit))
        .collect();
    if ahead.is_empty() {
        return true;
    }
    // replay preserves author dates; use them to bound diffs on diverged histories.
    let short = behind.len() <= 256;
    let wanted_times: HashSet<_> = ahead.iter().map(|commit| commit.at).collect();
    let candidates: Vec<_> = behind
        .iter()
        .filter(|commit| short || wanted_times.contains(commit.at))
        .map(|commit| commit.sha)
        .collect();
    if candidates.is_empty() {
        return false;
    }
    let all_shas: Vec<_> = ahead
        .iter()
        .map(|commit| commit.sha)
        .chain(candidates.iter().copied())
        .map(str::to_owned)
        .collect();
    let Some(patch_ids) = commit_patch_ids(path, &all_shas) else {
        return false;
    };
    let candidate_patches: HashSet<&str> = candidates
        .iter()
        .filter_map(|&sha| patch_ids.get(sha).map(String::as_str))
        .collect();
    ahead.iter().all(|commit| {
        patch_ids
            .get(commit.sha)
            .is_some_and(|patch| candidate_patches.contains(patch.as_str()))
    })
}

fn commit_patch_ids(path: &Path, shas: &[String]) -> Option<HashMap<String, String>> {
    if shas.is_empty() {
        return Some(HashMap::new());
    }
    // partial clones need the blobs behind replayed queue commits for patch ids.
    let mut diff_cmd = read_publication_git(path);
    diff_cmd
        .args(["diff-tree", "--stdin", "-p"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut diff_child, diff_deadline) =
        crate::session_resources::spawn_with_kill_deadline(&mut diff_cmd, LOCAL_INSPECTION_TIMEOUT)
            .ok()?;
    let input = format!("{}\n", shas.join("\n"));
    let mut stdin = diff_child.stdin.take()?;
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let diff_out = diff_child.wait_with_output().ok()?;
    let wrote = writer.join().ok()?.is_ok();
    if diff_deadline.disarm() || !wrote || !diff_out.status.success() {
        return None;
    }
    let mut patch_cmd = read_only_git(path);
    patch_cmd
        .args(["patch-id", "--stable"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut patch_child, patch_deadline) = crate::session_resources::spawn_with_kill_deadline(
        &mut patch_cmd,
        LOCAL_INSPECTION_TIMEOUT,
    )
    .ok()?;
    let mut stdin = patch_child.stdin.take()?;
    let writer = std::thread::spawn(move || stdin.write_all(&diff_out.stdout));
    let patch_out = patch_child.wait_with_output().ok()?;
    let wrote = writer.join().ok()?.is_ok();
    if patch_deadline.disarm() || !wrote || !patch_out.status.success() {
        return None;
    }
    let mut map = HashMap::new();
    for line in String::from_utf8_lossy(&patch_out.stdout).lines() {
        let mut fields = line.split_whitespace();
        if let (Some(patch_id), Some(commit_sha)) = (fields.next(), fields.next()) {
            map.insert(commit_sha.to_string(), patch_id.to_string());
        }
    }
    Some(map)
}

/// A fetched queue commit's body, trusted only when the commit retains its
/// claimed source as its first parent: the body alone is a claim, the
/// parentage is the retention, and only the lander-written shape carries
/// history a later refusal cannot silently drop.
fn queue_record(path: &Path, tip: &str, result: bool) -> Option<serde_json::Value> {
    let file = if result {
        "land-result.json"
    } else {
        "land-ticket.json"
    };
    let body = git_output_checked(
        path,
        &["cat-file", "-p", &format!("{tip}:{file}")],
        &mut read_publication_git(path),
    )
    .ok()?;
    let record: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let claimed = record.get("source")?.as_str()?;
    if claimed.len() != 40 || !claimed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let parents = git_checked(path, &["rev-list", "--parents", "-n", "1", tip]).ok()?;
    if parents.split_whitespace().nth(1) != Some(claimed) {
        return None;
    }
    Some(record)
}

/// Only undecided tickets retain work. A verdict shadows its ticket even if
/// the ref still exists, and a landed replay is proven through the default tip.
fn queued_carrier_tips(
    path: &Path,
    publication: &RemotePublication,
    fetched: &HashSet<String>,
    decided: &HashSet<String>,
) -> Vec<String> {
    let mut by_remote: HashMap<(&str, &str), Vec<(&str, &str)>> = HashMap::new();
    for (remote, url, tip, name) in &publication.queue {
        if name.starts_with("refs/land-queue/results/")
            || decided.contains(name)
            || tip.len() != 40
            || !tip.bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        by_remote
            .entry((remote.as_str(), url.as_str()))
            .or_default()
            .push((tip.as_str(), name.as_str()));
    }
    let mut retained = Vec::new();
    for ((remote, url), rows) in by_remote {
        // one round trip per remote however many tickets are queued; a ticket
        // that resolves mid-scan fails its own ref while the rest still land.
        let pending: Vec<&str> = rows
            .iter()
            .filter(|(tip, _)| !fetched.contains(*tip))
            .map(|(_, name)| *name)
            .collect();
        for chunk in pending.chunks(64) {
            let mut args = vec![
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                remote,
            ];
            args.extend(chunk.iter().copied());
            let _ = run_remote_git(path, &args, url);
        }
        let tips: Vec<&str> = rows.iter().map(|(tip, _)| *tip).collect();
        retained.extend(retaining_tickets(path, &tips).unwrap_or_default());
    }
    retained
}

/// The tips among `tips` that [`queue_record`] would trust as tickets, read
/// through one `git cat-file --batch`: each tip's commit for its first parent
/// and its `land-ticket.json` for the source it claims.
fn retaining_tickets(path: &Path, tips: &[&str]) -> Result<Vec<String>> {
    let (mut child, deadline) = crate::session_resources::spawn_with_kill_deadline(
        read_publication_git(path)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
        LOCAL_INSPECTION_TIMEOUT,
    )?;
    let input: String = tips
        .iter()
        .map(|tip| format!("{tip}\n{tip}:land-ticket.json\n"))
        .collect();
    let mut stdin = child.stdin.take().context("git ticket-read stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut stdout = BufReader::new(child.stdout.take().context("git ticket-read stdout")?);
    let mut read_object = || -> Result<Option<Vec<u8>>> {
        let mut header = String::new();
        if stdout.read_line(&mut header)? == 0 {
            bail!("git ticket read ended early");
        }
        if header.trim_end().ends_with(" missing") {
            return Ok(None);
        }
        let size: usize = header
            .split_whitespace()
            .nth(2)
            .and_then(|size| size.parse().ok())
            .with_context(|| format!("invalid git ticket-read header: {}", header.trim_end()))?;
        let mut body = vec![0; size + 1];
        stdout.read_exact(&mut body)?;
        body.truncate(size);
        Ok(Some(body))
    };
    let mut retained = Vec::new();
    let mut result = Ok(());
    for tip in tips {
        let (commit, ticket) = match (read_object(), read_object()) {
            (Ok(commit), Ok(ticket)) => (commit, ticket),
            (Err(error), _) | (_, Err(error)) => {
                result = Err(error);
                break;
            }
        };
        let (Some(commit), Some(ticket)) = (commit, ticket) else {
            continue;
        };
        let first_parent = String::from_utf8_lossy(&commit)
            .lines()
            .take_while(|line| !line.is_empty())
            .find_map(|line| line.strip_prefix("parent ").map(str::to_string));
        let claimed = serde_json::from_slice::<serde_json::Value>(&ticket)
            .ok()
            .and_then(|record| record.get("source")?.as_str().map(str::to_string))
            .filter(|source| source.len() == 40 && source.bytes().all(|b| b.is_ascii_hexdigit()));
        if claimed.is_some() && first_parent == claimed {
            retained.push(tip.to_string());
        }
    }
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let _ = writer.join();
    if deadline.disarm() {
        bail!("git ticket read timed out after {LOCAL_INSPECTION_TIMEOUT:?}");
    }
    result?;
    anyhow::ensure!(status.success(), "git ticket read exited with {status}");
    Ok(retained)
}

fn unpublished_by_sha(
    path: &Path,
    publication: &RemotePublication,
    head: &str,
) -> Result<Option<u32>> {
    if !publication.has_remotes {
        return Ok(Some(0));
    }
    // Both short answers below are reached only through live advertised tips,
    // so they prove exactly what the full walk would: a checkout at a tip, or
    // behind the remote's default branch, holds no unpublished commit.
    let resolved = git_checked(path, &["rev-parse", head]).ok();
    if let Some(resolved) = resolved.as_deref() {
        if publication.shas.iter().any(|sha| sha == resolved) {
            return Ok(Some(0));
        }
        if !publication.default_heads.is_empty()
            && git_excluding(
                path,
                &["rev-list", "--count", "--ignore-missing", "--stdin", head],
                &publication.default_heads,
                None,
            )
            .is_ok_and(|count| count.trim() == "0")
        {
            return Ok(Some(0));
        }
    }
    // The full walk starts from one proof root instead of every advertised
    // tip: the same zero for one object lookup instead of thousands. A zero
    // here is exact: pruning skips only missing tips, and every counted
    // commit had to answer against the present ones. A nonzero count is an
    // upper bound, so the legacy walk below decides it.
    if let Some(proof) = publication.proof.as_ref() {
        let root = std::slice::from_ref(&proof.sha);
        if git_excluding(
            path,
            &["rev-list", "--count", "--ignore-missing", "--stdin", head],
            root,
            Some(Path::new(&proof.store)),
        )
        .is_ok_and(|count| count.trim() == "0")
        {
            return Ok(Some(0));
        }
    }
    // Explicit exclusions are parse-checked, so a tip the clone lacks fails
    // this walk instead of silently pruning: only a fully answered walk can
    // support a positive count. The old --ignore-missing retry is subsumed by
    // the proof walk above, which already proved zero from present tips.
    // A checkout behind the remote fails here and reads unknown, and an
    // unanswered walk degrades to unknown rather than failing the scan: the
    // tree keeps its row and reads as work at risk instead of vanishing into
    // a scan error.
    let exact = git_excluding(
        path,
        &["rev-list", "--count", "--stdin", head],
        &publication.shas,
        None,
    );
    let Ok(count) = exact else {
        tracing::warn!(path = %path.display(), "publication walk unanswered");
        return Ok(None);
    };
    let Ok(count) = count.trim().parse::<u32>() else {
        tracing::warn!(path = %path.display(), "publication walk unparsable");
        return Ok(None);
    };
    Ok((count == 0 || publication.complete).then_some(count))
}

/// Run a revision walk that excludes `published`, fed over stdin because a
/// busy remote can advertise more refs than a command line holds.
/// Commits in one checkout that no reachable remote currently holds.
///
/// `None` means the question could not be answered: the checkout has remotes and
/// none of them replied, so nothing may be assumed published. Callers deciding
/// whether work is safe to destroy must read that as "unpublished".
/// A checkout with no remotes likewise counts all local history as work at risk
/// for this destructive caller, even though the drift report has no publication
/// claim to display.
///
/// A full scan walks every project on the machine, which is far too much for a
/// single tree's release decision, so this is the one-path door onto the same
/// evidence: the remote is asked, never `refs/remotes/*`.
pub fn unpublished_local_commits(path: &Path) -> Option<u32> {
    RemoteRefs::default().unpublished_ref_commits(path, "HEAD")
}

impl RemoteRefs {
    /// the same fresh remote proof for a retired worktree's pinned head, sharing
    /// one exchange per remote during this drain.
    pub(crate) fn unpublished_ref_commits(&self, path: &Path, head: &str) -> Option<u32> {
        let mut publication = remote_publication(path, self)?;
        if !publication.has_remotes {
            return git_checked(path, &["rev-list", "--count", head])
                .ok()?
                .parse::<u32>()
                .ok();
        }
        unpublished_count(path, self, &mut publication, head).ok()?
    }
}

fn git_excluding(
    path: &Path,
    args: &[&str],
    published: &[String],
    alternate: Option<&Path>,
) -> Result<String> {
    let mut command = tm_machine::git::command("git");
    command
        .arg("-C")
        .arg(path)
        .args(args)
        // an excluded tip the partial clone lacks fails the walk instead of
        // lazily fetching that one object; the --ignore-missing retry answers
        // from the tips it has, so the count can only err toward unpublished.
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(store) = alternate {
        // the proof root lives in the scan's own object store, never the
        // scanned repository, so the walk reads it as an alternate. set
        // after the routing strip above, which clears the ambient value.
        command.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", store);
    }
    let (mut child, deadline) =
        crate::session_resources::spawn_with_kill_deadline(&mut command, LOCAL_INSPECTION_TIMEOUT)
            .with_context(|| format!("spawn git {args:?} in {}", path.display()))?;
    {
        let mut stdin = child.stdin.take().context("git stdin")?;
        let exclusions = published
            .iter()
            .map(|sha| format!("^{sha}\n"))
            .collect::<String>();
        if let Err(error) = stdin.write_all(exclusions.as_bytes()) {
            // git exited before consuming stdin — rev-list fatals on the
            // first unknown SHA — so the pipe is broken. it is already
            // dead: kill (a no-op on the exited child) and wait to reap
            // it before reporting, or the unreaped child wedges as a
            // zombie. this is the normal "clone lacks remote tips" case,
            // which the caller retries with --ignore-missing.
            let _ = child.kill();
            let _ = child.wait();
            if deadline.disarm() {
                bail!(
                    "git {args:?} in {} timed out after {LOCAL_INSPECTION_TIMEOUT:?}",
                    path.display()
                );
            }
            return Err(error).with_context(|| format!("feed git {args:?}"));
        }
    }
    let output = child
        .wait_with_output()
        .with_context(|| format!("run git {args:?} in {}", path.display()))?;
    if deadline.disarm() {
        bail!(
            "git {args:?} in {} timed out after {LOCAL_INSPECTION_TIMEOUT:?}",
            path.display()
        );
    }
    if !output.status.success() {
        bail!(
            "git {args:?} failed in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string())
}

/// t-mvgjoadc-5vh0: the checked reads here include the working-file `status`
/// prune and the drift scan run in every tree. a plain status refreshes the
/// index under index.lock, so a long walk refused a concurrent base switch for
/// over a minute. the flag precedes the subcommand; the env covers git children.
fn read_only_git(path: &Path) -> Command {
    let mut command = tm_machine::git::command("git");
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .arg("-C")
        .arg(path)
        .arg("--no-optional-locks");
    command
}

fn read_publication_git(path: &Path) -> Command {
    let mut command = read_only_git(path);
    command
        .env("GIT_NO_LAZY_FETCH", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            crate::git_operations::noninteractive_git_ssh(&["-C".as_ref(), path.as_os_str()]),
        );
    command
}

fn git_checked(path: &Path, args: &[&str]) -> Result<String> {
    let bytes = git_bytes_checked(path, args)?;
    Ok(String::from_utf8_lossy(&bytes).trim_end().to_string())
}

fn git_bytes_checked(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    git_output_checked(path, args, &mut read_only_git(path))
}

fn git_output_checked(path: &Path, args: &[&str], command: &mut Command) -> Result<Vec<u8>> {
    let (child, deadline) = crate::session_resources::spawn_with_kill_deadline(
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        LOCAL_INSPECTION_TIMEOUT,
    )
    .with_context(|| format!("spawn git {args:?} in {}", path.display()))?;
    let output = child
        .wait_with_output()
        .with_context(|| format!("run git {args:?} in {}", path.display()))?;
    if deadline.disarm() {
        bail!(
            "git {args:?} in {} timed out after {LOCAL_INSPECTION_TIMEOUT:?}",
            path.display()
        );
    }
    if !output.status.success() {
        bail!(
            "git {args:?} failed in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

fn git_optional(path: &Path, args: &[&str]) -> Option<String> {
    git_checked(path, args)
        .ok()
        .filter(|value| !value.is_empty())
}

fn parse_status_z(raw: &[u8], limit: usize) -> (DriftDirtySummary, Vec<DriftFileStatus>) {
    let mut summary = DriftDirtySummary::default();
    let mut files = Vec::new();
    let mut fields = raw
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    while let Some(field) = fields.next() {
        if field.len() < 3 {
            continue;
        }
        let x = field[0] as char;
        let y = field[1] as char;
        let conflicted = matches!(
            (x, y),
            ('D', 'D')
                | ('A', 'U')
                | ('U', 'D')
                | ('U', 'A')
                | ('D', 'U')
                | ('A', 'A')
                | ('U', 'U')
        );
        summary.total += 1;
        if x == '?' && y == '?' {
            summary.untracked += 1;
        } else if conflicted {
            summary.conflicted += 1;
        } else {
            if x != ' ' {
                summary.staged += 1;
            }
            if y != ' ' {
                summary.unstaged += 1;
            }
        }
        if files.len() < limit {
            files.push(DriftFileStatus {
                path: String::from_utf8_lossy(&field[3..]).into_owned(),
                index_status: x,
                worktree_status: y,
                conflicted,
            });
        }
        if matches!(x, 'R' | 'C') {
            let _ = fields.next();
        }
    }
    (summary, files)
}

fn remote_refs_fetched_at_ms(path: &Path) -> Option<u64> {
    let common = git_optional(path, &["rev-parse", "--git-common-dir"])?;
    let common = PathBuf::from(common);
    let common = if common.is_absolute() {
        common
    } else {
        path.join(common)
    };
    std::fs::metadata(common.join("FETCH_HEAD"))
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// both scan passes for one checkout, as `scan_projects` runs them
    fn scan_worktree(
        machine_id: &str,
        project: &ProjectRecord,
        worktree: &WorktreeRecord,
        sessions: &[SessionRecord],
        path_limit: usize,
        remotes: &RemoteRefs,
    ) -> Result<WorktreeDrift> {
        let row = super::scan_worktree(machine_id, project, worktree, sessions, path_limit)?;
        with_publication(
            row,
            remote_publication(Path::new(&worktree.path), remotes),
            remotes,
        )
    }

    fn git(path: &Path, args: &[&str]) {
        let output = tm_machine::git::command("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .expect("run git fixture command");
        assert!(
            output.status.success(),
            "git {args:?} failed in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_fails(path: &Path, args: &[&str]) {
        let status = tm_machine::git::command("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .status()
            .expect("run failing git fixture command");
        assert!(!status.success(), "git {args:?} unexpectedly succeeded");
    }

    fn init_repo(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        git(path, &["init", "-q"]);
        crate::test_env::isolate_git_hooks(path);
        git(path, &["config", "user.email", "drift@test.invalid"]);
        git(path, &["config", "user.name", "Drift Test"]);
        git(path, &["config", "commit.gpgsign", "false"]);
        git(path, &["config", "branch.autoSetupMerge", "false"]);
        std::fs::write(path.join("tracked.txt"), "seed\n").unwrap();
        git(path, &["add", "."]);
        git(path, &["commit", "-q", "-m", "seed"]);
        git(path, &["branch", "-M", "main"]);
    }

    #[test]
    fn queue_and_landed_receipt_publish_only_their_source() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let origin = root.path().join("origin.git");
        init_repo(&work);
        git(root.path(), &["init", "-q", "--bare", "origin.git"]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "-q", "origin", "main"]);
        std::fs::write(work.join("tracked.txt"), "work\n").unwrap();
        git(&work, &["commit", "-qam", "work"]);
        let source = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        assert_ne!(unpublished_local_commits(&work), Some(0));
        let reference = format!("refs/land-queue/tickets/0001-{}-abcd", &source[..7]);
        std::fs::write(
            work.join("land-ticket.json"),
            format!("{{\"source\":\"{source}\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-ticket.json"]);
        git(&work, &["commit", "-qm", "ticket"]);
        let ticket_tip = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        git(
            &work,
            &["push", "-q", "origin", &format!("HEAD:{reference}")],
        );
        git(&work, &["reset", "-q", "--hard", &source]);
        assert_eq!(unpublished_local_commits(&work), Some(0));

        let result_ref = reference.replace("/tickets/", "/results/");
        std::fs::write(
            work.join("land-result.json"),
            format!("{{\"source\":\"{source}\",\"status\":\"refused\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-result.json"]);
        git(&work, &["commit", "-qm", "receipt"]);
        git(
            &work,
            &[
                "push",
                "-q",
                "origin",
                &format!("HEAD:{result_ref}"),
                &format!(":{reference}"),
            ],
        );
        git(&work, &["reset", "-q", "--hard", &source]);
        assert_ne!(unpublished_local_commits(&work), Some(0));

        // a lingering ticket beside its refused verdict stays unpublished:
        // the queue consumed the source, so the ticket no longer carries it.
        git(
            &work,
            &["push", "-q", "origin", &format!("{ticket_tip}:{reference}")],
        );
        assert_ne!(unpublished_local_commits(&work), Some(0));
        std::fs::write(
            work.join("land-result.json"),
            format!("{{\"source\":\"{source}\",\"status\":\"landed\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-result.json"]);
        git(&work, &["commit", "-qm", "landed receipt"]);
        git(
            &work,
            &[
                "push",
                "-q",
                "--force",
                "origin",
                &format!("HEAD:{result_ref}"),
            ],
        );
        git(&work, &["reset", "-q", "--hard", &source]);
        assert_eq!(unpublished_local_commits(&work), Some(0));
    }

    #[test]
    fn queued_tickets_keep_partial_clone_filter_for_exact_and_ancestor_sources() {
        let root = tempfile::tempdir().unwrap();
        let author = root.path().join("author");
        let work = root.path().join("work");
        let ancestor = root.path().join("ancestor");
        let origin = root.path().join("origin.git");
        init_repo(&author);
        git(
            root.path(),
            &[
                "init",
                "-q",
                "--bare",
                "--initial-branch=main",
                "origin.git",
            ],
        );
        git(&origin, &["config", "uploadpack.allowFilter", "true"]);
        let url = format!("file://{}", origin.display());
        git(&author, &["remote", "add", "origin", &url]);
        git(&author, &["push", "-q", "origin", "main"]);
        git(
            root.path(),
            &["clone", "-q", "--filter=blob:none", &url, "work"],
        );
        git(
            root.path(),
            &["clone", "-q", "--filter=blob:none", &url, "ancestor"],
        );
        crate::test_env::isolate_git_hooks(&ancestor);

        std::fs::write(author.join("tracked.txt"), "worker\n").unwrap();
        git(&author, &["commit", "-qam", "worker"]);
        let worker = git_checked(&author, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(author.join("tracked.txt"), "carrier\n").unwrap();
        git(&author, &["commit", "-qam", "carrier"]);
        let source = git_checked(&author, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(author.join("unrelated"), "unrelated blob\n").unwrap();
        git(&author, &["add", "unrelated"]);
        git(&author, &["commit", "-qm", "other parent"]);
        let other = git_checked(&author, &["rev-parse", "HEAD"]).unwrap();
        let blob = git_checked(&author, &["rev-parse", "HEAD:unrelated"]).unwrap();
        git(&author, &["checkout", "-q", "--detach", &source]);
        std::fs::write(
            author.join("land-ticket.json"),
            format!("{{\"source\":\"{source}\"}}\n"),
        )
        .unwrap();
        git(&author, &["add", "land-ticket.json"]);
        let tree = git_checked(&author, &["write-tree"]).unwrap();
        let ticket = git_checked(
            &author,
            &[
                "commit-tree",
                &tree,
                "-p",
                &source,
                "-p",
                &other,
                "-m",
                "ticket",
            ],
        )
        .unwrap();
        let reference = format!("refs/land-queue/tickets/0001-{}-abcd", &source[..7]);
        git(
            &author,
            &["push", "-q", "origin", &format!("{ticket}:{reference}")],
        );
        for (checkout, head) in [(&work, &source), (&ancestor, &worker)] {
            git(checkout, &["fetch", "-q", "--no-tags", "origin", &source]);
            git(checkout, &["checkout", "-q", "--detach", head]);
            assert_eq!(unpublished_local_commits(checkout), Some(0));
            let present = tm_machine::git::command("git")
                .arg("-C")
                .arg(checkout)
                .args(["cat-file", "-e", &blob])
                .env("GIT_NO_LAZY_FETCH", "1")
                .status()
                .unwrap()
                .success();
            assert!(!present, "ticket fetch downloaded an unrelated blob");
        }
        git(&ancestor, &["config", "user.email", "drift@test.invalid"]);
        git(&ancestor, &["config", "user.name", "Drift Test"]);
        std::fs::write(ancestor.join("tracked.txt"), "unpublished\n").unwrap();
        git(&ancestor, &["commit", "-qam", "unpublished"]);
        assert_ne!(unpublished_local_commits(&ancestor), Some(0));

        let replay_work = root.path().join("replay-work");
        git(
            root.path(),
            &["clone", "-q", "--filter=blob:none", &url, "replay-work"],
        );
        crate::test_env::isolate_git_hooks(&replay_work);
        git(
            &replay_work,
            &["config", "user.email", "drift@test.invalid"],
        );
        git(&replay_work, &["config", "user.name", "Drift Test"]);
        std::fs::write(replay_work.join("tracked.txt"), "replayed work\n").unwrap();
        git(&replay_work, &["commit", "-qam", "original"]);
        let original = git_checked(&replay_work, &["rev-parse", "HEAD"]).unwrap();
        git(&author, &["restore", "--staged", "land-ticket.json"]);
        std::fs::remove_file(author.join("land-ticket.json")).unwrap();
        git(&author, &["checkout", "-q", "--detach", "origin/main"]);
        std::fs::write(author.join("base-only.txt"), "base-only blob\n").unwrap();
        git(&author, &["add", "base-only.txt"]);
        git(&author, &["commit", "-qm", "new base"]);
        git(
            &author,
            &["fetch", "-q", replay_work.to_str().unwrap(), &original],
        );
        git(&author, &["cherry-pick", &original]);
        let replay = git_checked(&author, &["rev-parse", "HEAD"]).unwrap();
        assert_ne!(original, replay);
        std::fs::write(
            author.join("land-ticket.json"),
            format!("{{\"source\":\"{replay}\"}}\n"),
        )
        .unwrap();
        git(&author, &["add", "land-ticket.json"]);
        git(&author, &["commit", "-qm", "replay ticket"]);
        let replay_ref = format!("refs/land-queue/tickets/0002-{}-abcd", &replay[..7]);
        git(
            &author,
            &["push", "-q", "origin", &format!("HEAD:{replay_ref}")],
        );
        assert_eq!(unpublished_local_commits(&replay_work), Some(0));
        std::fs::write(replay_work.join("unpublished.txt"), "unpublished\n").unwrap();
        git(&replay_work, &["add", "unpublished.txt"]);
        git(&replay_work, &["commit", "-qm", "unpublished"]);
        assert_ne!(unpublished_local_commits(&replay_work), Some(0));
        git(&replay_work, &["reset", "-q", "--hard", &original]);

        git(&author, &["checkout", "-q", "--detach", &replay]);
        std::fs::write(
            author.join("land-result.json"),
            format!("{{\"source\":\"{replay}\",\"status\":\"refused\"}}\n"),
        )
        .unwrap();
        git(&author, &["add", "land-result.json"]);
        git(&author, &["commit", "-qm", "refused replay"]);
        let result_ref = replay_ref.replace("/tickets/", "/results/");
        git(
            &author,
            &["push", "-q", "origin", &format!("HEAD:{result_ref}")],
        );
        assert_ne!(unpublished_local_commits(&replay_work), Some(0));
    }

    /// A queued carrier publishes the worker HEAD it was built on: the ticket
    /// commit's parent is the carrier, so fetching the ticket retains the
    /// whole ancestry. t-mw2r79vn-13hl0: finish refused custody of a tree at
    /// da2a2d9 while its carrier 4c09079 sat queued, because only an exact
    /// source match counted. Refused results and unrelated tickets still
    /// publish nothing, a verdict shadows its lingering ticket, and a body
    /// naming anything but the retaining parent is not retention.
    #[test]
    fn a_queued_carrier_publishes_its_ancestor_source() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let origin = root.path().join("origin.git");
        init_repo(&work);
        git(root.path(), &["init", "-q", "--bare", "origin.git"]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "-q", "origin", "main"]);
        let seed = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(work.join("tracked.txt"), "work\n").unwrap();
        git(&work, &["commit", "-qam", "work"]);
        let parent = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(work.join("generated.lock"), "prescreen\n").unwrap();
        git(&work, &["add", "generated.lock"]);
        git(&work, &["commit", "-qm", "generated prescreen outputs"]);
        let carrier = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        git(&work, &["reset", "-q", "--hard", &parent]);

        // the worker never held the carrier: drop every dangling object so
        // each phase below proves its answer over the remote alone.
        let prune = |extra: &str| {
            git(&work, &["reflog", "expire", "--expire=now", "--all"]);
            git(&work, &["prune", "--expire=now"]);
            git_fails(&work, &["cat-file", "-e", &carrier]);
            git_fails(&work, &["cat-file", "-e", extra]);
        };
        assert_eq!(unpublished_local_commits(&work), Some(1));

        // a refused result for the carrier retains nothing usable: the ticket
        // is gone and the verdict is not a landing.
        let result_ref = format!("refs/land-queue/results/0001-{}-abcd", &carrier[..7]);
        git(&work, &["checkout", "-q", &carrier]);
        std::fs::write(
            work.join("land-result.json"),
            format!("{{\"source\":\"{carrier}\",\"status\":\"refused\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-result.json"]);
        git(&work, &["commit", "-qm", "refused receipt"]);
        let receipt = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        git(
            &work,
            &["push", "-q", "origin", &format!("HEAD:{result_ref}")],
        );
        git(&work, &["checkout", "-q", "main"]);
        prune(&receipt);
        assert_eq!(unpublished_local_commits(&work), Some(1));

        // the carrier queued under its own short sha: no hint matches the
        // parent, yet fetching the ticket retains the parent through it.
        git(
            &work,
            &[
                "fetch",
                "-q",
                "--no-write-fetch-head",
                "origin",
                &result_ref,
            ],
        );
        git(&work, &["checkout", "-q", &carrier]);
        std::fs::write(
            work.join("land-ticket.json"),
            format!("{{\"source\":\"{carrier}\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-ticket.json"]);
        git(&work, &["commit", "-qm", "carrier ticket"]);
        let ticket_tip = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        let ticket_ref = result_ref.replace("/results/", "/tickets/");
        git(
            &work,
            &[
                "push",
                "-q",
                "origin",
                &format!("HEAD:{ticket_ref}"),
                &format!(":{result_ref}"),
            ],
        );
        git(&work, &["checkout", "-q", "main"]);
        prune(&ticket_tip);
        assert_eq!(unpublished_local_commits(&work), Some(0));
        assert!(
            git_checked(&work, &["cat-file", "-e", &carrier]).is_ok(),
            "the publication check itself fetched the carrier through the ticket"
        );

        // a refused verdict shadows the lingering ticket: the queue consumed
        // the carrier, so its ancestors are back in custody even though the
        // ticket ref is still advertised.
        git(
            &work,
            &[
                "fetch",
                "-q",
                "--no-write-fetch-head",
                "origin",
                &ticket_ref,
            ],
        );
        git(&work, &["checkout", "-q", &carrier]);
        std::fs::write(
            work.join("land-result.json"),
            format!("{{\"source\":\"{carrier}\",\"status\":\"refused\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-result.json"]);
        git(&work, &["commit", "-qm", "shadowing refusal"]);
        let shadow = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        git(
            &work,
            &["push", "-q", "origin", &format!("HEAD:{result_ref}")],
        );
        git(&work, &["checkout", "-q", "main"]);
        prune(&shadow);
        assert_eq!(unpublished_local_commits(&work), Some(1));
        git(
            &work,
            &[
                "push",
                "-q",
                "origin",
                &format!(":{ticket_ref}"),
                &format!(":{result_ref}"),
            ],
        );

        // an unrelated queued ticket retains nothing of this tree.
        git(&work, &["checkout", "-q", "-b", "other", &seed]);
        std::fs::write(work.join("other.txt"), "other\n").unwrap();
        git(&work, &["add", "other.txt"]);
        git(&work, &["commit", "-qm", "other"]);
        let other = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(
            work.join("land-ticket.json"),
            format!("{{\"source\":\"{other}\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-ticket.json"]);
        git(&work, &["commit", "-qm", "other ticket"]);
        let other_tip = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        let other_ref = format!("refs/land-queue/tickets/0002-{}-abcd", &other[..7]);
        git(
            &work,
            &["push", "-q", "origin", &format!("HEAD:{other_ref}")],
        );
        git(&work, &["checkout", "-q", "main"]);
        git(&work, &["branch", "-q", "-D", "other"]);
        prune(&other_tip);
        assert_eq!(unpublished_local_commits(&work), Some(1));

        // a ticket body naming the carrier while its commit keeps another
        // parent retains nothing: the claim alone is not publication.
        git(&work, &["push", "-q", "origin", &format!(":{other_ref}")]);
        std::fs::write(
            work.join("land-ticket.json"),
            format!("{{\"source\":\"{carrier}\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-ticket.json"]);
        git(&work, &["commit", "-qm", "mismatched ticket"]);
        let bad_tip = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        let bad_ref = format!("refs/land-queue/tickets/0003-{}-abcd", &carrier[..7]);
        git(&work, &["push", "-q", "origin", &format!("HEAD:{bad_ref}")]);
        git(&work, &["reset", "-q", "--hard", &parent]);
        prune(&bad_tip);
        assert_eq!(unpublished_local_commits(&work), Some(1));

        // the same holds on the exact path: a hint-matching body whose commit
        // does not keep the claimed source publishes nothing.
        git(&work, &["push", "-q", "origin", &format!(":{bad_ref}")]);
        git(&work, &["checkout", "-q", &seed]);
        std::fs::write(
            work.join("land-ticket.json"),
            format!("{{\"source\":\"{parent}\"}}\n"),
        )
        .unwrap();
        git(&work, &["add", "land-ticket.json"]);
        git(&work, &["commit", "-qm", "mismatched exact ticket"]);
        let exact_tip = git_checked(&work, &["rev-parse", "HEAD"]).unwrap();
        let exact_ref = format!("refs/land-queue/tickets/0004-{}-abcd", &parent[..7]);
        git(
            &work,
            &["push", "-q", "origin", &format!("HEAD:{exact_ref}")],
        );
        git(&work, &["checkout", "-q", "main"]);
        prune(&exact_tip);
        assert_eq!(unpublished_local_commits(&work), Some(1));
    }

    #[test]
    fn status_parser_keeps_untracked_conflicts_and_bounds_paths() {
        let raw = b" M modified.txt\0A  staged.txt\0?? new.txt\0UU conflicted.txt\0";
        let (summary, files) = parse_status_z(raw, 2);

        assert_eq!(summary.total, 4);
        assert_eq!(summary.staged, 1);
        assert_eq!(summary.unstaged, 1);
        assert_eq!(summary.untracked, 1);
        assert_eq!(summary.conflicted, 1);
        assert_eq!(files.len(), 2);
    }

    #[test]
    fn unpublished_count_matches_git_for_local_pushed_and_no_remote_states() {
        let root = tempfile::tempdir().expect("root");
        let repo = root.path().join("repo");
        let remote = root.path().join("remote.git");
        init_repo(&repo);
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        let unpublished = || {
            let project = ProjectRecord::derive(&repo, Some("mc-test"));
            let primary = WorktreeRecord::derive_primary(&project, &[]);
            scan_worktree(
                "mc-test",
                &project,
                &primary,
                &[],
                50,
                &RemoteRefs::default(),
            )
            .unwrap()
            .unpublished_local_commits
        };
        assert_eq!(unpublished(), Some(0));

        std::fs::write(repo.join("local.txt"), "local\n").unwrap();
        git(&repo, &["add", "local.txt"]);
        git(&repo, &["commit", "-qm", "local work"]);
        assert_eq!(unpublished(), Some(1));

        git(&repo, &["push", "-q", "origin", "main"]);
        assert_eq!(unpublished(), Some(0));

        git(&repo, &["remote", "remove", "origin"]);
        assert_eq!(
            unpublished(),
            Some(0),
            "without a remote there is no publication claim to make"
        );
        assert_eq!(
            unpublished_local_commits(&repo),
            Some(2),
            "the destructive lifecycle caller must still preserve no-remote history"
        );
    }

    /// The proof root answers exactly what excluding every advertised tip
    /// would: exact counts when every tip is present, zero through a
    /// non-default tip, and unknown when a positive count needs tips the
    /// clone lacks.
    #[test]
    fn proof_root_matches_full_walk_verdicts() {
        let root = tempfile::tempdir().expect("root");
        let origin = root.path().join("origin.git");
        git(
            root.path(),
            &[
                "init",
                "-q",
                "--bare",
                "--initial-branch=main",
                "origin.git",
            ],
        );
        let work = root.path().join("work");
        init_repo(&work);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "-q", "-u", "origin", "main"]);
        // Cloned before the feature branch exists, so the feature tip is
        // advertised but missing locally for every check below.
        let thin = root.path().join("thin");
        git(
            root.path(),
            &["clone", "-q", origin.to_str().unwrap(), "thin"],
        );
        git(&thin, &["config", "user.email", "drift@test.invalid"]);
        git(&thin, &["config", "user.name", "Drift Test"]);
        git(&thin, &["config", "commit.gpgsign", "false"]);

        std::fs::write(work.join("tracked.txt"), "work\n").unwrap();
        git(&work, &["commit", "-qam", "work"]);
        assert_eq!(unpublished_local_commits(&work), Some(1));
        git(&work, &["push", "-q", "origin", "main"]);

        git(&work, &["checkout", "-qb", "feature"]);
        std::fs::write(work.join("tracked.txt"), "f1\n").unwrap();
        git(&work, &["commit", "-qam", "f1"]);
        std::fs::write(work.join("tracked.txt"), "f2\n").unwrap();
        git(&work, &["commit", "-qam", "f2"]);
        git(&work, &["push", "-q", "-u", "origin", "feature"]);
        // f1 is behind the feature tip but diverged from main, so the cheap
        // default-tip walk misses and the proof root proves zero.
        git(&work, &["checkout", "-q", "HEAD~1"]);
        assert_eq!(unpublished_local_commits(&work), Some(0));

        // The thin clone never fetched the feature tip: an unpublished
        // commit there cannot prove a positive count and reads unknown.
        std::fs::write(thin.join("tracked.txt"), "thin\n").unwrap();
        git(&thin, &["commit", "-qam", "thin"]);
        assert_eq!(unpublished_local_commits(&thin), None);
    }

    /// `tm run land` publishes a worker's patch under a new sha, leaving the
    /// worker's own commit on no remote tip. The patch is on the default
    /// branch, so the work is published and the tree can retire.
    #[test]
    fn a_commit_landed_by_cherry_pick_counts_as_published() {
        let root = tempfile::tempdir().expect("root");
        let repo = root.path().join("repo");
        let remote = root.path().join("remote.git");
        init_repo(&repo);
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare", "--initial-branch=main"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        git(&repo, &["remote", "set-head", "origin", "main"]);

        git(&repo, &["checkout", "-q", "-b", "tm/worker"]);
        std::fs::write(repo.join("work.txt"), "work\n").unwrap();
        git(&repo, &["add", "work.txt"]);
        git(&repo, &["commit", "-qm", "worker commit"]);
        assert_eq!(unpublished_local_commits(&repo), Some(1));

        let worker = git_checked(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&repo, &["checkout", "-q", "main"]);
        // main moved on, so the cherry-pick below cannot reproduce the worker's sha
        std::fs::write(repo.join("other.txt"), "other\n").unwrap();
        git(&repo, &["add", "other.txt"]);
        git(&repo, &["commit", "-qm", "other work"]);
        git(&repo, &["cherry-pick", &worker]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["checkout", "-q", "tm/worker"]);
        assert_eq!(unpublished_local_commits(&repo), Some(0));
    }

    /// A remote that cannot answer proves nothing, even when a cached
    /// `origin/HEAD` survives from a former URL: changing the URL must not turn
    /// an unreachable, possibly empty remote into proof that history is published.
    #[test]
    fn an_unanswering_remote_publishes_nothing_even_with_a_cached_default_branch() {
        let root = tempfile::tempdir().expect("root");
        let repo = root.path().join("repo");
        let remote = root.path().join("remote.git");
        init_repo(&repo);
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare", "--initial-branch=main"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        git(&repo, &["remote", "set-head", "origin", "main"]);
        assert_eq!(unpublished_local_commits(&repo), Some(0));

        let gone = root.path().join("gone.git");
        git(
            &repo,
            &["remote", "set-url", "origin", gone.to_str().unwrap()],
        );
        assert_eq!(
            unpublished_local_commits(&repo),
            None,
            "the cached origin/HEAD belongs to the former URL, so the silent new remote is unknown"
        );

        std::fs::create_dir_all(&gone).unwrap();
        git(&gone, &["init", "-q", "--bare", "--initial-branch=main"]);
        assert_eq!(
            unpublished_local_commits(&repo),
            Some(1),
            "the answering empty remote holds none of the history"
        );

        std::fs::rename(&gone, root.path().join("away.git")).unwrap();
        assert_eq!(
            unpublished_local_commits(&repo),
            None,
            "losing contact again returns to unknown, never to published"
        );
    }

    #[test]
    fn remote_tags_are_fetched_lazily_only_when_heads_leave_head_unproven() {
        let root = tempfile::tempdir().expect("root");
        let repo = root.path().join("repo");
        let remote = root.path().join("remote.git");
        init_repo(&repo);
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare", "--initial-branch=main"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        git(&repo, &["remote", "set-head", "origin", "main"]);

        // HEAD proven on main must not query refs/tags/* at all.
        let remotes = RemoteRefs::default();
        assert_eq!(remotes.unpublished_ref_commits(&repo, "HEAD"), Some(0));
        assert!(
            remotes.tags_by_url.lock().unwrap().is_empty(),
            "heads already proved HEAD published; refs/tags/* should not be queried"
        );

        // Commit published only through an annotated tag (no branch points to it)
        // triggers the lazy tag fallback and still proves published.
        git(&repo, &["checkout", "-qb", "tagged-only"]);
        std::fs::write(repo.join("release.txt"), "v1\n").unwrap();
        git(&repo, &["add", "release.txt"]);
        git(&repo, &["commit", "-qm", "tagged release"]);
        git(&repo, &["tag", "-a", "v1.0", "-m", "release v1.0"]);
        git(&repo, &["push", "-q", "origin", "refs/tags/v1.0"]);

        let remotes_for_tag = RemoteRefs::default();
        assert_eq!(
            remotes_for_tag.unpublished_ref_commits(&repo, "HEAD"),
            Some(0)
        );
        assert!(
            !remotes_for_tag.tags_by_url.lock().unwrap().is_empty(),
            "unproven HEAD must fall back to querying refs/tags/*"
        );
    }
}
