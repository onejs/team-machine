//! Durable, daemon-owned Git and managed-worktree mutations.
//!
//! Callers provide product identities, never mutation paths. Every operation is
//! serialized under the repository common directory and leaves a receipt that
//! can be reconciled after a crash. Existing, externally-created worktrees are
//! intentionally inspectable elsewhere but cannot be mutated here.

pub(crate) mod review;
mod setup;
pub use setup::{DependencyWriteAdmission, SetupWaitOutcome, SetupWaitResult};

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

/// unfinished setup is durable until every command succeeds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingSetup {
    pub(crate) slug: String,
    commands: Vec<String>,
    cache_misses: Vec<String>,
    #[serde(default)]
    hydrate_remaining: bool,
}
/// the owner publishes these phases while retaining the one setup lock.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupPhase {
    Roots,
    SetupCommands,
    Remaining,
    InstallCache,
    Complete,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SetupProgress {
    worktree_id: String,
    creation_operation: String,
    git_dir: String,
    generation: String,
    owner_pid: u32,
    owner_started: Option<u64>,
    phase: SetupPhase,
    #[serde(default)]
    input: Option<SetupInput>,
    #[serde(default)]
    setup: Option<PendingSetup>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SetupInput {
    head: String,
    lock: String,
}

fn setup_input(path: &Path) -> Result<SetupInput> {
    use std::os::unix::ffi::OsStrExt;
    let patterns: Vec<_> = crate::worktree_hydrate::LOCKFILE_NAMES
        .iter()
        .map(|name| format!(":(glob)**/{name}"))
        .collect();
    let mut args = vec![
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
    ];
    args.extend(patterns.iter().map(String::as_str));
    let listed = git_checked(path, &args, None)?;
    let paths: std::collections::BTreeSet<_> = listed
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .collect();
    let mut hash = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    for name in paths {
        let relative = Path::new(std::ffi::OsStr::from_bytes(name));
        let parent = relative.parent().unwrap_or(Path::new(""));
        if !parent.as_os_str().is_empty() && !path.join(parent).join("node_modules").is_dir() {
            continue;
        }
        hash.update(&(name.len() as u64).to_be_bytes());
        hash.update(name);
        let file = path.join(relative);
        match fs::read(&file) {
            Ok(bytes) => {
                hash.update(&(bytes.len() as u64).to_be_bytes());
                hash.update(&bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                hash.update(&u64::MAX.to_be_bytes())
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read setup lockfile {}", file.display()));
            }
        }
    }
    Ok(SetupInput {
        head: git_path(path, &["rev-parse", "HEAD"])?,
        lock: crate::crypto::hex(hash.finish().as_ref()),
    })
}

/// a point-in-time observation, never permission to start another installer.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorktreeSetupStatus {
    pub worktree_id: String,
    pub path: String,
    pub generation: Option<String>,
    pub phase: Option<SetupPhase>,
    pub lock: SetupLockState,
    pub root_commands_ready: bool,
    pub full_setup_ready: bool,
}

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::projects::ProjectRecord;
use crate::recovery::TemporaryGitIndex;

const ZERO_OID: &str = "0000000000000000000000000000000000000000";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    AdoptWorktree,
    CreateWorktree,
    CreateCheckpoint,
    ForkCheckpoint,
    RestoreWorktree,
    RewindWorktree,
    ArchiveWorktree,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Planned,
    Running,
    Succeeded,
    RolledBack,
    NeedsRecovery,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationReceipt {
    pub operation_id: String,
    pub kind: OperationKind,
    pub state: OperationState,
    pub request_fingerprint: String,
    pub request_id: String,
    pub actor: String,
    pub machine_id: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre: Option<GitFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<GitFacts>,
    #[serde(default)]
    pub safety_refs: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub audit_sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_instructions: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitFacts {
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub worktree_path: String,
    pub git_dir: String,
    pub status: StatusManifest,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusManifest {
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub conflicted: u32,
    pub ignored: u32,
    pub index_sha256: String,
}

impl StatusManifest {
    pub fn is_clean(&self) -> bool {
        self.staged == 0 && self.unstaged == 0 && self.untracked == 0 && self.conflicted == 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ManagedLifecycle {
    Planned,
    Active,
    ArchivePending,
    Archived,
    NeedsRecovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlannedCreationUse {
    Recover,
    Retire,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeRetirement {
    pub entry_path: String,
    pub retains_files: bool,
    pub prepared_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedWorktree {
    pub managed_worktree_id: String,
    pub repo_id: String,
    pub project_id: String,
    pub machine_id: String,
    pub canonical_path: String,
    pub git_dir: String,
    pub branch: String,
    pub requested_base: String,
    pub created_head: String,
    pub creator_actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub creation_operation: String,
    pub lifecycle: ManagedLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_setup: Option<PendingSetup>,
    #[serde(default)]
    pub attached_sessions: Vec<String>,
    /// latest exit, cleared when a session attaches again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ended_at_ms: Option<u64>,
    #[serde(default)]
    pub safety_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retirement: Option<WorktreeRetirement>,
    /// canonical managed root chosen for this tree. absent on trees created
    /// under the machine policy, which keep following that policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_root: Option<String>,
    pub ownership_version: u32,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// an exact session incarnation, never just a reusable session id.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct AdoptionSession {
    pub id: String,
    pub machine_id: String,
    pub started_at_ms: u64,
    pub launch_token: String,
}

impl AdoptionSession {
    pub(crate) fn read(record: &crate::session::SessionRecord) -> Result<Self> {
        if record.started_at_ms == 0 {
            bail!("session has no durable start generation");
        }
        Ok(Self {
            id: record.id.clone(),
            machine_id: record
                .machine_id
                .clone()
                .context("session has no owner machine")?,
            started_at_ms: record.started_at_ms,
            launch_token: record
                .launch_token
                .clone()
                .context("session has no launch token")?,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AdoptionProof {
    session: AdoptionSession,
    worktree: ManagedWorktree,
    adopted_at_ms: u64,
}

pub(crate) fn same_worktree_generation(a: &ManagedWorktree, b: &ManagedWorktree) -> bool {
    a.managed_worktree_id == b.managed_worktree_id
        && a.repo_id == b.repo_id
        && a.project_id == b.project_id
        && a.machine_id == b.machine_id
        && a.canonical_path == b.canonical_path
        && a.git_dir == b.git_dir
        && a.creation_operation == b.creation_operation
        && a.created_at_ms == b.created_at_ms
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateCapture {
    pub repo_id: String,
    pub facts: GitFacts,
    pub snapshot_commit: String,
    pub snapshot_tree: String,
    pub captured_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitCheckpoint {
    pub checkpoint_id: String,
    pub repo_id: String,
    pub project_id: String,
    pub source_worktree_id: String,
    pub base_ref: String,
    pub snapshot_ref: String,
    pub capture: StateCapture,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct CreateWorktree {
    pub branch: String,
    pub slug: Option<String>,
    pub base_ref: Option<String>,
    pub task_id: Option<String>,
    pub creator_session: Option<String>,
    pub request_id: String,
    pub detach: bool,
    pub no_hydrate: bool,
    /// managed root for this create. absent uses the configured machine root.
    pub root: Option<PathBuf>,
    /// Check out `branch` when it already exists instead of refusing; the
    /// tree starts at the branch tip and `base_ref` is ignored.
    pub existing_branch: bool,
    /// exact directory name under the root instead of `<project>-<slug>`.
    /// recovery recreates a tree named under an earlier project name.
    pub directory: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CreateCheckpoint {
    pub worktree_id: String,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub note: Option<String>,
    pub request_id: String,
}

#[derive(Debug, Clone)]
pub struct MaterializeCheckpoint {
    pub checkpoint_id: String,
    pub new_branch: String,
    pub task_id: Option<String>,
    pub creator_session: Option<String>,
    pub request_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindMode {
    RequireClean,
    SnapshotThenRewind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestructiveAuthority {
    HumanDevice,
    HumanDelegatedAgent,
}

#[derive(Debug, Clone)]
pub struct RewindWorktree {
    pub worktree_id: String,
    pub checkpoint_id: String,
    pub mode: RewindMode,
    pub active_sessions: Vec<String>,
    pub authority: Option<DestructiveAuthority>,
    pub request_id: String,
}

#[derive(Debug, Clone)]
pub struct ArchiveWorktree {
    pub worktree_id: String,
    pub active_sessions: Vec<String>,
    pub authority: Option<DestructiveAuthority>,
    pub request_id: String,
}

/// how the registry record for a live tree compares to the live git source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReconcileKind {
    /// the record matches, or the tree is unregistered and synthesized fresh.
    Current,
    /// an active record with stale identity fields, patched in memory; the
    /// payload names the drifted fields.
    Patched(Vec<&'static str>),
    /// an interrupted transition owns the record; it must resolve first.
    LifecycleRefused,
}

/// one validated ledger selection and its live source identity. a retired
/// receipt can select a path whose live tree is a new, unregistered incarnation.
pub(crate) struct WorktreeSourcePlan {
    pub recorded: Option<ManagedWorktree>,
    /// the recorded receipt no longer governs the live tree: the live root is
    /// a new incarnation at a reused path.
    pub receipt_retired: bool,
    pub source: ManagedWorktree,
    kind: ReconcileKind,
}

impl WorktreeSourcePlan {
    fn active_source(self) -> Result<ManagedWorktree> {
        match self.kind {
            ReconcileKind::Current => Ok(self.source),
            ReconcileKind::Patched(drifted) => {
                bail!(
                    "managed worktree identity or lifecycle does not match the source (drifted: {})",
                    drifted.join(", ")
                )
            }
            ReconcileKind::LifecycleRefused => {
                bail!(
                    "managed worktree {} is {:?}, not active",
                    self.source.managed_worktree_id,
                    self.source.lifecycle
                )
            }
        }
    }
}

/// which of two records claiming one path governs its live tree. retiring
/// then recreating a tree reuses the path, so a retired receipt and the live
/// record collide: the live tree always belongs to an active record, an
/// unfinished record outranks a finished retirement (a finished one owns its
/// trash entry only, and a newer one must not hide a pending receipt the
/// resume still has to finalize), and the newest touch breaks a same-rank
/// tie, so the answer never depends on directory order.
fn prefer_managed_record(candidate: &ManagedWorktree, current: &ManagedWorktree) -> bool {
    let rank = |managed: &ManagedWorktree| match managed.lifecycle {
        ManagedLifecycle::Active => 2,
        ManagedLifecycle::Archived => 0,
        _ => 1,
    };
    (
        rank(candidate),
        candidate.updated_at_ms,
        &candidate.managed_worktree_id,
    ) > (
        rank(current),
        current.updated_at_ms,
        &current.managed_worktree_id,
    )
}

/// select among repeated incarnations before touching their recorded paths.
/// retired receipts remain evidence, but resolving the same path for every
/// incarnation adds no information. aliases are still resolved independently
/// and compared again by the caller, with the same lifecycle/timestamp order.
fn preferred_managed_records(records: Vec<ManagedWorktree>) -> Vec<ManagedWorktree> {
    let mut by_path = std::collections::HashMap::new();
    for managed in records {
        match by_path.get(&managed.canonical_path) {
            Some(current) if !prefer_managed_record(&managed, current) => {}
            _ => {
                by_path.insert(managed.canonical_path.clone(), managed);
            }
        }
    }
    by_path.into_values().collect()
}

/// the canonical form of a recorded path, or the record's own text when the
/// path no longer resolves. records share a few parent directories, so each
/// parent is resolved once per read and only the final component is looked at;
/// a symlinked final component resolves in full.
fn canonical_record_path(
    recorded: &str,
    parents: &mut std::collections::HashMap<PathBuf, Option<PathBuf>>,
) -> PathBuf {
    let path = PathBuf::from(recorded);
    let full = |path: PathBuf| fs::canonicalize(&path).unwrap_or(path);
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return full(path);
    };
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return path;
    };
    if !metadata.is_dir() {
        return full(path);
    }
    let parent = parents
        .entry(parent.to_path_buf())
        .or_insert_with(|| fs::canonicalize(parent).ok());
    match parent {
        Some(parent) => parent.join(name),
        None => full(path),
    }
}

#[derive(Debug, Clone)]
pub struct GitOperations {
    project: ProjectRecord,
    actor: String,
    machine_id: String,
    repo_root: PathBuf,
    repo_id: String,
    store: PathBuf,
}

/// disk estimates a creation redoes when its base moves under the lock.
const CREATION_ESTIMATE_ATTEMPTS: u32 = 3;

impl GitOperations {
    pub fn open(
        project: ProjectRecord,
        local_machine_id: &str,
        actor: impl Into<String>,
    ) -> Result<Self> {
        let service = Self::resolve(project, local_machine_id, actor)?;
        for subdir in [
            "operations",
            "worktrees",
            "checkpoints",
            "idempotency",
            "locks",
        ] {
            fs::create_dir_all(service.store.join(subdir))
                .with_context(|| format!("create Git operations {subdir} directory"))?;
        }
        Ok(service)
    }

    // resolving identity and reading the ledger must not create it.
    pub(crate) fn resolve(
        project: ProjectRecord,
        local_machine_id: &str,
        actor: impl Into<String>,
    ) -> Result<Self> {
        if project
            .machine_id
            .as_deref()
            .is_some_and(|owner| owner != local_machine_id)
        {
            bail!("project {} belongs to another machine", project.project_id);
        }
        let root = project.git_root.as_deref().ok_or_else(|| {
            // no git root is either not a checkout, or a checkout git could
            // not read. the marker tells them apart, so a transient stall
            // reads as retryable instead of not-a-repository.
            if crate::scope::in_git_project(Path::new(&project.cwd)) {
                anyhow::anyhow!(
                    "could not read Git state for {}; retry the command",
                    project.cwd
                )
            } else {
                anyhow::anyhow!("project is not a Git repository")
            }
        })?;
        let repo_root = canonical_existing(Path::new(root))?;
        let common_dir = git_path(
            &repo_root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let common_dir = canonical_existing(Path::new(&common_dir))?;
        let repo_id = digest(format!("{local_machine_id}\0{}", common_dir.display()).as_bytes())
            [..24]
            .to_string();
        let store = common_dir.join("team-machine/git-operations");
        Ok(Self {
            project,
            actor: actor.into(),
            machine_id: local_machine_id.to_string(),
            repo_root,
            repo_id,
            store,
        })
    }

    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    pub fn project_name(&self) -> &str {
        &self.project.name
    }

    pub fn store_path(&self) -> &Path {
        &self.store
    }

    pub(crate) fn setup_log_path(&self, worktree_id: &str) -> PathBuf {
        self.store
            .join("setup-logs")
            .join(format!("{worktree_id}.log"))
    }

    pub fn machine_id(&self) -> &str {
        &self.machine_id
    }

    pub fn list_managed(&self) -> Result<Vec<ManagedWorktree>> {
        read_managed_dir(&self.store.join("worktrees"))
    }

    pub(crate) fn list_current_managed(&self) -> Result<Vec<ManagedWorktree>> {
        read_managed_dir_with(
            &self.store.join("worktrees"),
            true,
            |record| record.lifecycle != ManagedLifecycle::Archived,
            read_json,
        )
    }

    pub fn find_managed_by_path(&self, path: &Path) -> Result<Option<ManagedWorktree>> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut parents = std::collections::HashMap::new();
        let mut paths = std::collections::HashMap::new();
        let mut found: Option<ManagedWorktree> = None;
        // archived paths are receipts for an old checkout, so a symlink
        // created later at that path does not move the receipt with it.
        for managed in read_managed_dir_with(
            &self.store.join("worktrees"),
            true,
            |managed| {
                Path::new(&managed.canonical_path) == canonical
                    || (managed.lifecycle != ManagedLifecycle::Archived
                        && *paths
                            .entry(managed.canonical_path.clone())
                            .or_insert_with(|| {
                                canonical_record_path(&managed.canonical_path, &mut parents)
                            })
                            == canonical)
            },
            read_json,
        )? {
            match &found {
                Some(current) if !prefer_managed_record(&managed, current) => {}
                _ => found = Some(managed),
            }
        }
        Ok(found)
    }

    /// every managed worktree keyed by its canonical path, from one ledger
    /// read. a caller looking up many paths (the worktree sweep) uses this
    /// instead of [`Self::find_managed_by_path`], which rereads the whole
    /// ledger per lookup.
    pub fn managed_by_canonical_path(
        &self,
    ) -> Result<std::collections::HashMap<PathBuf, ManagedWorktree>> {
        let mut by_path = std::collections::HashMap::new();
        let mut parents = std::collections::HashMap::new();
        for managed in preferred_managed_records(self.list_managed()?) {
            let path = canonical_record_path(&managed.canonical_path, &mut parents);
            match by_path.get(&path) {
                Some(current) if !prefer_managed_record(&managed, current) => {}
                _ => {
                    by_path.insert(path, managed);
                }
            }
        }
        Ok(by_path)
    }

    pub fn persist_managed(&self, managed: &ManagedWorktree) -> Result<()> {
        atomic_json(&self.worktree_path(&managed.managed_worktree_id), managed)
    }

    /// drop archived retirement receipts whose tree and retired entry are gone and whose
    /// recovery window (`expire_after_ms` since the last touch, the same
    /// configured trash/archive expiry the drain uses) has passed. an
    /// archived record is evidence for its trash entry while recovery is
    /// still possible; after that it only taxes every registry read, and
    /// nothing removed it — thousands of receipts per live tree. a path any
    /// non-archived record still claims keeps all of its receipts, and an
    /// unconfigured expiry (`u64::MAX`) prunes nothing.
    pub(crate) fn prune_archived_managed(
        &self,
        expire_after_ms: u64,
        now_ms: u64,
    ) -> Result<usize> {
        if expire_after_ms == u64::MAX {
            return Ok(0);
        }
        let _lock = self.lock()?;
        let records = self.list_managed()?;
        let live_paths: std::collections::HashSet<&str> = records
            .iter()
            .filter(|record| record.lifecycle != ManagedLifecycle::Archived)
            .map(|record| record.canonical_path.as_str())
            .collect();
        let mut removed = 0usize;
        for record in &records {
            if record.lifecycle != ManagedLifecycle::Archived
                || live_paths.contains(record.canonical_path.as_str())
                || now_ms.saturating_sub(record.updated_at_ms) < expire_after_ms
                || fs::symlink_metadata(&record.canonical_path).is_ok()
                // the record is the drain's only proof of custody for its entry.
                || record
                    .retirement
                    .as_ref()
                    .is_some_and(|receipt| fs::symlink_metadata(&receipt.entry_path).is_ok())
            {
                continue;
            }
            if fs::remove_file(self.worktree_path(&record.managed_worktree_id)).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    // authenticate before creating even a ledger lock, then refresh again
    // under that lock. waiting for another operation must not preserve a
    // revoked grant. the verifier is internal, never a caller-supplied actor.
    pub(crate) fn adopt_existing(
        &self,
        path: &Path,
        mut verify_owner: impl FnMut(&ManagedWorktree) -> Result<crate::authorization::Actor>,
    ) -> Result<ManagedWorktree> {
        let source = match self.reconcile_drifted_source(path, |candidate| {
            Self::authorize_adoption(candidate, verify_owner(candidate)?)?;
            crate::worktree_lifecycle::ensure_adoption_cleanup_supported(candidate)?;
            Ok(())
        })? {
            (source, ReconcileKind::Current) | (source, ReconcileKind::Patched(_)) => source,
            (record, ReconcileKind::LifecycleRefused)
                if record.lifecycle == ManagedLifecycle::Planned =>
            {
                self.recover_planned_creation(path, &record, &mut verify_owner)?
            }
            (record, ReconcileKind::LifecycleRefused) => {
                bail!(
                    "managed worktree {} is {:?}, not active; resolve its interrupted transition before adoption",
                    record.managed_worktree_id,
                    record.lifecycle
                )
            }
        };
        Self::authorize_adoption(&source, verify_owner(&source)?)?;
        crate::worktree_lifecycle::ensure_adoption_cleanup_supported(&source)?;
        let _lock = self.lock()?;
        let mut managed = self.existing_worktree_source(path)?;
        let owner = Self::authorize_adoption(&managed, verify_owner(&managed)?)?;
        crate::worktree_lifecycle::ensure_adoption_cleanup_supported(&managed)?;
        let registration_service = Self {
            actor: format!("agent_session:{owner}"),
            ..self.clone()
        };
        let mut registration = if managed.creator_actor == "external"
            && managed.creation_operation.starts_with("adoption_")
        {
            Some(if managed.ownership_version == 0 {
                let mut receipt = registration_service.new_receipt(
                    managed.creation_operation.clone(),
                    OperationKind::AdoptWorktree,
                    format!("{}:{owner}", managed.managed_worktree_id),
                    fingerprint(&("adopt", &managed.repo_id, &managed.canonical_path, &owner))?,
                    None,
                );
                receipt.worktree_id = Some(managed.managed_worktree_id.clone());
                registration_service.persist_receipt(
                    &mut receipt,
                    OperationState::Running,
                    "adoption_registering",
                    None,
                )?;
                receipt
            } else {
                let receipt = self.inspect_operation(&managed.creation_operation)?;
                if receipt.kind != OperationKind::AdoptWorktree
                    || receipt.worktree_id.as_deref() != Some(managed.managed_worktree_id.as_str())
                {
                    bail!("adoption registration receipt does not match the source");
                }
                receipt
            })
        } else {
            None
        };
        if managed.attached_sessions.contains(&owner) {
            if let Some(receipt) = registration.as_mut()
                && receipt.state != OperationState::Succeeded
            {
                registration_service.persist_receipt(
                    receipt,
                    OperationState::Succeeded,
                    "adoption_registered",
                    None,
                )?;
            }
            self.persist_adoption_proof(&managed, &owner)?;
            return Ok(managed);
        }
        managed.attached_sessions.push(owner.clone());
        managed.ownership_version = managed
            .ownership_version
            .checked_add(1)
            .context("worktree ownership version exhausted")?;
        managed.updated_at_ms = now_ms();
        self.persist_managed(&managed)?;
        self.persist_adoption_proof(&managed, &owner)?;
        if let Some(receipt) = registration.as_mut()
            && receipt.state != OperationState::Succeeded
        {
            registration_service.persist_receipt(
                receipt,
                OperationState::Succeeded,
                "adoption_registered",
                None,
            )?;
        }
        crate::worktrees::invalidate_worktree_list_cache(&self.repo_root);
        Ok(managed)
    }

    // called only under the adoption ledger lock, after authenticated attachment.
    // remote holds remain valid holds; terminal local respawn proof requires the
    // owning machine's actual session record, not a mirrored session row.
    fn persist_adoption_proof(&self, managed: &ManagedWorktree, owner: &str) -> Result<()> {
        let (id, machine) = owner
            .split_once('@')
            .context("unqualified adoption owner")?;
        if machine != self.machine_id {
            return Ok(());
        }
        let record = match crate::session::load_live_record(id) {
            Ok(record) => record,
            Err(error) if error.is::<crate::session::SessionNotFound>() => return Ok(()),
            Err(error) => return Err(error),
        };
        if record.launch_token.is_none() {
            return Ok(());
        }
        let generation = AdoptionSession::read(&record)?;
        if generation.machine_id != machine || !crate::session::is_record_live_fresh(&record) {
            bail!("adoption owner changed or ended before its proof was persisted");
        }
        let proof = AdoptionProof {
            session: generation.clone(),
            worktree: managed.clone(),
            adopted_at_ms: now_ms(),
        };
        atomic_json(&self.adoption_proof_path(managed, &generation)?, &proof)
    }

    fn adoption_proof_path(
        &self,
        managed: &ManagedWorktree,
        owner: &AdoptionSession,
    ) -> Result<PathBuf> {
        Ok(self.store.join("adoptions").join(format!(
            "{}.json",
            fingerprint(&(
                &managed.managed_worktree_id,
                &managed.creation_operation,
                &managed.git_dir,
                owner,
            ))?
        )))
    }

    pub(crate) fn verify_adoption_proof(
        &self,
        managed: &ManagedWorktree,
        owner: &AdoptionSession,
        finished_at_ms: u64,
    ) -> Result<()> {
        let proof: AdoptionProof = read_json(&self.adoption_proof_path(managed, owner)?)
            .context("no durable adoption proof for this session and worktree generation")?;
        let adopted = &proof.worktree;
        if proof.session != *owner
            || !same_worktree_generation(adopted, managed)
            || adopted.lifecycle != ManagedLifecycle::Active
            || !adopted
                .attached_sessions
                .contains(&format!("{}@{}", owner.id, owner.machine_id))
            || adopted.ownership_version > managed.ownership_version
            || proof.adopted_at_ms < owner.started_at_ms
            || proof.adopted_at_ms > finished_at_ms
        {
            bail!("durable adoption proof does not match this source incarnation");
        }
        Ok(())
    }

    pub(crate) fn creation_lock_path(&self, request_id: &str) -> Result<PathBuf> {
        Ok(self
            .store
            .join("locks")
            .join(format!("create-{}.lock", fingerprint(&request_id)?)))
    }

    // creation owns this lock through checkout, hydration and publication.
    // a free lock fences that writer; the receipt separately qualifies recovery
    // or explicit preserving retirement of an unowned, unpublished creation.
    pub(crate) fn lock_interrupted_creation(
        &self,
        candidate: &ManagedWorktree,
        purpose: PlannedCreationUse,
    ) -> Result<crate::disk_cache::MaintenanceLock> {
        let initial_receipt = self.inspect_operation(&candidate.creation_operation)?;
        let Some(creation) = crate::disk_cache::MaintenanceLock::try_acquire(
            &self.creation_lock_path(&initial_receipt.request_id)?,
        )?
        else {
            bail!("worktree creation is still running; retain its planned checkout");
        };
        let _lock = self.lock()?;
        let current = self.inspect_worktree(&candidate.managed_worktree_id)?;
        let receipt = self.inspect_operation(&current.creation_operation)?;
        if receipt != initial_receipt
            || current != *candidate
            || current.lifecycle != ManagedLifecycle::Planned
            || receipt.operation_id != current.creation_operation
            || receipt.request_id.is_empty()
            || receipt.machine_id != current.machine_id
            || receipt.project_id != current.project_id
            || receipt.kind != OperationKind::CreateWorktree
            || !(receipt.state == OperationState::NeedsRecovery
                || (matches!(
                    receipt.state,
                    OperationState::Planned | OperationState::Running
                ) && crate::worktree_lifecycle::planned_creator_has_ended(&current))
                // the free creation lock proves the creating process is gone,
                // so a creator session that outlived it (the agent whose add
                // stalled and was killed) must not strand an explicit remove.
                || (purpose == PlannedCreationUse::Retire
                    && receipt.state == OperationState::Running
                    && receipt.post.is_none()
                    && receipt.actor == current.creator_actor))
            || receipt.worktree_id.as_deref() != Some(current.managed_worktree_id.as_str())
            || current.repo_id != self.repo_id
            || current.project_id != self.project.project_id
            || current.machine_id != self.machine_id
        {
            bail!("planned worktree lacks an interrupted creation receipt for this source");
        }
        Ok(creation)
    }

    pub(crate) fn verify_planned_source(&self, managed: &ManagedWorktree) -> Result<GitFacts> {
        let verified = self.verify_planned_registration(managed)?;
        if !verified.status.is_clean() {
            bail!("planned checkout is incomplete or changed; retain its files for recovery");
        }
        Ok(verified)
    }

    // identity, jail and branch checks without demanding a finished checkout.
    // retiring an interrupted creation preserves every file, so it needs the
    // tree to be the registered one, not to be complete.
    pub(crate) fn verify_planned_registration(
        &self,
        managed: &ManagedWorktree,
    ) -> Result<GitFacts> {
        self.verify_created_worktree(
            Path::new(&managed.canonical_path),
            &managed.branch,
            &managed.created_head,
            managed.branch.is_empty(),
            &self.jail_for_managed(managed)?,
            git_budget(),
        )
    }

    fn recover_planned_creation(
        &self,
        path: &Path,
        candidate: &ManagedWorktree,
        verify_owner: &mut impl FnMut(&ManagedWorktree) -> Result<crate::authorization::Actor>,
    ) -> Result<ManagedWorktree> {
        let mut authorize = |managed: &ManagedWorktree| {
            Self::authorize_adoption(managed, verify_owner(managed)?)?;
            crate::worktree_lifecycle::ensure_adoption_cleanup_supported(managed)
        };
        authorize(candidate)?;
        self.finish_planned_creation(path, candidate, authorize)
    }

    /// finish a creation whose creating process is gone. `authorize` runs again
    /// under the ledger lock on the current record.
    pub(crate) fn finish_planned_creation(
        &self,
        path: &Path,
        candidate: &ManagedWorktree,
        mut authorize: impl FnMut(&ManagedWorktree) -> Result<()>,
    ) -> Result<ManagedWorktree> {
        let _creation = self.lock_interrupted_creation(candidate, PlannedCreationUse::Recover)?;
        let lock = self.lock()?;
        let current = self.inspect_worktree(&candidate.managed_worktree_id)?;
        authorize(&current)?;
        if current != *candidate {
            bail!("planned worktree changed during verification; retain its files for recovery");
        }
        // the normal creation publisher verifies the checkout, finishes ignored
        // inputs and records pending setup before any owner can use the tree.
        drop(lock);
        let verified = self.verify_planned_source(&current)?;
        let lock = self.lock()?;
        if self.inspect_worktree(&current.managed_worktree_id)? != current {
            bail!("planned worktree changed during verification; retain its files for recovery");
        }
        self.publish_created_worktree(
            lock,
            false,
            path,
            verified,
            slug(&current.branch),
            &current.creation_operation,
        )?;
        self.ensure_worktree_setup(&current.managed_worktree_id, None)?;
        self.existing_worktree_source(path)
    }

    /// the source a relaunch or retirement must find unchanged. project_id derives from a
    /// git read that can differ between the restoring call and the original
    /// creation; with repo_id and the admin directory matching it is not
    /// ownership evidence, so a project_id-only drift leaves the record as is.
    pub(crate) fn relaunch_source(&self, path: &Path) -> Result<ManagedWorktree> {
        let plan = self.reconcile_plan(path)?;
        match (&plan.kind, plan.recorded.clone()) {
            (ReconcileKind::Patched(drifted), Some(recorded))
                if drifted.as_slice() == ["project_id"] =>
            {
                Ok(recorded)
            }
            _ => plan.active_source(),
        }
    }

    pub(crate) fn existing_worktree_source(&self, path: &Path) -> Result<ManagedWorktree> {
        self.reconcile_plan(path)?.active_source()
    }

    /// bring a drifted active record to current live-git identity under owner
    /// auth. the grant check runs before any write, and the write itself
    /// happens under a brief repository lock, so callers hold no lock (adopt
    /// before its lock, explicit remove before its release locks). lifecycle
    /// never reconciles: interrupted transitions defer to their own recovery,
    /// and retired receipts never govern a live tree.
    pub(crate) fn reconcile_drifted_source(
        &self,
        path: &Path,
        authorize: impl FnOnce(&ManagedWorktree) -> Result<()>,
    ) -> Result<(ManagedWorktree, ReconcileKind)> {
        let plan = self.reconcile_source_plan(path, self.reconcile_plan(path)?, authorize)?;
        Ok((plan.source, plan.kind))
    }

    /// explicit release needs both the recorded lifecycle and the validated
    /// source for authorization. share their selection until a lock or write
    /// requires a fresh ledger read; never cache this across release phases.
    pub(crate) fn reconcile_managed_source(
        &self,
        path: &Path,
        authorize: impl FnOnce(&ManagedWorktree) -> Result<()>,
    ) -> Result<Option<WorktreeSourcePlan>> {
        self.managed_source_plan(path)?
            .map(|plan| self.reconcile_source_plan(path, plan, authorize))
            .transpose()
    }

    fn managed_source_plan(&self, path: &Path) -> Result<Option<WorktreeSourcePlan>> {
        let Some(recorded) = self.find_managed_by_path(path)? else {
            return Ok(None);
        };
        let (canonical, git_dir) = self.live_source_facts(path)?;
        self.source_plan(&canonical, &git_dir, Some(recorded))
            .map(Some)
    }

    fn reconcile_source_plan(
        &self,
        path: &Path,
        plan: WorktreeSourcePlan,
        authorize: impl FnOnce(&ManagedWorktree) -> Result<()>,
    ) -> Result<WorktreeSourcePlan> {
        if !matches!(plan.kind, ReconcileKind::Patched(_)) {
            return Ok(plan);
        }
        authorize(&plan.source)?;
        let _lock = self.lock()?;
        // re-derive under the lock: a concurrent attach or detach lands in
        // the fresh record instead of being clobbered by the stale candidate.
        let mut plan = self.reconcile_plan(path)?;
        if let ReconcileKind::Patched(drifted) = &plan.kind {
            self.persist_managed(&plan.source)?;
            plan.recorded = Some(plan.source.clone());
            crate::worktrees::invalidate_worktree_list_cache(&self.repo_root);
            crate::process_hygiene::append_log(serde_json::json!({
                "ts_ms": now_ms(),
                "event": "worktree_reconcile",
                "path": plan.source.canonical_path,
                "worktree_id": plan.source.managed_worktree_id,
                "drifted": drifted,
            }));
        }
        Ok(plan)
    }

    fn reconcile_plan(&self, path: &Path) -> Result<WorktreeSourcePlan> {
        let (canonical, git_dir) = self.live_source_facts(path)?;
        let recorded = self.find_managed_by_path(&canonical)?;
        self.source_plan(&canonical, &git_dir, recorded)
    }

    fn source_plan(
        &self,
        canonical: &Path,
        git_dir: &Path,
        recorded: Option<ManagedWorktree>,
    ) -> Result<WorktreeSourcePlan> {
        let (source, kind) = self.reconcile_record(canonical, git_dir, recorded.clone())?;
        Ok(WorktreeSourcePlan {
            receipt_retired: recorded
                .as_ref()
                .is_some_and(|managed| Self::receipt_retired(managed, git_dir)),
            recorded,
            source,
            kind,
        })
    }

    fn reconcile_record(
        &self,
        canonical: &Path,
        git_dir: &Path,
        recorded: Option<ManagedWorktree>,
    ) -> Result<(ManagedWorktree, ReconcileKind)> {
        let Some(managed) = recorded else {
            return Ok((
                self.synthesize_unregistered(canonical, git_dir)?,
                ReconcileKind::Current,
            ));
        };
        if Self::receipt_retired(&managed, git_dir) {
            // a retired receipt never governs a live tree: the live root is a
            // new incarnation at a reused path and registers fresh below,
            // leaving the receipt's trash linkage intact.
            return Ok((
                self.synthesize_unregistered(canonical, git_dir)?,
                ReconcileKind::Current,
            ));
        }
        if managed.lifecycle != ManagedLifecycle::Active {
            return Ok((managed, ReconcileKind::LifecycleRefused));
        }
        let drifted_repo = managed.repo_id != self.repo_id;
        let drifted_project = managed.project_id != self.project.project_id;
        let drifted_machine = managed.machine_id != self.machine_id;
        let drifted_git = Path::new(&managed.git_dir) != git_dir;
        if drifted_git {
            // the admin directory name is lineage: a moved primary keeps it,
            // so only its parent reconciles. a different name is a different
            // tree the record does not describe.
            let same_admin = Path::new(&managed.git_dir)
                .file_name()
                .is_some_and(|name| Some(name) == git_dir.file_name());
            if !same_admin {
                bail!(
                    "managed worktree {} points at another git admin directory (recorded {}, live {})",
                    managed.managed_worktree_id,
                    managed.git_dir,
                    git_dir.display()
                );
            }
        }
        if !(drifted_repo || drifted_project || drifted_machine || drifted_git) {
            return Ok((managed, ReconcileKind::Current));
        }
        let mut patched = managed;
        let mut drifted = Vec::new();
        if drifted_repo {
            patched.repo_id = self.repo_id.clone();
            drifted.push("repo_id");
        }
        if drifted_project {
            patched.project_id = self.project.project_id.clone();
            drifted.push("project_id");
        }
        if drifted_machine {
            patched.machine_id = self.machine_id.clone();
            drifted.push("machine_id");
        }
        if drifted_git {
            patched.git_dir = git_dir.to_string_lossy().into_owned();
            drifted.push("git_dir");
        }
        patched.updated_at_ms = now_ms();
        Ok((patched, ReconcileKind::Patched(drifted)))
    }

    /// the live git facts a registry record must match: the exact worktree
    /// root, this repository's store, a registered linked worktree, and its
    /// current admin directory.
    fn live_source_facts(&self, path: &Path) -> Result<(PathBuf, PathBuf)> {
        let canonical = canonical_existing(path)?;
        let root = canonical_existing(Path::new(&git_path(
            &canonical,
            &["rev-parse", "--show-toplevel"],
        )?))?;
        if root != canonical {
            bail!("adoption requires the exact worktree root");
        }
        let common = canonical_existing(Path::new(&git_path(
            &canonical,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?))?;
        if self.store != common.join("team-machine/git-operations") {
            bail!("worktree belongs to another repository");
        }
        let listed = worktree_paths(&self.repo_root)?;
        if listed.first() == Some(&canonical) {
            bail!("refusing to adopt the primary checkout");
        }
        if !listed.contains(&canonical) {
            bail!("worktree is absent from the repository's Git inventory");
        }
        let git_dir = canonical_existing(Path::new(&git_path(
            &canonical,
            &["rev-parse", "--path-format=absolute", "--git-dir"],
        )?))?;
        if git_dir == common {
            bail!("adoption requires a linked worktree, not a standalone checkout");
        }
        Ok((canonical, git_dir))
    }

    /// a source record for a live tree the registry never governed. the id is
    /// deterministic on the tree, unless a retired receipt already owns it —
    /// then the new incarnation mints its own so the receipt keeps its trash
    /// linkage.
    fn synthesize_unregistered(&self, canonical: &Path, git_dir: &Path) -> Result<ManagedWorktree> {
        let head = git_path(canonical, &["rev-parse", "HEAD"])?;
        let branch = git_optional(canonical, &["symbolic-ref", "--quiet", "--short", "HEAD"])?
            .unwrap_or_else(|| "HEAD".into());
        let now = now_ms();
        let mut managed_worktree_id = format!(
            "wt_{}",
            &digest(format!("{}\0{}", self.repo_id, canonical.display()).as_bytes())[..24]
        );
        while self.worktree_path(&managed_worktree_id).exists() {
            managed_worktree_id = new_id("wt");
        }
        Ok(ManagedWorktree {
            managed_worktree_id,
            repo_id: self.repo_id.clone(),
            project_id: self.project.project_id.clone(),
            machine_id: self.machine_id.clone(),
            canonical_path: canonical.to_string_lossy().into_owned(),
            git_dir: git_dir.to_string_lossy().into_owned(),
            branch,
            requested_base: head.clone(),
            created_head: head,
            // the original creator of an unmanaged root is unknown.
            creator_actor: "external".into(),
            creator_session: None,
            task_id: None,
            creation_operation: new_id("adoption"),
            lifecycle: ManagedLifecycle::Active,
            pending_setup: None,
            attached_sessions: Vec::new(),
            session_ended_at_ms: None,
            safety_refs: Vec::new(),
            retirement: None,
            managed_root: None,
            ownership_version: 0,
            created_at_ms: now,
            updated_at_ms: now,
        })
    }

    /// whether a pending retirement receipt no longer governs its path's live
    /// tree. the live tree is a new incarnation at a reused path when its
    /// admin directory differs from the recorded one, so the receipt owns its
    /// trash entry only, never the live tree. the comparison mirrors the
    /// resume's own identity check exactly, so superseded here means the
    /// resume would refuse there.
    pub(crate) fn superseded_pending_receipt(
        recorded: &ManagedWorktree,
        live_git_dir: &Path,
    ) -> bool {
        recorded.lifecycle == ManagedLifecycle::ArchivePending
            && fs::canonicalize(Path::new(&recorded.git_dir)).ok()
                != fs::canonicalize(live_git_dir).ok()
    }

    /// whether a record is only a retirement receipt for its path: finished,
    /// or pending and superseded by a new incarnation. such a record owns its
    /// trash entry, never the live tree.
    pub(crate) fn receipt_retired(recorded: &ManagedWorktree, live_git_dir: &Path) -> bool {
        recorded.lifecycle == ManagedLifecycle::Archived
            || Self::superseded_pending_receipt(recorded, live_git_dir)
    }

    /// [`Self::receipt_retired`] against the live tree at `path`; false when
    /// the tree's git facts cannot be read, so an unreadable tree keeps its
    /// record's own lifecycle.
    pub(crate) fn receipt_retired_at(&self, recorded: &ManagedWorktree, path: &Path) -> bool {
        self.live_source_facts(path)
            .is_ok_and(|(_, git_dir)| Self::receipt_retired(recorded, &git_dir))
    }

    /// release identity for a tree the recorded entry does not govern: a
    /// fresh synthesized source when a pending receipt was superseded by a
    /// new incarnation, `None` otherwise. the removal registers its own
    /// receipt under the fresh id, leaving the old receipt's trash linkage
    /// intact for the drain.
    pub(crate) fn superseding_release_source(
        &self,
        path: &Path,
    ) -> Result<Option<ManagedWorktree>> {
        let (canonical, git_dir) = self.live_source_facts(path)?;
        let Some(recorded) = self.find_managed_by_path(&canonical)? else {
            return Ok(None);
        };
        if Self::superseded_pending_receipt(&recorded, &git_dir) {
            return self.synthesize_unregistered(&canonical, &git_dir).map(Some);
        }
        Ok(None)
    }

    fn authorize_adoption(
        managed: &ManagedWorktree,
        actor: crate::authorization::Actor,
    ) -> Result<String> {
        let owner_machine_id = actor
            .machine_id
            .as_deref()
            .context("adoption requires the verified session's owner machine")?;
        if actor.kind != crate::authorization::ActorKind::AgentSession
            || !crate::session_id::is_canonical(&actor.id)
            || owner_machine_id.is_empty()
            || owner_machine_id
                .bytes()
                .any(|b| b == b'@' || b.is_ascii_control())
        {
            bail!("adoption requires a canonical session and machine identity");
        }
        let decision = crate::authorization::authorize(
            &actor,
            crate::authorization::Action::WorkspaceWrite,
            &crate::authorization::Resource::worktree(
                &managed.managed_worktree_id,
                Some(managed.project_id.clone()),
                Some(managed.machine_id.clone()),
            ),
            now_ms(),
        );
        if !decision.allowed {
            bail!("worktree adoption denied: {}", decision.reason);
        }
        Ok(format!("{}@{owner_machine_id}", actor.id))
    }

    pub fn inspect_operation(&self, operation_id: &str) -> Result<OperationReceipt> {
        validate_id(operation_id, "operation")?;
        read_json(&self.operation_path(operation_id))
    }

    pub fn inspect_worktree(&self, worktree_id: &str) -> Result<ManagedWorktree> {
        validate_id(worktree_id, "worktree")?;
        read_json(&self.worktree_path(worktree_id))
    }

    pub fn inspect_checkpoint(&self, checkpoint_id: &str) -> Result<GitCheckpoint> {
        validate_id(checkpoint_id, "checkpoint")?;
        read_json(&self.checkpoint_path(checkpoint_id))
    }

    /// the checkout returns as soon as git and hydration publish it. setup
    /// stays durable in `pending_setup` until a caller that needs installed
    /// dependencies runs [`Self::ensure_worktree_setup`]; pending commands
    /// survive failure or exit.
    pub fn create_worktree(&self, request: CreateWorktree) -> Result<OperationReceipt> {
        let _creation = RepoLock::acquire(&self.creation_lock_path(&request.request_id)?)?;
        let receipt = self.create_worktree_locked(request)?;
        self.inspect_operation(&receipt.operation_id)
    }

    /// observe only an exact, currently registered managed root. no setup,
    /// repair, ledger creation or lock-file writes occur on this path.
    pub fn worktree_setup_status(&self, tree: &Path) -> Result<WorktreeSetupStatus> {
        let plan = self
            .managed_source_plan(tree)?
            .ok_or_else(|| anyhow::anyhow!("not a managed worktree: {}", tree.display()))?;
        // a retired receipt never governs a live tree: the live root is a new
        // incarnation at a reused path, so it is not a managed tree either.
        // without this the fresh incarnation synthesizes an id no record
        // carries, and the lookup below reports a missing record for it.
        if plan.receipt_retired {
            anyhow::bail!("not a managed worktree: {}", tree.display());
        }
        // names the drifted fields or the lifecycle instead of an opaque refusal.
        let managed = plan.active_source()?;
        if managed.lifecycle != ManagedLifecycle::Active {
            bail!(
                "managed worktree {} is {:?}, not active",
                managed.managed_worktree_id,
                managed.lifecycle
            );
        }
        let id = &managed.managed_worktree_id;
        let lock_path = self.setup_lock_path(id);
        let before = fs::read(&lock_path).ok();
        let progress_path = self.setup_progress_path(id);
        let progress: Option<SetupProgress> = match fs::read(&progress_path) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).context("decode setup progress")?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("read setup progress"),
        };
        let lock = probe_setup_lock(&lock_path);
        let after = fs::read(&lock_path).ok();
        let holder = after
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<LockHolder>(bytes).ok());
        let current = self.inspect_worktree(id)?;
        if current != managed || before != after {
            return Err(SetupObservationRace.into());
        }
        let progress = progress.filter(|progress| {
            progress.worktree_id == *id
                && progress.creation_operation == managed.creation_operation
                && progress.git_dir == managed.git_dir
        });
        let full_setup_ready = managed.pending_setup.is_none();
        let root_commands_ready = progress.as_ref().is_some_and(|progress| match lock {
            SetupLockState::Held { pid: Some(pid) } => {
                pid == progress.owner_pid
                    && progress
                        .owner_started
                        .is_some_and(|started| crate::windows::holder_alive(pid, started))
                    && holder.as_ref().is_some_and(|holder| {
                        holder.generation.as_deref() == Some(&progress.generation)
                    })
                    && matches!(
                        progress.phase,
                        SetupPhase::Remaining | SetupPhase::InstallCache | SetupPhase::Complete
                    )
                    && progress.input.as_ref().is_some_and(|input| {
                        setup_input(tree).is_ok_and(|current| current == *input)
                    })
            }
            SetupLockState::Free => {
                full_setup_ready
                    && progress.phase == SetupPhase::Complete
                    && progress.input.as_ref().is_none_or(|input| {
                        setup_input(tree).is_ok_and(|current| current == *input)
                    })
            }
            _ => false,
        });
        Ok(WorktreeSetupStatus {
            worktree_id: id.clone(),
            path: managed.canonical_path,
            generation: progress
                .as_ref()
                .map(|progress| progress.generation.clone()),
            phase: progress.map(|progress| progress.phase),
            lock,
            root_commands_ready,
            full_setup_ready: full_setup_ready && root_commands_ready,
        })
    }

    fn setup_progress_path(&self, id: &str) -> PathBuf {
        self.store.join("setup-progress").join(format!("{id}.json"))
    }

    /// verified setup progress for a join waiter, or none when it cannot be
    /// proven. only a generation that matches the holder record, the managed
    /// incarnation and a live owner pid counts; a live pid, log output or an
    /// unverified mtime alone never does. a retired tree aborts the wait here
    /// instead of queueing behind a stale holder.
    fn verified_setup_follow_token(
        &self,
        worktree_id: &str,
        lock_path: &Path,
    ) -> Result<Option<String>> {
        let managed = self.inspect_worktree(worktree_id)?;
        if managed.lifecycle != ManagedLifecycle::Active {
            bail!("worktree {worktree_id} is no longer active; its setup is not run");
        }
        let progress: SetupProgress = match read_json(&self.setup_progress_path(worktree_id)) {
            Ok(progress) => progress,
            Err(_) => return Ok(None),
        };
        let holder: LockHolder = match read_json(lock_path) {
            Ok(holder) => holder,
            Err(_) => return Ok(None),
        };
        let Some(started) = progress.owner_started else {
            return Ok(None);
        };
        if progress.worktree_id != worktree_id
            || progress.creation_operation != managed.creation_operation
            || progress.git_dir != managed.git_dir
            || holder.generation.as_deref() != Some(&progress.generation)
            || holder.pid != progress.owner_pid
            || !crate::windows::holder_alive(progress.owner_pid, started)
        {
            return Ok(None);
        }
        Ok(Some(format!(
            "{}:{:?}",
            progress.generation, progress.phase
        )))
    }

    pub fn ensure_worktree_setup(
        &self,
        worktree_id: &str,
        rejoin_slug: Option<&str>,
    ) -> Result<ManagedWorktree> {
        validate_id(worktree_id, "worktree")?;
        let pending = self.inspect_worktree(worktree_id)?;
        if pending.pending_setup.is_some() {
            // only the detached background launcher creates the log, so a
            // missing file is reported as observed, without naming the mode
            // of the setup owner.
            let log = self.setup_log_path(worktree_id);
            if log.is_file() {
                eprintln!(
                    "worktree: waiting for dependency setup of {}; setup log file present: {}",
                    pending.canonical_path,
                    log.display()
                );
            } else {
                eprintln!(
                    "worktree: waiting for dependency setup of {}; no setup log available at {}",
                    pending.canonical_path,
                    log.display()
                );
            }
        }
        // serialize retries for this tree without blocking other trees' setup.
        // a join follows verified setup progress under the default timeout: each
        // new generation-bound phase restarts the silence clock, so a progressing
        // install longer than the default still completes. an explicit caller
        // timeout stays absolute. a stalled or silent holder still times out,
        // and observation never grants ownership.
        let setup_lock_path = self.setup_lock_path(worktree_id);
        let mut follow = || self.verified_setup_follow_token(worktree_id, &setup_lock_path);
        let setup_lock = RepoLock::acquire_following(&setup_lock_path, &mut follow)?;
        let mut managed = self.inspect_worktree(worktree_id)?;
        if managed.pending_setup.is_none() {
            let progress: Option<SetupProgress> =
                read_json(&self.setup_progress_path(worktree_id)).ok();
            let complete = progress.filter(|progress| {
                progress.worktree_id == worktree_id
                    && progress.creation_operation == managed.creation_operation
                    && progress.git_dir == managed.git_dir
                    && progress.phase == SetupPhase::Complete
            });
            let path = Path::new(&managed.canonical_path);
            let setup = if let Some(progress) = complete {
                let Some(input) = progress.input else {
                    return Ok(managed);
                };
                if setup_input(path)? == input {
                    return Ok(managed);
                }
                progress
                    .setup
                    .context("completed setup has no recovery commands")?
            } else if let Some(slug) = rejoin_slug {
                let commands = crate::config::Config::load_for_worktree_setup(path)?
                    .worktree
                    .setup;
                if commands.is_empty() {
                    return Ok(managed);
                }
                PendingSetup {
                    slug: slug.into(),
                    commands,
                    cache_misses: Vec::new(),
                    hydrate_remaining: false,
                }
            } else {
                return Ok(managed);
            };
            let _lock = self.lock()?;
            managed = self.inspect_worktree(worktree_id)?;
            if managed.lifecycle != ManagedLifecycle::Active {
                bail!("worktree {worktree_id} is no longer active; its setup is not run");
            }
            if managed.pending_setup.is_none() {
                managed.pending_setup = Some(setup);
                atomic_json(&self.worktree_path(worktree_id), &managed)?;
            }
        }
        let setup = managed
            .pending_setup
            .as_ref()
            .context("pending setup missing")?;
        // read under the setup lock: a tree released while an earlier copy
        // held it is refused, never set up again unowned.
        if managed.lifecycle != ManagedLifecycle::Active {
            bail!("worktree {worktree_id} is no longer active; its setup is not run");
        }
        let path = PathBuf::from(&managed.canonical_path);
        let mut progress = SetupProgress {
            worktree_id: worktree_id.to_owned(),
            creation_operation: managed.creation_operation.clone(),
            git_dir: managed.git_dir.clone(),
            generation: setup_lock
                .holder
                .generation
                .clone()
                .context("setup lock has no generation")?,
            owner_pid: std::process::id(),
            owner_started: crate::windows::process_started_ms(std::process::id()),
            phase: SetupPhase::Roots,
            input: None,
            setup: Some(setup.clone()),
        };
        let progress_path = self.setup_progress_path(worktree_id);
        let mut publish_phase = |phase, input: Option<&SetupInput>| -> Result<()> {
            progress.phase = phase;
            progress.input = input.cloned();
            atomic_json(&progress_path, &progress)
        };
        let result = (|| -> Result<(Vec<String>, SetupInput)> {
            let mut warnings = Vec::new();
            let mut cache_misses = setup.cache_misses.clone();
            for _attempt in 0..2 {
                publish_phase(SetupPhase::Roots, None)?;
                let input = setup_input(&path)?;
                // finish declared roots, then install, before independent trees.
                // even a root directory clone can take minutes on a busy volume.
                if setup.hydrate_remaining {
                    eprintln!(
                        "worktree: hydrating dependency roots for {}",
                        path.display()
                    );
                    let hydrated = hydrate_ignored(
                        &self.primary_checkout(),
                        &path,
                        crate::worktree_hydrate::HydrationPhase::Roots,
                    )?;
                    warnings.extend(hydrated.warnings);
                    cache_misses.extend(hydrated.cache_misses);
                }
                if setup_input(&path)? != input {
                    eprintln!("worktree: checkout changed during hydration; preparing it again");
                    continue;
                }
                {
                    publish_phase(SetupPhase::SetupCommands, Some(&input))?;
                    let _timing = crate::worktree_hydrate::HydrationTrace::start("setup_commands");
                    let commands = crate::config::Config::load_for_worktree_setup(&path)?
                        .worktree
                        .setup;
                    let outcome = crate::worktree_hydrate::run_setup(&path, &commands);
                    if setup_input(&path)? != input {
                        eprintln!("worktree: checkout changed during setup; preparing it again");
                        continue;
                    }
                    outcome?;
                }
                publish_phase(SetupPhase::Remaining, Some(&input))?;
                if setup.hydrate_remaining {
                    eprintln!("worktree: hydrating remaining paths for {}", path.display());
                    let hydrated = hydrate_ignored(
                        &self.primary_checkout(),
                        &path,
                        crate::worktree_hydrate::HydrationPhase::Remaining,
                    )?;
                    warnings.extend(hydrated.warnings);
                    cache_misses.extend(hydrated.cache_misses);
                }
                if setup_input(&path)? != input {
                    eprintln!("worktree: checkout changed during hydration; preparing it again");
                    continue;
                }
                cache_misses.sort();
                cache_misses.dedup();
                eprintln!("worktree: publishing install cache for {}", path.display());
                {
                    publish_phase(SetupPhase::InstallCache, Some(&input))?;
                    let _timing = crate::worktree_hydrate::HydrationTrace::start("install_cache");
                    warnings.extend(crate::worktree_hydrate::populate_install_cache(
                        &path,
                        &cache_misses,
                        || {
                            if setup_input(&path)? != input {
                                bail!("checkout changed during install cache publication");
                            }
                            Ok(())
                        },
                    ));
                }
                if setup_input(&path)? != input {
                    bail!(
                        "checkout changed during install cache publication; rerun worktree setup"
                    );
                }
                return Ok((warnings, input));
            }
            bail!(
                "checkout changed repeatedly during setup; wait for checkout changes to finish and rerun worktree setup"
            )
        })();
        let _lock = self.lock()?;
        // reload so session ownership changes during setup are preserved.
        let mut managed = self.inspect_worktree(worktree_id)?;
        let mut receipt = self.inspect_operation(&managed.creation_operation)?;
        let (warnings, input) = match result {
            Ok(result) => result,
            Err(error) => {
                publish_phase(SetupPhase::Failed, None)?;
                let detail = format!(
                    "worktree {} is not ready: {error:#}; rerun `tm git worktree add {} --project {}`",
                    path.display(),
                    crate::activity::shell_quote(&setup.slug),
                    crate::activity::shell_quote(&self.primary_checkout().to_string_lossy()),
                );
                self.persist_receipt(
                    &mut receipt,
                    OperationState::Failed,
                    "setup_failed",
                    Some(detail.clone()),
                )?;
                bail!("{detail}");
            }
        };
        if setup_input(&path)? != input {
            publish_phase(SetupPhase::Failed, None)?;
            bail!("worktree checkout changed before setup completed; rerun worktree setup");
        }
        receipt.warnings.extend(warnings);
        receipt.recovery_instructions = None;
        self.persist_receipt(
            &mut receipt,
            OperationState::Succeeded,
            "setup_succeeded",
            None,
        )?;
        publish_phase(SetupPhase::Complete, Some(&input))?;
        managed.pending_setup = None;
        managed.updated_at_ms = now_ms();
        atomic_json(&self.worktree_path(worktree_id), &managed)?;
        eprintln!("worktree: dependency setup complete for {}", path.display());
        crate::worktrees::invalidate_worktree_list_cache(&self.repo_root);
        Ok(managed)
    }

    /// whether the request checks out an existing branch, and the commit the
    /// new tree starts from. refuses a branch that exists without being asked for.
    fn creation_base(&self, request: &CreateWorktree) -> Result<(bool, String)> {
        let branch_exists = !request.detach
            && git_success(
                &self.repo_root,
                &[
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{}", request.branch),
                ],
            )?;
        let checkout_existing = branch_exists && request.existing_branch;
        if branch_exists && !checkout_existing {
            bail!("branch already exists: {}", request.branch);
        }
        let base = if checkout_existing {
            format!("refs/heads/{}", request.branch)
        } else {
            request.base_ref.clone().unwrap_or_else(|| "HEAD".into())
        };
        let base_oid = git_path(
            &self.repo_root,
            &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        )?;
        Ok((checkout_existing, base_oid))
    }

    fn create_worktree_locked(&self, request: CreateWorktree) -> Result<OperationReceipt> {
        validate_request_id(&request.request_id)?;
        if request.detach {
            if !request.branch.is_empty() {
                bail!("detached worktrees do not take a branch name");
            }
        } else {
            validate_branch(&self.repo_root, &request.branch)?;
            refuse_protected_branch(&request.branch)?;
        }
        // an absent root stays out of the hash so a retry of a policy create
        // still matches the receipt written before per-invocation roots existed.
        let fingerprint = match &request.root {
            Some(root) => fingerprint(&(
                "create_worktree",
                &self.project.project_id,
                &request.branch,
                &request.slug,
                request.detach,
                &request.base_ref,
                &request.task_id,
                request.existing_branch,
                request.no_hydrate,
                root,
            ))?,
            None => fingerprint(&(
                "create_worktree",
                &self.project.project_id,
                &request.branch,
                &request.slug,
                request.detach,
                &request.base_ref,
                &request.task_id,
                request.existing_branch,
                request.no_hydrate,
            ))?,
        };
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let jail = self.jail_for_request(request.root.as_deref())?;
        let (responsive, detail) = crate::worktree_lifecycle::probe_root(&jail);
        if !responsive {
            bail!(
                "{}: {} before checkout; nothing created, retry later or pass --root",
                jail.display(),
                detail.as_deref().unwrap_or("destination is unresponsive")
            );
        }
        // estimate without the repository lock. if the base moves, only a disk
        // estimate for the new base may authorize that checkout.
        let guard = crate::windows::WorktreeDiskGuard::resolve(&jail)?;
        #[cfg(target_os = "macos")]
        let volume_checkout = if let Some(mount) = jail
            .ancestors()
            .find(|path| path.exists())
            .and_then(tm_machine::storage::volume_mount_at)
            .filter(|mount| mount.starts_with("/Volumes"))
        {
            use std::os::unix::fs::MetadataExt;

            guard.check()?;
            let device = fs::metadata(&mount)?.dev();
            crate::worktree_lifecycle::phase("waiting for the volume checkout lock");
            Some(RepoLock::acquire(
                &crate::paths::state_dir()?.join(format!("worktree-checkout-{device}.lock")),
            )?)
        } else {
            None
        };
        crate::worktree_lifecycle::phase("estimating the checkout's disk size");
        let mut estimates = 0;
        let (mut lock, checkout_existing, base_oid, objects_ready) = loop {
            let (_, admission_base) = self.creation_base(&request)?;
            let mut objects_ready = false;
            guard.check_with_headroom(|| {
                let bytes = crate::worktree_hydrate::estimate_creation_bytes(
                    &self.repo_root,
                    &self.primary_checkout(),
                    &jail,
                    &admission_base,
                    request.no_hydrate,
                )?;
                objects_ready = true;
                Ok(bytes)
            })?;
            crate::worktree_lifecycle::phase("waiting for the repository lock");
            let lock = self.lock()?;
            if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
                return Ok(receipt);
            }
            let (checkout_existing, base_oid) = self.creation_base(&request)?;
            if base_oid == admission_base {
                break (lock, checkout_existing, base_oid, objects_ready);
            }
            estimates += 1;
            if estimates >= CREATION_ESTIMATE_ATTEMPTS {
                bail!(
                    "base {} moved from {admission_base} to {base_oid} during {estimates} disk estimates; no checkout or branch created, retry",
                    request.base_ref.as_deref().unwrap_or("HEAD")
                );
            }
        };
        let operation_id = new_id("op");
        let worktree_id = new_id("wt");
        let slug = request
            .slug
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(slug)
            .unwrap_or_else(|| {
                if request.detach {
                    slug(&worktree_id)
                } else {
                    slug(&request.branch)
                }
            });
        fs::create_dir_all(&jail)
            .with_context(|| format!("create managed worktree jail {}", jail.display()))?;
        let jail = canonical_existing(&jail)?;
        let name = request.directory.clone().unwrap_or_else(|| {
            crate::worktree_lifecycle::directory_name(&self.project.name, &slug)
        });
        let mut path = jail.join(&name);
        if path.exists() {
            path = jail.join(format!(
                "{name}-{}",
                &worktree_id[worktree_id.len().saturating_sub(8)..]
            ));
        }
        validate_new_child(&jail, &path)?;
        let now = now_ms();
        let mut receipt = self.new_receipt(
            operation_id.clone(),
            OperationKind::CreateWorktree,
            request.request_id.clone(),
            fingerprint.clone(),
            request.task_id.clone(),
        );
        receipt.worktree_id = Some(worktree_id.clone());
        let mut managed = ManagedWorktree {
            managed_worktree_id: worktree_id.clone(),
            repo_id: self.repo_id.clone(),
            project_id: self.project.project_id.clone(),
            machine_id: self.machine_id.clone(),
            canonical_path: path.to_string_lossy().into_owned(),
            git_dir: String::new(),
            branch: request.branch.clone(),
            requested_base: base_oid.clone(),
            created_head: base_oid.clone(),
            creator_actor: self.actor.clone(),
            creator_session: request.creator_session,
            task_id: request.task_id,
            creation_operation: operation_id.clone(),
            lifecycle: ManagedLifecycle::Planned,
            pending_setup: None,
            attached_sessions: Vec::new(),
            session_ended_at_ms: None,
            safety_refs: Vec::new(),
            retirement: None,
            managed_root: request
                .root
                .is_some()
                .then(|| jail.to_string_lossy().into_owned()),
            ownership_version: 1,
            created_at_ms: now,
            updated_at_ms: now,
        };
        self.persist_receipt(&mut receipt, OperationState::Planned, "planned", None)?;
        self.persist_idempotency(&request.request_id, &fingerprint, &operation_id)?;
        atomic_json(&self.worktree_path(&worktree_id), &managed)?;
        self.persist_receipt(
            &mut receipt,
            OperationState::Running,
            "git_worktree_add_started",
            None,
        )?;

        let path_str = path.to_string_lossy().into_owned();
        crate::worktree_lifecycle::phase("running git worktree add");
        eprintln!(
            "worktree: creating {} from {} (timeout {}s)...",
            path.display(),
            base_oid,
            git_budget().as_secs()
        );
        let git_timeout = git_budget();
        let add_args: Vec<&str> = if request.detach {
            vec![
                "worktree",
                "add",
                "--no-checkout",
                "--detach",
                "-q",
                &path_str,
                &base_oid,
            ]
        } else {
            vec![
                "worktree",
                "add",
                "--no-checkout",
                "-q",
                &path_str,
                &request.branch,
            ]
        };
        // claim the branch and directory atomically so failed-add cleanup only
        // removes what this operation positively created. a caller racing past
        // the absent checks makes these claims fail instead of being deleted.
        let mut owns_branch = false;
        let mut owns_dir = false;
        let claim = (|| -> Result<()> {
            if !request.detach && !checkout_existing {
                git_checked_timeout(
                    &self.repo_root,
                    &[
                        "update-ref",
                        &format!("refs/heads/{}", request.branch),
                        &base_oid,
                        &"0".repeat(base_oid.len()),
                    ],
                    git_timeout,
                )
                .with_context(|| format!("claim branch {}", request.branch))?;
                owns_branch = true;
            }
            fs::create_dir(&path).with_context(|| format!("claim {}", path.display()))?;
            owns_dir = true;
            Ok(())
        })();
        let started = Instant::now();
        let remaining_budget = || -> Result<Duration> {
            git_timeout
                .checked_sub(started.elapsed())
                .filter(|remaining| !remaining.is_zero())
                .context("worktree creation exhausted its Git command budget")
        };
        let create_git = |root: &Path, args: &[&str]| -> Result<Output> {
            git_checked_timeout(root, args, remaining_budget()?)
        };
        let add = claim
            .and_then(|_| create_git(&self.repo_root, &add_args))
            .and_then(|_| create_git(&path, &["read-tree", &base_oid]));
        let add = match add {
            Ok(_) => {
                // publish the full index before filters run. checkout-index leaves
                // it intact on interruption and refuses to overwrite raced files.
                // registration is serialized; checkout owns only this new tree.
                // -u records each file's stat data: without it the first status
                // re-reads and hashes every file, which stalled verification for
                // minutes on a loaded volume while holding the creation lock.
                drop(lock);
                // sizing already hydrates the blobs when disk floors are enabled.
                let preflight = if objects_ready {
                    Ok(())
                } else {
                    prefetch_missing_objects(&path, &base_oid, &remaining_budget)
                };
                let checkout = preflight.and_then(|_| {
                    // a 49k-file tree took 11-36s serial and 6-10s with 8 workers.
                    create_git(
                        &path,
                        &[
                            "-c",
                            "checkout.workers=8",
                            "-c",
                            "checkout.thresholdForParallelism=500",
                            "checkout-index",
                            "--all",
                            "-u",
                        ],
                    )
                });
                #[cfg(target_os = "macos")]
                drop(volume_checkout);
                let checkout = checkout.and_then(|_| {
                    // the hook may start another worktree on the same volume.
                    create_git(
                        &path,
                        &[
                            "hook",
                            "run",
                            "--ignore-missing",
                            "post-checkout",
                            "--",
                            &"0".repeat(base_oid.len()),
                            &base_oid,
                            "1",
                        ],
                    )
                });
                // status can wait on a filesystem or fsmonitor after checkout has
                // finished. verification owns only this planned tree, so it must
                // finish before taking the shared ledger lock again.
                let verified = checkout.map(|_| {
                    self.verify_created_worktree(
                        &path,
                        &request.branch,
                        &base_oid,
                        request.detach,
                        &jail,
                        // a slow checkout still leaves verification a minimum
                        git_timeout
                            .saturating_sub(started.elapsed())
                            .max(Duration::from_secs(30)),
                    )
                });
                lock = self
                    .lock()
                    .context("checkout verification finished but its ledger is not published")?;
                managed = self.inspect_worktree(&worktree_id)?;
                receipt = self.inspect_operation(&operation_id)?;
                if managed.creation_operation != operation_id
                    || managed.canonical_path != path_str
                    || managed.lifecycle != ManagedLifecycle::Planned
                {
                    self.persist_receipt(
                        &mut receipt,
                        OperationState::NeedsRecovery,
                        "create_checkout_conflict",
                        Some("worktree changed during checkout or verification; retained the current record".into()),
                    )?;
                    return Ok(receipt);
                }
                verified
            }
            Err(error) => Err(error),
        };
        let verified = match add {
            Ok(verified) => verified,
            Err(error) => {
                let git_created = path.join(".git").exists();
                // a checkout that timed out or failed leaves a registered partial
                // tree holding the branch, so the next launch is refused with
                // "already checked out". this operation just created it, so it
                // retires it as it does a failed verification; only a rollback
                // that cannot run falls through to retaining it for recovery.
                if git_created
                    && self
                        .rollback_created_worktree(
                            &path,
                            &mut managed,
                            &mut receipt,
                            format!("worktree add failed: {error:#}"),
                            format!("worktree add failed and owned cleanup failed: {error:#}"),
                        )
                        .is_ok()
                {
                    return Ok(receipt);
                }
                let mut retained = Vec::new();
                if !git_created {
                    if owns_dir && let Err(cleanup) = fs::remove_dir_all(&path) {
                        retained.push(format!("directory {}: {cleanup}", path.display()));
                    }
                    let _ = git_output_owned(&self.repo_root, &["worktree", "prune"], None);
                    crate::worktrees::invalidate_worktree_list_cache(&self.repo_root);
                    if owns_branch {
                        // delete only while the ref still holds the tip this operation created
                        let ref_name = format!("refs/heads/{}", request.branch);
                        if git_success(
                            &self.repo_root,
                            &["show-ref", "--verify", "--quiet", &ref_name],
                        )? && let Err(cleanup) = git_checked_timeout(
                            &self.repo_root,
                            &["update-ref", "-d", &ref_name, &base_oid],
                            git_timeout,
                        ) {
                            retained.push(format!("branch {}: {cleanup:#}", request.branch));
                        }
                    }
                }
                if git_created || !retained.is_empty() {
                    managed.lifecycle = ManagedLifecycle::NeedsRecovery;
                } else {
                    managed.lifecycle = ManagedLifecycle::Archived;
                }
                let error = if retained.is_empty() {
                    error
                } else {
                    error.context(format!("retained for recovery: {}", retained.join("; ")))
                };
                managed.updated_at_ms = now_ms();
                atomic_json(&self.worktree_path(&worktree_id), &managed)?;
                self.persist_receipt(
                    &mut receipt,
                    OperationState::Failed,
                    "git_worktree_add_failed",
                    Some(format!("{error:#}")),
                )?;
                return Ok(receipt);
            }
        };

        match verified {
            Ok(facts) => {
                let canonical = canonical_existing(&path)?;
                ensure_within(&canonical, &jail)?;
                self.publish_created_worktree(
                    lock,
                    request.no_hydrate,
                    &canonical,
                    facts,
                    slug,
                    &operation_id,
                )
            }
            Err(error) => {
                let dir = path.clone();
                self.rollback_created_worktree(
                    &dir,
                    &mut managed,
                    &mut receipt,
                    format!("post-create verification failed: {error:#}"),
                    format!(
                        "verification and owned cleanup failed; inspect {}: {error:#}",
                        dir.display()
                    ),
                )?;
                Ok(receipt)
            }
        }
    }

    pub fn create_checkpoint(&self, request: CreateCheckpoint) -> Result<OperationReceipt> {
        validate_request_id(&request.request_id)?;
        let fingerprint = fingerprint(&(
            "create_checkpoint",
            &request.worktree_id,
            &request.task_id,
            &request.session_id,
            &request.note,
        ))?;
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let _lock = self.lock()?;
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let managed = self.resolve_managed(&request.worktree_id)?;
        let operation_id = new_id("op");
        let checkpoint_id = new_id("gcp");
        let mut receipt = self.new_receipt(
            operation_id.clone(),
            OperationKind::CreateCheckpoint,
            request.request_id.clone(),
            fingerprint.clone(),
            request.task_id.clone(),
        );
        receipt.worktree_id = Some(request.worktree_id.clone());
        receipt.checkpoint_id = Some(checkpoint_id.clone());
        self.persist_receipt(
            &mut receipt,
            OperationState::Running,
            "capture_started",
            None,
        )?;
        self.persist_idempotency(&request.request_id, &fingerprint, &operation_id)?;
        let worktree = Path::new(&managed.canonical_path);
        let capture = match self.capture(worktree, &operation_id) {
            Ok(capture) => capture,
            Err(error) => {
                self.persist_receipt(
                    &mut receipt,
                    OperationState::Failed,
                    "capture_failed",
                    Some(format!("{error:#}")),
                )?;
                return Ok(receipt);
            }
        };
        let base_ref = format!("refs/team-machine/checkpoints/{checkpoint_id}/base");
        let snapshot_ref = format!("refs/team-machine/checkpoints/{checkpoint_id}/snapshot");
        update_ref_absent(worktree, &base_ref, &capture.facts.head)?;
        if let Err(error) = update_ref_absent(worktree, &snapshot_ref, &capture.snapshot_commit) {
            let _ = delete_ref_expected(worktree, &base_ref, &capture.facts.head);
            self.persist_receipt(
                &mut receipt,
                OperationState::RolledBack,
                "checkpoint_ref_rollback",
                Some(format!("{error:#}")),
            )?;
            return Ok(receipt);
        }
        receipt.safety_refs = vec![base_ref.clone(), snapshot_ref.clone()];
        self.persist_receipt(
            &mut receipt,
            OperationState::Running,
            "checkpoint_refs_created",
            None,
        )?;
        let checkpoint = GitCheckpoint {
            checkpoint_id: checkpoint_id.clone(),
            repo_id: self.repo_id.clone(),
            project_id: self.project.project_id.clone(),
            source_worktree_id: request.worktree_id,
            base_ref: base_ref.clone(),
            snapshot_ref: snapshot_ref.clone(),
            capture: capture.clone(),
            task_id: request.task_id,
            session_id: request.session_id,
            note: request.note,
            created_at_ms: now_ms(),
        };
        if let Err(error) = atomic_json(&self.checkpoint_path(&checkpoint_id), &checkpoint) {
            let _ = delete_ref_expected(worktree, &snapshot_ref, &capture.snapshot_commit);
            let _ = delete_ref_expected(worktree, &base_ref, &capture.facts.head);
            self.persist_receipt(
                &mut receipt,
                OperationState::RolledBack,
                "checkpoint_persist_rollback",
                Some(format!("{error:#}")),
            )?;
            return Ok(receipt);
        }
        receipt.pre = Some(capture.facts.clone());
        receipt.post = Some(capture.facts);
        receipt.safety_refs = vec![base_ref, snapshot_ref];
        let provenance_head = receipt.post.as_ref().map(|facts| facts.head.clone());
        self.link_task_provenance(
            &mut receipt,
            provenance_head.as_deref(),
            checkpoint.session_id.as_deref(),
        );
        self.persist_receipt(&mut receipt, OperationState::Succeeded, "succeeded", None)?;
        self.persist_idempotency(&request.request_id, &fingerprint, &operation_id)?;
        Ok(receipt)
    }

    pub fn fork_checkpoint(&self, request: MaterializeCheckpoint) -> Result<OperationReceipt> {
        self.materialize_checkpoint(request, OperationKind::ForkCheckpoint)
    }

    pub fn restore_worktree(&self, request: MaterializeCheckpoint) -> Result<OperationReceipt> {
        self.materialize_checkpoint(request, OperationKind::RestoreWorktree)
    }

    fn materialize_checkpoint(
        &self,
        request: MaterializeCheckpoint,
        kind: OperationKind,
    ) -> Result<OperationReceipt> {
        validate_request_id(&request.request_id)?;
        let fingerprint = fingerprint(&(
            &kind,
            &request.checkpoint_id,
            &request.new_branch,
            &request.task_id,
        ))?;
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let checkpoint = self.inspect_checkpoint(&request.checkpoint_id)?;
        if checkpoint.repo_id != self.repo_id {
            bail!("checkpoint belongs to another repository");
        }
        let create_request_id = format!("{}-materialize", request.request_id);
        let mut receipt = self.create_worktree(CreateWorktree {
            branch: request.new_branch,
            base_ref: Some(checkpoint.snapshot_ref),
            task_id: request.task_id,
            creator_session: request.creator_session,
            request_id: create_request_id,
            ..Default::default()
        })?;
        // The materialization is one durable operation to clients even though
        // it deliberately reuses the single managed-create transaction.
        receipt.kind = kind;
        receipt.checkpoint_id = Some(request.checkpoint_id);
        receipt.request_id = request.request_id;
        receipt.request_fingerprint = fingerprint.clone();
        atomic_json(&self.operation_path(&receipt.operation_id), &receipt)?;
        self.persist_idempotency(&receipt.request_id, &fingerprint, &receipt.operation_id)?;
        Ok(receipt)
    }

    pub fn rewind_worktree(&self, request: RewindWorktree) -> Result<OperationReceipt> {
        validate_request_id(&request.request_id)?;
        if request.authority.is_none() {
            bail!("rewind requires HumanDevice or delegated-agent confirmation");
        }
        if !request.active_sessions.is_empty() {
            bail!(
                "worktree has active sessions: {}",
                request.active_sessions.join(", ")
            );
        }
        let fingerprint = fingerprint(&(
            "rewind_worktree",
            &request.worktree_id,
            &request.checkpoint_id,
            request.mode == RewindMode::SnapshotThenRewind,
        ))?;
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let _lock = self.lock()?;
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let managed = self.resolve_managed(&request.worktree_id)?;
        let checkpoint = self.inspect_checkpoint(&request.checkpoint_id)?;
        if checkpoint.repo_id != self.repo_id {
            bail!("checkpoint belongs to another repository");
        }
        let path = Path::new(&managed.canonical_path);
        let pre = facts(path)?;
        if pre.status.conflicted > 0 {
            bail!("conflicted worktree cannot be rewound");
        }
        if !pre.status.is_clean() && request.mode == RewindMode::RequireClean {
            bail!("dirty worktree requires snapshot_then_rewind mode");
        }
        if pre.status.ignored > 0 {
            bail!("ignored files block destructive rewind");
        }
        let operation_id = new_id("op");
        let mut receipt = self.new_receipt(
            operation_id.clone(),
            OperationKind::RewindWorktree,
            request.request_id.clone(),
            fingerprint.clone(),
            managed.task_id.clone(),
        );
        receipt.worktree_id = Some(request.worktree_id);
        receipt.checkpoint_id = Some(request.checkpoint_id);
        receipt.pre = Some(pre.clone());
        self.persist_receipt(
            &mut receipt,
            OperationState::Running,
            "pre_state_capture",
            None,
        )?;
        self.persist_idempotency(&request.request_id, &fingerprint, &operation_id)?;
        let capture = match self.capture(path, &operation_id) {
            Ok(capture) => capture,
            Err(error) => {
                self.persist_receipt(
                    &mut receipt,
                    OperationState::Failed,
                    "pre_state_capture_failed",
                    Some(format!("{error:#}")),
                )?;
                return Ok(receipt);
            }
        };
        let pre_ref = format!("refs/team-machine/restore/{operation_id}/pre-head");
        update_ref_absent(path, &pre_ref, &pre.head)?;
        let pre_tree_ref = format!(
            "refs/team-machine/safety/{}/{operation_id}/pre-tree",
            self.repo_id
        );
        update_ref_absent(path, &pre_tree_ref, &capture.snapshot_commit)?;
        receipt.safety_refs.push(pre_ref.clone());
        receipt.safety_refs.push(pre_tree_ref.clone());
        self.persist_receipt(
            &mut receipt,
            OperationState::Running,
            "rewind_safety_refs_created",
            None,
        )?;
        let branch = pre.branch.as_deref().ok_or_else(|| {
            anyhow::anyhow!("detached managed worktree cannot be rewound in phase 1")
        })?;
        if branch != managed.branch {
            bail!("managed branch identity changed; refusing rewind");
        }
        let target = git_path(path, &["rev-parse", "--verify", &checkpoint.snapshot_ref])?;
        let branch_ref = format!("refs/heads/{branch}");
        git_checked(path, &["update-ref", &branch_ref, &target, &pre.head], None)?;
        let checkout = if pre.status.is_clean() {
            git_checked(path, &["checkout", "--detach", &target], None)
                .and_then(|_| git_checked(path, &["checkout", branch], None))
        } else {
            git_checked(path, &["checkout", "--force", "--detach", &target], None)
                .and_then(|_| git_checked(path, &["clean", "-fd"], None))
                .and_then(|_| git_checked(path, &["checkout", branch], None))
        };
        if let Err(error) = checkout {
            let branch_rolled_back =
                git_checked(path, &["update-ref", &branch_ref, &pre.head, &target], None).is_ok();
            let checkout_rolled_back = branch_rolled_back
                && git_checked(path, &["checkout", "--detach", &pre.head], None).is_ok()
                && git_checked(path, &["checkout", branch], None).is_ok()
                && restore_capture_files(path, &capture).is_ok();
            let state = if checkout_rolled_back {
                receipt.warnings.push(
                    "pre-operation file bytes were restored; original staged/unstaged layers are recorded in the capture manifest"
                        .to_string(),
                );
                OperationState::RolledBack
            } else {
                OperationState::NeedsRecovery
            };
            let recovery = Some(format!(
                "restore HEAD from {pre_ref} and files from {pre_tree_ref} after checkout failure: {error:#}"
            ));
            receipt.recovery_instructions = recovery.clone();
            self.persist_receipt(&mut receipt, state, "rewind_checkout_rollback", recovery)?;
            return Ok(receipt);
        }
        let post = facts(path)?;
        if post.head != target || !post.status.is_clean() {
            let recovery = Some(format!("unexpected post-state; restore from {pre_ref}"));
            receipt.recovery_instructions = recovery.clone();
            self.persist_receipt(
                &mut receipt,
                OperationState::NeedsRecovery,
                "rewind_postcondition_failed",
                recovery,
            )?;
            return Ok(receipt);
        }
        receipt.post = Some(post);
        self.persist_receipt(&mut receipt, OperationState::Succeeded, "succeeded", None)?;
        self.persist_idempotency(&request.request_id, &fingerprint, &operation_id)?;
        Ok(receipt)
    }

    pub fn archive_worktree(&self, request: ArchiveWorktree) -> Result<OperationReceipt> {
        validate_request_id(&request.request_id)?;
        if request.authority.is_none() {
            bail!("archive requires HumanDevice or delegated-agent confirmation");
        }
        if !request.active_sessions.is_empty() {
            bail!(
                "worktree has active sessions: {}",
                request.active_sessions.join(", ")
            );
        }
        let fingerprint = fingerprint(&("archive_worktree", &request.worktree_id))?;
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let initial = self.resolve_managed(&request.worktree_id)?;
        let evidence = crate::worktree_lifecycle::prepare_archive_release(self, &initial)?;
        let _lock = self.lock()?;
        if let Some(receipt) = self.idempotent_receipt(&request.request_id, &fingerprint)? {
            return Ok(receipt);
        }
        let mut managed = self.resolve_managed(&request.worktree_id)?;
        let path = PathBuf::from(&managed.canonical_path);
        self.revalidate_owned_path(&path, &managed)?;
        let pre = facts(&path)?;
        if pre.status.conflicted > 0 {
            bail!("conflicted content blocks archive");
        }
        let operation_id = new_id("op");
        let mut receipt = self.new_receipt(
            operation_id.clone(),
            OperationKind::ArchiveWorktree,
            request.request_id.clone(),
            fingerprint.clone(),
            managed.task_id.clone(),
        );
        receipt.worktree_id = Some(request.worktree_id.clone());
        receipt.pre = Some(pre);
        self.persist_receipt(
            &mut receipt,
            OperationState::Running,
            "archive_capture",
            None,
        )?;
        self.persist_idempotency(&request.request_id, &fingerprint, &operation_id)?;
        let capture = match self.capture_index(&path, &operation_id, false) {
            Ok(capture) => capture,
            Err(error) => {
                self.persist_receipt(
                    &mut receipt,
                    OperationState::Failed,
                    "archive_capture_failed",
                    Some(format!("{error:#}")),
                )?;
                return Ok(receipt);
            }
        };
        let safety_ref = format!(
            "refs/team-machine/safety/{}/{operation_id}/pre-tree",
            self.repo_id
        );
        update_ref_absent(&path, &safety_ref, &capture.snapshot_commit)?;
        receipt.safety_refs.push(safety_ref.clone());
        self.persist_receipt(
            &mut receipt,
            OperationState::Running,
            "archive_safety_ref_created",
            None,
        )?;
        managed.safety_refs.push(safety_ref);
        let release = crate::worktree_lifecycle::archive_release_locked(self, &managed, &evidence)?;
        if release.action == crate::worktree_lifecycle::ReleaseAction::Kept {
            self.persist_receipt(
                &mut receipt,
                OperationState::Failed,
                "archive_kept",
                Some(release.detail),
            )?;
            return Ok(receipt);
        }
        receipt.recovery_instructions = Some(release.detail);
        self.persist_receipt(&mut receipt, OperationState::Succeeded, "succeeded", None)?;
        self.persist_idempotency(&request.request_id, &fingerprint, &operation_id)?;
        Ok(receipt)
    }

    /// Running records are never guessed successful after restart. The durable
    /// Git facts and safety refs remain available for explicit repair.
    pub fn reconcile_interrupted(&self) -> Result<Vec<OperationReceipt>> {
        let _lock = self.lock()?;
        let mut reconciled = Vec::new();
        for entry in fs::read_dir(self.store.join("operations"))? {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let mut receipt: OperationReceipt = read_json(&path)?;
            if matches!(
                receipt.state,
                OperationState::Planned | OperationState::Running
            ) {
                receipt.state = OperationState::NeedsRecovery;
                receipt.updated_at_ms = now_ms();
                receipt.recovery_instructions = Some(
                    "daemon restarted during mutation; inspect recorded Git facts and safety refs"
                        .to_string(),
                );
                atomic_json(&path, &receipt)?;
                reconciled.push(receipt);
            }
        }
        Ok(reconciled)
    }

    fn capture(&self, worktree: &Path, operation_id: &str) -> Result<StateCapture> {
        self.capture_index(worktree, operation_id, true)
    }

    fn capture_index(
        &self,
        worktree: &Path,
        operation_id: &str,
        include_untracked: bool,
    ) -> Result<StateCapture> {
        let facts = facts(worktree)?;
        if facts.status.conflicted > 0 {
            bail!("unmerged worktree cannot claim a lossless capture");
        }
        let temp = TemporaryGitIndex::create("git-operation")?;
        let index = temp.index_path();
        crate::recovery::initialize_capture_index(worktree, &index)?;
        git_checked(
            worktree,
            &["add", if include_untracked { "-A" } else { "-u" }],
            Some(&index),
        )?;
        let snapshot_tree = git_path_index(worktree, &["write-tree"], &index)?;
        let message = format!("team-machine checkpoint {operation_id}");
        let snapshot_commit = git_path(
            worktree,
            &[
                "commit-tree",
                &snapshot_tree,
                "-p",
                &facts.head,
                "-m",
                &message,
            ],
        )?;
        Ok(StateCapture {
            repo_id: self.repo_id.clone(),
            facts,
            snapshot_commit,
            snapshot_tree,
            captured_at_ms: now_ms(),
        })
    }

    fn resolve_managed(&self, worktree_id: &str) -> Result<ManagedWorktree> {
        let managed = self.inspect_worktree(worktree_id)?;
        if managed.repo_id != self.repo_id
            || managed.project_id != self.project.project_id
            || managed.machine_id != self.machine_id
        {
            bail!("managed worktree identity does not match this repository owner");
        }
        if managed.lifecycle != ManagedLifecycle::Active {
            bail!("managed worktree is not active");
        }
        self.revalidate_owned_path(Path::new(&managed.canonical_path), &managed)?;
        Ok(managed)
    }

    fn revalidate_owned_path(&self, path: &Path, managed: &ManagedWorktree) -> Result<()> {
        let canonical = canonical_existing(path)?;
        let jail = canonical_existing(&self.jail_for_managed(managed)?)?;
        ensure_within(&canonical, &jail)?;
        if canonical == self.repo_root || canonical == jail {
            bail!("primary or jail root is never a managed mutation target");
        }
        let listed = worktree_paths(&self.repo_root)?;
        if !listed.iter().any(|candidate| candidate == &canonical) {
            bail!("managed path is not registered by Git");
        }
        Ok(())
    }

    fn verify_created_worktree(
        &self,
        path: &Path,
        branch: &str,
        base: &str,
        detach: bool,
        jail: &Path,
        status_timeout: Duration,
    ) -> Result<GitFacts> {
        self.revalidate_created_path(path, jail)?;
        let result = facts_within(path, status_timeout)?;
        if result.head != base {
            bail!("created worktree does not match requested base");
        }
        if detach {
            if result.branch.is_some() {
                bail!("detached worktree checked out a branch");
            }
        } else if result.branch.as_deref() != Some(branch) {
            bail!("created worktree does not match requested branch/base");
        }
        Ok(result)
    }

    fn primary_checkout(&self) -> PathBuf {
        worktree_paths(&self.repo_root)
            .ok()
            .and_then(|paths| paths.into_iter().next())
            .unwrap_or_else(|| self.repo_root.clone())
    }

    /// git creation has been verified. hydration copies ignored files and does
    /// not mutate shared git or ledger state, so it runs without the repository
    /// lock. publishing the ledger, and rolling the tree back, take the lock
    /// again and reload the record so an attach during the copy survives.
    fn publish_created_worktree(
        &self,
        mut repo_lock: RepoLock,
        no_hydrate: bool,
        canonical: &Path,
        facts: GitFacts,
        slug: String,
        operation_id: &str,
    ) -> Result<OperationReceipt> {
        let hydrated = if no_hydrate {
            // no hydration still leaves the checkout's tracked mise config; trust it
            // when it matches the trusted donor, so plain shells and detached windows run.
            Ok(PreparedHydration {
                warnings: crate::worktree_hydrate::trust_matching_mise_config(
                    &self.primary_checkout(),
                    canonical,
                )
                .into_iter()
                .collect(),
                ..PreparedHydration::default()
            })
        } else {
            let donor = self.primary_checkout();
            drop(repo_lock);
            crate::worktree_lifecycle::phase("hydrating ignored paths into the checkout");
            eprintln!(
                "worktree: hydrating ignored paths into {} (copy-on-write; large checkouts can take a minute)...",
                canonical.display()
            );
            let hydrated = hydrate_ignored(
                &donor,
                canonical,
                crate::worktree_hydrate::HydrationPhase::Creation,
            );
            repo_lock = self.lock().with_context(|| {
                format!(
                    "hydration of {} finished, but its ledger was not published; the checkout exists and is not marked ready",
                    canonical.display()
                )
            })?;
            hydrated
        };
        let _repo_lock = repo_lock;
        let mut receipt = self.inspect_operation(operation_id)?;
        let worktree_id = receipt
            .worktree_id
            .clone()
            .context("create receipt missing worktree id")?;
        let mut managed = self.inspect_worktree(&worktree_id)?;
        // a concurrent attach or retirement landed while the copy ran. writing
        // the pre-copy record would drop that owner or undo the retirement.
        if managed.creation_operation != operation_id
            || managed.lifecycle != ManagedLifecycle::Planned
        {
            self.persist_receipt(
                &mut receipt,
                OperationState::NeedsRecovery,
                "create_publish_conflict",
                Some(format!(
                    "worktree {worktree_id} changed before its ledger could be published (lifecycle {:?}); kept the existing record",
                    managed.lifecycle
                )),
            )?;
            return Ok(receipt);
        }
        let hydrated = match hydrated {
            Ok(hydrated) => hydrated,
            Err(error) => {
                let detail = format!("{error:#}");
                self.rollback_created_worktree(
                    canonical,
                    &mut managed,
                    &mut receipt,
                    detail.clone(),
                    format!(
                        "hydration and owned cleanup failed; inspect {}: {detail}",
                        canonical.display()
                    ),
                )?;
                return Ok(receipt);
            }
        };
        let jail = self.jail_for_managed(&managed)?;
        if let Err(error) = self.revalidate_created_path(canonical, &jail) {
            self.rollback_created_worktree(
                canonical,
                &mut managed,
                &mut receipt,
                format!("post-create verification failed: {error:#}"),
                format!(
                    "verification and owned cleanup failed; inspect {}: {error:#}",
                    canonical.display()
                ),
            )?;
            return Ok(receipt);
        }
        managed.canonical_path = canonical.to_string_lossy().into_owned();
        managed.git_dir = facts.git_dir.clone();
        managed.lifecycle = ManagedLifecycle::Active;
        managed.updated_at_ms = now_ms();
        managed.pending_setup =
            (!hydrated.setup.is_empty() || hydrated.deferred).then_some(PendingSetup {
                slug,
                commands: hydrated.setup,
                cache_misses: hydrated.cache_misses,
                hydrate_remaining: hydrated.deferred,
            });
        atomic_json(&self.worktree_path(&worktree_id), &managed)?;
        crate::worktrees::invalidate_worktree_list_cache(&self.repo_root);
        receipt.warnings.extend(hydrated.warnings);
        receipt.post = Some(facts);
        self.link_task_provenance(&mut receipt, None, managed.creator_session.as_deref());
        let state = if managed.pending_setup.is_some() {
            OperationState::Running
        } else {
            OperationState::Succeeded
        };
        self.persist_receipt(&mut receipt, state, "created", None)?;
        self.persist_idempotency(
            &receipt.request_id,
            &receipt.request_fingerprint,
            operation_id,
        )?;
        Ok(receipt)
    }

    /// Remove a just-created worktree after a post-create failure (bad verify
    /// or failed hydration) so a retry starts clean instead of hitting
    /// "branch already exists". Rolls the managed record to Archived when the
    /// owned cleanup works, NeedsRecovery when it does not.
    fn rollback_created_worktree(
        &self,
        dir: &Path,
        managed: &mut ManagedWorktree,
        receipt: &mut OperationReceipt,
        rolled_back_detail: String,
        needs_recovery_detail: String,
    ) -> Result<()> {
        let jail = self.jail_for_managed(managed)?;
        self.revalidate_created_path(dir, &jail)?;
        let cleanup = crate::worktree_lifecycle::retire_created_worktree_locked(
            self,
            managed,
            &receipt.operation_id,
        );
        let (state, recovery) = match cleanup {
            Ok(destination) => {
                *managed = self.inspect_worktree(&managed.managed_worktree_id)?;
                let _ = git_output_owned(&self.repo_root, &["worktree", "prune"], None);
                crate::worktrees::invalidate_worktree_list_cache(&self.repo_root);
                (
                    OperationState::RolledBack,
                    Some(format!(
                        "{rolled_back_detail}; files retained at {}",
                        destination.join("tree").display()
                    )),
                )
            }
            Err(error) => {
                // never replace a pending receipt after an uncertain rename.
                *managed = self.inspect_worktree(&managed.managed_worktree_id)?;
                if managed.lifecycle != ManagedLifecycle::ArchivePending {
                    managed.lifecycle = ManagedLifecycle::NeedsRecovery;
                    managed.updated_at_ms = now_ms();
                    self.persist_managed(managed)?;
                }
                (
                    OperationState::NeedsRecovery,
                    Some(format!("{needs_recovery_detail}: {error:#}")),
                )
            }
        };
        self.persist_receipt(receipt, state, "create_rolled_back", recovery)?;
        Ok(())
    }

    fn revalidate_created_path(&self, path: &Path, jail: &Path) -> Result<()> {
        let canonical = canonical_existing(path)?;
        let jail = canonical_existing(jail)?;
        ensure_within(&canonical, &jail)?;
        let listed = worktree_paths(&self.repo_root)?;
        if !listed.iter().any(|candidate| candidate == &canonical) {
            bail!("created worktree is absent from Git inventory");
        }
        Ok(())
    }

    fn worktree_jail(&self) -> Result<PathBuf> {
        crate::worktree_lifecycle::managed_worktree_root()
    }

    fn jail_for_request(&self, explicit: Option<&Path>) -> Result<PathBuf> {
        match explicit {
            Some(root) => crate::worktree_lifecycle::validate_managed_root(root),
            None => self.worktree_jail(),
        }
    }

    fn jail_for_managed(&self, managed: &ManagedWorktree) -> Result<PathBuf> {
        match managed.managed_root.as_deref() {
            Some(root) => crate::worktree_lifecycle::validate_managed_root(Path::new(root)),
            None => self.worktree_jail(),
        }
    }

    #[track_caller]
    pub(crate) fn lock(&self) -> Result<RepoLock> {
        RepoLock::acquire(&self.lock_path())
    }

    pub(crate) fn try_lock(&self) -> Result<Option<crate::disk_cache::MaintenanceLock>> {
        crate::disk_cache::MaintenanceLock::try_acquire(&self.lock_path())
    }

    /// the ownership of one worktree's retirement from its pending receipt to
    /// its recorded finish. the finalizer works outside the repository lock, so
    /// a resume or drain that holds that lock must find this fence free before
    /// it may treat the pending record as interrupted. a dead owner's flock
    /// frees itself, which is what lets a crashed retirement resume.
    pub(crate) fn try_retirement_fence(
        &self,
        worktree_id: &str,
    ) -> Result<Option<crate::disk_cache::MaintenanceLock>> {
        crate::disk_cache::MaintenanceLock::try_acquire(
            &self
                .store
                .join("locks")
                .join(format!("{}.retire-{worktree_id}.lock", self.repo_id)),
        )
    }

    pub(crate) fn try_setup_lock(
        &self,
        worktree_id: &str,
    ) -> Result<Option<crate::disk_cache::MaintenanceLock>> {
        crate::disk_cache::MaintenanceLock::try_acquire(&self.setup_lock_path(worktree_id))
    }

    fn setup_lock_path(&self, worktree_id: &str) -> PathBuf {
        self.store
            .join("locks")
            .join(format!("{worktree_id}-setup.lock"))
    }

    fn lock_path(&self) -> PathBuf {
        self.store
            .join("locks")
            .join(format!("{}.lock", self.repo_id))
    }

    fn operation_path(&self, id: &str) -> PathBuf {
        self.store.join("operations").join(format!("{id}.json"))
    }

    fn worktree_path(&self, id: &str) -> PathBuf {
        self.store.join("worktrees").join(format!("{id}.json"))
    }

    fn checkpoint_path(&self, id: &str) -> PathBuf {
        self.store.join("checkpoints").join(format!("{id}.json"))
    }

    fn idempotency_path(&self, request_id: &str) -> PathBuf {
        let actor = digest(self.actor.as_bytes());
        self.store
            .join("idempotency")
            .join(&actor[..24])
            .join(format!("{}.json", digest(request_id.as_bytes())))
    }

    fn idempotent_receipt(
        &self,
        request_id: &str,
        expected_fingerprint: &str,
    ) -> Result<Option<OperationReceipt>> {
        let path = self.idempotency_path(request_id);
        if !path.exists() {
            return Ok(None);
        }
        let row: IdempotencyRow = read_json(&path)?;
        if row.request_id != request_id || row.fingerprint != expected_fingerprint {
            bail!("request id was already used with a different payload");
        }
        Ok(Some(self.inspect_operation(&row.operation_id)?))
    }

    fn persist_idempotency(
        &self,
        request_id: &str,
        fingerprint: &str,
        operation_id: &str,
    ) -> Result<()> {
        atomic_json(
            &self.idempotency_path(request_id),
            &IdempotencyRow {
                request_id: request_id.to_string(),
                fingerprint: fingerprint.to_string(),
                operation_id: operation_id.to_string(),
            },
        )
    }

    fn new_receipt(
        &self,
        operation_id: String,
        kind: OperationKind,
        request_id: String,
        request_fingerprint: String,
        task_id: Option<String>,
    ) -> OperationReceipt {
        let now = now_ms();
        OperationReceipt {
            operation_id,
            kind,
            state: OperationState::Planned,
            request_fingerprint,
            request_id,
            actor: self.actor.clone(),
            machine_id: self.machine_id.clone(),
            project_id: self.project.project_id.clone(),
            worktree_id: None,
            checkpoint_id: None,
            task_id,
            pre: None,
            post: None,
            safety_refs: Vec::new(),
            warnings: Vec::new(),
            audit_sequence: 0,
            recovery_instructions: None,
            created_at_ms: now,
            updated_at_ms: now,
        }
    }

    fn persist_receipt(
        &self,
        receipt: &mut OperationReceipt,
        state: OperationState,
        event: &str,
        detail: Option<String>,
    ) -> Result<()> {
        receipt.state = state;
        receipt.updated_at_ms = now_ms();
        if detail.is_some() {
            receipt.recovery_instructions = detail.clone();
        }
        receipt.audit_sequence = append_audit(
            &self.store.join("audit.jsonl"),
            &AuditEvent {
                sequence: 0,
                timestamp_ms: receipt.updated_at_ms,
                operation_id: receipt.operation_id.clone(),
                request_id: receipt.request_id.clone(),
                actor: self.actor.clone(),
                machine_id: self.machine_id.clone(),
                project_id: self.project.project_id.clone(),
                worktree_id: receipt.worktree_id.clone(),
                task_id: receipt.task_id.clone(),
                event: event.to_string(),
                state,
                pre_head: receipt.pre.as_ref().map(|facts| facts.head.clone()),
                post_head: receipt.post.as_ref().map(|facts| facts.head.clone()),
                refs: receipt.safety_refs.clone(),
                detail,
            },
        )?;
        atomic_json(&self.operation_path(&receipt.operation_id), receipt)
    }

    fn link_task_provenance(
        &self,
        receipt: &mut OperationReceipt,
        commit: Option<&str>,
        session: Option<&str>,
    ) {
        let Some(task_id) = receipt.task_id.as_deref() else {
            return;
        };
        if let Some(session) = session
            && let Err(error) = crate::tasks::link_session(&self.repo_root, task_id, session)
        {
            receipt.warnings.push(format!(
                "could not link session provenance to task {task_id}: {error:#}"
            ));
        }
        if let Some(commit) = commit
            && let Err(error) = crate::tasks::link_commit(&self.repo_root, task_id, commit)
        {
            receipt.warnings.push(format!(
                "could not link commit provenance to task {task_id}: {error:#}"
            ));
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct IdempotencyRow {
    request_id: String,
    fingerprint: String,
    operation_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct AuditEvent {
    sequence: u64,
    timestamp_ms: u64,
    operation_id: String,
    request_id: String,
    actor: String,
    machine_id: String,
    project_id: String,
    worktree_id: Option<String>,
    task_id: Option<String>,
    event: String,
    state: OperationState,
    pre_head: Option<String>,
    post_head: Option<String>,
    refs: Vec<String>,
    detail: Option<String>,
}

pub(crate) struct RepoLock {
    file: File,
    path: PathBuf,
    holder: LockHolder,
    held_since: Instant,
}

/// what the exclusive holder writes into the lock file so a waiter can say who
/// it is queued behind and what that holder is doing. flock reports no holder,
/// and lsof only lists openers.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LockHolder {
    pid: u32,
    /// the call site that took the lock (file:line).
    operation: String,
    started_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<String>,
}

/// a hold longer than this is logged when it ends, naming the call site, so
/// the paths that queue worktree removal behind them show up in the daemon log.
const SLOW_LOCK_HOLD: Duration = Duration::from_secs(5);

/// longest a releasing holder waits for a queued waiter to take the lock.
const WAITER_YIELD: Duration = Duration::from_millis(250);

/// a waiter holds this file's exclusive lock while it waits for the main lock,
/// so a releasing holder can see that someone is queued.
fn queue_path(path: &Path) -> PathBuf {
    let mut queue = path.as_os_str().to_owned();
    queue.push(".queue");
    PathBuf::from(queue)
}

/// a loop that takes and releases the lock per item re-takes it within
/// microseconds, so a poller never lands in the gap and starves for minutes.
/// after unlocking, a holder waits here until the queued waiter has the lock
/// (it drops the queue lock on acquiring), or the cap passes.
fn yield_to_waiter(path: &Path) {
    let Ok(queue) = File::open(queue_path(path)) else {
        return;
    };
    let start = Instant::now();
    while start.elapsed() < WAITER_YIELD {
        // SAFETY: flock only observes the valid descriptor owned by `queue`.
        let rc = unsafe { libc::flock(queue.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
        if rc == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// the recorded holder of `path`, when its process is still alive. a record
/// left by a crashed holder is ignored: its flock died with it.
fn recorded_lock_holder(path: &Path) -> Option<String> {
    live_lock_holder(path).map(|holder| {
        format!(
            "held by pid {} in {} for {}s",
            holder.pid,
            holder.operation,
            now_ms().saturating_sub(holder.started_ms) / 1000
        )
    })
}

fn live_lock_holder(path: &Path) -> Option<LockHolder> {
    let holder: LockHolder = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    // SAFETY: signal 0 only probes for the process.
    let alive = unsafe { libc::kill(holder.pid as libc::pid_t, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    alive.then_some(holder)
}

/// Whether this tree's setup lock is held. `Free` includes a missing lock and
/// a probe that took the flock itself. `Held { pid: None }` means the flock
/// is busy and the recorded pid is missing or dead, so the caller cannot
/// tell which process owns the copy. `Unknown` preserves lookup and probe
/// failures; these must never be treated as evidence of a free setup lock.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SetupLockState {
    Unknown,
    Free,
    Held { pid: Option<u32> },
}

pub(crate) fn setup_lock_state(tree: &Path) -> SetupLockState {
    let Ok(common) = git_path(
        tree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) else {
        return SetupLockState::Unknown;
    };
    let common = PathBuf::from(common);
    let Ok(records) = read_managed_dir(&common.join("team-machine/git-operations/worktrees"))
    else {
        return SetupLockState::Unknown;
    };
    let canonical = fs::canonicalize(tree).unwrap_or_else(|_| tree.to_path_buf());
    let mut parents = std::collections::HashMap::new();
    let Some(managed) = records
        .into_iter()
        .filter(|managed| canonical_record_path(&managed.canonical_path, &mut parents) == canonical)
        .reduce(|current, candidate| {
            if prefer_managed_record(&candidate, &current) {
                candidate
            } else {
                current
            }
        })
    else {
        return SetupLockState::Free;
    };
    let lock = common.join(format!(
        "team-machine/git-operations/locks/{}-setup.lock",
        managed.managed_worktree_id
    ));
    probe_setup_lock(&lock)
}

fn probe_setup_lock(path: &Path) -> SetupLockState {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return SetupLockState::Free,
        Err(_) => return SetupLockState::Unknown,
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return SetupLockState::Unknown;
    }
    // SAFETY: flock only observes the descriptor this function owns, and the
    // unlock runs before that descriptor closes. the probe never writes.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        return SetupLockState::Free;
    }
    if std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock {
        return SetupLockState::Unknown;
    }
    SetupLockState::Held {
        pid: live_lock_holder(path).map(|holder| holder.pid),
    }
}

#[derive(Default)]
struct PreparedHydration {
    setup: Vec<String>,
    cache_misses: Vec<String>,
    warnings: Vec<String>,
    deferred: bool,
}

fn hydrate_ignored(
    donor: &Path,
    canonical: &Path,
    phase: crate::worktree_hydrate::HydrationPhase,
) -> Result<PreparedHydration> {
    let result = match phase {
        crate::worktree_hydrate::HydrationPhase::Creation => {
            crate::worktree_hydrate::hydrate_for_creation(donor, canonical)
        }
        crate::worktree_hydrate::HydrationPhase::Roots => {
            crate::worktree_hydrate::hydrate_roots(donor, canonical)
        }
        crate::worktree_hydrate::HydrationPhase::Remaining => {
            crate::worktree_hydrate::hydrate_remaining(donor, canonical)
        }
    };
    let report = match result {
        Ok(report) => report,
        Err(error) => bail!("hydration failed: {error:#}"),
    };
    if report.cloned.is_empty() && !report.failed.is_empty() {
        bail!(
            "hydration failed: every hydrated path failed ({}); {}",
            report.failed.join(", "),
            report.warnings.first().cloned().unwrap_or_default()
        );
    }
    eprintln!(
        "worktree: hydration done ({} cloned, {} skipped)",
        report.cloned.len(),
        report.skipped.len()
    );
    let mut warnings = report.warnings;
    warnings.extend(crate::worktree_hydrate::trust_matching_mise_config(
        donor, canonical,
    ));
    if !report.shared_tracked.is_empty() {
        warnings.push(format!(
            "shared {} tracked files ({} MiB) with the donor checkout",
            report.shared_tracked.len(),
            report.shared_tracked_bytes >> 20
        ));
    }
    if !report.cloned.is_empty() {
        warnings.push(format!("hydrated {}", report.cloned.join(", ")));
    }
    let setup = if matches!(phase, crate::worktree_hydrate::HydrationPhase::Creation) {
        crate::config::Config::load_for_worktree_setup(canonical)
            .with_context(|| format!("load worktree setup config for {}", canonical.display()))?
            .worktree
            .setup
    } else {
        Vec::new()
    };
    Ok(PreparedHydration {
        setup,
        cache_misses: report.cache_misses,
        warnings,
        deferred: report.deferred,
    })
}

/// who has the lock file open. flock on macOS does not report a holder pid, so
/// the openers are the evidence: one of them holds the exclusive lock.
fn describe_lock_holders(path: &Path) -> String {
    let mut command = Command::new("lsof");
    command
        .args(["-nP", "-F", "p", "--"])
        .arg(path)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output =
        match crate::session_resources::run_command_with_timeout(command, Duration::from_secs(2)) {
            Ok(output) => output,
            Err(error) => {
                return format!(
                    "could not list processes with {} open: {error:#}",
                    path.display()
                );
            }
        };
    let status = output.status.code();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !matches!(status, Some(0 | 1)) {
        return format!(
            "could not list processes with {} open: lsof exited {} {}",
            path.display(),
            status
                .map(|code| code.to_string())
                .unwrap_or_else(|| "from a signal".into()),
            stderr
        );
    }
    let mut pids = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some(rest) = line.strip_prefix('p') else {
            continue;
        };
        if let Ok(pid) = rest.trim().parse::<u32>()
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
    }
    if pids.is_empty() {
        let detail = if stderr.is_empty() {
            format!("lsof status {}", status.unwrap_or(-1))
        } else {
            format!("lsof status {}: {stderr}", status.unwrap_or(-1))
        };
        return format!(
            "no process has {} open ({detail}). The holder released it during the wait, or it is not visible to this user; retry the operation",
            path.display()
        );
    }
    let commands = process_command_lines(&pids);
    let waiter = std::process::id();
    let mut lines = vec![format!(
        "processes with {} open (one holds the exclusive lock; this waiter is pid {waiter}):",
        path.display()
    )];
    for pid in pids {
        let command = commands
            .iter()
            .find(|(candidate, _)| *candidate == pid)
            .map(|(_, command)| command.clone())
            .unwrap_or_else(|| {
                crate::session_resources::process_exe_path(pid)
                    .unwrap_or_else(|| "command unavailable".to_string())
            });
        let here = if pid == waiter { " (this process)" } else { "" };
        lines.push(format!("pid {pid}{here} {command}"));
    }
    lines.push("retry when the holder finishes; leave the lock file in place".to_string());
    lines.join("\n")
}

fn process_command_lines(pids: &[u32]) -> Vec<(u32, String)> {
    if pids.is_empty() {
        return Vec::new();
    }
    let listed = pids
        .iter()
        .map(|pid| pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut command = Command::new("ps");
    command
        .args(["-p", &listed, "-o", "pid=,args="])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let Ok(output) =
        crate::session_resources::run_command_with_timeout(command, Duration::from_secs(1))
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split_whitespace();
        let Some(pid) = parts.next().and_then(|pid| pid.parse::<u32>().ok()) else {
            continue;
        };
        let args = parts.collect::<Vec<_>>().join(" ");
        if !args.is_empty() {
            found.push((pid, args));
        }
    }
    found
}

impl RepoLock {
    #[track_caller]
    fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_inner(path, std::panic::Location::caller(), None)
    }

    /// setup joins follow verified owner progress. each new token restarts
    /// the silence timeout so a progressing install can finish. a stalled
    /// holder, an unverifiable owner and a follower error keep the bounded
    /// wait; following never grants ownership.
    #[track_caller]
    fn acquire_following(
        path: &Path,
        follow: &mut dyn FnMut() -> Result<Option<String>>,
    ) -> Result<Self> {
        Self::acquire_inner(path, std::panic::Location::caller(), Some(follow))
    }

    fn acquire_inner(
        path: &Path,
        caller: &'static std::panic::Location<'static>,
        mut follow: Option<&mut dyn FnMut() -> Result<Option<String>>>,
    ) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            // a lock file holds no content and another holder may have it open;
            // truncating it would be a write to someone else's descriptor.
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        let configured = crate::config_engine::worktree_setting(|cfg| cfg.lock_timeout_secs);
        let timeout = Duration::from_secs(configured.map_or(600, |secs| u64::from(secs.get())));
        let following = follow.is_some();
        let acquire_start = Instant::now();
        let mut progress_at = acquire_start;
        let mut last_token: Option<String> = None;
        let mut last_follow: Option<Instant> = None;
        let mut last_beat = Instant::now();
        let mut announced = false;
        // held while queued so a releasing holder yields; dropped on acquiring.
        let mut queue: Option<File> = None;
        loop {
            // SAFETY: flock only observes the valid descriptor owned by `file`.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                drop(queue);
                let holder = LockHolder {
                    pid: std::process::id(),
                    operation: format!("{}:{}", caller.file(), caller.line()),
                    started_ms: now_ms(),
                    generation: Some(new_id("lock")),
                };
                // best effort: the record is evidence, never a precondition.
                // only the exclusive holder writes it, so the empty-file
                // contract for other openers still holds.
                if let Ok(record) = serde_json::to_vec(&holder) {
                    use std::os::unix::fs::FileExt;
                    let _ = file.set_len(0).and_then(|()| file.write_all_at(&record, 0));
                }
                return Ok(Self {
                    file,
                    path: path.to_path_buf(),
                    holder,
                    held_since: Instant::now(),
                });
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::WouldBlock {
                return Err(err).context("lock Git operations ledger");
            }
            if let Some(follow) = follow.as_deref_mut()
                && last_follow.is_none_or(|at| at.elapsed() >= Duration::from_millis(500))
            {
                last_follow = Some(Instant::now());
                // a follower error (a retired tree) aborts even an explicit wait.
                let token = follow()?;
                if following {
                    match token {
                        Some(token) if last_token.as_ref() != Some(&token) => {
                            let first = last_token.is_none();
                            last_token = Some(token.clone());
                            // the first verified observation anchors the wait; only
                            // a later change proves the holder moved forward.
                            if !first {
                                progress_at = Instant::now();
                                eprintln!(
                                    "worktree: setup progressed to {token} ({}s total), extending lock wait for {}",
                                    acquire_start.elapsed().as_secs(),
                                    path.display()
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            // a contention shorter than this is a normal handoff, and the
            // holder's record lands just after its flock, so naming it from
            // the first line needs the short delay.
            if !announced && acquire_start.elapsed() >= Duration::from_millis(250) {
                eprintln!(
                    "worktree: waiting for repository lock {} (timeout {}s) behind {}; called from {}:{}",
                    path.display(),
                    timeout.as_secs(),
                    recorded_lock_holder(path).unwrap_or_else(|| "holder not recorded".to_string()),
                    caller.file(),
                    caller.line()
                );
                announced = true;
                last_beat = Instant::now();
            } else if announced && last_beat.elapsed() >= Duration::from_secs(5) {
                if following {
                    eprintln!(
                        "worktree: still waiting for repository lock {} ({}s total, {}s without progress) at {}:{}: {}",
                        path.display(),
                        acquire_start.elapsed().as_secs(),
                        progress_at.elapsed().as_secs(),
                        caller.file(),
                        caller.line(),
                        recorded_lock_holder(path)
                            .unwrap_or_else(|| "holder not recorded".to_string())
                    );
                } else {
                    eprintln!(
                        "worktree: still waiting for repository lock {} ({}s) at {}:{}: {}",
                        path.display(),
                        acquire_start.elapsed().as_secs(),
                        caller.file(),
                        caller.line(),
                        recorded_lock_holder(path)
                            .unwrap_or_else(|| "holder not recorded".to_string())
                    );
                }
                last_beat = Instant::now();
            }
            if queue.is_none() {
                // best effort: without the queue the waiter polls as before.
                queue = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(queue_path(path))
                    .ok()
                    .filter(|queue| {
                        // SAFETY: flock only observes the valid descriptor owned by `queue`.
                        let rc = unsafe {
                            libc::flock(queue.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB)
                        };
                        rc == 0
                    });
            }
            if progress_at.elapsed() >= timeout {
                let evidence = match recorded_lock_holder(path) {
                    Some(recorded) => format!("{recorded}\n{}", describe_lock_holders(path)),
                    None => describe_lock_holders(path),
                };
                if following {
                    let last = last_token
                        .as_deref()
                        .unwrap_or("no verified setup progress");
                    bail!(
                        "timed out after {}s without setup progress ({}s total) waiting for repository lock {}\nlast verified: {last}\n{evidence}",
                        timeout.as_secs(),
                        acquire_start.elapsed().as_secs(),
                        path.display()
                    );
                }
                bail!(
                    "timed out after {}s waiting for repository lock {}\n{evidence}",
                    timeout.as_secs(),
                    path.display()
                );
            }
            // the holder's release is a gap of microseconds: poll finely.
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Run `git -C <path> <args>` with a wall-clock timeout. A stalled transport
/// or a wedged index lock must fail fast with a clear error, never hang the
/// `tm git worktree` command silently.
/// The ssh transport for git commands no one can answer: never prompt (a
/// passphrase or host-key prompt on the session's terminal stalls until the
/// caller's timeout), give up on an unreachable host quickly, and drop a
/// connection that stops answering mid-transfer. `GIT_SSH_COMMAND` replaces
/// the repository's own ssh command outright, so these options extend it: a
/// checkout that reaches its remote only through a configured deploy key
/// (`core.sshCommand -i <key>`) was refused every task fetch without them.
/// ssh keeps the first value it sees for an option, so they go directly after
/// the program word, ahead of any conflicting `-o` the configured command
/// carries; everything after that word is left untouched.
/// `repo` selects the repository the way the caller's git invocation does
/// (`-C <path>` or `--git-dir=<dir>`).
pub(crate) fn noninteractive_git_ssh(repo: &[&std::ffi::OsStr]) -> String {
    git_ssh_with_options(repo, SshProfile::Noninteractive)
}

/// the bounded option sets that extend a repository's ssh command. the
/// fleet-sync profile is what `fleet-sync-realign.ts` runs on every host: it
/// also refuses connection multiplexing, which a worker pass must not share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SshProfile {
    Noninteractive,
    FleetSync,
}

impl SshProfile {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "fleet-sync" => Some(Self::FleetSync),
            "noninteractive" => Some(Self::Noninteractive),
            _ => None,
        }
    }

    fn options(self) -> &'static str {
        match self {
            Self::Noninteractive => {
                "-o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=10 -o ServerAliveCountMax=3"
            }
            Self::FleetSync => {
                "-o ControlMaster=no -o ControlPath=none -o ConnectTimeout=10 -o ServerAliveInterval=15 -o ServerAliveCountMax=6"
            }
        }
    }
}

/// `tm _git-ssh-command <profile>`: the ssh command for the repository in the
/// current directory, printed for a shell caller. needs no daemon.
pub(crate) fn run_git_ssh_command(profile: &str) -> anyhow::Result<i32> {
    let profile = SshProfile::parse(profile)
        .ok_or_else(|| anyhow::anyhow!("unknown ssh profile {profile:?}"))?;
    println!(
        "{}",
        git_ssh_with_options(&["-C".as_ref(), ".".as_ref()], profile)
    );
    Ok(0)
}

pub(crate) fn git_ssh_with_options(repo: &[&std::ffi::OsStr], profile: SshProfile) -> String {
    let base = (profile == SshProfile::Noninteractive)
        .then(|| std::env::var("GIT_SSH_COMMAND").ok())
        .flatten()
        .filter(|command| !command.trim().is_empty())
        .or_else(|| {
            let output = tm_machine::git::command("git")
                .args(repo)
                .args(["config", "--get", "core.sshCommand"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        })
        .filter(|command| !command.trim().is_empty())
        .unwrap_or_else(|| "ssh".to_string());
    let (head, rest) = base.split_at(program_word_end(&base));
    format!("{head} {}{rest}", profile.options())
}

/// byte offset just past the program word of a shell command line. Words are
/// split the way a shell does (quotes and backslashes keep characters inside
/// one word). Leading `NAME=value` assignments are skipped, and so is an `env`
/// wrapper with its options and their operands (`-i`, `-u NAME`, `-C dir`,
/// `-P path`, `--unset=NAME`, `--`, `NAME=value`), so the program word is the
/// one that finally runs. An `env -S` / `--split-string` operand is itself a
/// command line that env splits, so the program word is found inside it and
/// the offset points at that spot in the original text.
fn program_word_end(command: &str) -> usize {
    program_word_end_in(
        command,
        false,
        &ExpansionEnv::default(),
        &ExpansionEnv::default(),
    )
}

/// the environment an `env -S` string expands `${NAME}` from: env's own
/// starting environment (this process's, as changed by the leading shell
/// assignments and by an outer `env` whose `-i`, `-u` and `NAME=value`
/// precede a nested `env`, inside an `-S` string included). An env's own
/// options never affect its own `-S`.
#[derive(Clone, Default)]
struct ExpansionEnv {
    cleared: bool,
    changes: Vec<(String, Option<String>)>,
}

/// `env_split` lexes `command` as an `env -S` string instead of a shell line:
/// `\_` separates words (or is a space inside double quotes), `\c` ends the
/// string (the word before it ends at the `\c`), `#` at a word start begins a
/// comment, and inside single quotes only `\\` and `\'` are escapes.
/// `base` is the environment this line's `${NAME}` expand from and `inherited`
/// what its first env passes on (the outer env's options before an `-S` string).
fn program_word_end_in(
    command: &str,
    env_split: bool,
    base: &ExpansionEnv,
    inherited: &ExpansionEnv,
) -> usize {
    // next word at or after `at`: (end offset, unquoted text, raw offset of
    // each unquoted byte, raw offset just past the last one); None at the end
    fn word(
        command: &str,
        at: usize,
        env_split: bool,
        base: &ExpansionEnv,
    ) -> Option<(usize, String, Vec<usize>, usize)> {
        let mut start = at;
        loop {
            let trimmed = start + command[start..].len() - command[start..].trim_start().len();
            start = if env_split && command[trimmed..].starts_with("\\_") {
                trimmed + 2
            } else {
                trimmed
            };
            if start == trimmed {
                break;
            }
        }
        if start == command.len()
            || (env_split && command[start..].starts_with('#'))
            || (env_split && command[start..].starts_with("\\c"))
        {
            return None;
        }
        let (mut quote, mut escaped) = (None, None);
        let (mut text, mut raw) = (String::new(), Vec::new());
        let mut text_end = start;
        let mut expanded_to = start;
        for (i, c) in command[start..].char_indices() {
            let i = start + i;
            if i < expanded_to {
                continue;
            }
            if let Some(escape_at) = escaped.take() {
                if env_split {
                    match c {
                        '_' if quote.is_none() => return Some((escape_at, text, raw, text_end)),
                        'c' => return Some((escape_at, text, raw, text_end)),
                        _ => {}
                    }
                }
                let c = match (env_split, c) {
                    (true, '_') => ' ',
                    (true, 'f') => '\x0c',
                    (true, 'n') => '\n',
                    (true, 'r') => '\r',
                    (true, 't') => '\t',
                    (true, 'v') => '\x0b',
                    _ => c,
                };
                text.push(c);
                raw.extend(std::iter::repeat_n(escape_at, c.len_utf8()));
                text_end = i + c.len_utf8();
                continue;
            }
            match (quote, c) {
                // env -S expands `${NAME}` (unset is empty) into the word's
                // text from env's own environment; the expansion is not
                // re-split and maps back to the `$` in the raw text
                (None | Some('"'), '$') if env_split && command[i + 1..].starts_with('{') => {
                    let name_len = command[i + 2..]
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .unwrap_or(0);
                    let name = &command[i + 2..i + 2 + name_len];
                    if name_len > 0
                        && !name.starts_with(|c: char| c.is_ascii_digit())
                        && command[i + 2 + name_len..].starts_with('}')
                    {
                        let value = match base.changes.iter().rev().find(|(set, _)| set == name) {
                            Some((_, value)) => value.clone().unwrap_or_default(),
                            None if base.cleared => String::new(),
                            None => std::env::var_os(name)
                                .map(|v| v.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        };
                        text.push_str(&value);
                        raw.extend(std::iter::repeat_n(i, value.len()));
                        text_end = i + 3 + name_len;
                        expanded_to = text_end;
                    } else {
                        text.push(c);
                        raw.push(i);
                        text_end = i + 1;
                    }
                }
                (None | Some('"'), '\\') => escaped = Some(i),
                (Some('\''), '\\') if env_split => {
                    if matches!(command[i + 1..].chars().next(), Some('\\' | '\'')) {
                        escaped = Some(i);
                    } else {
                        text.push(c);
                        raw.push(i);
                        text_end = i + 1;
                    }
                }
                (Some(open), _) if c == open => quote = None,
                (None, '\'' | '"') => quote = Some(c),
                (None, _) if c.is_whitespace() => return Some((i, text, raw, text_end)),
                _ => {
                    text.push(c);
                    raw.extend(std::iter::repeat_n(i, c.len_utf8()));
                    text_end = i + c.len_utf8();
                }
            }
        }
        Some((command.len(), text, raw, text_end))
    }
    let is_assignment = |text: &str| {
        text.split_once('=').is_some_and(|(name, _)| {
            name.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    // `env` options that consume an operand; the rest are bare flags
    // --default-signal, --block-signal and --ignore-signal take only an
    // attached optional =SIG, so they never consume the next word
    const ENV_OPERAND_FLAGS: [char; 5] = ['u', 'C', 'P', 'S', 'a'];
    const ENV_OPERAND_LONG: [&str; 4] = ["--unset", "--chdir", "--argv0", "--split-string"];
    let mut at = 0;
    let mut end = 0;
    let mut in_env = false;
    let mut options_done = false;
    // `scope` expands this env's `-S`; `pending` is what its program inherits
    let mut scope = inherited.clone();
    let mut pending = inherited.clone();
    while let Some((word_end, text, raw, text_end)) = word(command, at, env_split, base) {
        end = word_end;
        at = word_end;
        if is_assignment(&text) {
            let (name, value) = text.split_once('=').unwrap_or_default();
            pending
                .changes
                .push((name.to_string(), Some(value.to_string())));
            continue;
        }
        let is_env = text.rsplit('/').next() == Some("env");
        if !in_env {
            if !is_env {
                return end;
            }
            in_env = true;
            scope = pending.clone();
            continue;
        }
        if options_done || !text.starts_with('-') || text == "-" {
            // a nested env runs with what this one set and unset
            if !is_env {
                return end;
            }
            scope = pending.clone();
            options_done = false;
            continue;
        }
        let ignores_environment = match text.strip_prefix("--") {
            Some(long) => long == "ignore-environment",
            None => text[1..]
                .chars()
                .take_while(|c| !ENV_OPERAND_FLAGS.contains(c))
                .any(|c| c == 'i'),
        };
        if ignores_environment {
            pending = ExpansionEnv {
                cleared: true,
                changes: Vec::new(),
            };
        }
        // where the option's operand starts in this word's text, or the next
        // word when nothing follows it in this one
        let (operand_flag, operand_from) = if text == "--" {
            options_done = true;
            continue;
        } else if let Some(long) = text.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            let attached = long.find('=').map(|i| i + 3);
            (
                ENV_OPERAND_LONG
                    .contains(&format!("--{name}").as_str())
                    .then(|| format!("--{name}")),
                attached,
            )
        } else {
            // a short cluster: the first operand flag takes the rest of the
            // word, or the next word when nothing follows it
            match text[1..].find(ENV_OPERAND_FLAGS) {
                Some(i) => (
                    Some(text[1 + i..2 + i].to_string()),
                    (i + 2 < text.len()).then_some(i + 2),
                ),
                None => (None, None),
            }
        };
        let Some(flag) = operand_flag else { continue };
        let split = flag == "S" || flag == "--split-string";
        let (operand, operand_raw, operand_text_end) = match operand_from {
            Some(from) => (text[from..].to_string(), raw[from..].to_vec(), text_end),
            None => match word(command, at, env_split, base) {
                Some((operand_end, operand, operand_raw, operand_text_end)) => {
                    (end, at) = (operand_end, operand_end);
                    (operand, operand_raw, operand_text_end)
                }
                None => return end,
            },
        };
        if flag == "u" || flag == "--unset" {
            pending.changes.push((operand.clone(), None));
        }
        if split {
            let inner = program_word_end_in(&operand, true, &scope, &pending);
            return operand_raw.get(inner).copied().unwrap_or(operand_text_end);
        }
    }
    end
}

pub(crate) fn run_git_with_timeout(
    path: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<Output> {
    run_git_with_stdin(path, args, Stdio::null(), timeout)
}

pub(crate) fn run_git_with_stdin(
    path: &Path,
    args: &[&str],
    stdin: Stdio,
    timeout: Duration,
) -> Result<Output> {
    // every call here names its target with -C: strip the invoker's repo
    // routing (GIT_DIR/GIT_WORK_TREE/...) so a stale export cannot move
    // the read onto another repo or fail it as bare.
    let mut child = tm_machine::git::command("git");
    // checkout runs lfs hooks, which need git-lfs from the login PATH
    if let Some(tools) = crate::headless_cli::path_with_login_tools() {
        child.env("PATH", tools);
    }
    // t-mv9nldpn-1yqd0: reads through here (the release sweep's
    // `status` in every tree included) must never take index.lock: a
    // plain status rewrites the index, failing a concurrent rebase's
    // picks. the flag precedes the subcommand; the env covers git
    // children. required locks (commit, add, merge) are unaffected.
    child.env("GIT_OPTIONAL_LOCKS", "0");
    child
        .arg("-C")
        .arg(path)
        .arg("--no-optional-locks")
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // the runner drains both pipes while it waits: reading only after exit let
    // output past the pipe buffer (a tamagui tree's `status --ignored` is 67KB)
    // block git until the timeout, so a fast command read as a hang.
    crate::session_resources::run_command_with_timeout(child, timeout).map_err(|error| {
        anyhow::anyhow!(
            "git {args:?} in {} failed: {error:#} (timeout {}s)",
            path.display(),
            timeout.as_secs()
        )
    })
}

pub(crate) fn select_promisor_remote(
    path: &Path,
    include_partial_filter: bool,
    timeout: Duration,
) -> Result<Option<String>> {
    let output = run_git_with_timeout(
        path,
        &[
            "config",
            "--null",
            "--get-regexp",
            r"^remote\..*\.(url|promisor|partialclonefilter)$",
        ],
        timeout,
    )?;
    if !output.status.success() && output.status.code() != Some(1) {
        bail!(
            "reading promisor remotes in {} failed: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    #[derive(Default)]
    struct Entry {
        has_url: bool,
        promisor: bool,
        partial_filter: bool,
    }
    let mut order: Vec<String> = Vec::new();
    let mut entries: std::collections::HashMap<String, Entry> = std::collections::HashMap::new();
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(record);
        let (key, value) = text.split_once('\n').unwrap_or((text.as_ref(), ""));
        let Some(rest) = key.trim().strip_prefix("remote.") else {
            continue;
        };
        let Some((name, field)) = rest.rsplit_once('.') else {
            continue;
        };
        let state = entries.entry(name.to_string()).or_insert_with(|| {
            order.push(name.to_string());
            Entry::default()
        });
        match field {
            "url" if !value.trim().is_empty() => state.has_url = true,
            "promisor" => state.promisor = value.trim().eq_ignore_ascii_case("true"),
            "partialclonefilter" if !value.trim().is_empty() => state.partial_filter = true,
            _ => {}
        }
    }
    let eligible = |name: &str| {
        entries
            .get(name)
            .is_some_and(|state| state.promisor || (include_partial_filter && state.partial_filter))
    };
    if eligible("origin") {
        return Ok(Some("origin".to_string()));
    }
    if let Some(named) = order
        .iter()
        .find(|name| eligible(name) && entries[*name].has_url)
    {
        return Ok(Some(named.clone()));
    }
    Ok(order.into_iter().find(|name| eligible(name)))
}

pub(crate) fn fetch_promisor_objects(
    path: &Path,
    remote: &str,
    objects: &[&str],
    stdin: Stdio,
    timeout: Duration,
) -> Result<Output> {
    let promisor = format!("remote.{remote}.promisor=true");
    let filter = format!("remote.{remote}.partialclonefilter=blob:none");
    let mut args = vec![
        "-c",
        "fetch.negotiationAlgorithm=noop",
        "-c",
        &promisor,
        "-c",
        &filter,
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-auto-maintenance",
        "--no-write-commit-graph",
        "--recurse-submodules=no",
    ];
    args.push(remote);
    args.extend_from_slice(objects);
    run_git_with_stdin(path, &args, stdin, timeout)
}

/// fetch every blob the base tree lacks in one request before checkout-index.
/// checkout-index lazy-fetches a missing blob through its own fetch, about a
/// second each over ssh: 79 missing blobs took 109s of a 300s budget and each
/// extra fetch is another chance for the transport to fail. git checkout
/// batches this itself; checkout-index does not. a complete clone lists none.
fn prefetch_missing_objects(
    path: &Path,
    base_oid: &str,
    remaining_budget: &dyn Fn() -> Result<Duration>,
) -> Result<()> {
    let listing = git_checked_timeout(
        path,
        &[
            "--no-lazy-fetch",
            "rev-list",
            "--objects",
            "--no-object-names",
            "--missing=print",
            "--no-walk",
            base_oid,
        ],
        remaining_budget()?,
    )?;
    let missing: String = String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix('?'))
        .flat_map(|oid| [oid, "\n"])
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let remote = select_promisor_remote(path, false, remaining_budget()?)?.with_context(|| {
        format!(
            "{base_oid} has {} objects missing locally and the repository has no promisor remote to fetch them",
            missing.lines().count()
        )
    })?;
    let mut oids = tempfile::tempfile().context("create prefetch object list")?;
    oids.write_all(missing.as_bytes())
        .and_then(|_| oids.rewind())
        .context("write prefetch object list")?;
    // exact objects need no haves, and refetch skips git's complete-ref scan.
    let fetched = fetch_promisor_objects(
        path,
        &remote,
        &["--refetch", "--stdin"],
        oids.into(),
        remaining_budget()?,
    )?;
    if !fetched.status.success() {
        bail!(
            "prefetching {} missing objects of {base_oid} from {remote} failed: {}",
            missing.lines().count(),
            String::from_utf8_lossy(&fetched.stderr).trim()
        );
    }
    Ok(())
}

pub(crate) fn git_budget() -> Duration {
    let configured = crate::config_engine::worktree_setting(|cfg| cfg.git_timeout_secs);
    Duration::from_secs(configured.map_or(300, |secs| u64::from(secs.get())))
}

pub(crate) fn worktree_fetch_timeout() -> Duration {
    let configured = crate::config_engine::worktree_setting(|cfg| cfg.fetch_timeout_secs);
    Duration::from_secs(configured.map_or(60, |secs| u64::from(secs.get())))
}

fn git_checked_timeout(path: &Path, args: &[&str], timeout: Duration) -> Result<Output> {
    let output = run_git_with_timeout(path, args, timeout)?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

/// a setup write landed between the reads of one status observation. that
/// write also raises a filesystem event, so an event waiter re-observes on it.
#[derive(Debug)]
struct SetupObservationRace;

impl std::fmt::Display for SetupObservationRace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("setup ownership changed during observation; query again")
    }
}

impl std::error::Error for SetupObservationRace {}

impl Drop for RepoLock {
    fn drop(&mut self) {
        let held = self.held_since.elapsed();
        if held >= SLOW_LOCK_HOLD {
            tracing::warn!(
                operation = %self.holder.operation,
                lock = %self.path.display(),
                held_secs = held.as_secs(),
                "repository lock held long"
            );
        }
        // the record goes before the lock so no waiter reads a finished holder.
        let _ = self.file.set_len(0);
        // SAFETY: the descriptor remains valid until after this drop body.
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        yield_to_waiter(&self.path);
    }
}

fn facts(path: &Path) -> Result<GitFacts> {
    facts_within(path, git_budget())
}

/// the status walk is the one slow read: a stalled volume must fail the
/// caller, which holds the creation lock, instead of blocking it unbounded.
fn facts_within(path: &Path, status_timeout: Duration) -> Result<GitFacts> {
    let head = git_path(path, &["rev-parse", "HEAD"])?;
    let branch = git_optional(path, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    // Asked through `rev-parse @{upstream}`, a branch with no upstream is exit
    // 128 with "no upstream configured" — indistinguishable from a broken repo,
    // and `git_optional` only treats exit 1 as absence. Every freshly created
    // managed worktree therefore looked like a failed post-create verification
    // and rolled itself straight back. `for-each-ref` answers the same question
    // by printing nothing and exiting 0, so absence stays absence.
    let upstream = match branch.as_deref() {
        Some(branch) => {
            let output = git_checked(
                path,
                &[
                    "for-each-ref",
                    "--format=%(upstream:short)",
                    &format!("refs/heads/{branch}"),
                ],
                None,
            )?;
            let value = String::from_utf8(output.stdout)?.trim().to_string();
            (!value.is_empty()).then_some(value)
        }
        None => None,
    };
    let git_dir = git_path(path, &["rev-parse", "--path-format=absolute", "--git-dir"])?;
    let worktree_path = canonical_existing(path)?.to_string_lossy().into_owned();
    let status = status_manifest(path, status_timeout)?;
    Ok(GitFacts {
        head,
        branch,
        upstream,
        worktree_path,
        git_dir,
        status,
    })
}

fn status_manifest(path: &Path, timeout: Duration) -> Result<StatusManifest> {
    let output = git_checked_timeout(
        path,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
        ],
        timeout,
    )?;
    let mut manifest = StatusManifest::default();
    for row in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        match row.first().copied() {
            Some(b'1') | Some(b'2') => {
                if row.get(2).is_some_and(|value| *value != b'.') {
                    manifest.staged += 1;
                }
                if row.get(3).is_some_and(|value| *value != b'.') {
                    manifest.unstaged += 1;
                }
            }
            Some(b'u') => manifest.conflicted += 1,
            Some(b'?') => manifest.untracked += 1,
            Some(b'!') => manifest.ignored += 1,
            _ => {}
        }
    }
    let index = git_path(
        path,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    manifest.index_sha256 = match fs::read(index) {
        Ok(bytes) => digest(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => digest(&[]),
        Err(error) => return Err(error).context("read Git index"),
    };
    Ok(manifest)
}

fn worktree_paths(repo: &Path) -> Result<Vec<PathBuf>> {
    let output = git_checked(repo, &["worktree", "list", "--porcelain", "-z"], None)?;
    let text = String::from_utf8(output.stdout).context("Git worktree list was not UTF-8")?;
    let mut paths = Vec::new();
    for field in text.split('\0') {
        if let Some(path) = field.strip_prefix("worktree ") {
            match fs::canonicalize(path) {
                Ok(path) => paths.push(path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("canonicalize worktree {path}"));
                }
            }
        }
    }
    Ok(paths)
}

fn restore_capture_files(path: &Path, capture: &StateCapture) -> Result<()> {
    // This restores every tracked/untracked byte from the temporary-index
    // snapshot without moving HEAD. Phase 1 intentionally flattens the prior
    // staged/unstaged layers; the manifest retains those facts for the receipt.
    git_checked(
        path,
        &["read-tree", "--reset", "-u", &capture.snapshot_commit],
        None,
    )?;
    Ok(())
}

fn validate_branch(repo: &Path, branch: &str) -> Result<()> {
    if branch.trim() != branch || branch.is_empty() || branch.starts_with('-') {
        bail!("invalid branch name");
    }
    git_checked(repo, &["check-ref-format", "--branch", branch], None)?;
    // a local branch named `origin/main` shadows the remote-tracking ref, so
    // every later `origin/main` in that checkout is ambiguous. callers asking
    // for a remote branch mean it as the base, not the new branch's name.
    let remotes = git_checked(repo, &["remote"], None)?;
    for remote in String::from_utf8_lossy(&remotes.stdout).lines() {
        if let Some(rest) = branch.strip_prefix(&format!("{remote}/")) {
            bail!(
                "branch `{branch}` would shadow the remote-tracking ref of the same name; \
                 to start from it pass `--base {branch}` (with `--branch {rest}` or `--detach`)"
            );
        }
    }
    Ok(())
}

fn validate_request_id(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 200 || value.bytes().any(|byte| byte < 0x20) {
        bail!("invalid request id");
    }
    Ok(())
}

fn validate_id(value: &str, kind: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 96
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        bail!("invalid {kind} id");
    }
    Ok(())
}

fn validate_new_child(jail: &Path, target: &Path) -> Result<()> {
    if target.exists() || target == jail || target.parent() != Some(jail) {
        bail!("invalid managed worktree target");
    }
    if target
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        bail!("managed worktree target escapes jail");
    }
    let nearest = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("target has no parent"))?;
    if canonical_existing(nearest)? != jail {
        bail!("managed worktree parent changed identity");
    }
    Ok(())
}

fn ensure_within(path: &Path, jail: &Path) -> Result<()> {
    if path == jail || !path.starts_with(jail) {
        bail!("managed path escapes its repository jail");
    }
    Ok(())
}

fn canonical_existing(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).with_context(|| format!("canonicalize {}", path.display()))
}

pub(crate) fn slug_for_path(value: &str) -> String {
    slug(value)
}

fn refuse_protected_branch(branch: &str) -> Result<()> {
    match branch {
        "main" | "master" => bail!("refusing to create a worktree on {branch}"),
        _ => Ok(()),
    }
}

fn slug(value: &str) -> String {
    let value: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let value = value.trim_matches('-');
    if value.is_empty() {
        "worktree".to_string()
    } else {
        value.chars().take(40).collect()
    }
}

fn new_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let entropy = format!(
        "{}\0{}\0{}\0{}",
        prefix,
        now_ms(),
        std::process::id(),
        sequence
    );
    format!("{prefix}_{}", &digest(entropy.as_bytes())[..24])
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn digest(bytes: &[u8]) -> String {
    crate::crypto::sha256_hex(bytes)
}

fn fingerprint<T: Serialize>(value: &T) -> Result<String> {
    Ok(digest(&serde_json::to_vec(value)?))
}

fn git_optional(path: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = git_output(path, args, None)?;
    if output.status.success() {
        return Ok(Some(String::from_utf8(output.stdout)?.trim().to_string()));
    }
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    bail!(
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

/// Managed worktree records for a repository, read without opening the service.
///
/// `GitOperations::open` provisions the operation store and needs a machine
/// identity, which `Machine::load_or_init` will WRITE if the state directory has
/// none. A projection rebuild lists worktrees and must create neither, so this is
/// the read-only door onto the same files `list_managed` reads.
pub fn list_managed_for_repo(repo_root: &Path) -> Result<Vec<ManagedWorktree>> {
    read_managed_dir(&managed_ledger_dir(repo_root)?)
}

fn managed_ledger_dir(repo_root: &Path) -> Result<PathBuf> {
    // placement reads this ledger for every project per request window, so
    // the common-dir lookup is bounded like other metadata reads; a timeout
    // degrades to no managed rows at the caller instead of hanging placement.
    let output = crate::git::git_output(
        repo_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    if !output.status.success() {
        bail!(
            "git rev-parse --git-common-dir failed in {}: {}",
            repo_root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let common_dir = String::from_utf8(output.stdout)?.trim().to_string();
    if common_dir.is_empty() {
        bail!("git rev-parse --git-common-dir returned an empty value");
    }
    Ok(Path::new(&common_dir).join("team-machine/git-operations/worktrees"))
}

/// a projection's view of the ledger lives this long without a re-read when the
/// ledger directory has not moved.
const PROJECTION_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

struct ProjectionMemo {
    dir: PathBuf,
    dir_checked_at: std::time::Instant,
    dir_mtime_ns: Option<i128>,
    read_at: std::time::Instant,
    rows: std::sync::Arc<Vec<ManagedWorktree>>,
}

static PROJECTION_MEMOS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, ProjectionMemo>>,
> = std::sync::LazyLock::new(Default::default);

/// `list_managed_for_repo` for the inventory and worktree projections that run
/// every few seconds per project. `list_managed_for_repo` stats every record
/// (about a thousand per repository) and spawns git on each call, which was a
/// quarter of a busy daemon's CPU. Records are published by atomic replace, so
/// an unmoved ledger directory mtime means no record was added, removed or
/// rewritten; an in-place edit that leaves it alone is picked up after
/// `PROJECTION_RECHECK`. Lifecycle decisions keep the exact reader.
pub fn list_managed_for_projection(
    repo_root: &Path,
) -> Result<std::sync::Arc<Vec<ManagedWorktree>>> {
    let known_dir = PROJECTION_MEMOS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(repo_root)
        .filter(|memo| memo.dir_checked_at.elapsed() < PROJECTION_RECHECK)
        .map(|memo| (memo.dir.clone(), memo.dir_checked_at));
    let (dir, dir_checked_at) = match known_dir {
        Some(dir) => dir,
        None => (managed_ledger_dir(repo_root)?, std::time::Instant::now()),
    };
    let dir_mtime_ns = fs::metadata(&dir).ok().map(|metadata| {
        use std::os::unix::fs::MetadataExt;
        i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec())
    });
    if let Some(memo) = PROJECTION_MEMOS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get_mut(repo_root)
        && memo.dir == dir
        && memo.dir_mtime_ns == dir_mtime_ns
        && memo.read_at.elapsed() < PROJECTION_RECHECK
    {
        memo.dir_checked_at = dir_checked_at;
        return Ok(memo.rows.clone());
    }
    let rows = std::sync::Arc::new(read_managed_dir_with(&dir, true, |_| true, read_json)?);
    PROJECTION_MEMOS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            repo_root.to_path_buf(),
            ProjectionMemo {
                dir,
                dir_checked_at,
                dir_mtime_ns,
                read_at: std::time::Instant::now(),
                rows: rows.clone(),
            },
        );
    Ok(rows)
}

/// what a ledger file looked like when it was parsed. a rewrite replaces the
/// file (new inode) or moves its mtime or size, so an unchanged stamp is an
/// unchanged record.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct RecordStamp {
    device: u64,
    inode: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

impl RecordStamp {
    fn of(metadata: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mtime_ns: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
            ctime_ns: i128::from(metadata.ctime()) * 1_000_000_000
                + i128::from(metadata.ctime_nsec()),
        }
    }

    /// a file written within the timestamp granularity of now could be
    /// rewritten again without moving its mtime, so it is parsed every time
    /// until it has aged past that.
    fn settled(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as i128);
        now - self.mtime_ns > 2_000_000_000
    }
}

type LedgerRecords = std::collections::HashMap<std::ffi::OsString, (RecordStamp, ManagedWorktree)>;
type LedgerCache = std::collections::HashMap<PathBuf, LedgerRecords>;

#[derive(Serialize, Deserialize)]
struct CachedManagedRecord {
    name: Vec<u8>,
    stamp: RecordStamp,
    record: ManagedWorktree,
}

#[derive(Serialize, Deserialize)]
struct ManagedLedgerCache {
    schema: u32,
    directory: Vec<u8>,
    records: Vec<CachedManagedRecord>,
}

fn managed_ledger_cache_path(dir: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // a projection may run without machine state. caching must never create it
    // or write into a repository that the caller opened only for observation.
    let state = crate::paths::require_state_dir().ok()?;
    Some(
        state
            .join("cache/managed-worktrees")
            .join(format!("{}.json", digest(dir.as_os_str().as_bytes()))),
    )
}

fn load_managed_ledger_cache(path: &Path, dir: &Path) -> Option<LedgerRecords> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let cache: ManagedLedgerCache = read_json(path).ok()?;
    if cache.schema != 1 || cache.directory != dir.as_os_str().as_bytes() {
        return None;
    }
    let mut records = LedgerRecords::with_capacity(cache.records.len());
    for cached in cache.records {
        if records
            .insert(
                std::ffi::OsString::from_vec(cached.name),
                (cached.stamp, cached.record),
            )
            .is_some()
        {
            return None;
        }
    }
    Some(records)
}

fn store_managed_ledger_cache(path: &Path, dir: &Path, records: &LedgerRecords) {
    use std::os::unix::ffi::OsStrExt;
    let cache = ManagedLedgerCache {
        schema: 1,
        directory: dir.as_os_str().as_bytes().to_vec(),
        records: records
            .iter()
            .map(|(name, (stamp, record))| CachedManagedRecord {
                name: name.as_bytes().to_vec(),
                stamp: *stamp,
                record: record.clone(),
            })
            .collect(),
    };
    // this is disposable parsed content, never a second authority. an absent,
    // damaged or unwritable cache costs a cold ledger read, not a failed lookup.
    // atomic publication also lets concurrent readers publish in either order:
    // every consumer revalidates all filenames and stamps against the ledger.
    let _ = atomic_json(path, &cache);
}

/// parsed records survive CLI invocations, but the ledger remains authoritative:
/// every read enumerates and stats all records, including nonmatches. internal
/// atomic writers and external in-place edits both invalidate their own stamps;
/// only unchanged content can skip an open. a cold legacy ledger is read in full.
///
/// the saved set holds every record, so republishing it costs the whole ledger
/// (megabytes at thousands of records). a few changed or removed records are
/// cheaper to parse again next time than to rewrite the set after each read,
/// which a removal's many reads of one churning record paid every time.
const CACHE_REPUBLISH_DELTA: usize = 32;

static MANAGED_RECORDS: std::sync::LazyLock<std::sync::Mutex<LedgerCache>> =
    std::sync::LazyLock::new(Default::default);

fn read_managed_dir(dir: &Path) -> Result<Vec<ManagedWorktree>> {
    read_managed_dir_matching(dir, |_| true)
}

fn read_managed_dir_matching(
    dir: &Path,
    matches: impl FnMut(&ManagedWorktree) -> bool,
) -> Result<Vec<ManagedWorktree>> {
    read_managed_dir_with(dir, false, matches, read_json)
}

/// `trust_inode` skips the per-record stat when the directory entry's inode
/// matches the cached stamp: every ledger write is an atomic replace whose temp
/// file exists beside the old record, so a rewrite always lands a new inode.
fn read_managed_dir_with(
    dir: &Path,
    trust_inode: bool,
    mut matches: impl FnMut(&ManagedWorktree) -> bool,
    mut read_record: impl FnMut(&Path) -> Result<ManagedWorktree>,
) -> Result<Vec<ManagedWorktree>> {
    let mut rows = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            MANAGED_RECORDS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(dir);
            return Ok(rows);
        }
        Err(error) => return Err(error).context("read managed worktree ledger"),
    };
    let cache_path = managed_ledger_cache_path(dir);
    let known = MANAGED_RECORDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(dir);
    let known = known.or_else(|| {
        cache_path
            .as_deref()
            .and_then(|path| load_managed_ledger_cache(path, dir))
    });
    let cache_miss = known.is_none();
    let mut known = known.unwrap_or_default();
    let mut next = std::collections::HashMap::with_capacity(known.len());
    let mut parsed = 0usize;
    let mut read = 0usize;
    let mut result = Ok(());
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                result = Err(anyhow::Error::from(error).context("read managed worktree ledger"));
                break;
            }
        };
        let name = entry.file_name();
        if Path::new(&name)
            .extension()
            .and_then(|value| value.to_str())
            != Some("json")
        {
            continue;
        }
        read += 1;
        if trust_inode && let Some((cached, record)) = known.remove(&name) {
            use std::os::unix::fs::DirEntryExt;
            if cached.inode == entry.ino() {
                if matches(&record) {
                    rows.push(record.clone());
                }
                next.insert(name, (cached, record));
                continue;
            }
            known.insert(name.clone(), (cached, record));
        }
        let path = entry.path();
        let stamp = fs::metadata(&path)
            .ok()
            .map(|metadata| RecordStamp::of(&metadata));
        match (known.remove(&name), stamp) {
            (Some((cached, record)), Some(stamp)) if cached == stamp => {
                if matches(&record) {
                    rows.push(record.clone());
                }
                next.insert(name, (stamp, record));
            }
            (_, stamp) => {
                let record: ManagedWorktree = match read_record(&path) {
                    Ok(record) => record,
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                };
                parsed += 1;
                if matches(&record) {
                    rows.push(record.clone());
                }
                if let Some(stamp) = stamp.filter(RecordStamp::settled) {
                    next.insert(name, (stamp, record));
                }
            }
        }
    }
    // the stamp is read before the content, so a rewrite between the two
    // leaves a stamp that no longer matches and the next read parses again.
    // never publish partial reconciliation after a ledger error. deletions,
    // additions and changed files all replace the saved set on success.
    if result.is_ok()
        && (cache_miss || parsed + known.len() > CACHE_REPUBLISH_DELTA)
        && let Some(path) = cache_path.as_deref()
    {
        store_managed_ledger_cache(path, dir, &next);
    }
    MANAGED_RECORDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(dir.to_path_buf(), next);
    result?;
    crate::worktree_lifecycle::phase(&format!(
        "read {read} managed worktree records ({parsed} parsed, {} selected)",
        rows.len()
    ));
    Ok(rows)
}

fn git_path(path: &Path, args: &[&str]) -> Result<String> {
    let output = git_checked(path, args, None)?;
    let value = String::from_utf8(output.stdout)?.trim().to_string();
    if value.is_empty() {
        bail!("git {args:?} returned an empty value");
    }
    Ok(value)
}

fn git_path_index(path: &Path, args: &[&str], index: &Path) -> Result<String> {
    let output = git_checked(path, args, Some(index))?;
    let value = String::from_utf8(output.stdout)?.trim().to_string();
    if value.is_empty() {
        bail!("git {args:?} returned an empty value");
    }
    Ok(value)
}

fn git_success(path: &Path, args: &[&str]) -> Result<bool> {
    let output = git_output(path, args, None)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

fn git_output(path: &Path, args: &[&str], index: Option<&Path>) -> Result<Output> {
    let mut command = tm_machine::git::command("git");
    if let Some(tools) = crate::headless_cli::path_with_login_tools() {
        command.env("PATH", tools);
    }
    command.arg("-C").arg(path).args(args);
    if let Some(index) = index {
        // set after the routing strip above, which clears ambient GIT_INDEX_FILE.
        command.env("GIT_INDEX_FILE", index);
    }
    command
        .output()
        .with_context(|| format!("spawn git {args:?} in {}", path.display()))
}

fn git_output_owned(path: &Path, args: &[&str], index: Option<&Path>) -> Result<Output> {
    git_checked(path, args, index)
}

fn git_checked(path: &Path, args: &[&str], index: Option<&Path>) -> Result<Output> {
    let output = git_output(path, args, index)?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

fn update_ref_absent(path: &Path, refname: &str, oid: &str) -> Result<()> {
    git_checked(path, &["update-ref", refname, oid, ZERO_OID], None).map(|_| ())
}

fn delete_ref_expected(path: &Path, refname: &str, oid: &str) -> Result<()> {
    git_checked(path, &["update-ref", "-d", refname, oid], None).map(|_| ())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))
}

fn atomic_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    crate::paths::atomic_write_json_private(path, value)
}

fn append_audit(path: &Path, event: &AuditEvent) -> Result<u64> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("audit path has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut sequence = 1;
    if path.exists() {
        let mut bytes = Vec::new();
        File::open(path)?.read_to_end(&mut bytes)?;
        sequence += bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
    }
    let mut row = serde_json::to_value(event)?;
    row["sequence"] = serde_json::Value::from(sequence);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut line = serde_json::to_vec(&row)?;
    line.push(b'\n');
    file.write_all(&line)?;
    file.sync_all()?;
    File::open(parent)?.sync_all()?;
    Ok(sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_completes_a_partial_clone_base_before_checkout() {
        let root = tempfile::tempdir().expect("temp root");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "protocol.file.allow=always"])
                .args(args)
                .output()
                .expect("git");
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let origin = root.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q"]);
        git(&origin, &["config", "uploadpack.allowFilter", "true"]);
        git(
            &origin,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        for index in 0..20 {
            fs::write(origin.join(format!("f{index}")), format!("blob {index}")).unwrap();
        }
        git(&origin, &["add", "."]);
        git(
            &origin,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "base",
            ],
        );
        let base = git(&origin, &["rev-parse", "HEAD"]).trim().to_string();
        let clone = root.path().join("clone");
        git(
            root.path(),
            &[
                "clone",
                "-q",
                "--no-checkout",
                "--filter=blob:none",
                &format!("file://{}", origin.display()),
                clone.to_str().unwrap(),
            ],
        );
        let missing = |dir: &Path| {
            git(
                dir,
                &[
                    "--no-lazy-fetch",
                    "rev-list",
                    "--objects",
                    "--missing=print",
                    "--no-walk",
                    &base,
                ],
            )
            .lines()
            .filter(|line| line.starts_with('?'))
            .count()
        };
        assert_eq!(missing(&clone), 20);
        // a broken url-only promisor section before origin must not shadow origin
        git(
            &clone,
            &[
                "config",
                "remote.linux-builder:/home/ubuntu/builder-1-work/gone.promisor",
                "true",
            ],
        );
        assert_eq!(
            select_promisor_remote(&clone, false, Duration::from_secs(10))
                .unwrap()
                .as_deref(),
            Some("origin")
        );
        git(
            &clone,
            &["config", "--unset", "remote.origin.partialclonefilter"],
        );
        prefetch_missing_objects(&clone, &base, &|| Ok(Duration::from_secs(30))).unwrap();
        assert_eq!(missing(&clone), 0);
        assert!(
            git(
                &clone,
                &[
                    "config",
                    "--default",
                    "",
                    "--get",
                    "remote.origin.partialclonefilter"
                ]
            )
            .trim()
            .is_empty()
        );

        // a repository without a promisor remote names the gap instead of fetching
        let plain = root.path().join("plain");
        git(
            root.path(),
            &[
                "clone",
                "-q",
                "--no-checkout",
                "--filter=blob:none",
                &format!("file://{}", origin.display()),
                plain.to_str().unwrap(),
            ],
        );
        git(&plain, &["config", "--unset", "remote.origin.promisor"]);
        let error =
            prefetch_missing_objects(&plain, &base, &|| Ok(Duration::from_secs(30))).unwrap_err();
        assert!(
            format!("{error:#}").contains("no promisor remote"),
            "{error:#}"
        );
    }

    #[test]
    fn git_reads_ignore_ambient_git_routing() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let root = tempfile::tempdir().expect("temp root");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("git");
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let bare = root.path().join("bare.git");
        fs::create_dir(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare"]);
        let missing = root.path().join("no-such-worktree");
        // poison after the fixtures exist: stale routing from the invoker
        // must not move an explicit -C read onto the bare repo.
        let mut env = crate::test_env::EnvGuard::new();
        env.set_var("GIT_DIR", &bare)
            .set_var("GIT_WORK_TREE", &missing);
        let canonical = fs::canonicalize(&repo).unwrap();
        let top = git_path(&repo, &["rev-parse", "--show-toplevel"]).unwrap();
        assert_eq!(Path::new(&top), canonical.as_path());
        let output = run_git_with_timeout(
            &repo,
            &["rev-parse", "--show-toplevel"],
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            canonical.to_string_lossy()
        );
    }

    #[test]
    fn resolve_names_an_unreadable_checkout_not_a_non_repo() {
        let root = tempfile::tempdir().expect("temp root");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("git");
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        // a checkout git could not read keeps its marker: retryable, not absent.
        let mut unreadable =
            crate::projects::ProjectRecord::derive(&repo, Some("mc-resolve-probe"));
        unreadable.git_root = None;
        let error = GitOperations::resolve(unreadable, "mc-resolve-probe", "test").unwrap_err();
        assert!(
            format!("{error:#}").contains("could not read Git state"),
            "{error:#}"
        );
        let plain = root.path().join("plain");
        fs::create_dir(&plain).unwrap();
        let mut missing = crate::projects::ProjectRecord::derive(&plain, Some("mc-resolve-probe"));
        missing.git_root = None;
        let error = GitOperations::resolve(missing, "mc-resolve-probe", "test").unwrap_err();
        assert_eq!(format!("{error:#}"), "project is not a Git repository");
    }
}
