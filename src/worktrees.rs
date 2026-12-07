//! derived and created worktree records for the GUI tree rail.
//!
//! the sidebar projection keeps inactive task worktrees hidden so large repos
//! stay readable. id lookups include inactive worktrees so a just-created tree
//! can be spawned into before it has an active session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::projects::ProjectRecord;
use crate::session::SessionRecord;

mod overview_store;

const WORKTREE_LIST_CACHE_TTL: Duration = Duration::from_secs(2);

struct CachedWorktreeList {
    entries: Vec<GitWorktree>,
    expires_at: Instant,
}

fn worktree_list_cache() -> &'static Mutex<HashMap<String, CachedWorktreeList>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedWorktreeList>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeKind {
    Primary,
    Task,
    Plain,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeState {
    Active,
    Paused,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct WorktreeDirtySummary {
    /// `false` when the daemon cannot inspect the path, such as a remote
    /// peer's working copy or a deleted local checkout.
    pub scanned: bool,
    pub total: u32,
    pub modified: u32,
    pub deleted: u32,
    pub renamed: u32,
    pub untracked: u32,
    pub conflicted: u32,
}

impl WorktreeDirtySummary {
    pub fn clean_scanned() -> Self {
        Self {
            scanned: true,
            total: 0,
            modified: 0,
            deleted: 0,
            renamed: 0,
            untracked: 0,
            conflicted: 0,
        }
    }

    pub fn unavailable() -> Self {
        Self {
            scanned: false,
            total: 0,
            modified: 0,
            deleted: 0,
            renamed: 0,
            untracked: 0,
            conflicted: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct StatusCache {
    pub cached_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct GitCommitSummary {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub author: String,
    pub authored_at_ms: u64,
    #[serde(default)]
    pub committed_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_at_ms: Option<u64>,
    // the Team Machine sessions its trailers name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct WorktreeGitOverview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteGitSource>,
    pub branch: String,
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<u32>,
    pub dirty: WorktreeDirtySummary,
    pub additions: u32,
    pub deletions: u32,
    pub commits: Vec<GitCommitSummary>,
    // the default branch's first-parent commits of the last day, for a remote read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pace: Vec<GitPacePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct GitPacePoint {
    pub committed_at_ms: u64,
    // the Team Machine sessions its trailers name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct RemoteGitSource {
    pub name: String,
    pub checked_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct WorktreeRecord {
    pub worktree_id: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub kind: WorktreeKind,
    pub state: WorktreeState,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    // absent on rows replicated from machines that cannot scan this checkout
    // (the cloud projection omits it): default is unscanned, not clean.
    #[serde(default)]
    pub dirty: WorktreeDirtySummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_cache: Option<StatusCache>,
    pub hidden: bool,
    pub worktree_deleted: bool,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_ms: Option<u64>,
    #[serde(default)]
    pub managed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_owner_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_after_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateWorktreeRequest {
    pub branch: String,
    pub path: Option<PathBuf>,
    pub base: Option<String>,
    pub request_id: Option<String>,
    pub prepare: bool,
    pub actor: Option<String>,
}

impl WorktreeRecord {
    /// a task tree no live session has touched is real, so placement sees it,
    /// but lists leave it out as noise.
    pub(crate) fn listed(&self) -> bool {
        !matches!(self.kind, WorktreeKind::Task) || self.last_active_ms.is_some()
    }

    pub fn derive_primary(project: &ProjectRecord, sessions: &[SessionRecord]) -> Self {
        let kind = if project.git_root.is_some() {
            WorktreeKind::Primary
        } else {
            WorktreeKind::Plain
        };
        let path = project
            .git_root
            .clone()
            .unwrap_or_else(|| project.cwd.clone());
        let worktree_id = worktree_id(project, kind, &path);
        let matching_sessions = sessions.iter().filter(|session| {
            session_matches_worktree_id(session, project, &worktree_id, kind, &path)
        });
        let last_active_ms = matching_sessions
            .clone()
            .map(|session| session.last_state_change_ms.max(session.started_at_ms))
            .max();

        Self {
            worktree_id,
            project_id: project.project_id.clone(),
            machine_id: project.machine_id.clone(),
            kind,
            state: WorktreeState::Active,
            path: path.clone(),
            git_root: project.git_root.clone(),
            branch: project.branch.clone(),
            target_branch: None,
            head: project.head.clone(),
            // identity-only: lookups never shell out to git. dirty is filled
            // on demand (parallel, off the runtime thread) by the list path.
            dirty: WorktreeDirtySummary::unavailable(),
            status_cache: None,
            hidden: false,
            worktree_deleted: false,
            created_at_ms: 0,
            last_active_ms,
            managed: false,
            locked_by: None,
            last_owner_session_id: None,
            remove_after_ms: None,
        }
    }
}

pub fn list_for_project(
    project: &ProjectRecord,
    sessions: &[SessionRecord],
) -> Vec<WorktreeRecord> {
    list_for_project_filtered(project, sessions, false, false)
}

pub(crate) fn list_for_project_including_inactive(
    project: &ProjectRecord,
    sessions: &[SessionRecord],
) -> Vec<WorktreeRecord> {
    list_for_project_filtered(project, sessions, true, false)
}

pub(crate) fn list_for_project_projection(
    project: &ProjectRecord,
    sessions: &[SessionRecord],
    include_inactive_tasks: bool,
) -> Vec<WorktreeRecord> {
    list_for_project_filtered(project, sessions, include_inactive_tasks, true)
}

/// The authoritative inventory: uncached, and an error rather than a degraded
/// primary-only guess. `include_inactive_tasks` means the same thing it does
/// for the cached list — a task worktree no session has touched is sidebar
/// noise, but it is still a real worktree, and a caller that just created one
/// has to be able to see it.
pub(crate) fn list_for_project_complete(
    project: &ProjectRecord,
    sessions: &[SessionRecord],
    include_inactive_tasks: bool,
) -> Result<Vec<WorktreeRecord>> {
    let Some(git_root) = project.git_root.as_deref() else {
        return Ok(vec![WorktreeRecord::derive_primary(project, sessions)]);
    };
    let entries = git_worktree_list_complete(Path::new(git_root), false)?;
    if entries.is_empty() {
        bail!("git worktree list returned no entries for {git_root}");
    }
    Ok(records_from_git_entries(
        project,
        sessions,
        entries,
        include_inactive_tasks,
        false,
    ))
}

fn list_for_project_filtered(
    project: &ProjectRecord,
    sessions: &[SessionRecord],
    include_inactive_tasks: bool,
    projection: bool,
) -> Vec<WorktreeRecord> {
    let Some(git_root) = project.git_root.as_deref() else {
        return vec![WorktreeRecord::derive_primary(project, sessions)];
    };
    let Some(entries) = git_worktree_list_cached(Path::new(git_root)) else {
        return vec![WorktreeRecord::derive_primary(project, sessions)];
    };
    if entries.is_empty() {
        return vec![WorktreeRecord::derive_primary(project, sessions)];
    }
    records_from_git_entries(
        project,
        sessions,
        entries,
        include_inactive_tasks,
        projection,
    )
}

fn records_from_git_entries(
    project: &ProjectRecord,
    sessions: &[SessionRecord],
    entries: Vec<GitWorktree>,
    include_inactive_tasks: bool,
    projection: bool,
) -> Vec<WorktreeRecord> {
    let git_root = project.git_root.as_deref().unwrap_or(&project.cwd);
    let primary_path = entries
        .iter()
        .find(|entry| !entry.bare)
        .map(|entry| entry.path.clone())
        .unwrap_or_else(|| canonical_path_string(Path::new(git_root)));
    let managed = ManagedIndex::load(project, projection);
    let mut out = Vec::new();
    for entry in entries.into_iter().filter(|entry| !entry.bare) {
        let kind = if same_path_string(&entry.path, &primary_path) {
            WorktreeKind::Primary
        } else {
            WorktreeKind::Task
        };
        let record = record_from_git_entry(project, &entry, kind, sessions, &managed);
        if !include_inactive_tasks && !record.listed() {
            continue;
        }
        out.push(record);
    }
    out.sort_by_key(|record| match record.kind {
        WorktreeKind::Primary => 0,
        WorktreeKind::Task => 1,
        WorktreeKind::Plain => 2,
    });
    out
}

fn record_from_git_entry(
    project: &ProjectRecord,
    entry: &GitWorktree,
    kind: WorktreeKind,
    sessions: &[SessionRecord],
    managed_index: &ManagedIndex,
) -> WorktreeRecord {
    let worktree_id = worktree_id(project, kind, &entry.path);
    let managed_row = managed_index.get(&entry.path);
    let last_active_ms = sessions
        .iter()
        .filter(|session| {
            session_matches_worktree_id(session, project, &worktree_id, kind, &entry.path)
        })
        .map(|session| session.last_state_change_ms.max(session.started_at_ms))
        // adopted peer owners need no worker record on this machine.
        .chain(
            managed_row
                .filter(|row| !row.attached_sessions.is_empty())
                .map(|row| row.updated_at_ms),
        )
        .max();
    let locked_by = lock_reason_from_entry(entry);
    WorktreeRecord {
        worktree_id,
        project_id: project.project_id.clone(),
        machine_id: project.machine_id.clone(),
        kind,
        state: WorktreeState::Active,
        path: entry.path.clone(),
        git_root: Some(entry.path.clone()),
        branch: entry.branch.clone(),
        // adopted trees record their own HEAD at adoption as requested_base, not a fork point.
        target_branch: managed_row
            .filter(|managed| !managed.creation_operation.starts_with("adoption_"))
            .map(|managed| managed.requested_base.trim().to_string())
            .filter(|base| !base.is_empty()),
        head: entry.head.clone(),
        // identity-only (see derive_primary); filled by list_for_project_with_dirty.
        dirty: WorktreeDirtySummary::unavailable(),
        status_cache: None,
        hidden: false,
        worktree_deleted: false,
        created_at_ms: 0,
        last_active_ms,
        // "managed" means tm holds a durable record for this tree and its sweep
        // may remove it. Living under `~/.worktrees` proves nothing: about a
        // hundred hand-made trees are already there, and calling those managed
        // would offer the GUI a removal tm will never perform.
        managed: managed_row.is_some(),
        remove_after_ms: managed_row.and_then(|managed| {
            remove_after_ms(managed, last_active_ms, locked_by.is_some(), managed_index)
        }),
        last_owner_session_id: managed_row.and_then(|managed| {
            managed
                .attached_sessions
                .last()
                .cloned()
                .or_else(|| managed.creator_session.clone())
        }),
        locked_by,
    }
}

/// Managed records for one project's repository, read once per listing.
struct ManagedIndex {
    rows: HashMap<String, crate::git_operations::ManagedWorktree>,
    clean_idle_ms: u64,
}

impl ManagedIndex {
    fn load(project: &ProjectRecord, projection: bool) -> Self {
        let clean_idle_ms = crate::config::Config::load()
            .ok()
            .and_then(|config| {
                crate::timeutil::parse_duration_ms(config.worktree.clean_idle.as_deref()?).ok()
            })
            .unwrap_or(u64::MAX);
        let root = project.git_root.as_deref().unwrap_or(&project.cwd);
        let managed = if projection {
            crate::git_operations::list_managed_for_projection(Path::new(root))
        } else {
            crate::git_operations::list_managed_for_repo(Path::new(root)).map(std::sync::Arc::new)
        };
        let rows = managed
            .ok()
            .map(|managed| {
                managed
                    .iter()
                    .filter(|row| row.lifecycle == crate::git_operations::ManagedLifecycle::Active)
                    .map(|row| {
                        (
                            canonical_path_string(Path::new(&row.canonical_path)),
                            row.clone(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            rows,
            clean_idle_ms,
        }
    }

    fn get(&self, path: &str) -> Option<&crate::git_operations::ManagedWorktree> {
        self.rows.get(&canonical_path_string(Path::new(path)))
    }
}

/// The earliest the sweep could remove this tree: the clean-and-published
/// grace, which is the shortest of the two. A locked tree has an owner, so it
/// has no removal time at all.
fn remove_after_ms(
    managed: &crate::git_operations::ManagedWorktree,
    last_active_ms: Option<u64>,
    locked: bool,
    index: &ManagedIndex,
) -> Option<u64> {
    if locked || !managed.attached_sessions.is_empty() {
        return None;
    }
    let idle_from = last_active_ms.unwrap_or(managed.updated_at_ms);
    Some(idle_from.saturating_add(index.clean_idle_ms))
}

fn lock_reason_from_entry(entry: &GitWorktree) -> Option<String> {
    entry.locked.clone().map(|reason| {
        reason
            .strip_prefix(crate::worktree_lifecycle::LOCK_REASON_PREFIX)
            .map(str::to_string)
            .unwrap_or(reason)
    })
}

/// Like [`list_for_project`] but fills each record's dirty summary with a real
/// `git status`. The scans run in parallel and block — call this inside
/// `spawn_blocking`, never directly on the async runtime, so a repo with many
/// worktrees can't starve the PTY loop. Lookups (`find_worktree*`) deliberately
/// skip this; only the sidebar list needs dirty.
pub fn list_for_project_with_dirty(
    project: &ProjectRecord,
    sessions: &[SessionRecord],
) -> Vec<WorktreeRecord> {
    let mut records = list_for_project(project, sessions);
    fill_dirty(&mut records);
    records
}

/// Replace each record's dirty summary with a fresh `git status`, scanning all
/// records concurrently (one scoped thread each). Blocking — runtime callers
/// must wrap in `spawn_blocking`.
pub fn fill_dirty(records: &mut [WorktreeRecord]) {
    if records.is_empty() {
        return;
    }
    let summaries: Vec<WorktreeDirtySummary> = std::thread::scope(|scope| {
        let handles: Vec<_> = records
            .iter()
            .map(|record| {
                let path = record.path.clone();
                scope.spawn(move || dirty_summary(Path::new(&path)))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| WorktreeDirtySummary::unavailable())
            })
            .collect()
    });
    for (record, dirty) in records.iter_mut().zip(summaries) {
        record.dirty = dirty;
    }
}

/// On-demand Git dashboard data for one worktree. This deliberately stays out
/// of the Zero identity row: status and history are filesystem-backed, can be
/// expensive, and only the visible Git tab needs them.
pub fn git_overview(path: &Path, limit: usize) -> Result<WorktreeGitOverview> {
    let branch = run_git_checked(path, &["branch", "--show-current"])?;
    let head = run_git_checked(path, &["rev-parse", "--short=10", "HEAD"])?;
    let upstream = run_git_optional(
        path,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    );
    let (ahead, behind) = upstream
        .as_ref()
        .and_then(|_| {
            run_git_optional(
                path,
                &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
            )
        })
        .and_then(|counts| {
            let mut parts = counts.split_whitespace();
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        })
        .map_or((None, None), |(ahead, behind)| (Some(ahead), Some(behind)));
    let log = run_git_checked(
        path,
        &[
            "log",
            "--no-decorate",
            &format!("-n{}", limit.clamp(1, 50)),
            GIT_LOG_FORMAT,
        ],
    )?;
    // Keep the dashboard totals aligned with the expanded Changes view. That
    // view includes untracked files, unlike `git diff --numstat` on its own.
    let changes = crate::turns::worktree_change_set("git_overview", path, false, None)?;
    let additions = changes.files.iter().fold(0u32, |total, file| {
        total.saturating_add(file.additions as u32)
    });
    let deletions = changes.files.iter().fold(0u32, |total, file| {
        total.saturating_add(file.deletions as u32)
    });
    let mut dirty = dirty_summary(path);
    dirty.untracked = changes
        .files
        .iter()
        .filter(|file| file.status == crate::turns::ChangeStatus::Untracked)
        .count() as u32;
    dirty.total = changes.files.len() as u32;
    let commits = parse_git_log(&log);
    Ok(WorktreeGitOverview {
        remote: None,
        branch: if branch.is_empty() {
            "Detached HEAD".into()
        } else {
            branch
        },
        head,
        upstream,
        ahead,
        behind,
        dirty,
        additions,
        deletions,
        commits,
        pace: Vec::new(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHead {
    pub branch: String,
    pub sha: String,
    pub identity_head: Option<String>,
}

/// probe origin's default branch and HEAD sha without fetching objects.
pub fn remote_head(path: &Path) -> Result<RemoteHead> {
    let remote_head = run_remote_git(
        path,
        &[
            "-c",
            "credential.interactive=false",
            "ls-remote",
            "--symref",
            "origin",
            "HEAD",
            crate::source_identity::SOURCE_IDENTITY_REF,
        ],
    )?;
    if !remote_head.status.success() {
        bail!("Could not read origin. Check the repository's remote access on its machine.");
    }
    let head = String::from_utf8(remote_head.stdout)?;
    let branch = head
        .lines()
        .find_map(|line| {
            line.strip_prefix("ref: refs/heads/")?
                .strip_suffix("\tHEAD")
        })
        .context("Origin has no default branch")?
        .to_string();
    let sha = head
        .lines()
        .find_map(|line| {
            let (sha, name) = line.split_once('\t')?;
            (name == "HEAD" && !sha.starts_with("ref:")).then_some(sha)
        })
        .context("Origin has no HEAD commit")?
        .to_string();
    let identity_head = head.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name == crate::source_identity::SOURCE_IDENTITY_REF).then(|| sha.to_string())
    });
    Ok(RemoteHead {
        branch,
        sha,
        identity_head,
    })
}

/// read the remote's current default branch, independent of the checkout's
/// branch and tracking refs. fetch objects only; never move a checkout or index.
pub fn remote_git_overview(path: &Path, limit: usize) -> Result<WorktreeGitOverview> {
    let head = remote_head(path)?;
    remote_git_overview_for_head(path, limit, &head)
}

pub fn remote_git_overview_for_head(
    path: &Path,
    limit: usize,
    remote: &RemoteHead,
) -> Result<WorktreeGitOverview> {
    let store = overview_store::OverviewStore::for_checkout(path)?;
    let deadline = Instant::now() + REMOTE_GIT_FETCH_TIMEOUT;
    store.update(path, remote, deadline)?;
    let sha = remote.sha.as_str();
    let log = run_git_checked(
        &store.main,
        &[
            "log",
            "--first-parent",
            "--no-decorate",
            &format!("-n{}", limit.clamp(1, 50)),
            GIT_LOG_FORMAT,
            sha,
            "--",
        ],
    )?;
    let now = now_ms();
    let pace_cutoff_ms = now.saturating_sub(REMOTE_PACE_WINDOW_MS);
    let mut commits = parse_git_log(&log);
    let landed_times = if let Some(identity) = &remote.identity_head {
        let times = crate::source_identity::publication_times(
            &store.ledger,
            &store.main,
            identity,
            sha,
            &commits
                .iter()
                .map(|commit| commit.sha.as_str())
                .collect::<Vec<_>>(),
            Some(pace_cutoff_ms),
            &|blobs| store.fetch_ledger_blobs(path, blobs, deadline),
        )?;
        for commit in &mut commits {
            commit.landed_at_ms = times.get(&commit.sha).copied();
        }
        times
    } else {
        std::collections::HashMap::new()
    };
    Ok(remote_overview(
        remote.branch.clone(),
        sha.into(),
        now,
        commits,
        remote_pace(&store.main, sha, &landed_times, pace_cutoff_ms),
    ))
}

pub(crate) fn remote_overview(
    branch: String,
    head: String,
    checked_at_ms: u64,
    commits: Vec<GitCommitSummary>,
    pace: Vec<GitPacePoint>,
) -> WorktreeGitOverview {
    WorktreeGitOverview {
        remote: Some(RemoteGitSource {
            name: "origin".into(),
            checked_at_ms,
        }),
        branch,
        head,
        upstream: None,
        ahead: None,
        behind: None,
        dirty: WorktreeDirtySummary::unavailable(),
        additions: 0,
        deletions: 0,
        commits,
        pace,
    }
}

pub(crate) fn commit_diff(path: &Path, sha: &str) -> Result<crate::turns::CommitDiffResponse> {
    if crate::git::commit_exists(path, sha) {
        return crate::turns::build_commit_diff(path, sha);
    }
    overview_store::OverviewStore::for_checkout(path)?.commit_diff(path, sha)
}

pub(crate) fn reap_git_overview_attempts() -> Result<()> {
    overview_store::reap_interrupted()
}

// stream non-merge commits and stop after 256 consecutive commits older than
// 24h: avoids walking 50k+ commits like `--since-as-filter`, preserves real
// commits and session trailers behind merge commits, and substitutes
// source-identity publication clocks when available so queued commits are
// counted when they landed rather than when they were authored.
const REMOTE_PACE_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
const REMOTE_PACE_STOP_AFTER_OLDER: usize = 256;
const REMOTE_PACE_FORMAT: &str =
    "--format=%x1e%H%x00%ct%x00%(trailers:key=Team-Machine-Session,valueonly,separator=%x2C)";

fn remote_pace(
    path: &Path,
    sha: &str,
    landed_times: &std::collections::HashMap<String, u64>,
    cutoff_ms: u64,
) -> Vec<GitPacePoint> {
    let mut child = match tm_machine::git::command("git")
        .arg("-C")
        .arg(path)
        .args(["log", "--no-merges", REMOTE_PACE_FORMAT, sha, "--"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Vec::new(),
    };
    let (mut points, seen) = child
        .stdout
        .take()
        .map(|stdout| {
            read_git_pace_bounded(
                std::io::BufReader::new(stdout),
                landed_times,
                cutoff_ms,
                REMOTE_PACE_STOP_AFTER_OLDER,
            )
        })
        .unwrap_or_default();
    let _ = child.kill();
    let _ = child.wait();

    // A commit landed in the last 24h whose committer timestamp is older than
    // the bounded committer-date walk still belongs in the landing pace.
    let missing: Vec<&str> = landed_times
        .iter()
        .filter(|(commit_sha, ms)| **ms >= cutoff_ms && !seen.contains(commit_sha.as_str()))
        .map(|(commit_sha, _)| commit_sha.as_str())
        .collect();
    if !missing.is_empty() {
        for chunk in missing.chunks(200) {
            let mut command = tm_machine::git::command("git");
            command
                .arg("-C")
                .arg(path)
                .args(["log", "--no-walk", "--no-merges", REMOTE_PACE_FORMAT])
                .args(chunk)
                .env("GIT_OPTIONAL_LOCKS", "0")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            if let Ok(output) = command.output()
                && output.status.success()
            {
                let (extra, _) = read_git_pace_bounded(
                    std::io::Cursor::new(output.stdout),
                    landed_times,
                    cutoff_ms,
                    usize::MAX,
                );
                points.extend(extra);
            }
        }
    }
    points
}

fn read_git_pace_bounded<R: std::io::BufRead>(
    mut reader: R,
    landed_times: &std::collections::HashMap<String, u64>,
    cutoff_ms: u64,
    stop_after_older: usize,
) -> (Vec<GitPacePoint>, std::collections::HashSet<String>) {
    let mut points = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut older_streak = 0usize;
    let mut buf = Vec::new();
    while reader.read_until(b'\x1e', &mut buf).unwrap_or(0) > 0 {
        let raw = String::from_utf8_lossy(&buf);
        if let Some((commit_sha, mut point)) = parse_git_pace_record(raw.trim_end_matches('\x1e')) {
            if let Some(sha) = commit_sha {
                if let Some(&landed_ms) = landed_times.get(sha) {
                    point.committed_at_ms = landed_ms;
                }
                seen.insert(sha.to_string());
            }
            if point.committed_at_ms >= cutoff_ms {
                older_streak = 0;
                points.push(point);
            } else {
                older_streak += 1;
                if older_streak >= stop_after_older {
                    break;
                }
            }
        }
        buf.clear();
    }
    (points, seen)
}

fn session_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|session| !session.is_empty())
        .map(String::from)
        .collect()
}

fn parse_git_pace_record(record: &str) -> Option<(Option<&str>, GitPacePoint)> {
    let trimmed = record.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.splitn(3, '\0');
    let first = parts.next()?;
    let second = parts.next();
    let third = parts.next();
    let (sha, at, sessions) = match (second, third) {
        (Some(at), Some(sessions)) => (Some(first), at, sessions),
        (Some(sessions), None) => (None, first, sessions),
        (None, _) => (None, first, ""),
    };
    Some((
        sha.filter(|s| !s.is_empty()),
        GitPacePoint {
            committed_at_ms: at.parse::<u64>().ok()?.saturating_mul(1000),
            sessions: session_list(sessions),
        },
    ))
}

const REMOTE_GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(120);

// remote reads do not run checkout filters and need no login-shell discovery.
// disable credential prompts and bound the whole process group, including ssh.
fn run_remote_git(path: &Path, args: &[&str]) -> Result<std::process::Output> {
    let mut command = remote_git_command(path);
    command.args(args);
    crate::session_resources::run_command_with_timeout(command, Duration::from_secs(30))
}

fn remote_git_command(path: &Path) -> std::process::Command {
    let mut command = tm_machine::git::command("git");
    command
        .arg("-C")
        .arg(path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command
}

pub fn find_worktree(
    worktree_id: &str,
    projects: &[ProjectRecord],
    sessions: &[SessionRecord],
) -> Option<WorktreeRecord> {
    find_worktree_with_project(worktree_id, projects, sessions).map(|(_, worktree)| worktree)
}

pub fn find_worktree_with_project(
    worktree_id: &str,
    projects: &[ProjectRecord],
    sessions: &[SessionRecord],
) -> Option<(ProjectRecord, WorktreeRecord)> {
    projects.iter().find_map(|project| {
        list_for_project_including_inactive(project, sessions)
            .into_iter()
            .find(|worktree| worktree.worktree_id == worktree_id)
            .map(|worktree| (project.clone(), worktree))
    })
}

pub fn create_for_project(
    project: &ProjectRecord,
    request: CreateWorktreeRequest,
) -> Result<WorktreeRecord> {
    let branch = request.branch.trim();
    if branch.is_empty() {
        bail!("branch must not be empty");
    }
    if request.path.is_some() {
        bail!("managed worktree creation does not accept a filesystem path");
    }
    let base = request
        .base
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let machine_id = project
        .machine_id
        .clone()
        .or_else(crate::machine::this_machine_id)
        .ok_or_else(|| anyhow::anyhow!("local machine identity is unavailable"))?;
    let compatibility_key = format!(
        "{}\0{}\0{}",
        project.project_id,
        branch,
        base.as_deref().unwrap_or("HEAD")
    );
    let request_id = request.request_id.unwrap_or_else(|| {
        format!(
            "compat-create-{}",
            crate::federation::sha256_hex(compatibility_key.as_bytes())
        )
    });
    let service = crate::git_operations::GitOperations::open(
        project.clone(),
        &machine_id,
        request
            .actor
            .as_deref()
            .unwrap_or("workspace-write-adapter"),
    )?;
    let receipt = service.create_worktree(crate::git_operations::CreateWorktree {
        branch: branch.to_string(),
        base_ref: base,
        task_id: None,
        creator_session: None,
        request_id,
        ..Default::default()
    })?;
    let receipt = if request.prepare
        && let Some(id) = receipt.worktree_id.as_deref()
    {
        let managed = service.inspect_worktree(id)?;
        let path = Path::new(&managed.canonical_path);
        if managed.lifecycle != crate::git_operations::ManagedLifecycle::Active
            || managed.creation_operation != receipt.operation_id
            || !path.is_dir()
            || service.find_managed_by_path(path)?.as_ref() != Some(&managed)
        {
            bail!("checkout is missing or has changed: {}", path.display());
        }
        // a failed setup leaves the original checkout owned by the create receipt.
        service.ensure_worktree_setup(id, None)?;
        service.inspect_operation(&receipt.operation_id)?
    } else {
        receipt
    };
    if !matches!(
        receipt.state,
        crate::git_operations::OperationState::Succeeded
            | crate::git_operations::OperationState::Running
    ) {
        bail!(
            "managed worktree operation {} ended {:?}: {}",
            receipt.operation_id,
            receipt.state,
            receipt
                .recovery_instructions
                .as_deref()
                .unwrap_or("no detail")
        );
    }
    let managed_id = receipt
        .worktree_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("managed create receipt has no worktree id"))?;
    let managed = service.inspect_worktree(managed_id)?;
    let canonical = canonical_path_string(Path::new(&managed.canonical_path));
    // a worktree created moments ago has no session activity yet, so the
    // sidebar's inactive-task filter would hide the very row we just made.
    let listed = list_for_project_complete(project, &[], true)?;
    let mut record = listed
        .iter()
        .find(|record| same_path_string(&record.path, &canonical))
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "managed worktree {canonical} was not reported by Git; Git listed {:?}",
                listed.iter().map(|record| &record.path).collect::<Vec<_>>()
            )
        })?;
    record.created_at_ms = now_ms();
    fill_dirty(std::slice::from_mut(&mut record));
    Ok(record)
}

pub fn session_matches_worktree(
    session: &SessionRecord,
    project: &ProjectRecord,
    worktree: &WorktreeRecord,
) -> bool {
    session_matches_worktree_id(
        session,
        project,
        &worktree.worktree_id,
        worktree.kind,
        &worktree.path,
    )
}

pub fn worktree_id_for_cwd(project: &ProjectRecord, cwd: &Path) -> String {
    if project.git_root.is_none() {
        return worktree_id(project, WorktreeKind::Plain, &project.cwd);
    }
    let git_root = project.git_root.as_deref().map(Path::new).unwrap_or(cwd);
    let root = canonical_path_string(git_root);
    let Some(entries) = git_worktree_list_cached(git_root) else {
        return worktree_id(project, WorktreeKind::Primary, &root);
    };
    let primary_path = entries
        .iter()
        .find(|entry| !entry.bare)
        .map(|entry| entry.path.clone())
        .unwrap_or(root.clone());
    let cwd_root = canonical_path_string(cwd);
    let matching = entries
        .iter()
        .filter(|entry| !entry.bare)
        .find(|entry| {
            same_path_string(&entry.path, &cwd_root)
                || Path::new(&cwd_root).starts_with(&entry.path)
        })
        .map(|entry| entry.path.as_str())
        .unwrap_or(&root);
    let kind = if same_path_string(matching, &primary_path) {
        WorktreeKind::Primary
    } else {
        WorktreeKind::Task
    };
    worktree_id(project, kind, matching)
}

fn session_matches_worktree_id(
    session: &SessionRecord,
    project: &ProjectRecord,
    expected_worktree_id: &str,
    kind: WorktreeKind,
    path: &str,
) -> bool {
    if let Some(session_worktree_id) = &session.worktree_id {
        return session_worktree_id == expected_worktree_id;
    }
    if let Some(session_project_id) = &session.project_id
        && session_project_id != &project.project_id
    {
        return false;
    }
    if project.machine_id.is_some() && session.machine_id != project.machine_id {
        return false;
    }
    if worktree_id(project, kind, path) != expected_worktree_id {
        return false;
    }
    path_within(&session.cwd, path)
}

fn path_within(path: &str, root: &str) -> bool {
    let path = path.trim_end_matches('/');
    let root = root.trim_end_matches('/');
    path == root || path.starts_with(&format!("{root}/"))
}

fn worktree_id(project: &ProjectRecord, kind: WorktreeKind, path: &str) -> String {
    match kind {
        WorktreeKind::Primary => format!("primary:{}", project.project_id),
        WorktreeKind::Plain => format!("plain:{}", project.project_id),
        WorktreeKind::Task => {
            let machine = project.machine_id.as_deref().unwrap_or("local");
            let key = format!(
                "task\0{}\0{}\0{}",
                project.project_id,
                machine,
                path.trim_end_matches('/')
            );
            format!("task:{}", crate::session_id::base36(fnv1a(key.as_bytes())))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitWorktree {
    path: String,
    head: Option<String>,
    branch: Option<String>,
    bare: bool,
    locked: Option<String>,
    prunable: Option<String>,
}

fn git_worktree_list(repo: &Path) -> Option<Vec<GitWorktree>> {
    git_worktree_list_output(repo)
        .ok()
        .map(|raw| parse_git_worktree_list(&raw))
}

fn git_worktree_list_complete(repo: &Path, skip_prunable: bool) -> Result<Vec<GitWorktree>> {
    let raw = git_worktree_list_output(repo)?;
    let mut entries = parse_git_worktree_list(&raw);
    if entries.iter().any(|entry| entry.path.trim().is_empty()) {
        bail!(
            "git worktree inventory for {} contains an empty path",
            repo.display()
        );
    }
    if entries.iter().any(|entry| entry.prunable.is_some()) {
        if !skip_prunable {
            bail!(
                "git worktree inventory for {} contains a prunable entry",
                repo.display()
            );
        }
        let skipped: Vec<&str> = entries
            .iter()
            .filter(|entry| entry.prunable.is_some())
            .map(|entry| entry.path.as_str())
            .collect();
        tracing::warn!(
            repo = %repo.display(),
            skipped = ?skipped,
            "skipping prunable worktree entries with no usable checkout"
        );
        entries.retain(|entry| entry.prunable.is_none());
    }
    Ok(entries)
}

pub(crate) fn linked_worktree_paths_complete(repo: &Path) -> Result<Vec<PathBuf>> {
    let entries = git_worktree_list_complete(repo, true)?;
    anyhow::ensure!(
        !entries.is_empty(),
        "git worktree list returned no entries for {}",
        repo.display()
    );
    Ok(entries
        .into_iter()
        .skip(1)
        .filter(|entry| !entry.bare)
        .map(|entry| PathBuf::from(entry.path))
        .collect())
}

pub(crate) fn linked_worktree_registrations(
    repo: &Path,
) -> Result<impl Iterator<Item = (PathBuf, Option<String>)>> {
    let entries = git_worktree_list_complete(repo, true)?;
    anyhow::ensure!(
        !entries.is_empty(),
        "git worktree list returned no entries for {}",
        repo.display()
    );
    Ok(entries
        .into_iter()
        .filter(|entry| !entry.bare)
        .skip(1)
        .map(|entry| (PathBuf::from(entry.path), entry.locked)))
}

fn git_worktree_list_output(repo: &Path) -> Result<String> {
    // placement lists every project's worktrees per request window, so this
    // read must be bounded like every other git metadata read: the shared
    // helper carries the 30s worktree-list timeout instead of hanging a
    // placement on a stalled volume.
    let out = crate::git::git_output(repo, &["worktree", "list", "--porcelain"])
        .with_context(|| format!("run git worktree list in {}", repo.display()))?;
    if !out.status.success() {
        bail!(
            "git worktree list failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8(out.stdout).context("git worktree list output is not utf-8")
}

/// Session identity normalization can touch many rows from the same checkout
/// in one list request. Cache that checkout's authoritative worktree inventory
/// so it does not shell out to `git worktree list` per row.
fn git_worktree_list_cached(repo: &Path) -> Option<Vec<GitWorktree>> {
    let now = Instant::now();
    let cache_key = canonical_path_string(repo);
    {
        let mut cache = worktree_list_cache().lock().expect("worktree list cache");
        cache.retain(|_, entry| entry.expires_at > now);
        if let Some(entry) = cache.get(&cache_key) {
            return Some(entry.entries.clone());
        }
    }

    let entries = git_worktree_list(repo)?;
    worktree_list_cache()
        .lock()
        .expect("worktree list cache")
        .insert(
            cache_key,
            CachedWorktreeList {
                entries: entries.clone(),
                expires_at: Instant::now() + WORKTREE_LIST_CACHE_TTL,
            },
        );
    Some(entries)
}

pub(crate) fn invalidate_worktree_list_cache(repo: &Path) {
    let cache_key = canonical_path_string(repo);
    worktree_list_cache()
        .lock()
        .expect("worktree list cache")
        .remove(&cache_key);
}

/// Every checkout path registered for the Git project containing `repo`.
/// Uses the same short-lived inventory cache as project/worktree views so
/// session discovery does not spawn one Git process per record.
pub(crate) fn project_worktree_paths(repo: &Path) -> Vec<PathBuf> {
    git_worktree_list_cached(repo)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| !entry.bare)
        .map(|entry| PathBuf::from(entry.path))
        .collect()
}

fn run_git_checked(repo: &Path, args: &[&str]) -> Result<String> {
    let out = tm_machine::git::command("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .with_context(|| format!("failed to spawn git {args:?}"))?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn run_git_optional(repo: &Path, args: &[&str]) -> Option<String> {
    run_git_checked(repo, args)
        .ok()
        .filter(|value| !value.is_empty())
}

pub(crate) const GIT_LOG_FORMAT: &str = "--format=%H%x00%h%x00%an%x00%at%x00%ct%x00%s%x00%(trailers:key=Team-Machine-Session,valueonly,separator=%x2C)%x1e";

pub(crate) fn parse_git_log(raw: &str) -> Vec<GitCommitSummary> {
    raw.split('\x1e')
        .filter_map(|record| {
            let mut fields = record.trim_matches(['\n', '\r']).split('\0');
            let sha = fields.next()?.to_string();
            if sha.is_empty() {
                return None;
            }
            Some(GitCommitSummary {
                sha,
                short_sha: fields.next()?.to_string(),
                author: fields.next()?.to_string(),
                authored_at_ms: fields.next()?.parse::<u64>().ok()?.saturating_mul(1000),
                committed_at_ms: fields.next()?.parse::<u64>().ok()?.saturating_mul(1000),
                landed_at_ms: None,
                subject: fields.next()?.to_string(),
                sessions: fields.next().map(session_list).unwrap_or_default(),
            })
        })
        .collect()
}

fn parse_git_worktree_list(raw: &str) -> Vec<GitWorktree> {
    let mut out = Vec::new();
    let mut current: Option<GitWorktree> = None;
    for line in raw.lines() {
        if line.trim().is_empty() {
            if let Some(entry) = current.take() {
                out.push(entry);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                out.push(entry);
            }
            current = Some(GitWorktree {
                path: path.to_string(),
                head: None,
                branch: None,
                bare: false,
                locked: None,
                prunable: None,
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(head) = line.strip_prefix("HEAD ") {
            entry.head = Some(head.to_string());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            entry.branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_string(),
            );
        } else if line == "bare" {
            entry.bare = true;
        } else if line == "locked" {
            entry.locked = Some(String::new());
        } else if let Some(reason) = line.strip_prefix("locked ") {
            entry.locked = Some(reason.to_string());
        } else if let Some(reason) = line.strip_prefix("prunable ") {
            entry.prunable = Some(reason.to_string());
        }
    }
    if let Some(entry) = current {
        out.push(entry);
    }
    out
}

fn canonical_path_string(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn same_path_string(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
}

fn dirty_summary(path: &Path) -> WorktreeDirtySummary {
    // t-mv9nldpn-1yqd0: this runs in every tree for the sidebar list and
    // must never take index.lock: a plain status rewrites the index,
    // failing a concurrent rebase's picks. the flag precedes the
    // subcommand; the env covers git children.
    let Ok(out) = tm_machine::git::command("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(path)
        .arg("--no-optional-locks")
        .args(["status", "--porcelain=v1", "--untracked-files=no"])
        .output()
    else {
        return WorktreeDirtySummary::unavailable();
    };
    if !out.status.success() {
        return WorktreeDirtySummary::unavailable();
    }
    parse_porcelain_status(&String::from_utf8_lossy(&out.stdout))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn parse_porcelain_status(raw: &str) -> WorktreeDirtySummary {
    let mut out = WorktreeDirtySummary::clean_scanned();
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        out.total += 1;
        let bytes = line.as_bytes();
        let x = bytes.first().copied().unwrap_or(b' ');
        let y = bytes.get(1).copied().unwrap_or(b' ');
        if x == b'?' && y == b'?' {
            out.untracked += 1;
            continue;
        }
        if x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D') {
            out.conflicted += 1;
            continue;
        }
        if x == b'R' || y == b'R' {
            out.renamed += 1;
        } else if x == b'D' || y == b'D' {
            out.deleted += 1;
        } else {
            out.modified += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) {
        let ok = tm_machine::git::command("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git")
            .status
            .success();
        assert!(ok, "git {args:?} failed");
    }

    fn init_repo(repo: &Path) {
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.email", "t@t.test"]);
        git(repo, &["config", "user.name", "T"]);
        git(repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hi\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "seed"]);
    }

    fn session_at(cwd: &Path) -> SessionRecord {
        let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            finish_notice_muted: false,
            id: "ab-worktree-test".into(),
            machine_id: Some("mc-test".into()),
            project_id: None,
            worktree_id: None,
            wrapper_pid: None,
            pid: std::process::id(),
            command: vec!["codex".into()],
            cwd: cwd.to_string_lossy().into_owned(),
            scope: "repo".into(),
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
            state: crate::state::State::Running,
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
            title: None,
            slug: None,
            slug_pinned: false,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: None,
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 1,
            last_state_change_ms: 2,
            socket_path: cwd.join("sock"),
            pty_log_path: cwd.join("pty.log"),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: cwd.join("events.jsonl"),
            summary_path: cwd.join("summary.md"),
            exited_at_ms: None,
            terminal_detached_at_ms: None,
            exit_code: None,
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: Default::default(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        }
    }

    #[test]
    fn worktree_inventory_keeps_git_identity_and_refuses_unsafe_paths() {
        // t-mv9nldpn-1yqd0: the sidebar list runs `git status` in every
        // tree; a plain status rewrites the index (taking index.lock) and
        // fails a concurrent rebase's picks. the summary must report the
        // edit while leaving the index file untouched.
        {
            use std::os::unix::fs::MetadataExt;

            let dir = tempfile::tempdir().expect("tempdir");
            init_repo(dir.path());
            // a longer replacement stales the index stat info, so a plain
            // status would rewrite the index to record it.
            std::fs::write(dir.path().join("README.md"), "hi\nedited\nmore\n").unwrap();
            let before = std::fs::metadata(dir.path().join(".git/index"))
                .unwrap()
                .ino();
            let summary = dirty_summary(dir.path());
            assert!(summary.scanned);
            assert_eq!(summary.modified, 1);
            let after = std::fs::metadata(dir.path().join(".git/index"))
                .unwrap()
                .ino();
            assert_eq!(
                before, after,
                "a status read must not rewrite the index (t-mv9nldpn-1yqd0)"
            );
        }

        {
            let raw = "/tmp/ignored\nworktree /repo/main\nHEAD abc\nbranch refs/heads/main\n\nworktree /repo/task\nHEAD def\nbranch refs/heads/feature\n\n";
            let entries = parse_git_worktree_list(raw);

            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].branch.as_deref(), Some("main"));
            assert_eq!(entries[1].branch.as_deref(), Some("feature"));
            assert!(!entries[0].bare);
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");
            let main = dir.path().join("main");
            std::fs::create_dir_all(&main).unwrap();
            init_repo(&main);
            let project = ProjectRecord::derive(&main, Some("mc-test"));
            let error = create_for_project(
                &project,
                CreateWorktreeRequest {
                    branch: "managed-only".into(),
                    path: Some(dir.path().join("outside")),
                    base: None,
                    request_id: None,
                    prepare: false,
                    actor: None,
                },
            )
            .expect_err("client path must be rejected");
            assert!(
                error
                    .to_string()
                    .contains("does not accept a filesystem path")
            );
            assert!(!dir.path().join("outside").exists());
        }
    }

    #[test]
    fn prepares_the_same_local_checkout_after_setup_fails() {
        let _home = crate::machine::TempStateHome::new();
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".team-machine")).unwrap();
        std::fs::write(
            repo.join(".team-machine/config.yaml"),
            r#"{"worktree":{"setup":["test -f ready || { echo setup-blocked >&2; exit 1; }; printf done > setup.marker"]}}"#,
        ).unwrap();
        run_git_checked(repo, &["add", ".team-machine/config.yaml"]).unwrap();
        run_git_checked(repo, &["commit", "-qm", "checkout setup"]).unwrap();
        assert!(run_git_checked(repo, &["remote"]).unwrap().is_empty());
        let project = ProjectRecord::derive(repo, Some("mc-test"));
        let request = |prepare| CreateWorktreeRequest {
            branch: "test-review-checkout".into(),
            path: None,
            base: Some("HEAD".into()),
            request_id: Some("same-checkout".into()),
            prepare,
            actor: None,
        };
        let created = create_for_project(&project, request(false)).unwrap();
        let error = create_for_project(&project, request(true)).unwrap_err();
        assert!(format!("{error:#}").contains("setup-blocked"));
        let path = Path::new(&created.path);
        std::fs::write(path.join("ready"), "").unwrap();
        let prepared = create_for_project(&project, request(true)).unwrap();
        assert_eq!(prepared.path, created.path);
        assert_eq!(prepared.worktree_id, created.worktree_id);
        assert_eq!(
            std::fs::read_to_string(path.join("setup.marker")).unwrap(),
            "done"
        );
    }

    #[test]
    fn git_overview_keeps_two_publications_without_writing_the_checkout() {
        let _home = crate::machine::TempStateHome::new();
        let dir = tempfile::tempdir().unwrap();
        let upstream = dir.path().join("upstream");
        let local = dir.path().join("local");
        std::fs::create_dir(&upstream).unwrap();
        init_repo(&upstream);
        git(&upstream, &["branch", "-M", "published"]);
        git(&upstream, &["config", "uploadpack.allowFilter", "true"]);
        git(
            &upstream,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let initial = run_git_checked(&upstream, &["rev-parse", "HEAD"]).unwrap();
        let initial_blob = run_git_checked(&upstream, &["rev-parse", "HEAD:README.md"]).unwrap();
        let origin = format!("file://{}", upstream.display());
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                "--no-checkout",
                &origin,
                local.to_str().unwrap(),
            ],
        );
        git(&local, &["repack", "-ad"]);
        let refs = run_git_checked(&local, &["show-ref"]).unwrap();
        let pack_names = || {
            let mut files = std::fs::read_dir(local.join(".git/objects/pack"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            files.sort();
            files
        };
        let packs = pack_names();
        let mut previous_main = initial;
        let mut previous_identity: Option<String> = None;
        let mut expected = Vec::new();
        let publication_base = chrono::Utc::now() - chrono::Duration::minutes(10);
        for sequence in 1..=2 {
            std::fs::write(upstream.join("README.md"), format!("payload {sequence}\n")).unwrap();
            git(&upstream, &["add", "README.md"]);
            git(
                &upstream,
                &[
                    "commit",
                    "-qm",
                    &format!("published {sequence}"),
                    "-m",
                    "Team-Machine-Session: fixture",
                ],
            );
            let sha = run_git_checked(&upstream, &["rev-parse", "HEAD"]).unwrap();
            let payload = run_git_checked(&upstream, &["rev-parse", "HEAD:README.md"]).unwrap();
            if previous_identity.is_some() {
                git(&upstream, &["switch", "-q", "ledger"]);
            } else {
                git(&upstream, &["switch", "-q", "--orphan", "ledger"]);
            }
            let at = (publication_base + chrono::Duration::seconds(sequence as i64)).to_rfc3339();
            let json = serde_json::json!({
                "schema": crate::source_identity::SOURCE_IDENTITY_SCHEMA,
                "at": at,
                "previous": previous_identity,
                "previousMain": previous_main,
                "main": sha,
                "retained": [sha],
                "tickets": [{
                    "ticket": format!("fixture-{sequence}"), "source": sha, "status": "landed",
                    "mode": "ancestry", "landed": sha,
                    "pairs": [{"original": sha, "landed": sha, "kind": "ancestry"}],
                }],
            });
            let identity_file = crate::source_identity::SOURCE_IDENTITY_FILE;
            std::fs::write(upstream.join(identity_file), json.to_string()).unwrap();
            git(&upstream, &["add", identity_file]);
            let tree = run_git_checked(&upstream, &["write-tree"]).unwrap();
            let mut args = vec!["commit-tree", &tree, "-m", "publication"];
            if let Some(previous) = previous_identity.as_deref() {
                args.extend(["-p", previous]);
            }
            args.extend(["-p", &sha]);
            let identity = run_git_checked(&upstream, &args).unwrap();
            git(&upstream, &["update-ref", "refs/heads/ledger", &identity]);
            git(
                &upstream,
                &[
                    "update-ref",
                    crate::source_identity::SOURCE_IDENTITY_REF,
                    "HEAD",
                ],
            );
            previous_identity = Some(identity);
            git(&upstream, &["switch", "-q", "published"]);

            let mut repack = (sequence == 2).then(|| {
                tm_machine::git::command("git")
                    .arg("-C")
                    .arg(&local)
                    .args(["repack", "-ad"])
                    .spawn()
                    .unwrap()
            });
            let overview = remote_git_overview(&local, 10).unwrap();
            if let Some(repack) = &mut repack {
                assert!(repack.wait().unwrap().success());
            }
            let landed_at = chrono::DateTime::parse_from_rfc3339(&at)
                .unwrap()
                .timestamp_millis() as u64;
            expected.insert(0, (sha.clone(), Some(landed_at)));
            let actual: Vec<_> = overview
                .commits
                .iter()
                .take(sequence)
                .map(|c| (c.sha.clone(), c.landed_at_ms))
                .collect();
            assert_eq!(actual, expected);
            assert_eq!(overview.branch, "published");
            assert_eq!(overview.head, sha);
            let mut pace_times: Vec<_> = overview
                .pace
                .iter()
                .filter(|p| p.sessions == ["fixture"])
                .map(|p| p.committed_at_ms)
                .collect();
            pace_times.sort_unstable();
            let mut expected_times: Vec<_> = expected.iter().map(|(_, at)| at.unwrap()).collect();
            expected_times.sort_unstable();
            assert_eq!(pace_times, expected_times);

            let store = overview_store::OverviewStore::for_checkout(&local).unwrap();
            assert!(crate::git::commit_exists(&store.main, &sha));
            assert!(!crate::git::commit_exists(&local, &sha));
            assert!(
                run_git_checked(
                    &store.main,
                    &["--no-lazy-fetch", "cat-file", "-e", &payload]
                )
                .is_err()
            );
            assert!(
                run_git_checked(
                    &store.ledger,
                    &["--no-lazy-fetch", "cat-file", "-e", &payload]
                )
                .is_err()
            );
            for entry in std::fs::read_dir(store.main.join("objects/pack")).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|ext| ext == "idx") {
                    let contents = run_git_checked(
                        &store.main,
                        &["verify-pack", "-v", path.to_str().unwrap()],
                    )
                    .unwrap();
                    assert!(!contents.lines().any(|line| line.starts_with(&initial_blob)));
                }
            }
            assert!(
                run_git_checked(
                    &store.ledger,
                    &[
                        "show",
                        &format!("{}:{identity_file}", previous_identity.as_deref().unwrap())
                    ]
                )
                .is_ok()
            );
            drop(store);
            assert_eq!(run_git_checked(&local, &["show-ref"]).unwrap(), refs);
            assert_eq!(pack_names(), packs);
            previous_main = sha;
        }
        let diff = commit_diff(&local, &previous_main).unwrap();
        assert_eq!(diff.sha, previous_main);
        assert!(diff.files[0].patch.as_ref().unwrap().contains("+payload 2"));
        assert_eq!(pack_names(), packs);
        git(
            &local,
            &[
                "remote",
                "set-url",
                "origin",
                dir.path().join("missing").to_str().unwrap(),
            ],
        );
        assert!(remote_git_overview(&local, 10).is_err());
    }

    #[test]
    fn linked_worktree_gets_task_identity() {
        let dir = tempfile::tempdir().expect("tempdir");
        let main = dir.path().join("main");
        let task = dir.path().join("task");
        std::fs::create_dir_all(&main).unwrap();
        init_repo(&main);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                task.to_str().unwrap(),
            ],
        );

        let project = ProjectRecord::derive(&main, Some("mc-test"));
        let sessions = vec![session_at(&task)];
        let records = list_for_project(&project, &sessions);

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].kind, WorktreeKind::Primary);
        assert_eq!(
            records[0].worktree_id,
            format!("primary:{}", project.project_id)
        );
        assert_eq!(records[1].kind, WorktreeKind::Task);
        assert!(records[1].worktree_id.starts_with("task:"));
        assert_eq!(records[1].branch.as_deref(), Some("feature"));
        assert_eq!(
            worktree_id_for_cwd(&ProjectRecord::derive(&task, Some("mc-test")), &task),
            records[1].worktree_id
        );
        assert_eq!(worktree_id_for_cwd(&project, &task), records[1].worktree_id);
        assert_ne!(worktree_id_for_cwd(&project, &task), records[0].worktree_id);
    }

    #[test]
    fn authoritative_inventory_observes_in_place_ledger_changes() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        let task = dir.path().join("task");
        std::fs::create_dir_all(&main).unwrap();
        init_repo(&main);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                task.to_str().unwrap(),
            ],
        );
        let ledger = main.join(".git/team-machine/git-operations/worktrees");
        std::fs::create_dir_all(&ledger).unwrap();
        let file = ledger.join("task.json");
        let mut row = serde_json::json!({
            "managed_worktree_id": "task", "repo_id": "repo", "project_id": "project",
            "machine_id": "machine", "canonical_path": canonical_path_string(&task),
            "git_dir": "git", "branch": "feature", "requested_base": "main",
            "created_head": "head", "creator_actor": "actor", "creator_session": "old",
            "creation_operation": "operation", "lifecycle": "active", "ownership_version": 1,
            "created_at_ms": 1, "updated_at_ms": 1
        });
        std::fs::write(&file, serde_json::to_vec(&row).unwrap()).unwrap();
        let project = ProjectRecord::derive(&main, Some("mc-test"));
        let owner = |records: Vec<WorktreeRecord>| {
            records
                .into_iter()
                .find(|record| record.kind == WorktreeKind::Task)
                .unwrap()
                .last_owner_session_id
        };
        assert_eq!(
            owner(list_for_project_projection(&project, &[], true)).as_deref(),
            Some("old")
        );
        row["creator_session"] = serde_json::json!("new-owner");
        std::fs::write(&file, serde_json::to_vec(&row).unwrap()).unwrap();
        assert_eq!(
            owner(list_for_project_projection(&project, &[], true)).as_deref(),
            Some("old")
        );
        assert_eq!(
            owner(list_for_project_complete(&project, &[], true).unwrap()).as_deref(),
            Some("new-owner")
        );
    }

    /// a deleted linked checkout must not block a respawn handoff: the
    /// custody inventory skips entries git calls prunable, while the strict
    /// inventory keeps refusing them so a rebuild cannot hide a linked tree.
    #[test]
    fn custody_inventory_skips_a_prunable_entry_the_strict_inventory_refuses() {
        let dir = tempfile::tempdir().expect("tempdir");
        let main = dir.path().join("main");
        let task = dir.path().join("task");
        std::fs::create_dir_all(&main).unwrap();
        init_repo(&main);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                task.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&task).unwrap();
        let porcelain = tm_machine::git::command("git")
            .arg("-C")
            .arg(&main)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .expect("git worktree list")
            .stdout;
        assert!(
            String::from_utf8_lossy(&porcelain).contains("prunable "),
            "the control did not make real Git report a prunable entry"
        );

        let project = ProjectRecord::derive(&main, Some("mc-test"));
        let strict =
            list_for_project_complete(&project, &[], true).expect_err("strict inventory refuses");
        assert!(strict.to_string().contains("prunable"), "{strict:#}");

        let mut registrations =
            linked_worktree_registrations(&main).expect("custody inventory skips prunable entries");
        assert_eq!(registrations.next(), None);
    }
}
