//! Lock, release, and sweep managed worktrees created by `tm git worktree`.
//!
//! GitOperations is the durable create/archive path. This module is the
//! lifetime: session lock, last-session release, daemon sweep, and the CLI
//! prune that prints the same plan.
//!
//! Removal never deletes a tree in place: the tree is renamed into `.trash`
//! or `.archive` on the source volume (the configured root when that volume
//! matches, otherwise the source parent). Regenerable ignored
//! output is staged at retirement and drained immediately, so retaining
//! recovery files does not retain installs and builds. A marker inside each
//! retirement entry proves it is a former worktree. The sweep can delete clean,
//! published source without waiting out the remaining recovery grace.

pub(crate) mod prune;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::drift::{self, WorktreeDrift};
use crate::git_operations::{
    GitOperations, ManagedLifecycle, ManagedWorktree, RepoLock, SshProfile, WorktreeRetirement,
    git_ssh_with_options,
};
use crate::projects::ProjectRecord;
use crate::recovery::{self, PreserveOutcome};
use crate::session::{self, ScopeFilter};
use crate::tasks::{self, TaskStatus};
use crate::timeutil;

pub const LOCK_REASON_PREFIX: &str = "team-machine:";
/// how long a removal spends reclaiming source before it hands the rest to the
/// trash drain.
const RETIRE_COMPACT_BUDGET: Duration = Duration::from_secs(30);

static PHASE_SINK: OnceLock<fn(&str)> = OnceLock::new();

/// name the slow step now running to the command that asked for it. a release
/// can wait on a remote or a large delete for minutes; the CLI shows the phase
/// so a quiet terminal is never mistaken for a wedged one. only the CLI sets a
/// sink, so the daemon's sweeps and exits stay silent.
pub fn report_phases_with(sink: fn(&str)) {
    let _ = PHASE_SINK.set(sink);
}

pub(crate) fn phase(message: &str) {
    if let Some(sink) = PHASE_SINK.get() {
        sink(message);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseAction {
    Kept,
    Removed,
    Preserved,
    Pruned,
    Unlocked,
}

/// the explicit release succeeded and the checkout stays until session exit.
pub(crate) const OWN_PROCESSES_HOLD: &str = "scheduled for release when this session exits";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseReport {
    pub path: String,
    pub worktree_id: Option<String>,
    pub action: ReleaseAction,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SweepReport {
    pub rows: Vec<ReleaseReport>,
    /// retirement roots the pass learned from receipts, for a drain that runs
    /// after it instead of inside it.
    #[serde(skip)]
    pub drain_roots: Vec<PathBuf>,
    /// the next queued or deferred unit when a bounded pass has work left.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_after: Option<String>,
    #[serde(skip)]
    retry_cleanup: bool,
}

/// releases at session exit, explicit remove, and task close run in the
/// wrapper or the CLI, where no tracing subscriber is installed, so every
/// decision lands in the process-hygiene log the sweep's browser kills use.
fn record_release(report: &ReleaseReport, owner: &str, reason: &str) {
    crate::process_hygiene::append_log(serde_json::json!({
        "ts_ms": crate::events::now_ms(),
        "event": "worktree_release",
        "path": report.path,
        "worktree_id": report.worktree_id,
        "action": format!("{:?}", report.action),
        "owner": owner,
        "reason": reason,
        "detail": report.detail,
        // the remover itself: the daemon sweep runs in `tm daemon serve`, so
        // its pid and exe name are the only attribution an unowned removal has.
        "caller_pid": std::process::id(),
        "caller_exe": std::env::current_exe()
            .ok()
            .and_then(|exe| exe.file_name().map(|name| name.to_string_lossy().into_owned())),
        "caller_session": crate::authorization::current_session(),
    }));
}

/// Every removal, preserve, and unlock goes to the process-hygiene log, and to
/// the daemon log when the sweep runs it, with its path, owner, and reason.
/// `serve.rs` discards the sweep report, so without this there is no record of
/// who removed what. The sweep keeps most trees every tick, so a keep is
/// recorded only where it is a one-off decision (see `release_on_exit`).
fn log_release(report: &ReleaseReport, owner: &str, reason: &str) {
    match report.action {
        ReleaseAction::Removed
        | ReleaseAction::Preserved
        | ReleaseAction::Unlocked
        | ReleaseAction::Pruned => {
            record_release(report, owner, reason);
            tracing::info!(
                path = %report.path,
                worktree_id = ?report.worktree_id,
                action = ?report.action,
                owner = %owner,
                reason = %reason,
                detail = %report.detail,
                "worktree release",
            );
        }
        ReleaseAction::Kept => {}
    }
}

#[cfg(not(test))]
type CachedRootProbe = (bool, Instant, Option<String>);

#[cfg(not(test))]
static ROOT_RESPONSIVE_CACHE: Mutex<std::collections::BTreeMap<PathBuf, CachedRootProbe>> =
    Mutex::new(std::collections::BTreeMap::new());

/// touches and removes a file in the root, or in its nearest existing ancestor.
/// stat stays fast on a stalled volume while opens and creates block, so only a
/// create answers whether a root can host a worktree. exit 1 names the touch
/// stage and 2 the remove stage; stderr is kept so a refusal can quote it.
const ROOT_PROBE_SCRIPT: &str = r#"target="$1"
while [ ! -d "$target" ] && [ "$target" != "/" ] && [ "$target" != "." ]; do
    target="$(dirname "$target")"
done
probe="$target/.tm-probe-$$"
if ! touch "$probe"; then
    echo "touch $probe failed" >&2
    exit 1
fi
if ! rm -f "$probe"; then
    echo "rm $probe failed" >&2
    exit 2
fi
# a probe killed by its timeout between touch and rm leaves its file behind;
# sweep those detached with closed pipes so the sweep never delays this
# answer; the alarm bounds the sweep so a slow directory cannot leave find
# behind (a sweep stuck in uninterruptible io still waits for the volume
# like any other io). TM_PROBE_SWEEP_SECS overrides the 10s bound for tests.
(/usr/bin/perl -e 'alarm($ENV{TM_PROBE_SWEEP_SECS} || 10); exec @ARGV' find "$target" -maxdepth 1 -name '.tm-probe-*' -mmin +10 -delete </dev/null >/dev/null 2>&1 &)"#;

pub fn is_root_responsive(root: &Path) -> bool {
    probe_root(root).0
}

/// bounded create/remove probe with exact failure evidence for refusals.
/// same 2s timeout and same admission as before: success only when both
/// touch and rm succeed; timeout, spawn failure and nonzero exit all stay
/// unresponsive. the detail names the stage plus a shell stderr snippet.
pub(crate) fn probe_root(root: &Path) -> (bool, Option<String>) {
    #[cfg(not(test))]
    {
        let now = Instant::now();
        if let Ok(guard) = ROOT_RESPONSIVE_CACHE.lock()
            && let Some((responsive, cached_at, detail)) = guard.get(root)
            && now.duration_since(*cached_at) < Duration::from_secs(30)
        {
            if *responsive {
                return (true, None);
            }
            let age = now.duration_since(*cached_at).as_secs();
            let detail = detail
                .clone()
                .map(|detail| format!("{detail} (cached {age}s ago)"))
                .or_else(|| Some(format!("cached failure {age}s ago")));
            return (false, detail);
        }
    }

    let start = Instant::now();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(ROOT_PROBE_SCRIPT)
        .arg("--")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (responsive, detail) =
        match crate::session_resources::run_command_with_timeout(cmd, Duration::from_secs(2)) {
            Ok(output) if output.status.success() => (true, None),
            Ok(output) => {
                let stage = match output.status.code() {
                    Some(1) => "touch/create",
                    Some(2) => "remove",
                    _ => "probe",
                };
                let stderr = trim_probe_text(&String::from_utf8_lossy(&output.stderr));
                let stdout = trim_probe_text(&String::from_utf8_lossy(&output.stdout));
                let evidence = if !stderr.is_empty() { stderr } else { stdout };
                let code = output
                    .status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".into());
                let mut detail = format!("{stage} failed after {:?} exit {code}", start.elapsed());
                if !evidence.is_empty() {
                    detail.push_str(": ");
                    detail.push_str(&evidence);
                }
                (false, Some(detail))
            }
            Err(error) => {
                let message = error.to_string();
                if message.contains("timed out") {
                    (
                        false,
                        Some("probe timed out after 2s (touch/remove did not complete)".into()),
                    )
                } else {
                    (
                        false,
                        Some(format!(
                            "probe spawn/wait failed after {:?}: {}",
                            start.elapsed(),
                            trim_probe_text(&message)
                        )),
                    )
                }
            }
        };

    #[cfg(not(test))]
    if let Ok(mut guard) = ROOT_RESPONSIVE_CACHE.lock() {
        guard.insert(
            root.to_path_buf(),
            (responsive, Instant::now(), detail.clone()),
        );
    }

    (responsive, detail)
}

/// single-line bounded snippet for refusal text.
fn trim_probe_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn validate_managed_root_fs_bounded(root: &Path, timeout: Duration) -> Result<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    let root_buf = root.to_path_buf();
    let handle = std::thread::Builder::new()
        .name("tm-root-fs-validate".into())
        .spawn(move || {
            let _ = tx.send(validate_managed_root_fs(&root_buf));
        });

    // no validator thread means no deadline for the metadata read: refuse the root
    if handle.is_err() {
        return Ok(false);
    }

    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => Ok(true),
        Ok(Err(err)) => Err(err),
        Err(
            std::sync::mpsc::RecvTimeoutError::Timeout
            | std::sync::mpsc::RecvTimeoutError::Disconnected,
        ) => Ok(false),
    }
}

pub(crate) fn default_worktree_root() -> Result<PathBuf> {
    let root = if crate::paths::is_default_state_dir()? {
        crate::paths::login_home_dir()?.join(".worktrees")
    } else {
        crate::paths::state_dir()?.join("worktrees")
    };
    lexical_validate_managed_root(&root)
}

fn login_worktree_root() -> Option<PathBuf> {
    crate::paths::login_home_dir()
        .ok()
        .map(|home| home.join(".worktrees"))
}

pub(super) fn is_isolated_state_dir() -> bool {
    !crate::paths::is_default_state_dir().unwrap_or(false)
}

pub(super) fn paths_equal_or_within(path: &Path, root: &Path) -> bool {
    let path = crate::paths::canonical_or_ancestor(path);
    let root = crate::paths::canonical_or_ancestor(root);
    path == root || path.starts_with(&root)
}

pub(super) fn is_disallowed_isolated_path(path: &Path) -> bool {
    if !is_isolated_state_dir() {
        return false;
    }
    let Some(login_root) = login_worktree_root() else {
        return false;
    };
    if crate::paths::state_dir()
        .ok()
        .is_some_and(|state| paths_equal_or_within(path, &state))
    {
        return false;
    }
    paths_equal_or_within(path, &login_root)
}

pub(super) fn configured_worktree_roots() -> Result<Vec<PathBuf>> {
    let mut roots = vec![default_worktree_root()?];
    let policy = crate::windows::configured_local_policy()?;
    if let Some(root) = policy.worktree_root {
        roots.push(lexical_validate_managed_root(&root)?);
    }
    if let Some(fallback) = policy.storage_fallback_root {
        roots.push(lexical_validate_managed_root(&fallback.join("worktrees"))?);
    }
    roots.retain(|root| !is_disallowed_isolated_path(root));
    roots.sort();
    roots.dedup();
    Ok(roots)
}

pub(super) fn record_belongs_to_active_state(managed: &ManagedWorktree) -> bool {
    if !is_isolated_state_dir() {
        return true;
    }
    let Some(machine_id) = crate::machine::this_machine_id() else {
        return false;
    };
    if managed.machine_id != machine_id {
        return false;
    }
    if is_disallowed_isolated_path(Path::new(&managed.canonical_path)) {
        return false;
    }
    if let Some(root) = managed.managed_root.as_deref()
        && is_disallowed_isolated_path(Path::new(root))
    {
        return false;
    }
    if let Some(receipt) = managed.retirement.as_ref()
        && is_disallowed_isolated_path(Path::new(&receipt.entry_path))
    {
        return false;
    }
    true
}

fn path_owned_by_active_state(cwd: &Path) -> Result<bool> {
    if configured_worktree_roots()?
        .iter()
        .any(|root| paths_equal_or_within(cwd, root))
    {
        return Ok(true);
    }
    if let Some(service) = open_for_path(cwd)?
        && let Some(managed) = service.find_managed_by_path(cwd)?
        && record_belongs_to_active_state(&managed)
    {
        return Ok(true);
    }
    if let Some((_, record, _)) = open_service_for_missing_source(cwd)?
        && record_belongs_to_active_state(&record)
    {
        return Ok(true);
    }
    Ok(false)
}

pub fn managed_worktree_root() -> Result<PathBuf> {
    // the internal fallback root replaces a stalled external root only when
    // the host configures one (`storage_fallback_root`).
    let policy = crate::windows::local_policy()?;
    let default_root = default_worktree_root()?;
    validate_managed_root_fs(&default_root)?;
    if let Some(configured) = &policy.worktree_root {
        let root = lexical_validate_managed_root(configured)?;
        if root == default_root {
            return Ok(root);
        }
        // a stalled external root fails the launch unless the host configured a
        // fallback root, which local_policy already swapped in. falling back to the
        // internal default refilled the disk the external root exists to spare.
        let (responsive, detail) = probe_root(&root);
        if !responsive {
            let detail = detail
                .map(|detail| format!(" ({detail})"))
                .unwrap_or_default();
            bail!(
                "configured worktree root {} is unresponsive{detail}",
                root.display()
            );
        }
        if !validate_managed_root_fs_bounded(&root, Duration::from_secs(2))? {
            #[cfg(not(test))]
            if let Ok(mut guard) = ROOT_RESPONSIVE_CACHE.lock() {
                guard.insert(
                    root.to_path_buf(),
                    (
                        false,
                        Instant::now(),
                        Some("metadata read timed out after 2s".into()),
                    ),
                );
            }
            bail!(
                "configured worktree root {} is unresponsive (metadata read timed out after 2s)",
                root.display()
            );
        }
        return Ok(root);
    }
    Ok(default_root)
}

pub fn lexical_validate_managed_root(configured: &Path) -> Result<PathBuf> {
    let root = PathBuf::from(crate::paths::expand_home(&configured.to_string_lossy()));
    if !root.is_absolute()
        || root
            .to_string_lossy()
            .split(std::path::MAIN_SEPARATOR)
            .any(|part| matches!(part, "." | ".."))
    {
        bail!(
            "worktree root must be absolute without dot or parent components: {}",
            root.display()
        );
    }
    Ok(root)
}

pub fn validate_managed_root_fs(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => bail!("worktree root is not a plain directory: {}", root.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("inspect worktree root {}", root.display()));
        }
    }
    Ok(())
}

/// absolute path, no `.` or `..` components, and a plain directory when it
/// already exists. a symlink or file is refused. missing is allowed so the
/// create path can make the directory. policy and an explicit invocation share
/// this check.
pub fn validate_managed_root(configured: &Path) -> Result<PathBuf> {
    let root = lexical_validate_managed_root(configured)?;
    validate_managed_root_fs(&root)?;
    Ok(root)
}

fn volume_id(path: &Path) -> Option<u64> {
    let mut current = Some(path);
    while let Some(candidate) = current {
        if let Ok(meta) = fs::symlink_metadata(candidate) {
            return Some(meta.dev());
        }
        current = candidate.parent();
    }
    None
}

fn volumes_match(left: &Path, right: &Path) -> bool {
    match (volume_id(left), volume_id(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// recorded root when the tree names one, otherwise the configured root, when
/// the source is on that volume. otherwise the source parent so `rename(2)`
/// stays atomic. never copies.
fn retirement_root_for(source: &Path, selected: Option<&Path>) -> Result<PathBuf> {
    let configured = match selected {
        Some(root) => validate_managed_root(root)?,
        None => managed_worktree_root()?,
    };
    if volumes_match(source, &configured) {
        return Ok(configured);
    }
    let Some(parent) = source.parent() else {
        bail!(
            "worktree path is not a plain directory: {}",
            source.display()
        );
    };
    if !parent.is_absolute()
        || parent
            .to_string_lossy()
            .split(std::path::MAIN_SEPARATOR)
            .any(|part| matches!(part, "." | ".."))
        || !plain_directory(parent)
    {
        bail!(
            "worktree retirement root is not a plain directory: {}",
            parent.display()
        );
    }
    Ok(parent.to_path_buf())
}

fn retirement_worktree_root_from_entry(entry: &Path) -> Option<PathBuf> {
    let dir = entry.parent()?;
    let name = dir.file_name()?;
    if name != ".trash" && name != ".archive" {
        return None;
    }
    dir.parent().map(Path::to_path_buf)
}

fn extra_retirement_roots_from_records<'a>(
    records: impl IntoIterator<Item = &'a ManagedWorktree>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for managed in records {
        let Some(receipt) = managed.retirement.as_ref() else {
            continue;
        };
        let Some(root) = retirement_worktree_root_from_entry(Path::new(&receipt.entry_path)) else {
            continue;
        };
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// roots the retirement drain and legacy migration sweep: the active managed
/// root, the default internal root and the configured fallback root when they
/// still hold a retirement bin, and
/// any receipt-known extra roots. retirements land beside their source when
/// its volume differs from the active root, so after the root moves to an
/// external volume legacy internal trees retire into `~/.worktrees/.trash`
/// and `.archive`; without the default root here only a receipt from a
/// snapshot-touched repository would ever drain them, and a fully retired
/// repository has no snapshot rows. the existence gate keeps the extra root
/// (and its idle sample) out of sweeps with nothing stranded there.
fn retirement_drain_roots(extra_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(root) = managed_worktree_root() {
        roots.push(root);
    }
    if let Ok(default_root) = default_worktree_root()
        && validate_managed_root_fs(&default_root).is_ok()
        && !roots.iter().any(|existing| existing == &default_root)
        && [".trash", ".archive"]
            .iter()
            .any(|dir| trash_is_directory(&default_root.join(dir)))
    {
        roots.push(default_root);
    }
    // a stalled external volume moves launches onto the fallback root, and
    // trees retired there keep their bins once the volume answers again: the
    // active root moves back and no receipt names the fallback root.
    if let Ok(policy) = crate::windows::configured_local_policy()
        && let Some(fallback) = &policy.storage_fallback_root
        && let Ok(fallback_root) = validate_managed_root(&fallback.join("worktrees"))
        && !roots.iter().any(|existing| existing == &fallback_root)
        && [".trash", ".archive"]
            .iter()
            .any(|dir| trash_is_directory(&fallback_root.join(dir)))
    {
        roots.push(fallback_root);
    }
    for root in extra_roots {
        if !roots.iter().any(|existing| existing == root) {
            roots.push(root.clone());
        }
    }
    roots.retain(|root| !is_disallowed_isolated_path(root));
    roots
}

fn plain_directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_dir())
        .unwrap_or(false)
}

fn trash_is_directory(trash: &Path) -> bool {
    trash.parent().is_some_and(plain_directory) && plain_directory(trash)
}

const TRASH_MARKER_FILE: &str = ".tm-trash";
const ARCHIVE_STRIPPED_FILE: &str = ".tm-archive-compacted";
const ARCHIVE_SOURCE_PATHS_FILE: &str = ".tm-restorable-source";
const ARCHIVE_SALVAGE_FILE: &str = ".tm-salvage";
const ARCHIVE_SALVAGE_FAILED_FILE: &str = ".tm-salvage-failed";
const SALVAGE_BUDGET: Duration = Duration::from_secs(300);
const RETIRED_OUTPUT_DIR: &str = "output";
const TRASH_MARKER_VERSION: u32 = 2;

/// marker written into a new trash entry before the rename. the sweep and the
/// background delete only touch entries carrying a valid one, so a stray file
/// or directory under `.trash` is never deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TrashMarker {
    version: u32,
    worktree_id: Option<String>,
    original_path: String,
    trashed_at_ms: u64,
    pid: u32,
    #[serde(default)]
    repository_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo_id: Option<String>,
}

/// a retirement marker read outside the repository lock. `entry` is the
/// receipt's own path, derived with no I/O; `marker` is `None` for a missing,
/// unreadable, or invalid marker, which the locked tail keeps for repair.
struct ResumeMarkerRead {
    entry: PathBuf,
    marker: Option<TrashMarker>,
}

/// read the resume marker with no lock held. the filesystem read can block on
/// a stalled volume, and under the repository mutation lock it stalls every
/// disjoint operation on the repository. callers read before locking and hand
/// the result to [`resume_archive_pending_locked`], which revalidates the
/// receipt under the lock before trusting it.
fn pre_read_resume_marker(managed: &ManagedWorktree) -> Option<ResumeMarkerRead> {
    let entry = PathBuf::from(managed.retirement.as_ref()?.entry_path.clone());
    Some(ResumeMarkerRead {
        marker: trash_marker(&entry),
        entry,
    })
}

fn trash_marker(path: &Path) -> Option<TrashMarker> {
    let marker_path = path.join(TRASH_MARKER_FILE);
    if !fs::symlink_metadata(&marker_path)
        .ok()?
        .file_type()
        .is_file()
    {
        return None;
    }
    let text = fs::read_to_string(marker_path).ok()?;
    let marker: TrashMarker = serde_json::from_str(&text).ok()?;
    if marker.version != TRASH_MARKER_VERSION || marker.original_path.is_empty() {
        return None;
    }
    Some(marker)
}

fn is_trash_entry(path: &Path, trash: &Path) -> bool {
    if path.parent() != Some(trash) || !trash_is_directory(trash) {
        return false;
    }
    // symlink metadata, so a link pointing at a directory is not a directory
    // here: nothing under `.trash` is ever followed.
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    trash_marker(path).is_some()
}

/// create a marked retirement entry. deletion requires its matching archived
/// registry receipt; interrupted transitions retain both entry and source.
fn prepare_retirement_entry(
    path: &Path,
    managed: &ManagedWorktree,
    repository: &Path,
    repo_id: &str,
    retains_files: bool,
) -> Result<PathBuf> {
    if path.components().any(|part| {
        matches!(
            part,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) || !plain_directory(path)
    {
        bail!("worktree path is not a plain directory: {}", path.display());
    }
    let selected = managed.managed_root.as_deref().map(Path::new);
    let root = retirement_root_for(path, selected)?;
    let trash = root.join(if retains_files { ".archive" } else { ".trash" });
    fs::create_dir_all(&root)
        .with_context(|| format!("create worktree root {}", root.display()))?;
    if !plain_directory(&root) {
        bail!("worktree root is not a plain directory: {}", root.display());
    }
    if let Err(error) = fs::create_dir(&trash)
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(error).with_context(|| format!("create worktree trash {}", trash.display()));
    }
    if !trash_is_directory(&trash) {
        bail!(
            "worktree trash is not a plain directory: {}",
            trash.display()
        );
    }
    let base = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("tree");
    let pid = std::process::id();
    let mut attempt = 0u32;
    let dest = loop {
        let name = if attempt == 0 {
            format!("{base}-{pid}-{}", now_ms())
        } else {
            format!("{base}-{pid}-{}-{attempt}", now_ms())
        };
        let candidate = trash.join(name);
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("create worktree trash entry"),
        }
        attempt += 1;
        if attempt > 100 {
            bail!("worktree trash is crowded; could not name a free entry");
        }
    };
    let marker = TrashMarker {
        version: TRASH_MARKER_VERSION,
        worktree_id: Some(managed.managed_worktree_id.clone()),
        original_path: path.to_string_lossy().into_owned(),
        trashed_at_ms: now_ms(),
        pid,
        repository_path: Some(repository.to_string_lossy().into_owned()),
        repo_id: Some(repo_id.to_string()),
    };
    let text = match serde_json::to_string(&marker) {
        Ok(text) => text,
        Err(error) => {
            let _ = fs::remove_dir(&dest);
            return Err(error).context("encode trash marker");
        }
    };
    let marker_path = dest.join(TRASH_MARKER_FILE);
    let mut marker_file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker_path)
    {
        Ok(file) => file,
        Err(error) => {
            let _ = fs::remove_dir(&dest);
            return Err(error)
                .with_context(|| format!("mark worktree trash entry {}", dest.display()));
        }
    };
    if let Err(error) = marker_file.write_all(text.as_bytes()) {
        let _ = fs::remove_file(&marker_path);
        let _ = fs::remove_dir(&dest);
        return Err(error).context("write worktree trash marker");
    }
    marker_file.sync_all()?;
    drop(marker_file);
    fs::File::open(&dest)?.sync_all()?;
    fs::File::open(&trash)?.sync_all()?;
    Ok(dest)
}

/// retire a tree whose caller already read its status (the release
/// observation), so no whole-tree scan runs under the repository lock. an
/// edit that lands after that read is in the moved tree, and
/// [`finish_retirement`] reads the moved tree and keeps it for the archive
/// window. a held `lock` is released for that scan and reacquired to record
/// the finish.
fn retire_worktree_observed(
    service: &GitOperations,
    managed: &ManagedWorktree,
    retains_files: bool,
    compact_source: bool,
    lock: Option<RepoLock>,
) -> Result<PathBuf> {
    if managed.lifecycle != ManagedLifecycle::Active {
        bail!("worktree is not active; retain its unresolved retirement");
    }
    let path = Path::new(&managed.canonical_path);
    let source = service.relaunch_source(path)?;
    if source.managed_worktree_id != managed.managed_worktree_id {
        bail!("worktree retirement identity changed");
    }
    let moved = begin_retirement_locked(service, managed, retains_files)?;
    finish_retirement(service, moved, compact_source, lock)
}

pub(crate) fn planned_creator_has_ended(managed: &ManagedWorktree) -> bool {
    let Some(id) = managed.creator_session.as_deref() else {
        return false;
    };
    if crate::session_move::cloud_publish_withheld(id)
        || crate::session_move::moved_owner(id).is_some_and(|owner| owner != managed.machine_id)
        || ProcessPins::load().pins(Path::new(&managed.canonical_path))
    {
        return false;
    }
    session::load_record(id).ok().is_some_and(|record| {
        record.machine_id.as_deref() == Some(managed.machine_id.as_str())
            && (record.exited_at_ms.is_some() || record.state == crate::state::State::Exited)
            && !session::is_record_live_fresh(&record)
    })
}

pub(crate) fn retire_created_worktree_locked(
    service: &GitOperations,
    managed: &ManagedWorktree,
    creation_operation: &str,
) -> Result<PathBuf> {
    let current = service.inspect_worktree(&managed.managed_worktree_id)?;
    if current.creation_operation != creation_operation
        || managed.creation_operation != creation_operation
        || current.canonical_path != managed.canonical_path
        || current.lifecycle != ManagedLifecycle::Planned
        || !current.attached_sessions.is_empty()
        || ProcessPins::load().pins(Path::new(&managed.canonical_path))
    {
        bail!("created worktree cleanup lacks current exclusive creation ownership");
    }
    // a failed creation cannot claim a clean, published tree. keep its source
    // and evidence, including untracked files setup or hydration left behind.
    let moved = begin_retirement_locked(service, managed, true)?;
    finish_retirement(service, moved, false, None)
}

/// a retirement past its rename: the tree sits in its entry and the receipt is
/// persisted as `ArchivePending`; staging output and the finish record remain.
struct MovedRetirement {
    pending: ManagedWorktree,
    dest: PathBuf,
    repository: PathBuf,
    globs: Vec<String>,
    /// held until the finish is recorded; resume refuses while it is held.
    fence: crate::disk_cache::MaintenanceLock,
}

/// everything up to the atomic move aside, which needs the repository lock.
/// no whole-tree scan runs here: `retains_files` is the caller's decision.
fn begin_retirement_locked(
    service: &GitOperations,
    managed: &ManagedWorktree,
    retains_files: bool,
) -> Result<MovedRetirement> {
    // setup can take the repository lock while holding this lock.
    let Some(_setup) = service.try_setup_lock(&managed.managed_worktree_id)? else {
        bail!("worktree dependency setup or write is still active");
    };
    phase("preserving worktree source and retirement receipt");
    let path = Path::new(&managed.canonical_path);
    crate::execution_target::ensure_worktree_released(path)?;
    let common =
        git_common_dir(service.repo_root()).context("retirement repository unavailable")?;
    let repository =
        primary_checkout(&common).context("retirement primary checkout unavailable")?;
    if paths_equal(&repository, path) || git_common_dir(&repository).as_ref() != Some(&common) {
        bail!("retirement lacks a surviving checkout in the same repository");
    }
    // classify against the live index, which also protects force-added files
    // under ignored directories. preserve the same evidence as the sweep.
    let globs = Config::load_for_cwd(path)?.worktree.evidence_globs;
    let dest =
        prepare_retirement_entry(path, managed, &repository, service.repo_id(), retains_files)?;
    let prepare_pending = (|| -> Result<(ManagedWorktree, crate::disk_cache::MaintenanceLock)> {
        let mut pending = managed.clone();
        // a published branch may be deleted below; retain its final source for resume.
        let head_ref = format!(
            "refs/recovery/worktrees/{}-head",
            managed.managed_worktree_id
        );
        pin_head(path, &head_ref)?;
        if !pending.safety_refs.contains(&head_ref) {
            pending.safety_refs.push(head_ref);
        }
        // working bytes can match HEAD while the index still holds unique staged
        // source. pin that tree before pruning the worktree's admin directory.
        // an unmerged index cannot be written as a tree. drop the conflicted paths
        // from a temp copy of the index (their working bytes move into the archive
        // entry intact) so every other staged blob still gets a recovery ref.
        // a missing index file holds no staged entries (write-tree on a missing
        // temp index writes the empty tree, which differs from HEAD^{tree} and
        // would record a bogus *-index ref that blocks clean-entry disposal).
        let index_file =
            crate::recovery::git_checked(path, &["rev-parse", "--git-path", "index"], None)?;
        let index_file = path.join(String::from_utf8(index_file.stdout)?.trim());
        if index_file.exists() {
            let scratch = tempfile::tempdir()?;
            let temp_index = scratch.path().join("index");
            fs::copy(&index_file, &temp_index).context("copy worktree index")?;
            let unmerged = crate::recovery::git_checked(
                path,
                &["ls-files", "--unmerged", "-z"],
                Some(&temp_index),
            )?;
            let mut conflicted = std::collections::BTreeSet::new();
            for record in unmerged.stdout.split(|byte| *byte == 0) {
                if let Some(tab) = record.iter().position(|byte| *byte == b'\t') {
                    conflicted.insert(String::from_utf8(record[tab + 1..].to_vec())?);
                }
            }
            if !conflicted.is_empty() {
                let mut args = vec!["update-index", "--force-remove", "--"];
                args.extend(conflicted.iter().map(String::as_str));
                crate::recovery::git_checked(path, &args, Some(&temp_index))?;
            }
            let index = crate::recovery::git_checked(path, &["write-tree"], Some(&temp_index))?;
            let index = String::from_utf8(index.stdout)?.trim().to_string();
            let head_tree =
                crate::recovery::git_checked(path, &["rev-parse", "HEAD^{tree}"], None)?;
            if !index.is_empty() && index != String::from_utf8(head_tree.stdout)?.trim() {
                let index_ref = format!(
                    "refs/recovery/worktrees/{}-index",
                    managed.managed_worktree_id
                );
                let snapshot = crate::recovery::git_checked(
                    path,
                    &[
                        "commit-tree",
                        &index,
                        "-p",
                        "HEAD",
                        "-m",
                        "recovery: worktree staged source",
                    ],
                    None,
                )?;
                let snapshot = String::from_utf8(snapshot.stdout)?;
                git(path, &["update-ref", &index_ref, snapshot.trim()])?;
                pending.safety_refs.push(index_ref);
            }
        }
        let Some(fence) = service.try_retirement_fence(&managed.managed_worktree_id)? else {
            bail!("another process is finalizing this worktree's retirement");
        };
        pending.lifecycle = ManagedLifecycle::ArchivePending;
        pending.retirement = Some(WorktreeRetirement {
            entry_path: dest.to_string_lossy().into_owned(),
            retains_files,
            prepared_at_ms: now_ms(),
        });
        pending.updated_at_ms = now_ms();
        // old wrappers also recognize this as a human lock. an interrupted pending
        // transition must survive cleanup by binaries without retirement receipts.
        // the caller's hold check already found any owner lock's holder finished
        // (a live or unseen holder refuses earlier), so that stale claim is
        // replaced by the pending mark. a human lock never reaches here.
        match lock_reason(path)?.as_deref() {
            Some("archive pending") => {}
            Some(reason) if reason.starts_with(LOCK_REASON_PREFIX) => {
                git(path, &["worktree", "unlock", &managed.canonical_path])?;
                git(
                    path,
                    &[
                        "worktree",
                        "lock",
                        "--reason",
                        "archive pending",
                        &managed.canonical_path,
                    ],
                )?;
            }
            _ => git(
                path,
                &[
                    "worktree",
                    "lock",
                    "--reason",
                    "archive pending",
                    &managed.canonical_path,
                ],
            )?,
        }
        service.persist_managed(&pending)?;
        Ok((pending, fence))
    })();
    let (pending, fence) = match prepare_pending {
        Ok(prepared) => prepared,
        Err(error) => {
            // an aborted retirement before ArchivePending persists must not leave
            // an unreceipted marker-only directory behind.
            let _ = fs::remove_file(dest.join(TRASH_MARKER_FILE));
            let _ = fs::remove_dir(&dest);
            return Err(error);
        }
    };
    phase("moving worktree into recovery custody");
    fs::rename(path, dest.join("tree"))
        .with_context(|| format!("move {} aside to {}", path.display(), dest.display()))?;
    fs::File::open(path.parent().context("worktree has no parent")?)?.sync_all()?;
    fs::File::open(&dest)?.sync_all()?;
    Ok(MovedRetirement {
        pending,
        dest,
        repository,
        globs,
        fence,
    })
}

/// the part of a retirement after the move aside. nothing can reach the tree
/// now, so the scan of its status and the staging of regenerable output need no
/// repository lock: a held `lock` is released for them, then reacquired to
/// record the finish. an interruption leaves the `ArchivePending` receipt the
/// sweep resumes.
fn finish_retirement(
    service: &GitOperations,
    moved: MovedRetirement,
    compact_source: bool,
    lock: Option<RepoLock>,
) -> Result<PathBuf> {
    let MovedRetirement {
        mut pending,
        dest,
        repository,
        globs,
        fence: _fence,
    } = moved;
    let relock = lock.is_some();
    drop(lock);
    let tree = dest.join("tree");
    phase("classifying the moved worktree");
    let status = crate::recovery::git_checked(
        &tree,
        &["status", "--porcelain=v1", "-z", "--ignored=matching"],
        None,
    )?
    .stdout;
    let (_, ignored) = parse_nontracked(&status);
    // an edit that landed between the caller's evidence and the rename is in
    // the moved tree now; its receipt keeps it for the archive window too.
    let keeps_files = status_is_dirty(&status)
        || ignored
            .iter()
            .any(|ignored| may_hold_evidence(ignored, &globs));
    // stage only ignored entries classified against the live index. renames
    // stay on this volume and do not walk dependency trees under the repository
    // lock. the existing admitted trash drain owns deletion after retirement.
    let ignored_output = regenerable_ignored_entries(ignored, &globs);
    if !ignored_output.is_empty() {
        let output = dest.join(RETIRED_OUTPUT_DIR);
        fs::create_dir(&output)?;
        // keep each entry's original relative path: a bare index hid a dotenv
        // file from name-based guards, and evidence readers could not tell
        // output to avoid from output to read.
        for ignored in &ignored_output {
            let relative = ignored.trim_end_matches('/');
            let source = tree.join(relative);
            let staged = output.join(relative);
            if let Some(parent) = staged.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&source, &staged)
                .with_context(|| format!("stage ignored output {}", source.display()))?;
        }
        fs::File::open(&output)?.sync_all()?;
        fs::File::open(&dest)?.sync_all()?;
    }
    // dirty source reaches origin before anything can purge it; a failed push
    // leaves the archive and its salvage retry at the purge gate.
    if status_is_dirty(&status)
        && let Err(error) = salvage_retired_source(
            service,
            &pending.managed_worktree_id,
            pending.task_id.as_deref(),
            &pending.canonical_path,
            &dest,
        )
    {
        tracing::warn!(entry = %dest.display(), %error, "retired source not salvaged yet; the purge retries");
    }
    // keep ArchivePending and the retirement fence through compaction, so a
    // concurrent sweep cannot delete the entry while it is being inspected.
    // published source is already recoverable; on a volume under its
    // maintenance floor, do not leave a full checkout waiting for the
    // background sweep while the next worktree needs its space. with room to
    // spare the drain reclaims it and the removal returns without spending the
    // budget. raw blob proof preserves edits, evidence and materialized LFS payloads.
    if compact_source
        && below_maintenance_floor(&dest)
        && ProcessPins::load().hold_detail(&dest).is_none()
    {
        phase("reclaiming reconstructible retired source");
        // best effort inside a budget: a slow or stalled volume must not hold
        // the removal open until its caller times out and strands the receipt.
        // whatever is left stays in the entry for the trash drain, which runs
        // the same proof and strip.
        let deadline = Instant::now() + RETIRE_COMPACT_BUDGET;
        match restorable_source_paths(
            &repository,
            &dest,
            &format!(
                "refs/recovery/worktrees/{}-head",
                pending.managed_worktree_id
            ),
            Some(deadline),
        ) {
            Ok(source) => {
                for paths in source.chunks(512) {
                    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                        tracing::warn!(entry = %dest.display(), "retired source compaction left for the trash drain");
                        break;
                    };
                    let mut command = archive_strip_command(&dest.join("tree"), paths);
                    command.stdout(Stdio::piped()).stderr(Stdio::piped());
                    match crate::session_resources::run_command_with_timeout(command, left) {
                        Ok(output) if output.status.success() => {}
                        outcome => {
                            let reason = match outcome {
                                Ok(output) => {
                                    String::from_utf8_lossy(&output.stderr).trim().to_string()
                                }
                                Err(error) => error.to_string(),
                            };
                            tracing::warn!(entry = %dest.display(), %reason, "retired source compaction left for the trash drain");
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(entry = %dest.display(), %error, "retired source compaction left for the trash drain");
            }
        }
    }
    let _relocked = if relock {
        phase("waiting for the repository lock to record the retirement");
        Some(service.lock()?)
    } else {
        None
    };
    // a resume may have recorded the finish while the lock was free; keep its
    // record and add only what this scan found.
    if relock {
        pending = service.inspect_worktree(&pending.managed_worktree_id)?;
    }
    if keeps_files && let Some(receipt) = pending.retirement.as_mut() {
        receipt.retains_files = true;
    }
    pending.lifecycle = ManagedLifecycle::Archived;
    pending.attached_sessions.clear();
    pending.updated_at_ms = now_ms();
    phase("recording completed worktree retirement");
    service.persist_managed(&pending)?;
    git(
        &repository,
        &["worktree", "unlock", &pending.canonical_path],
    )?;
    // recovery custody is durable. drain regenerable output now; a deferred
    // drain stays for the sweep, without delaying this removal or touching tree.
    if !ignored_output.is_empty() && ProcessPins::load().hold_detail(&dest).is_none() {
        match configured_worktree_delete() {
            Ok(hook) => {
                let mut command = match hook {
                    Some(hook) => {
                        let output = dest.join(RETIRED_OUTPUT_DIR);
                        let mut command = guarded_delete_command(&output);
                        command.arg(hook).arg("--entries").arg(output);
                        command
                    }
                    None => archive_strip_command(&dest, &[RETIRED_OUTPUT_DIR.to_string()]),
                };
                std::os::unix::process::CommandExt::process_group(&mut command, 0);
                match command
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(mut child) => {
                        std::thread::spawn(move || child.wait());
                    }
                    Err(error) => {
                        tracing::warn!(entry = %dest.display(), %error, "retired output drain left for the sweep")
                    }
                }
            }
            Err(error) => {
                tracing::warn!(entry = %dest.display(), %error, "retired output drain left for the sweep")
            }
        }
    }
    Ok(dest)
}

fn retirement_entry_landed(entry: &Path) -> bool {
    plain_directory(&entry.join("tree"))
        || entry.join(RETIRED_OUTPUT_DIR).is_dir()
        || entry.join(ARCHIVE_SOURCE_PATHS_FILE).is_file()
}

fn retired_entry_custody(
    service: &GitOperations,
    record: &ManagedWorktree,
    entry: &Path,
) -> Result<()> {
    if retirement_entry_landed(entry) {
        let head = format!(
            "refs/recovery/worktrees/{}-head",
            record.managed_worktree_id
        );
        anyhow::ensure!(
            record.safety_refs.contains(&head),
            "retirement HEAD ref was not recorded"
        );
        for reference in &record.safety_refs {
            crate::recovery::git_checked(
                service.repo_root(),
                &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
                None,
            )
            .with_context(|| format!("recovery ref {reference} is missing"))?;
        }
    }
    Ok(())
}

/// Resume a retirement that persisted its `ArchivePending` receipt but never
/// finished the move aside (or never recorded the finish). The receipt's own
/// entry is the only destination, and only when the tree is clean, published,
/// and held by nobody: anything needing a snapshot, a live holder, a foreign
/// lock, or a changed source stays kept with its reason. `Planned` trees never
/// resume here; only exclusive creation proof may clean those up. The caller
/// holds the repository mutation lock and verified its release authority.
/// The marker arrives pre-read outside the lock ([`pre_read_resume_marker`]):
/// a blocked marker read under the lock stalls every disjoint operation, so
/// no filesystem marker I/O happens here. A pre-read for another entry, or
/// none at all, means the ledger moved under the read and keeps the tree as
/// changed; a missing or unreadable marker keeps it for repair, exactly as a
/// locked read did. Returns `None` when `managed` is not an interrupted
/// retirement.
#[allow(clippy::too_many_arguments)]
fn resume_archive_pending_locked(
    service: &GitOperations,
    managed: &ManagedWorktree,
    session_id: &str,
    live: &LiveSessions,
    explicit_owner: Option<&str>,
    keep_branch: bool,
    observation: Option<&ReleaseObservation>,
    resume_marker: Option<&ResumeMarkerRead>,
) -> Option<ReleaseReport> {
    if managed.lifecycle != ManagedLifecycle::ArchivePending {
        return None;
    }
    let path = Path::new(&managed.canonical_path);
    let kept = |detail: &str| kept_report(path, Some(managed), detail);
    // a live finalizer works outside the repository lock; its pending record
    // is not interrupted. held for the whole resume.
    let _fence = match service.try_retirement_fence(&managed.managed_worktree_id) {
        Ok(Some(fence)) => fence,
        Ok(None) => return Some(kept("retirement is being finalized by another process")),
        Err(_) => {
            return Some(kept(
                "cannot verify the retirement finalizer; kept for repair",
            ));
        }
    };
    if managed.repo_id != service.repo_id() {
        // names the recorded and current identities and the facts already in
        // hand so the owner can tell drift from a genuinely foreign record.
        return Some(kept(&format!(
            "interrupted retirement records repo {} (machine {}, managed worktree root {}) but this repository is {} (machine {}, checkout {})",
            managed.repo_id,
            managed.machine_id,
            // an absent root means the tree follows the machine policy.
            managed
                .managed_root
                .as_deref()
                .unwrap_or("from machine policy"),
            service.repo_id(),
            service.machine_id(),
            service.repo_root().display(),
        )));
    }
    let Some(receipt) = managed.retirement.as_ref() else {
        return Some(kept(
            "interrupted retirement has no receipt; kept for repair",
        ));
    };
    let entry = PathBuf::from(&receipt.entry_path);
    let Some(read) = resume_marker else {
        return Some(kept("worktree changed while checking release evidence"));
    };
    if read.entry != entry {
        return Some(kept("worktree changed while checking release evidence"));
    }
    let Some(marker) = read.marker.as_ref() else {
        return Some(kept("retirement entry marker is missing; kept for repair"));
    };
    if marker.worktree_id.as_deref() != Some(managed.managed_worktree_id.as_str())
        || marker.original_path != managed.canonical_path
    {
        return Some(kept("retirement entry does not match its registry receipt"));
    }
    // the rename aside persists its entry before anything else touches it, so a
    // tree, staged output or compaction receipt in the entry proves the retired
    // tree left the path. whatever stands at the path now is another
    // incarnation, not the tree this receipt governs.
    let landed = retirement_entry_landed(&entry);
    match ReleaseSource::read(service, path) {
        Ok(source) if !landed => Some(resume_pending_source_locked(
            service,
            managed,
            session_id,
            live,
            explicit_owner,
            keep_branch,
            observation,
            &source,
            receipt,
            &entry,
            &kept,
        )),
        _ => Some(resume_pending_moved_locked(
            service, managed, live, &entry, landed, &kept,
        )),
    }
}

/// Finish an interrupted retirement whose source still stands: the receipt's
/// own entry is the only destination, and only for a clean, published tree
/// nobody holds. Mirrors the tail of `commit_retirement_locked` without
/// preparing a second entry.
#[allow(clippy::too_many_arguments)]
fn resume_pending_source_locked(
    service: &GitOperations,
    managed: &ManagedWorktree,
    session_id: &str,
    live: &LiveSessions,
    explicit_owner: Option<&str>,
    keep_branch: bool,
    observation: Option<&ReleaseObservation>,
    source: &ReleaseSource,
    receipt: &WorktreeRetirement,
    entry: &Path,
    kept: &dyn Fn(&str) -> ReleaseReport,
) -> ReleaseReport {
    let path = Path::new(&managed.canonical_path);
    // the caller's evidence fences this attempt: a source that moved under us
    // keeps its reason instead of resuming a stale receipt.
    if observation.is_some_and(|baseline| baseline.source != *source) {
        return kept("worktree changed while checking release evidence");
    }
    // identity: the same repository, a surviving primary checkout, and the
    // recorded admin directory. anything else is a different tree wearing the
    // record's path.
    let common = git_common_dir(path);
    let expected = git_common_dir(service.repo_root());
    let (Some(common), Some(expected)) = (common, expected) else {
        return kept("retirement repository unavailable");
    };
    if common != expected {
        return kept("worktree moved to another repository");
    }
    let Some(repository) = primary_checkout(&common) else {
        return kept("retirement primary checkout unavailable");
    };
    if paths_equal(&repository, path) {
        return kept("refusing to retire the primary checkout");
    }
    if git_common_dir(&repository).as_ref() != Some(&common) {
        return kept("retirement lacks a surviving checkout in the same repository");
    }
    let live_git_dir = String::from_utf8_lossy(&source.git_dir).trim().to_string();
    let same_admin = fs::canonicalize(Path::new(&live_git_dir)).ok()
        == fs::canonicalize(Path::new(&managed.git_dir)).ok();
    if !same_admin {
        return kept("worktree retirement identity changed");
    }
    // holds: no live session, no task, no creator claim, no process pin. a
    // remote holder unseen past the grace needs a snapshot first, which this
    // resume does not take, so it stays too.
    let live_now = match live.reloaded() {
        Ok(live_now) => live_now,
        Err(_) => return kept("cannot verify live holders; tree kept"),
    };
    let unpublished =
        observation.map_or_else(|| unpublished_commits(path), |read| read.unpublished);
    match release_hold(
        path,
        Some(managed),
        &live_now,
        &ProcessPins::load(),
        explicit_owner,
    ) {
        Ok(Hold::Free) => {}
        Ok(Hold::Held(detail)) => return kept(&detail),
        Err(_) => return kept("cannot verify live holders; tree kept"),
    }
    // only clean, published work moves without a snapshot. an edit that landed
    // after the interruption has no snapshot, so it keeps the tree for a fresh
    // release instead of retiring it under the old receipt.
    match worktree_has_nontracked_files(path) {
        Ok(false) => {}
        _ => {
            return kept(
                "worktree changed since its interrupted retirement; kept for a fresh snapshot release",
            );
        }
    }
    if worktree_is_dirty(path) || unpublished {
        return kept(
            "worktree changed since its interrupted retirement; kept for a fresh snapshot release",
        );
    }
    // locks: only our own intermediate mark or a dead owner's claim may go. a
    // live owner's claim and any human lock stay exactly as they are.
    unlock_if_ours(path, session_id, &live_now).ok();
    match lock_reason(path).unwrap_or(None).as_deref() {
        None | Some("archive pending") => {}
        Some(reason) if reason.starts_with(LOCK_REASON_PREFIX) => {
            return kept("worktree is locked by a live session");
        }
        Some(_) => return kept("worktree has a human lock"),
    }
    if !plain_directory(entry) {
        return kept("retirement entry is gone; kept for repair");
    }
    // the canonical tail: rename aside, record the finish, release the mark.
    // a failure here keeps the record pending with its reason; a rename that
    // landed before the failure finalizes on the next attempt.
    let tail = (|| -> Result<()> {
        fs::rename(path, entry.join("tree"))
            .with_context(|| format!("move {} aside to {}", path.display(), entry.display()))?;
        fs::File::open(path.parent().context("worktree has no parent")?)?.sync_all()?;
        fs::File::open(entry)?.sync_all()?;
        let mut done = managed.clone();
        // an edit that raced the rename is in the moved tree now; its receipt
        // keeps it for the archive window too, as in the canonical path.
        if !receipt.retains_files
            && worktree_is_dirty(&entry.join("tree"))
            && let Some(resumed) = done.retirement.as_mut()
        {
            resumed.retains_files = true;
        }
        done.lifecycle = ManagedLifecycle::Archived;
        done.attached_sessions.clear();
        done.updated_at_ms = now_ms();
        service.persist_managed(&done)?;
        // best effort after the finish is recorded: a stale mark never blocks
        // the sweep's receipt check, and the prune below drops the old path.
        let _ = git(
            &repository,
            &["worktree", "unlock", &managed.canonical_path],
        );
        Ok(())
    })();
    if let Err(error) = tail {
        return kept(&format!("interrupted retirement resume failed: {error:#}"));
    }
    let _ = git(&repository, &["worktree", "prune"]);
    if !keep_branch && !managed.branch.is_empty() && managed.branch != "HEAD" {
        let _ = git(&repository, &["branch", "-d", &managed.branch]);
    }
    crate::worktrees::invalidate_worktree_list_cache(&repository);
    ReleaseReport {
        path: managed.canonical_path.clone(),
        worktree_id: Some(managed.managed_worktree_id.clone()),
        action: ReleaseAction::Removed,
        detail: retired_detail(service, &managed.managed_worktree_id, entry),
    }
}

/// Record the finish of an interrupted retirement whose rename already landed:
/// the source is gone, the receipt's entry holds the tree, and every named
/// holder is provably dead. Writes the `Archived` receipt the sweep drains on;
/// moves and deletes nothing.
fn resume_pending_moved_locked(
    service: &GitOperations,
    managed: &ManagedWorktree,
    live: &LiveSessions,
    entry: &Path,
    landed: bool,
    kept: &dyn Fn(&str) -> ReleaseReport,
) -> ReleaseReport {
    let path = Path::new(&managed.canonical_path);
    // a landed retirement already holds the tree in its entry: no claim can
    // protect what moved, and the path may carry a recreated husk. only an
    // unproven move needs the source gone and its holders dead.
    if !landed {
        if path.exists() {
            return kept("worktree source is unreadable but present; kept for repair");
        }
        if !plain_directory(&entry.join("tree")) && !entry.join(TRASH_MARKER_FILE).is_file() {
            return kept("retirement source and entry are both gone; kept for repair");
        }
        // only provably dead local holders finalize here. a live claim, or a
        // remote claim silence cannot disprove, keeps the record pending.
        let live_now = match live.reloaded() {
            Ok(live_now) => live_now,
            Err(_) => return kept("cannot verify live holders; tree kept"),
        };
        let mut holders = managed.attached_sessions.clone();
        if let Some(creator) = managed.creator_session.as_deref() {
            holders.push(creator.to_string());
        }
        for holder in &holders {
            let id = holder.split('@').next().unwrap_or(holder);
            if live_now.rows.iter().any(|(row, _)| row == id) {
                return kept(&format!("live session {holder} still claims this tree"));
            }
            if holder.contains('@') {
                return kept(&format!("remote holder {holder} still claims this tree"));
            }
            if !crate::session_id::is_canonical(id) {
                continue;
            }
            if session::load_record(id).is_ok_and(|record| session::is_record_live_fresh(&record)) {
                return kept(&format!("live session {holder} still claims this tree"));
            }
        }
    }
    let mut done = managed.clone();
    done.lifecycle = ManagedLifecycle::Archived;
    done.attached_sessions.clear();
    done.updated_at_ms = now_ms();
    if let Err(error) = service.persist_managed(&done) {
        return kept(&format!("interrupted retirement resume failed: {error:#}"));
    }
    // the interrupted finish never released git's "archive pending" lock, and
    // prune skips locked registrations, so the record of the moved path would
    // outlive its tree until someone ran git by hand.
    let repository = service.repo_root();
    let _ = git(repository, &["worktree", "unlock", &managed.canonical_path]);
    let _ = git(repository, &["worktree", "prune"]);
    crate::worktrees::invalidate_worktree_list_cache(repository);
    // the entry keeps its archive-window receipt; the sweep drains it next pass.
    ReleaseReport {
        path: managed.canonical_path.clone(),
        worktree_id: Some(managed.managed_worktree_id.clone()),
        action: ReleaseAction::Removed,
        detail: retired_detail(service, &managed.managed_worktree_id, entry),
    }
}

const DRY_RUN_RESUME_DETAIL: &str = "interrupted retirement; an applied sweep resumes it";

/// Finalize stranded `ArchivePending` retirements whose source is already
/// gone: the scan only yields rows for live checkouts, so these records never
/// reach the row flow. Each candidate re-reads its record under the mutation
/// lock and runs the same resume, with the same receipt, holder, and race
/// fences; anything unresumable stays kept with its reason. Records no live
/// row can reference are the only ones finalized here, so the row flow never
/// reports the same tree twice.
fn resume_stranded_retirements(
    service: &GitOperations,
    live: &LiveSessions,
    report: &mut SweepReport,
    stranded: Vec<ManagedWorktree>,
    apply: bool,
) -> Result<()> {
    for candidate in stranded {
        let path = Path::new(&candidate.canonical_path);
        // a dry run only observes: resuming renames the tree and persists the
        // ledger, so it reports the pending retirement and touches nothing.
        if !apply {
            report
                .rows
                .push(kept_report(path, Some(&candidate), DRY_RUN_RESUME_DETAIL));
            continue;
        }
        live.prepare_holders(path, Some(&candidate))?;
        let resume_marker = pre_read_resume_marker(&candidate);
        let _lock = service.lock()?;
        let Some(managed) = service.find_managed_by_path(path)? else {
            continue;
        };
        if managed != candidate {
            continue;
        }
        let Some(resumed) = resume_archive_pending_locked(
            service,
            &managed,
            "sweep",
            live,
            None,
            false,
            None,
            resume_marker.as_ref(),
        ) else {
            continue;
        };
        if !matches!(resumed.action, ReleaseAction::Kept) {
            log_release(
                &resumed,
                "sweep",
                "managed sweep, resumed interrupted retirement",
            );
        }
        report.rows.push(resumed);
    }
    Ok(())
}

/// what a release report says about where the space went, from the receipt:
/// recovery files are purged once their archive or trash grace expires.
fn retired_detail(service: &GitOperations, worktree_id: &str, destination: &Path) -> String {
    if !destination.exists() {
        return "clean, published worktree deleted; regenerable output reclaimed".into();
    }
    let tree = destination.join("tree");
    let retains_files = service
        .inspect_worktree(worktree_id)
        .ok()
        .and_then(|managed| managed.retirement)
        .is_none_or(|receipt| receipt.retains_files);
    if retains_files {
        let hours = Config::load()
            .unwrap_or_default()
            .worktree
            .archive_expire_hours;
        let mut detail = format!(
            "Archived edits and evidence in {}; unchanged source restores from the recovery HEAD",
            tree.display()
        );
        if let Some(hours) = hours {
            detail.push_str(&format!(". The sweep purges archived files after {hours}h. Move the archive entry to the sibling .held directory to keep it."));
        }
        detail
    } else {
        format!(
            "source retired to {}; deletion deferred to the next admitted sweep",
            tree.display()
        )
    }
}

/// the archived registry record owning this exact retirement entry, whether or
/// not sessions are still attached to it.
fn retired_trash_registry_record(
    service: &GitOperations,
    marker: &TrashMarker,
    entry: &Path,
) -> Result<ManagedWorktree> {
    let id = marker
        .worktree_id
        .as_deref()
        .context("trash has no registry identity")?;
    let managed = service.inspect_worktree(id)?;
    let receipt = managed
        .retirement
        .as_ref()
        .context("trash has no durable retirement receipt")?;
    // the owning git registry and exact retirement receipt survive a primary
    // move. repo_id hashes the common-directory path, so its cached value is
    // not retirement lineage once that path changes. an archived record means
    // the move aside finished, so a tree at the original path is a new
    // incarnation of a reused name and never keeps this entry.
    if managed.lifecycle != ManagedLifecycle::Archived
        || managed.managed_worktree_id != id
        || managed.canonical_path != marker.original_path
        || Path::new(&receipt.entry_path) != entry
    {
        bail!("trash does not match a retired registry record");
    }
    Ok(managed)
}

fn retired_trash_record(
    service: &GitOperations,
    marker: &TrashMarker,
    entry: &Path,
) -> Result<ManagedWorktree> {
    let managed = retired_trash_registry_record(service, marker, entry)?;
    if !managed.attached_sessions.is_empty() {
        bail!("trash does not match a retired registry record");
    }
    Ok(managed)
}

fn is_not_found_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

fn is_record_missing(service: &GitOperations, worktree_id: &str) -> bool {
    matches!(service.inspect_worktree(worktree_id), Err(error) if is_not_found_error(&error))
}

fn superseded_archived_record(
    service: &GitOperations,
    marker: &TrashMarker,
    entry: &Path,
) -> Result<Option<ManagedWorktree>> {
    let Some(id) = marker.worktree_id.as_deref() else {
        return Ok(None);
    };
    let record = match service.inspect_worktree(id) {
        Ok(record) => record,
        Err(error) if is_not_found_error(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(receipt) = &record.retirement else {
        return Ok(None);
    };
    if record.lifecycle != ManagedLifecycle::Archived
        || record.managed_worktree_id != id
        || record.canonical_path != marker.original_path
        || !record.attached_sessions.is_empty()
        || Path::new(&receipt.entry_path) == entry
        || receipt.prepared_at_ms < marker.trashed_at_ms
    {
        return Ok(None);
    }
    Ok(Some(record))
}

// an interrupted attempt can leave a marker before its receipt is written.
// preserve it separately only when a later archived receipt owns the same
// identity and no source or other evidence remains in this entry.
fn reconcile_superseded_marker(
    service: &GitOperations,
    marker: &TrashMarker,
    entry: &Path,
    pins: &ProcessPins,
    apply: bool,
) -> Result<Option<ReleaseReport>> {
    let Some(id) = marker.worktree_id.as_deref() else {
        return Ok(None);
    };
    if pins.hold_detail(entry).is_some() {
        return Ok(None);
    }
    let Some(_lock) = service.try_lock()? else {
        return Ok(None);
    };
    let Some(superseded) = superseded_archived_record(service, marker, entry)? else {
        return Ok(None);
    };
    if !record_belongs_to_active_state(&superseded) {
        return Ok(None);
    }
    let Some(_fence) = service.try_retirement_fence(id)? else {
        return Ok(None);
    };
    let mut entries = fs::read_dir(entry)?;
    if entries
        .next()
        .transpose()?
        .is_none_or(|item| item.file_name() != TRASH_MARKER_FILE)
        || entries.next().transpose()?.is_some()
        || trash_marker(entry).as_ref() != Some(marker)
    {
        return Ok(None);
    }
    let root = entry
        .parent()
        .and_then(Path::parent)
        .context("retirement root missing")?;
    let held = root.join(".held");
    let mut detail = "superseded retirement marker; apply preserves it in .held".to_string();
    if apply {
        fs::create_dir_all(&held)?;
        anyhow::ensure!(
            plain_directory(&held),
            "retirement evidence hold is not a plain directory"
        );
        let name = entry
            .file_name()
            .context("retirement entry has no name")?
            .to_string_lossy();
        let bucket = held.join(format!(
            "{name}-evidence-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir(&bucket)?;
        let destination = bucket.join(entry.file_name().unwrap());
        fs::rename(entry, &destination)?;
        fs::File::open(&bucket)?.sync_all()?;
        fs::File::open(&held)?.sync_all()?;
        fs::File::open(entry.parent().unwrap())?.sync_all()?;
        detail = format!(
            "superseded retirement marker preserved in {}",
            destination.display()
        );
    }
    Ok(Some(ReleaseReport {
        path: entry.to_string_lossy().into_owned(),
        worktree_id: Some(id.to_string()),
        action: ReleaseAction::Removed,
        detail,
    }))
}

/// v1 marker: the pre-receipt shape. [`TrashMarker`] parses these bytes but
/// version-gates them out of the drain; this shape names exactly the five v1
/// fields and rejects anything else, so unknown versions and shapes never
/// reach the migration below.
const LEGACY_TRASH_MARKER_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyTrashMarker {
    version: u32,
    worktree_id: Option<String>,
    original_path: String,
    trashed_at_ms: u64,
    pid: u32,
}

/// read a version-1 marker, `None` for anything else: a missing or non-plain
/// marker, malformed json, an unknown shape, or any version that is not 1.
/// those entries are not legacy retirements; the sweep leaves them exactly as
/// the drain does today.
fn legacy_trash_marker(entry: &Path) -> Option<LegacyTrashMarker> {
    let marker_path = entry.join(TRASH_MARKER_FILE);
    if !fs::symlink_metadata(&marker_path)
        .ok()?
        .file_type()
        .is_file()
    {
        return None;
    }
    let text = fs::read_to_string(marker_path).ok()?;
    let marker: LegacyTrashMarker = serde_json::from_str(&text).ok()?;
    if marker.version != LEGACY_TRASH_MARKER_VERSION {
        return None;
    }
    Some(marker)
}

/// one legacy entry's migration outcome. a migrated entry carries a v2 marker
/// and a durable receipt the drain owns from here. a kept entry stays
/// untouched with the gate that refused it. an unknown id names no record in
/// this repository, so the driver tries the next one.
#[derive(Debug)]
enum LegacyMigration {
    NotLegacy,
    /// migrated and unknown entries carry no id: the driver test pins the
    /// migrated path row-less and the unknown row id-less, so the upgraded
    /// marker and the drain's later verdict are what carry the identity.
    /// kept entries report their id in their row instead.
    Migrated,
    Kept {
        worktree_id: Option<String>,
        detail: String,
    },
    UnknownId,
}

/// Migrate one verified version-1 trash entry onto the native retirement path:
/// the same registry match, entry boundary, hold, and preservation gates as
/// any release, then the same durable receipt the drain deletes on. `None`
/// (via [`LegacyMigration::NotLegacy`]) when the entry carries no v1 marker
/// at all: stray files, v2 entries, and malformed or unknown markers are not
/// legacy retirements and stay exactly as the drain leaves them. Anything
/// v1-shaped but unverifiable is kept with the gate that refused it. In
/// particular a tree whose git metadata is gone is never declared clean from
/// its age, its empty safety refs, or its marker: only a live git linkage
/// that proves clean and published, with no untracked files and no holder,
/// earns the receipt. The caller holds no lock; the transition re-validates
/// and persists under the repository mutation lock, receipt before marker, so
/// a retry completes either half.
fn migrate_legacy_trash_entry(
    service: &GitOperations,
    entry: &Path,
    pins: &ProcessPins,
) -> Result<LegacyMigration> {
    let Some(marker) = legacy_trash_marker(entry) else {
        return Ok(LegacyMigration::NotLegacy);
    };
    // entry boundary: a plain directory directly under a `.trash` or
    // `.archive` dir. symlinks are never followed here.
    if !plain_directory(entry)
        || entry.parent().is_none_or(|trash| {
            trash
                .file_name()
                .is_none_or(|name| name != ".trash" && name != ".archive")
        })
    {
        return Ok(LegacyMigration::Kept {
            worktree_id: marker.worktree_id,
            detail:
                "legacy trash entry is not directly under a retirement directory; kept for repair"
                    .into(),
        });
    }
    let Some(id) = marker.worktree_id.clone().filter(|id| !id.is_empty()) else {
        return Ok(LegacyMigration::Kept {
            worktree_id: None,
            detail: "legacy trash has no registry identity; kept for repair".into(),
        });
    };
    if marker.original_path.is_empty()
        || !Path::new(&marker.original_path).is_absolute()
        || Path::new(&marker.original_path).components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Ok(LegacyMigration::Kept {
            worktree_id: Some(id),
            detail: "legacy trash names an invalid original path; kept for repair".into(),
        });
    }
    let Ok(managed) = service.inspect_worktree(&id) else {
        return Ok(LegacyMigration::UnknownId);
    };
    let kept = |detail: &str| {
        Ok(LegacyMigration::Kept {
            worktree_id: Some(id.clone()),
            detail: detail.into(),
        })
    };
    // only an archived record without a competing receipt can migrate: any
    // other lifecycle belongs to its own recovery, and a receipt for another
    // entry means this entry is not the retired tree. a receipt for this very
    // entry is a previous attempt that persisted the receipt but never
    // upgraded the marker; it re-verifies and completes below.
    if managed.lifecycle != ManagedLifecycle::Archived {
        return kept("registry lifecycle does not authorize a legacy migration; kept");
    }
    if managed.repo_id != service.repo_id() {
        return kept("legacy trash belongs to another repository; kept");
    }
    if managed.canonical_path != marker.original_path {
        return kept("legacy trash does not match its registry record; kept");
    }
    if !managed.attached_sessions.is_empty() {
        return kept("live sessions still claim this tree; kept");
    }
    if let Some(receipt) = managed.retirement.as_ref()
        && Path::new(&receipt.entry_path) != entry
    {
        return kept("legacy trash does not match its registry receipt; kept");
    }
    // a tree recreated at the original path since the move-aside owns the
    // path now; the legacy entry is not it.
    let original = Path::new(&marker.original_path);
    match fs::symlink_metadata(original) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {
            return kept("original path is live again; kept for an explicit decision");
        }
        Err(_) => return kept("cannot verify the original path; kept"),
    }
    let tree = entry.join("tree");
    if !plain_directory(&tree) {
        return kept("legacy trash holds no tree; kept for repair");
    }
    // the `.git` pointer must be a plain file: a symlink, a directory, or a
    // missing pointer is not a worktree admin link, and without it no git
    // read below can prove anything about the tree.
    if !fs::symlink_metadata(tree.join(".git")).is_ok_and(|meta| meta.file_type().is_file()) {
        return kept("legacy trash git metadata is gone; kept for repair");
    }
    // live linkage, proven against this repository by genuine git: a pruned
    // admin directory fails here, and a failed proof keeps the tree instead
    // of reading its silence as clean.
    let expected = git_common_dir(service.repo_root());
    if expected.is_none() || git_common_dir(&tree) != expected {
        return kept("legacy trash git metadata is gone; kept for repair");
    }
    match git_registers(service.repo_root(), original) {
        Ok(false) => {}
        Ok(true) => {
            return kept("git still registers the original path; kept for explicit linkage repair");
        }
        Err(_) => return kept("cannot verify git registration; kept"),
    }
    // a live process with its cwd or an open file in the entry keeps it, as
    // it would have kept the tree: a cwd follows the rename.
    if let Some(detail) = pins.hold_detail(entry) {
        return Ok(LegacyMigration::Kept {
            worktree_id: Some(id),
            detail: format!("trash; {detail}"),
        });
    }
    // only a clean, published tree with no untracked files is disposable from
    // the entry itself. dirt, unpublished commits, and untracked work all
    // keep the whole tree for an explicit snapshot-first decision; the
    // archive window cannot cover them because it already elapsed years ago.
    if worktree_is_dirty(&tree) {
        return kept("legacy trash holds uncommitted work; kept for an explicit snapshot release");
    }
    if unpublished_commits(&tree) {
        return kept(
            "legacy trash holds unpublished commits; kept for an explicit snapshot release",
        );
    }
    match worktree_has_nontracked_files(&tree) {
        Ok(false) => {}
        Ok(true) => {
            return kept("legacy trash holds untracked files; kept whole for an explicit decision");
        }
        Err(_) => return kept("cannot verify untracked files; kept"),
    }
    // the preservation gate runs even though the tree reads clean: a failure
    // here keeps the tree, and dirt that raced the checks above lands in a
    // snapshot and keeps the tree instead of disposing it.
    match recovery::preserve_tracked_worktree(
        &tree.to_string_lossy(),
        &format!("worktrees/{id}"),
        "legacy trash migration",
    ) {
        PreserveOutcome::Clean => {}
        PreserveOutcome::Preserved { refname, .. } => {
            return Ok(LegacyMigration::Kept {
                worktree_id: Some(id),
                detail: format!(
                    "legacy trash changed during preservation; snapshotted to {refname}, tree kept"
                ),
            });
        }
        PreserveOutcome::Error { error } => {
            return Ok(LegacyMigration::Kept {
                worktree_id: Some(id),
                detail: format!("preserve failed: {error}"),
            });
        }
    }
    let _lock = service.lock()?;
    // re-validate under the lock: a concurrent ledger or filesystem change
    // keeps the tree instead of migrating a stale read.
    let current = match service.inspect_worktree(&id) {
        Ok(current) => current,
        Err(_) => return kept("registry record changed while verifying; kept"),
    };
    if current != managed
        || legacy_trash_marker(entry).as_ref() != Some(&marker)
        || fs::symlink_metadata(original).is_ok()
        || worktree_is_dirty(&tree)
    {
        return kept("legacy trash changed while verifying; kept");
    }
    let mut done = current;
    done.retirement = Some(WorktreeRetirement {
        entry_path: entry.to_string_lossy().into_owned(),
        retains_files: false,
        prepared_at_ms: now_ms(),
    });
    done.updated_at_ms = now_ms();
    service.persist_managed(&done)?;
    // the earned upgrade: the same history, plus the repository this service
    // just proved. written atomically; a crash before it retries from the
    // receipt above.
    let upgraded = TrashMarker {
        version: TRASH_MARKER_VERSION,
        worktree_id: Some(id.clone()),
        original_path: marker.original_path.clone(),
        trashed_at_ms: marker.trashed_at_ms,
        pid: marker.pid,
        repository_path: Some(service.repo_root().to_string_lossy().into_owned()),
        repo_id: Some(service.repo_id().to_string()),
    };
    let text = serde_json::to_string(&upgraded).context("encode trash marker")?;
    let staging = entry.join(".tm-trash.migrating");
    fs::write(&staging, text.as_bytes())
        .with_context(|| format!("stage upgraded marker for {}", entry.display()))?;
    fs::rename(&staging, entry.join(TRASH_MARKER_FILE))
        .with_context(|| format!("upgrade marker for {}", entry.display()))?;
    // the canonical tail drops the stale registration the same way.
    let _ = git(service.repo_root(), &["worktree", "prune"]);
    Ok(LegacyMigration::Migrated)
}

/// Migrate verified v1 trash entries at the known retirement roots onto the
/// native path, before the drain deletes what the migration receipted. Runs
/// only on applying sweeps: it writes the ledger. The owning repository is
/// the one whose ledger names the marker's worktree id; an entry no opened
/// repository names is kept once, not once per repository. Anything
/// unverifiable stays kept with its reason, exactly like an unconfirmable v2
/// entry.
fn migrate_legacy_trash(
    report: &mut SweepReport,
    capacity: &mut impl FnMut(&Path) -> bool,
    services: &std::collections::HashMap<PathBuf, GitOperations>,
    extra_roots: &[PathBuf],
) {
    let roots = retirement_drain_roots(extra_roots);
    let pins = ProcessPins::load();
    let mut ordered: Vec<&GitOperations> = services.values().collect();
    ordered.sort_by(|left, right| left.store_path().cmp(right.store_path()));
    let mut remaining = Config::load()
        .unwrap_or_default()
        .worktree
        .cleanup_batch_size;
    for root in &roots {
        if !capacity(root) {
            continue;
        }
        for dir in [".trash", ".archive"] {
            let trash = root.join(dir);
            if !trash_is_directory(&trash) {
                continue;
            }
            let entries = match fs::read_dir(&trash) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .collect();
            paths.sort();
            for path in paths {
                if !plain_directory(&path) || legacy_trash_marker(&path).is_none() {
                    continue;
                }
                if remaining == 0 || !capacity(&path) {
                    return;
                }
                remaining -= 1;
                let mut unknown = false;
                for service in &ordered {
                    let outcome = migrate_legacy_trash_entry(service, &path, &pins);
                    unknown = matches!(&outcome, Ok(LegacyMigration::UnknownId));
                    match outcome {
                        Err(error) => {
                            report.rows.push(ReleaseReport {
                                path: path.to_string_lossy().into_owned(),
                                worktree_id: None,
                                action: ReleaseAction::Kept,
                                detail: format!("legacy trash; migration failed: {error:#}"),
                            });
                            break;
                        }
                        Ok(LegacyMigration::NotLegacy) => break,
                        Ok(LegacyMigration::UnknownId) => {}
                        Ok(LegacyMigration::Migrated) => break,
                        Ok(LegacyMigration::Kept {
                            worktree_id,
                            detail,
                        }) => {
                            report.rows.push(ReleaseReport {
                                path: path.to_string_lossy().into_owned(),
                                worktree_id,
                                action: ReleaseAction::Kept,
                                detail: format!("legacy trash; {detail}"),
                            });
                            break;
                        }
                    }
                }
                if unknown {
                    report.rows.push(ReleaseReport {
                        path: path.to_string_lossy().into_owned(),
                        worktree_id: None,
                        action: ReleaseAction::Kept,
                        detail: "legacy trash names an unknown worktree; kept".into(),
                    });
                }
            }
        }
    }
}

/// configured executable shared by trash and install-cache deletion.
pub(crate) fn configured_worktree_delete() -> Result<Option<PathBuf>> {
    let snapshot = crate::config_engine::current_runtime_global_snapshot()?;
    Ok(snapshot
        .engine
        .as_ref()
        .and_then(|engine| engine.value.worktree.delete_command.as_deref())
        .map(|command| PathBuf::from(crate::paths::expand_home(command))))
}

/// delete children before the marker so an interrupted sweep can resume.
/// a configured hook runs under the same volume guard as the default command.
fn trash_delete_command(trash_path: &Path) -> Command {
    let mut command = guarded_delete_command(trash_path);
    match configured_worktree_delete() {
        Ok(Some(hook)) => {
            command.arg(hook).arg(trash_path).arg(TRASH_MARKER_FILE);
            command.stdin(Stdio::null());
            return command;
        }
        Err(error) => {
            command
                .args([
                    "sh",
                    "-c",
                    "printf '%s\\n' \"$1\" >&2; exit 1",
                    "tm-delete-error",
                ])
                .arg(error.to_string())
                .stdin(Stdio::null());
            return command;
        }
        Ok(None) => {}
    }
    // the salvage receipt leaves with the marker, last: a delete that stops
    // partway must keep it, or the next drain pushes the same source again.
    command
        .arg("sh")
        .arg("-c")
        .arg("find \"$1\" -mindepth 1 -maxdepth 1 ! -name \"$2\" ! -name \"$3\" -exec rm -rf -- {} + 2>/dev/null || { find \"$1\" -mindepth 1 -maxdepth 1 ! -name \"$2\" ! -name \"$3\" -exec chmod -R u+rwX -- {} + ; find \"$1\" -mindepth 1 -maxdepth 1 ! -name \"$2\" ! -name \"$3\" -exec rm -rf -- {} + ; } && rm -f -- \"$1/$3\" \"$1/$2\" && rmdir \"$1\"")
        .arg("tm-trash-delete")
        .arg(trash_path)
        .arg(TRASH_MARKER_FILE)
        .arg(ARCHIVE_SALVAGE_FILE)
        .stdin(Stdio::null());
    command
}

/// what a drain does with each expired entry.
#[derive(Clone, Copy)]
pub(crate) enum DrainMode<'a> {
    #[cfg(test)]
    Delete,
    /// report what `Delete` would remove and change nothing
    Plan,
    /// delete only these entry paths: the plan the caller already printed
    Only(&'a std::collections::HashSet<String>),
    /// the caller drains separately, after the release pass
    Skip,
}

/// returns whether work was selected or another drain holds a root, so the
/// scheduler retries pending work rather than stamping the pass empty.
pub(crate) fn empty_trash_scoped(
    report: &mut SweepReport,
    idle: impl FnMut() -> Option<f64>,
    extra_roots: &[PathBuf],
    mode: DrainMode<'_>,
) -> bool {
    empty_trash_at_worktree_roots_with_output(
        report,
        idle,
        extra_roots,
        mode,
        |window, command, lock| window.output(command, |command| lock.inherit_into(command)),
    )
}

/// the expired entries a drain would delete, as rows, with nothing deleted,
/// migrated or rewritten. the drain's own guards decide, so this lists what
/// the apply pass is about to remove.
pub(crate) fn plan_expired_retirements(
    report: &mut SweepReport,
    idle: impl FnMut() -> Option<f64>,
    extra_roots: &[PathBuf],
) {
    empty_trash_at_worktree_roots_with_output(
        report,
        idle,
        extra_roots,
        DrainMode::Plan,
        |_, _, _| Err(std::io::Error::other("dry run never deletes")),
    );
}

fn empty_trash_at_worktree_roots_with_output(
    report: &mut SweepReport,
    idle: impl FnMut() -> Option<f64>,
    extra_roots: &[PathBuf],
    mode: DrainMode<'_>,
    mut output: impl FnMut(
        &crate::windows::BackgroundWindow,
        Command,
        &crate::disk_cache::MaintenanceLock,
    ) -> std::io::Result<std::process::Output>,
) -> bool {
    if matches!(mode, DrainMode::Skip) {
        return false;
    }
    let mut capacity = retirement_capacity(idle);
    let mut pending = false;
    let roots = retirement_drain_roots(extra_roots);
    let worktree_config = Config::load().unwrap_or_default().worktree;
    let archive_expire_ms = worktree_config.archive_expire_ms();
    let trash_expire_ms = worktree_config.trash_expire_ms();
    let pins = ProcessPins::load();
    let mut remaining = worktree_config.cleanup_batch_size;
    for root in roots {
        let trash = root.join(".trash");
        let archive = root.join(".archive");
        if !trash_is_directory(&trash) && !trash_is_directory(&archive) {
            continue;
        }
        if !matches!(mode, DrainMode::Plan) {
            for bin in [
                &trash,
                &archive,
                &root.join(".held"),
                &archive.join(".held"),
            ] {
                drop_stale_entry_fences(bin);
            }
        }
        // scans hold no window; each restartable deletion yields to queued quiet work.
        let mut delete_command = |entry: &Path, command: Command| {
            // selecting work is enough to retry next tick: a bounded helper can
            // unlink many files yet leave the entry, or admission can defer it.
            pending = true;
            if matches!(mode, DrainMode::Plan) {
                return Err(std::io::Error::other("dry run never deletes"));
            }
            if remaining == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "maintenance batch complete; continue cleanup in the next normal prune pass",
                ));
            }
            remaining -= 1;
            let window = retirement_window(false)?;
            phase("deleting retired files at background priority");
            let fence = try_entry_fence(entry)
                .map_err(std::io::Error::other)?
                .ok_or_else(|| std::io::Error::other("entry is being drained elsewhere"))?;
            let output = output(&window, command, &fence);
            forget_gone_entry_fence(entry);
            deletion_output(output?)
        };
        if !drain_retired(
            report,
            &mut capacity,
            &mut delete_command,
            &pins,
            &[(&trash, false), (&archive, true)],
            archive_expire_ms,
            trash_expire_ms,
            mode,
        ) {
            if remaining == 0 {
                return pending;
            }
            continue;
        }
        if !matches!(mode, DrainMode::Plan)
            && !strip_held_output(
                report,
                &mut capacity,
                &mut delete_command,
                &pins,
                &[root.join(".held"), archive.join(".held")],
                mode,
            )
        {
            if remaining == 0 {
                return pending;
            }
            continue;
        }
    }
    pending
}

/// a held entry is kept by hand for its tree, but the staged output/ beside it
/// is regenerable ignored output the sweep itself moved there. drop it so a
/// hold costs the untracked work it exists for. false once deletion deferred.
fn strip_held_output(
    report: &mut SweepReport,
    capacity: &mut impl FnMut(&Path) -> bool,
    delete_command: &mut impl FnMut(&Path, Command) -> std::io::Result<std::process::Output>,
    pins: &ProcessPins,
    held_dirs: &[PathBuf],
    mode: DrainMode<'_>,
) -> bool {
    for held in held_dirs {
        if !trash_is_directory(held) {
            continue;
        }
        let Ok(entries) = fs::read_dir(held) else {
            continue;
        };
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if !is_trash_entry(&path, held)
                || fs::symlink_metadata(path.join(RETIRED_OUTPUT_DIR)).is_err()
                || pins.hold_detail(&path).is_some()
                || matches!(mode, DrainMode::Only(planned)
                    if !planned.contains(path.to_string_lossy().as_ref()))
            {
                continue;
            }
            if !capacity(&path) {
                return false;
            }
            let command = archive_strip_command(&path, &[RETIRED_OUTPUT_DIR.to_string()]);
            match delete_command(&path, command) {
                Ok(output) if output.status.success() => report.rows.push(ReleaseReport {
                    path: path.to_string_lossy().into_owned(),
                    worktree_id: trash_marker(&path).and_then(|marker| marker.worktree_id),
                    action: ReleaseAction::Removed,
                    detail: "held; staged output dropped".into(),
                }),
                Ok(_) => {}
                Err(error) if is_cleanup_deferral(&error) => return false,
                Err(_) => {}
            }
        }
    }
    true
}

/// batch exhaustion and a held quiet window are the cleanup's own capacity
/// limits and end the drain. any other delete failure belongs to its entry:
/// the sweep reports it and moves on, retrying it next sweep.
fn is_cleanup_deferral(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::Interrupted
}

// exit 75 is temporary admission/budget exhaustion, rather than an entry error.
fn deletion_output(output: std::process::Output) -> std::io::Result<std::process::Output> {
    if output.status.code() == Some(75) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            format!(
                "deletion deferred: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(output)
}

const RETIREMENT_WINDOW_WAIT_SECS: u64 = 60;
const RETIREMENT_WINDOW_POLL_MS: u64 = 250;

fn retirement_window(parallel: bool) -> std::io::Result<crate::windows::BackgroundWindow> {
    retirement_window_until(parallel, None)
}

fn retirement_window_until(
    parallel: bool,
    deadline_secs: Option<u64>,
) -> std::io::Result<crate::windows::BackgroundWindow> {
    use crate::windows::BackgroundWindow;

    let wait_budget = match deadline_secs {
        Some(epoch_secs) => {
            Duration::from_secs(epoch_secs.saturating_sub(now_ms() / 1000).saturating_sub(5))
        }
        None => Duration::from_secs(RETIREMENT_WINDOW_WAIT_SECS),
    };
    retirement_window_with(
        || match BackgroundWindow::try_acquire_child("worktree archive cleanup", parallel)
            .map_err(std::io::Error::other)?
        {
            crate::windows::BackgroundAcquire::Granted(window) => Ok(Ok(*window)),
            crate::windows::BackgroundAcquire::Denied(reason) => Ok(Err(reason)),
        },
        crate::daemon_restart::launches_closed,
        wait_budget,
        Duration::from_millis(RETIREMENT_WINDOW_POLL_MS),
    )
}

/// wait briefly when another maintenance delete holds the background slot so
/// concurrent sweeps and `--entry` runs serialize instead of dropping planned
/// drains. quiet windows and daemon restarts still preempt immediately.
fn retirement_window_with<T>(
    mut try_acquire: impl FnMut() -> std::io::Result<
        std::result::Result<T, crate::windows::BackgroundDenial>,
    >,
    mut launches_closed: impl FnMut() -> bool,
    wait_budget: Duration,
    poll_interval: Duration,
) -> std::io::Result<T> {
    use crate::windows::BackgroundDenial;

    let deadline = Instant::now() + wait_budget;
    let mut announced = false;
    loop {
        match try_acquire()? {
            Ok(window) => return Ok(window),
            Err(BackgroundDenial::Quiet) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    BackgroundDenial::Quiet.detail(),
                ));
            }
            Err(BackgroundDenial::Busy) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if launches_closed() || remaining.is_zero() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        BackgroundDenial::Busy.detail(),
                    ));
                }
                if !announced {
                    phase("waiting for maintenance window");
                    announced = true;
                }
                std::thread::sleep(poll_interval.min(remaining));
            }
        }
    }
}

fn run_retirement_command(
    mut command: Command,
    lock: &crate::disk_cache::MaintenanceLock,
    deadline_secs: Option<u64>,
    parallel: bool,
) -> std::io::Result<std::process::Output> {
    let window = retirement_window_until(parallel, deadline_secs)?;
    if let Some(deadline) = deadline_secs {
        command.env("TM_TRASH_STEP_DEADLINE", deadline.to_string());
    }
    if parallel {
        command.env("TM_PRUNE_DELETE_SLOTS", PARALLEL_DELETE_SLOTS.to_string());
    }
    deletion_output(window.output(command, |command| lock.inherit_into(command))?)
}

/// disk pressure must not depend on CPU idleness: the existing deletion guard
/// throttles IO and CPU and still yields to quiet work. measure the entry's
/// volume, not HOME, so external worktree roots use their own free space.
fn retirement_capacity(mut idle: impl FnMut() -> Option<f64>) -> impl FnMut(&Path) -> bool {
    let minimum = crate::config_engine::runtime_global_engine()
        .ok()
        .and_then(|engine| engine.disk.cleanup_minimum_idle_percent);
    let free_gib_floor = crate::windows::configured_local_policy()
        .ok()
        .and_then(|policy| policy.maintenance_free_disk_gib);
    move |path| {
        minimum
            .is_none_or(|minimum| idle().is_some_and(|sample| (minimum..=100.0).contains(&sample)))
            || free_gib_floor.is_some_and(|floor| below_free_space_floor(path, floor))
    }
}

fn below_maintenance_floor(path: &Path) -> bool {
    let floor = crate::windows::configured_local_policy()
        .ok()
        .and_then(|policy| policy.maintenance_free_disk_gib);
    floor.is_some_and(|floor| below_free_space_floor(path, floor))
}

fn below_free_space_floor(path: &Path, floor: f64) -> bool {
    crate::machine::disk_free_bytes_at(path)
        .is_some_and(|free| (free as f64) < floor * 1024.0 * 1024.0 * 1024.0)
}

/// delete slots a parallel drain batch shares: the host's child core cap, so
/// distinct volumes can progress together.
const PARALLEL_DELETE_SLOTS: usize = crate::windows::BACKGROUND_CHILD_CORES;

/// a retirement entry keeps a tree's untracked work for its recovery
/// window, but its ignored output (node_modules, dist, target) is what an
/// install or build regenerates. unchanged tracked files in archives also
/// restore from the pinned HEAD. disposable files go at background
/// priority, keeping every ignored entry that may hold evidence, so an archive
/// costs about the untracked work it exists for. a stamp beside the marker
/// records the strip; an entry held by a live process waits for a later sweep.
/// an error row ends this batch only when deletion itself was deferred.
fn strip_retired_output(
    entry: &Path,
    marker: &TrashMarker,
    pins: &ProcessPins,
    capacity: &mut impl FnMut(&Path) -> bool,
    run: &mut impl FnMut(Command) -> std::io::Result<std::process::Output>,
    dependencies_only: bool,
) -> std::result::Result<Option<ReleaseReport>, ReleaseReport> {
    let stamp = entry.join(ARCHIVE_STRIPPED_FILE);
    if fs::symlink_metadata(&stamp).is_ok() || pins.hold_detail(entry).is_some() || !capacity(entry)
    {
        return Ok(None);
    }
    let tree = entry.join("tree");
    let row = |action, detail: String| ReleaseReport {
        path: entry.to_string_lossy().into_owned(),
        worktree_id: marker.worktree_id.clone(),
        action,
        detail,
    };
    let regenerable = (|| -> Result<Vec<String>> {
        let service = open_retired_entry_repository(marker, entry)?;
        let repo = service.repo_root();
        // the lock confirms the receipt and nothing more: the scan below walks
        // an unbounded ignored tree and must never run while it is held, or
        // every worktree remove and prune on the repository queues behind it.
        let retired = {
            let _registry = service.try_lock()?.context("archive repository is busy")?;
            retired_trash_record(&service, marker, entry)?
        };
        let snapshot = format!("refs/recovery/worktrees/{}", retired.managed_worktree_id);
        let head = if retired.safety_refs.contains(&snapshot) {
            snapshot
        } else {
            format!("{snapshot}-head")
        };
        let ignored = archived_ignored_entries(repo, &tree, &head)?;
        // a tree's config resolves through its primary checkout, so these are
        // the globs that sent it to the archive.
        let globs = Config::load_for_cwd(repo)?.worktree.evidence_globs;
        let mut disposable = regenerable_ignored_entries(ignored, &globs)
            .into_iter()
            .filter(|ignored| {
                !dependencies_only
                    || Path::new(ignored)
                        .components()
                        .any(|part| part.as_os_str() == "node_modules")
            })
            .collect::<Vec<_>>();
        if !dependencies_only {
            let source = restorable_source_paths(
                repo,
                entry,
                &format!(
                    "refs/recovery/worktrees/{}-head",
                    retired.managed_worktree_id
                ),
                None,
            )?;
            disposable.extend(source);
        }
        Ok(disposable)
    })();
    let regenerable = match regenerable {
        Ok(regenerable) => regenerable,
        Err(error) => {
            return Ok(Some(row(
                ReleaseAction::Kept,
                format!("archive; ignored output kept: {error:#}"),
            )));
        }
    };
    // this directory was staged under the repository lock using the live index
    // and evidence globs. its receipt was verified above; deletion holds only
    // the maintenance window and drain lock, including during the recovery grace.
    let staged = fs::symlink_metadata(entry.join(RETIRED_OUTPUT_DIR)).is_ok();
    let commands = staged
        .then(|| archive_strip_command(entry, &[RETIRED_OUTPUT_DIR.to_string()]))
        .into_iter()
        .chain(
            regenerable
                .chunks(512)
                .map(|chunk| archive_strip_command(&tree, chunk)),
        );
    for command in commands {
        match run(command) {
            Ok(output) if output.status.success() => {}
            outcome => {
                let deferred = outcome.as_ref().is_err_and(is_cleanup_deferral);
                let reason = match outcome {
                    Ok(output) => format!(
                        "{}: {}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr).trim()
                    ),
                    Err(error) => error.to_string(),
                };
                let kept = row(
                    ReleaseAction::Kept,
                    format!("retirement; dropping regenerable files deferred: {reason}"),
                );
                // a deferral ends the drain; a failed command is this entry's
                // alone, so the entries behind it still get their turn.
                return if deferred { Err(kept) } else { Ok(Some(kept)) };
            }
        }
    }
    if let Err(error) = fs::write(&stamp, b"") {
        return Ok(Some(row(
            ReleaseAction::Kept,
            format!("archive; strip stamp not written: {error}"),
        )));
    }
    Ok((staged || !regenerable.is_empty()).then(|| {
        row(
            ReleaseAction::Pruned,
            format!(
                "archive; dropped {} regenerable entries, edits and evidence kept",
                regenerable.len() + usize::from(staged)
            ),
        )
    }))
}

/// remove tree-relative paths at background priority. rm never follows a
/// link, so a linked dependency directory loses only its link.
fn archive_strip_command(tree: &Path, paths: &[String]) -> Command {
    let mut command = guarded_delete_command(tree);
    match configured_worktree_delete() {
        Ok(Some(hook)) => {
            command.arg(hook).arg("--entries");
            command.args(paths.iter().map(|path| tree.join(path)));
        }
        Ok(None) => {
            command.args([
                "sh",
                "-c",
                "cd \"$1\" && shift && rm -rf -- \"$@\"",
                "tm-archive-strip",
            ]);
            command.arg(tree).args(paths);
        }
        Err(error) => {
            command.args([
                "sh",
                "-c",
                "printf '%s\\n' \"$1\" >&2; exit 1",
                "tm-delete-error",
            ]);
            command.arg(error.to_string());
        }
    }
    command.stdin(Stdio::null());
    command
}

/// share volume exclusion and git admission with other guarded deletes. embed the
/// guard so an installed binary never depends on a mutable checkout script.
fn guarded_delete_command(path: &Path) -> Command {
    let mut command = match crate::paths::running_binary() {
        Ok(executable) => Command::new(executable),
        Err(error) => {
            let mut command = Command::new("sh");
            command.args(["-c", "printf '%s\\n' \"$1\" >&2; exit 1", "tm-delete-error"]);
            command.arg(error.to_string());
            return command;
        }
    };
    command
        .arg("_guarded-delete")
        .arg(path)
        .env_remove("TM_PRUNE_DELETE_SLOTS");
    command
}

/// drain both retirement bins by recovery deadline before compacting young
/// entries; false once capacity ran out. a young large tree must not spend
/// every deletion command while expired archives accumulate beside it.
#[allow(clippy::too_many_arguments)]
fn drain_retired(
    report: &mut SweepReport,
    capacity: &mut impl FnMut(&Path) -> bool,
    delete_command: &mut impl FnMut(&Path, Command) -> std::io::Result<std::process::Output>,
    pins: &ProcessPins,
    directories: &[(&Path, bool)],
    expire_ms: u64,
    trash_expire_ms: u64,
    mode: DrainMode<'_>,
) -> bool {
    let mut paths = Vec::new();
    for &(directory, archive_dir) in directories {
        if !trash_is_directory(directory) {
            continue;
        }
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if !is_trash_entry(&path, directory) {
                continue;
            }
            let Some(marker) = trash_marker(&path) else {
                continue;
            };
            // trash with retained recovery files waits for both grace periods.
            let retention = if archive_dir {
                expire_ms
            } else {
                expire_ms.max(trash_expire_ms)
            };
            paths.push((
                marker.trashed_at_ms.saturating_add(retention),
                path,
                directory,
                archive_dir,
            ));
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let remotes = drift::RemoteRefs::default();
    for (_, path, directory, archive_dir) in paths {
        if !drain_retired_entries(
            report,
            capacity,
            delete_command,
            pins,
            directory,
            expire_ms,
            trash_expire_ms,
            archive_dir,
            vec![path],
            &remotes,
            mode,
        ) {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn drain_retired_entries(
    report: &mut SweepReport,
    capacity: &mut impl FnMut(&Path) -> bool,
    delete_command: &mut impl FnMut(&Path, Command) -> std::io::Result<std::process::Output>,
    pins: &ProcessPins,
    trash: &Path,
    expire_ms: u64,
    trash_expire_ms: u64,
    archive_dir: bool,
    paths: Vec<PathBuf>,
    remotes: &drift::RemoteRefs,
    mode: DrainMode<'_>,
) -> bool {
    let dry_run = matches!(mode, DrainMode::Plan);
    for path in paths {
        if !is_trash_entry(&path, trash) {
            continue;
        }
        let Some(marker) = trash_marker(&path) else {
            continue;
        };
        if let Some(detail) = pins.declared_detail(&[&path, Path::new(&marker.original_path)]) {
            report.rows.push(ReleaseReport {
                path: path.to_string_lossy().into_owned(),
                worktree_id: marker.worktree_id,
                action: ReleaseAction::Kept,
                detail: format!("trash; {detail}"),
            });
            continue;
        }
        let young = now_ms().saturating_sub(marker.trashed_at_ms) < expire_ms;
        let trash_young = now_ms().saturating_sub(marker.trashed_at_ms) < trash_expire_ms;
        // the host-wide holder scan waits until an entry is about to be
        // deleted; a held or uninspectable entry then reports why below
        // instead of vanishing from the sweep without a row.
        let retired = (|| -> Result<_> {
            let service = open_retired_entry_repository(&marker, &path)?;
            let observed = retired_trash_record(&service, &marker, &path)?;
            // proof of recoverability only matters to an entry the grace or a
            // retaining receipt would otherwise keep, or an earlier salvage
            // attempt failed and the upstream may already hold the source.
            // the walks run outside the repository lock. the remote answer can take long
            // enough for the source to change without touching the registry
            // record, so the tree is proven clean again after it; only an
            // entry clean on both sides of the remote proof is disposable.
            let receipt_holds = observed
                .retirement
                .as_ref()
                .is_none_or(|receipt| receipt.retains_files);
            let blocked =
                (young && (archive_dir || receipt_holds)) || (!archive_dir && trash_young);
            let salvage_failed = path.join(ARCHIVE_SALVAGE_FAILED_FILE).is_file();
            let head = if blocked || salvage_failed {
                retired_source_head_if_clean(&service, &observed, &path)
                    .ok()
                    .flatten()
            } else {
                None
            };
            let published = head.as_ref().is_some_and(|head| {
                remotes.unpublished_ref_commits(service.repo_root(), head) == Some(0)
            });
            let head = if published {
                retired_source_head_if_clean(&service, &observed, &path)
                    .ok()
                    .flatten()
                    .filter(|rescanned| Some(rescanned) == head.as_ref())
            } else {
                None
            };
            // a busy repository defers only this entry to a later sweep; a
            // wait here would hold the root-wide drain lock for every entry.
            let Some(registry_lock) = service.try_lock()? else {
                bail!("trash repository is busy; a later sweep retries this entry");
            };
            let record = retired_trash_record(&service, &marker, &path)?;
            let disposable = head.is_some() && record == observed;
            Ok((service, registry_lock, record, disposable))
        })();
        let (service, registry_lock, mut record, disposable) = match retired {
            Ok(retired) => retired,
            Err(error)
                if ((error.is::<RepositoryGone>() && !retirement_entry_landed(&path))
                    || error.is::<RegistryRecordMissing>())
                    && !young
                    && pins.hold_detail(&path).is_none() =>
            {
                // no repository remains to salvage into or to hold a receipt:
                // the archive window is the only retention left, and it expired.
                // a receipt pruned before its entry drained leaves the repository
                // but no record; that entry goes once salvage proves its source
                // clean against its recovery head or puts it on origin.
                let reason = if error.is::<RepositoryGone>() {
                    "repository gone"
                } else {
                    match orphan_retired_repository(&marker) {
                        Err(identity) => {
                            report.rows.push(ReleaseReport {
                                path: path.to_string_lossy().into_owned(),
                                worktree_id: marker.worktree_id,
                                action: ReleaseAction::Kept,
                                detail: format!("trash; receipt missing and {identity:#}"),
                            });
                            continue;
                        }
                        // salvage is itself the proof: a tree with nothing past its
                        // recovery head records `clean`, anything else reaches origin.
                        Ok((service, worktree_id)) => {
                            if dry_run {
                                "receipt missing, apply salvages its source to origin first"
                            } else if let Err(error) = salvage_retired_source(
                                &service,
                                worktree_id,
                                None,
                                &marker.original_path,
                                &path,
                            ) {
                                record_salvage_failure(&path, &error);
                                report.rows.push(ReleaseReport {
                                    path: path.to_string_lossy().into_owned(),
                                    worktree_id: marker.worktree_id,
                                    action: ReleaseAction::Kept,
                                    detail: format!(
                                        "trash; receipt missing, kept, source not salvaged to origin: {error:#}"
                                    ),
                                });
                                continue;
                            } else {
                                "receipt missing, source clean or salvaged to origin"
                            }
                        }
                    }
                };
                let display = path.to_string_lossy().into_owned();
                let (action, detail) = if dry_run {
                    (
                        ReleaseAction::Removed,
                        format!("trash; {reason}; expired, apply deletes it"),
                    )
                } else {
                    match delete_command(&path, trash_delete_command(&path)) {
                        Ok(output) if output.status.success() || !path.exists() => {
                            (ReleaseAction::Removed, format!("trash; {reason}; deleted"))
                        }
                        Ok(output) => (
                            ReleaseAction::Kept,
                            format!("trash; background delete failed ({})", output.status),
                        ),
                        Err(error) => {
                            let deferred = is_cleanup_deferral(&error);
                            report.rows.push(ReleaseReport {
                                path: display,
                                worktree_id: marker.worktree_id,
                                action: ReleaseAction::Kept,
                                detail: format!("trash; background delete failed: {error}"),
                            });
                            if deferred {
                                return false;
                            }
                            continue;
                        }
                    }
                };
                report.rows.push(ReleaseReport {
                    path: display,
                    worktree_id: marker.worktree_id,
                    action,
                    detail,
                });
                continue;
            }
            Err(error) => {
                if !matches!(mode, DrainMode::Only(planned) if !planned.contains(path.to_string_lossy().as_ref()))
                    && let Ok(service) = open_retired_entry_repository(&marker, &path)
                    && let Ok(Some(_entry_lock)) = try_entry_fence(&path)
                    && let Ok(Some(row)) =
                        reconcile_superseded_marker(&service, &marker, &path, pins, !dry_run)
                {
                    if !dry_run {
                        forget_gone_entry_fence(&path);
                    }
                    report.rows.push(row);
                    continue;
                }
                report.rows.push(ReleaseReport {
                    path: path.to_string_lossy().into_owned(),
                    worktree_id: marker.worktree_id,
                    action: ReleaseAction::Kept,
                    detail: format!("trash; registry could not confirm retirement: {error:#}"),
                });
                continue;
            }
        };
        // a receipt from an older binary can have retained a clean interrupted
        // creation unconditionally. prove recoverability from the archived
        // bytes and fresh remote refs rather than trusting that classification.
        if disposable
            && !dry_run
            && pins.hold_detail(&path).is_none()
            && let Some(receipt) = record.retirement.as_mut()
            && receipt.retains_files
        {
            receipt.retains_files = false;
            if service.persist_managed(&record).is_err() {
                continue;
            }
        }
        let receipt_holds = record
            .retirement
            .as_ref()
            .is_none_or(|receipt| receipt.retains_files);
        if !disposable
            && ((young && (archive_dir || receipt_holds)) || (!archive_dir && trash_young))
        {
            drop(registry_lock);
            if dry_run {
                continue;
            }
            // the trash grace drops installed dependencies only; the archive
            // window also drops other regenerable ignored output.
            match strip_retired_output(
                &path,
                &marker,
                pins,
                capacity,
                &mut |command| delete_command(&path, command),
                !archive_dir,
            ) {
                Ok(Some(row)) => report.rows.push(row),
                Ok(None) => {}
                Err(row) => {
                    report.rows.push(row);
                    return false;
                }
            }
            continue;
        }
        if let DrainMode::Only(planned) = mode
            && !planned.contains(path.to_string_lossy().as_ref())
        {
            continue;
        }
        if let Some(detail) = pins.hold_detail(&path) {
            report.rows.push(ReleaseReport {
                path: path.to_string_lossy().into_owned(),
                worktree_id: marker.worktree_id,
                action: ReleaseAction::Kept,
                detail: format!("trash; {detail}"),
            });
            continue;
        }
        if let Err(error) = retired_entry_custody(&service, &record, &path) {
            report.rows.push(ReleaseReport {
                path: path.to_string_lossy().into_owned(),
                worktree_id: marker.worktree_id,
                action: ReleaseAction::Kept,
                detail: format!("trash; recovery custody unconfirmed: {error:#}"),
            });
            continue;
        }
        // an expired entry deletes at any load: the background window and
        // batch size throttle it, and an idle gate starves it on busy hosts.
        if dry_run {
            report.rows.push(ReleaseReport {
                path: path.to_string_lossy().into_owned(),
                worktree_id: marker.worktree_id,
                action: ReleaseAction::Removed,
                detail: "trash; expired, apply checks salvage before deleting".into(),
            });
            continue;
        }
        // the receipt proves this uniquely named entry is disposable. the drain
        // lock protects its deletion; new trees at the original path need only
        // the repository lock, which must not follow this entry into rm.
        drop(registry_lock);
        // an entry that is not proven recoverable may hold the only copy of
        // source: it reaches origin first, and stays when the push fails.
        if !disposable
            && let Err(error) = salvage_retired_source(
                &service,
                &record.managed_worktree_id,
                record.task_id.as_deref(),
                &record.canonical_path,
                &path,
            )
        {
            record_salvage_failure(&path, &error);
            report.rows.push(ReleaseReport {
                path: path.to_string_lossy().into_owned(),
                worktree_id: marker.worktree_id,
                action: ReleaseAction::Kept,
                detail: format!("trash; kept, source not salvaged to origin: {error:#}"),
            });
            continue;
        }
        if let Err(error) = fs::remove_file(path.join(ARCHIVE_SALVAGE_FAILED_FILE))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(entry = %path.display(), %error, "could not clear salvage failure");
        }
        let display = path.to_string_lossy().into_owned();
        let mut deferred = false;
        let (action, detail) = match delete_command(&path, trash_delete_command(&path)) {
            Ok(output) if output.status.success() || !path.exists() => {
                (ReleaseAction::Removed, "trash; deleted".into())
            }
            Ok(output) => (
                ReleaseAction::Kept,
                format!(
                    "trash; background delete failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                        .lines()
                        .next()
                        .unwrap_or_default()
                ),
            ),
            Err(error) => {
                deferred = is_cleanup_deferral(&error);
                (
                    ReleaseAction::Kept,
                    format!("trash; background delete failed: {error}"),
                )
            }
        };
        report.rows.push(ReleaseReport {
            path: display,
            worktree_id: marker.worktree_id,
            action,
            detail,
        });
        if deferred {
            return false;
        }
    }
    true
}

pub fn directory_name(project_name: &str, slug: &str) -> String {
    let project = crate::git_operations::slug_for_path(project_name);
    let slug = crate::git_operations::slug_for_path(slug);
    // agents name trees `<project>-<slug>` as the worktree rule says, so a
    // slug that already carries the project prefix is used as is.
    if slug.starts_with(&format!("{project}-")) {
        slug
    } else {
        format!("{project}-{slug}")
    }
}

pub fn cargo_target_dir_for(cwd: &Path) -> Option<PathBuf> {
    let repo = git_common_dir(cwd)?;
    let primary = primary_checkout(&repo)?;
    if paths_equal(&primary, cwd) {
        return None;
    }
    let target = primary.join("build");
    target.is_dir().then_some(target)
}

// recovery recreates only clean source. archived working files require an explicit
// restore, so relaunch cannot silently replace them with a commit checkout.
pub(crate) struct RelaunchWorktree {
    pub cwd: PathBuf,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MovedWorktree {
    branch: String,
    head: MovedWorktreeHead,
    subdir: PathBuf,
    execution: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum MovedWorktreeHead {
    Commit(String),
    Snapshot(MovedWorktreeChanges),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MovedWorktreeChanges {
    base: String,
    snapshot: String,
    pack: String,
}

// base64 still leaves space for the rest of the move in the federation frame.
const MOVE_PACK_LIMIT: u64 = 32 * 1024 * 1024;

pub(crate) fn move_worktree(cwd: &Path) -> Result<Option<MovedWorktree>> {
    let cwd = fs::canonicalize(cwd)?;
    let Some(common) = git_common_dir(&cwd) else {
        return Ok(None);
    };
    let read = |args: &[&str]| move_git(&cwd, args, None);
    let root = PathBuf::from(read(&["rev-parse", "--show-toplevel"])?);
    if primary_checkout(&common).as_deref() == Some(root.as_path()) {
        return Ok(None);
    }
    let branch = read(&["symbolic-ref", "--short", "HEAD"])?;
    let head = read(&["rev-parse", "HEAD"])?;
    let marker = root.join(".tm-execution.json");
    let execution = marker
        .is_file()
        .then(|| -> Result<_> { Ok(serde_json::from_slice(&fs::read(&marker)?)?) })
        .transpose()?;
    Ok(Some(MovedWorktree {
        branch,
        head: MovedWorktreeHead::Commit(head),
        subdir: cwd.strip_prefix(&root)?.to_path_buf(),
        execution,
    }))
}

fn move_git(cwd: &Path, args: &[&str], index: Option<&Path>) -> Result<String> {
    let output = recovery::git_checked(cwd, args, index)?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn move_git_input(cwd: &Path, args: &[&str], bytes: &[u8]) -> Result<String> {
    let mut input = tempfile::tempfile()?;
    input.write_all(bytes)?;
    input.rewind()?;
    let output = crate::git_operations::run_git_with_stdin(
        cwd,
        args,
        Stdio::from(input),
        crate::git_operations::worktree_fetch_timeout(),
    )?;
    if !output.status.success() {
        bail!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

impl MovedWorktree {
    fn base(&self) -> &str {
        match &self.head {
            MovedWorktreeHead::Commit(head) => head,
            MovedWorktreeHead::Snapshot(changes) => &changes.base,
        }
    }

    // the target rebuilds the tree from origin, so a local commit travels on its own branch.
    pub(crate) fn publish(&self, cwd: &Path) -> Result<()> {
        let refspec = format!("{}:refs/heads/{}", self.base(), self.branch);
        git(cwd, &["push", "origin", &refspec])
            .context("push the moving session's branch to origin")
    }

    pub(crate) fn capture_changes(&mut self, cwd: &Path, replace: bool) -> Result<()> {
        if replace {
            // the live predecessor still owns its builder workspace.
            self.execution = None;
        }
        let root = crate::git::toplevel(cwd).context("locate source worktree")?;
        let head = self.base();
        anyhow::ensure!(
            move_git(&root, &["rev-parse", "HEAD"], None)? == head,
            "source HEAD changed before capturing worktree"
        );
        let status = recovery::git_checked(
            &root,
            &["status", "--porcelain=v2", "--ignore-submodules=none", "-z"],
            None,
        )?;
        if status.stdout.is_empty() {
            return Ok(());
        }
        for row in status.stdout.split(|&byte| byte == 0) {
            if matches!(row.first(), Some(b'1' | b'2' | b'u'))
                && matches!(row.get(5..9), Some([b'S', _, b'M', _] | [b'S', _, _, b'U']))
            {
                bail!("a submodule has working changes that cannot move with its parent worktree");
            }
        }
        let base_tree = move_git(&root, &["rev-parse", "HEAD^{tree}"], None)?;
        let (staged, working) = move_trees(&root)?;
        if staged == base_tree && working == base_tree {
            return Ok(());
        }
        anyhow::ensure!(
            move_git(&root, &["rev-parse", "HEAD"], None)? == head,
            "source HEAD changed while capturing worktree"
        );
        let staged = move_git(
            &root,
            &["commit-tree", &staged, "-p", head, "-m", "move: index"],
            None,
        )?;
        let snapshot = move_git(
            &root,
            &[
                "commit-tree",
                &working,
                "-p",
                &staged,
                "-m",
                "move: worktree",
            ],
            None,
        )?;
        let dir = tempfile::tempdir()?;
        let prefix = dir.path().join("move");
        let pack_id = move_git_input(
            &root,
            &[
                "pack-objects",
                "--revs",
                prefix.to_str().context("invalid pack path")?,
            ],
            format!("{snapshot}\n^{head}\n").as_bytes(),
        )?;
        let path = dir.path().join(format!("move-{pack_id}.pack"));
        anyhow::ensure!(
            fs::metadata(&path)?.len() <= MOVE_PACK_LIMIT,
            "worktree changes exceed the 32 MiB move limit"
        );
        let pack = base64::engine::general_purpose::STANDARD.encode(fs::read(path)?);
        // a peer that only accepts a commit must refuse a packed head.
        self.head = MovedWorktreeHead::Snapshot(MovedWorktreeChanges {
            base: head.to_owned(),
            snapshot,
            pack,
        });
        Ok(())
    }
}

fn move_trees(cwd: &Path) -> Result<(String, String)> {
    let temp = recovery::TemporaryGitIndex::create("move")?;
    let index = temp.index_path();
    recovery::initialize_capture_index(cwd, &index)?;
    let staged = move_git(cwd, &["write-tree"], Some(&index))?;
    move_git(cwd, &["add", "-A"], Some(&index))?;
    let working = move_git(cwd, &["write-tree"], Some(&index))?;
    Ok((staged, working))
}

impl MovedWorktreeChanges {
    fn restore(&self, cwd: &Path) -> Result<()> {
        anyhow::ensure!(
            valid_move_oid(&self.snapshot),
            "invalid moved worktree snapshot"
        );
        anyhow::ensure!(
            self.pack.len() as u64 <= MOVE_PACK_LIMIT.div_ceil(3) * 4,
            "moved worktree pack exceeds its size limit"
        );
        let pack = base64::engine::general_purpose::STANDARD.decode(&self.pack)?;
        move_git_input(cwd, &["index-pack", "--stdin"], &pack)?;
        let parent = format!("{}^", self.snapshot);
        let base = move_git(cwd, &["rev-parse", &format!("{parent}^")], None)?;
        anyhow::ensure!(
            base == self.base,
            "moved worktree snapshot has another base"
        );
        let staged = move_git(cwd, &["rev-parse", &format!("{parent}^{{tree}}")], None)?;
        let working = move_git(
            cwd,
            &["rev-parse", &format!("{}^{{tree}}", self.snapshot)],
            None,
        )?;
        let base_tree = move_git(cwd, &["rev-parse", "HEAD^{tree}"], None)?;
        let (target_index, target_work) = move_trees(cwd)?;
        if target_index == staged && target_work == working {
            return Ok(());
        }
        if target_index == base_tree && target_work == base_tree {
            git(cwd, &["read-tree", "-m", "-u", &self.base, &self.snapshot])?;
        } else {
            anyhow::ensure!(
                target_index == working && target_work == working,
                "destination worktree contains changes outside this move"
            );
        }
        git(cwd, &["read-tree", &staged])
    }
}

fn valid_move_oid(oid: &str) -> bool {
    oid.len() == 40 && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn moved_worktree_path(
    project: &Path,
    session_id: &str,
    tree: &MovedWorktree,
) -> Result<PathBuf> {
    if !valid_move_oid(tree.base())
        || tree
            .subdir
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        bail!("invalid moved worktree identity");
    }
    let name = project
        .file_name()
        .context("move project has no directory name")?
        .to_string_lossy();
    let slug = crate::git_operations::slug_for_path(&format!("move-{session_id}"));
    let mut cwd = managed_worktree_root()?.join(directory_name(&name, &slug));
    cwd.extend(tree.subdir.iter());
    Ok(cwd)
}

pub(crate) fn recreate_moved_worktree(
    project: &Path,
    session_id: &str,
    tree: &MovedWorktree,
) -> Result<PathBuf> {
    let cwd = moved_worktree_path(project, session_id, tree)?;
    let mut root = cwd.clone();
    for _ in tree.subdir.components() {
        root.pop();
    }
    let base = tree.base();
    if !root.exists() {
        git(project, &["fetch", "--no-tags", "origin", base])
            .context("move needs the source commit pushed to origin")?;
        let branch_ref = format!("refs/heads/{}", tree.branch);
        let existing = Command::new("git")
            .arg("-C")
            .arg(project)
            .args(["show-ref", "--verify", "--quiet", &branch_ref])
            .status()?
            .success();
        if existing {
            git(project, &["merge-base", "--is-ancestor", &branch_ref, base])
                .context("target branch has work outside the moved session")?;
            git(project, &["branch", "-f", &tree.branch, base])?;
        }
        let service = crate::commands::worktree::open_service(project)?;
        let receipt = service.create_worktree(crate::git_operations::CreateWorktree {
            branch: tree.branch.clone(),
            slug: Some(crate::git_operations::slug_for_path(&format!(
                "move-{session_id}"
            ))),
            directory: Some(
                root.file_name()
                    .context("moved tree has no name")?
                    .to_string_lossy()
                    .into_owned(),
            ),
            base_ref: Some(base.to_owned()),
            creator_session: Some(session_id.to_string()),
            request_id: format!("move-{session_id}-{}", session::now_ms()),
            existing_branch: existing,
            no_hydrate: tree.execution.is_some(),
            root: root.parent().map(Path::to_path_buf),
            ..Default::default()
        })?;
        if !matches!(
            receipt.state,
            crate::git_operations::OperationState::Succeeded
                | crate::git_operations::OperationState::Running
        ) {
            bail!(
                "move worktree creation failed: {:?}: {:?}",
                receipt.state,
                receipt.recovery_instructions
            );
        }
    }
    if move_git(&root, &["rev-parse", "HEAD"], None)? != base {
        bail!("target worktree holds another commit; move refused");
    }
    if registered_holders(&root, Some(session_id))?.in_use {
        bail!("another session holds the destination worktree; move refused");
    }
    if let MovedWorktreeHead::Snapshot(changes) = &tree.head {
        changes.restore(&root)?;
    }
    if let Some(record) = &tree.execution {
        let exclude = git_common_dir(&root)
            .context("moved worktree has no git store")?
            .join("info/exclude");
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(exclude)?;
        writeln!(file, "\n.tm-execution.json")?;
        crate::paths::atomic_write_private(
            &root.join(".tm-execution.json"),
            &serde_json::to_vec(record)?,
        )?;
    }
    if !cwd.is_dir() {
        bail!("moved working directory {} is missing", cwd.display());
    }
    Ok(cwd)
}

pub(crate) fn recover_relaunch_worktree(
    record: &session::SessionRecord,
) -> Result<RelaunchWorktree> {
    let context = session::config_resolution_cwd(record);
    recover_worktree(record, context, RELAUNCH_FINALIZER_WAIT)
}

pub(crate) fn try_recover_resume_worktree(
    record: &session::SessionRecord,
    context: &Path,
) -> Result<RelaunchWorktree> {
    recover_worktree(record, context, Duration::ZERO)
}

pub(crate) fn relaunch_lifecycle(path: &Path, context: &Path) -> Result<Option<ManagedLifecycle>> {
    let service = match open_for_path(path)? {
        None if path != context => open_for_path(context)?,
        service => service,
    };
    Ok(match service {
        Some(service) => service
            .find_managed_by_path(path)?
            .map(|tree| tree.lifecycle),
        None => None,
    })
}

fn recover_worktree(
    record: &session::SessionRecord,
    context: &Path,
    retirement_wait: Duration,
) -> Result<RelaunchWorktree> {
    let note = recreate_relaunch_worktree(record, context, retirement_wait).with_context(|| {
        format!(
            "cannot relaunch session {} in {}; its source was kept",
            record.id, record.cwd
        )
    })?;
    let path = Path::new(&record.cwd);
    finish_interrupted_relaunch_tree(path, &record.id)?;
    let _fence = hold_relaunch_worktree(path, context)?;
    Ok(RelaunchWorktree {
        cwd: path.to_path_buf(),
        note,
    })
}

/// a relaunch cut off while it recreated this session's tree (tm session resume piped
/// to head died mid-hydration) leaves that creation Planned; the next relaunch
/// of the same session finishes it instead of refusing every retry.
pub(crate) fn finish_interrupted_relaunch_tree(path: &Path, session_id: &str) -> Result<()> {
    if let Some(service) = open_for_path(path)?
        && let Some(managed) = service.find_managed_by_path(path)?
        && managed.lifecycle == ManagedLifecycle::Planned
        && managed.creator_session.as_deref() == Some(session_id)
    {
        service
            .finish_planned_creation(path, &managed, |_| Ok(()))
            .context("finish this session's interrupted worktree recreation")?;
    }
    Ok(())
}

// respawn keeps this fence through successor attachment, without holding the
// repository lock across launch. other recovery callers only validate here.
pub(crate) fn hold_relaunch_worktree(
    path: &Path,
    context: &Path,
) -> Result<Option<crate::disk_cache::MaintenanceLock>> {
    if inside_primary_checkout(path) {
        return Ok(None);
    }
    // a partially removed directory may no longer resolve through its own git
    // file. read its owning ledger through the recorded project context too.
    let service = match open_for_path(path)? {
        Some(service) => Some(service),
        None => open_for_path(context)?,
    };
    let Some(service) = service else {
        return Ok(None);
    };
    if service.find_managed_by_path(path)?.is_none() {
        return Ok(None);
    }
    let _lock = service.lock()?;
    let managed = service
        .find_managed_by_path(path)?
        .context("managed worktree disappeared during relaunch")?;
    if managed.lifecycle != ManagedLifecycle::Active {
        bail!(
            "managed worktree {} is {:?}; resolve its transition before relaunching",
            path.display(),
            managed.lifecycle
        );
    }
    if service.relaunch_source(path)? != managed {
        bail!("managed worktree identity changed; inspect it before relaunching");
    }
    let fence = service
        .try_retirement_fence(&managed.managed_worktree_id)?
        .context(
            "worktree retirement or another relaunch is in progress; retry after it finishes",
        )?;
    Ok(Some(fence))
}

/// the sweep deletes an expired archive entry without touching its receipt, so
/// `retains_files` outlives the files. the entry counts as purged only when
/// reads positively answer NotFound for it and for its `.held` twin while the
/// archive bin is a readable plain directory. any other answer (permission or
/// io error, a vanished mount) leaves the archive protected. a file moved by
/// hand anywhere but `.held` cannot be told from a purge; the documented way to
/// keep an archive is `.held`.
fn archive_purged(entry: &Path) -> bool {
    let (Some(bin), Some(name)) = (entry.parent(), entry.file_name()) else {
        return false;
    };
    let Some(root) = bin.parent() else {
        return false;
    };
    let not_found = |path: &Path| {
        matches!(
            fs::symlink_metadata(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    };
    trash_is_directory(bin)
        && fs::read_dir(bin).is_ok()
        && not_found(entry)
        && not_found(&root.join(".held").join(name))
}

/// Record the finish of a stranded `ArchivePending` retirement before relaunch
/// recovery. The source is already gone, so this runs the same receipt,
/// holder, and race fences as the sweep's resume and moves nothing. A live
/// finalizer or an unresumable receipt stays a refusal with its reason; the
/// sweep finishes the former on its next pass.
const RELAUNCH_FINALIZER_WAIT: Duration = Duration::from_secs(60);

fn finalize_pending_retirement_for_relaunch(
    service: &GitOperations,
    record: &session::SessionRecord,
    managed: &ManagedWorktree,
    retirement_wait: Duration,
) -> Result<ManagedWorktree> {
    let path = Path::new(&record.cwd);
    // a session that just ended is still being retired by its own finalizer;
    // wait for it outside the repository lock it needs to record the finish,
    // then recover from whatever it left.
    let deadline = Instant::now() + retirement_wait;
    while service
        .try_retirement_fence(&managed.managed_worktree_id)?
        .is_none()
    {
        if Instant::now() >= deadline {
            bail!("worktree retirement is still in progress");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let managed = &service
        .find_managed_by_path(path)?
        .context("managed worktree disappeared during relaunch")?;
    if managed.lifecycle != ManagedLifecycle::ArchivePending {
        return Ok(managed.clone());
    }
    let live = LiveSessions::load()?;
    live.prepare_holders(path, Some(managed))?;
    // the marker can block on a stalled volume, so read it before the lock;
    // the resume revalidates the receipt under the lock before trusting it.
    let resume_marker = pre_read_resume_marker(managed);
    let _lock = service.lock()?;
    let current = service
        .find_managed_by_path(path)?
        .context("managed worktree disappeared during relaunch")?;
    if current != *managed {
        bail!("managed worktree changed during recovery; its registration was kept");
    }
    if current.lifecycle != ManagedLifecycle::ArchivePending {
        return Ok(current);
    }
    let resumed = resume_archive_pending_locked(
        service,
        &current,
        &record.id,
        &live,
        None,
        false,
        None,
        resume_marker.as_ref(),
    )
    .context("retirement resume refused a pending record")?;
    if !matches!(resumed.action, ReleaseAction::Removed) {
        bail!(
            "session {} worktree is missing with its retirement still pending: {}; resolve its managed worktree or retry after the sweep finishes it",
            record.id,
            resumed.detail
        );
    }
    log_release(
        &resumed,
        &record.id,
        "relaunch recovery, resumed interrupted retirement",
    );
    service.inspect_worktree(&current.managed_worktree_id)
}

fn recreate_relaunch_worktree(
    record: &session::SessionRecord,
    context: &Path,
    retirement_wait: Duration,
) -> Result<Option<String>> {
    let path = Path::new(&record.cwd);
    if path.is_dir() {
        return Ok(None);
    }
    let Some(service) = open_for_path(context)? else {
        bail!("no repository found for removed worktree");
    };
    let Some(managed) = service.find_managed_by_path(path)? else {
        bail!("no managed record for removed worktree");
    };
    // a retirement that persisted its `ArchivePending` receipt but never
    // recorded the finish strands a relaunch for the whole window: the source
    // is already moved aside, so there is nothing left to recover from the old
    // tree. the sweep finalizes exactly this state, so the relaunch does the
    // same before recovering.
    let managed = if managed.lifecycle == ManagedLifecycle::ArchivePending {
        finalize_pending_retirement_for_relaunch(&service, record, &managed, retirement_wait)?
    } else {
        managed
    };
    if !matches!(
        managed.lifecycle,
        ManagedLifecycle::Archived | ManagedLifecycle::Active
    ) {
        bail!(
            "session {} worktree is missing in {:?}; inspect its managed worktree before relaunching",
            record.id,
            managed.lifecycle
        );
    }
    let snapshot = format!("refs/recovery/worktrees/{}", managed.managed_worktree_id);
    let head = format!("{snapshot}-head");
    let branch = format!("refs/heads/{}", managed.branch);
    let resolves = |reference: &str| {
        git(
            service.repo_root(),
            &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
        )
        .is_ok()
    };
    // an agent can switch branches inside its tree, so the registered branch
    // may not be what the archived tree was on. the pinned head is the archive's
    // actual final commit: when the branch no longer contains it, recreate
    // there instead of at the stale branch tip.
    let branch_lost_head = resolves(&head)
        && resolves(&branch)
        && git(
            service.repo_root(),
            &["merge-base", "--is-ancestor", &head, &branch],
        )
        .is_err();
    let source = if branch_lost_head {
        head.as_str()
    } else {
        [
            branch.as_str(),
            snapshot.as_str(),
            head.as_str(),
            managed.created_head.as_str(),
            managed.requested_base.as_str(),
        ]
        .into_iter()
        .filter(|reference| !reference.is_empty())
        .find(|reference| resolves(reference))
        .context("removed worktree has no available branch or recorded base")?
    };
    // archived working files stay where they are: the tree restarts from the
    // pushed source and the note names the archive, so nothing is replaced
    // silently and nothing needs a hand restore before the session resumes.
    let archived_files = managed
        .retirement
        .as_ref()
        .filter(|receipt| receipt.retains_files && !archive_purged(Path::new(&receipt.entry_path)))
        .map(|receipt| receipt.entry_path.clone());
    // the tree keeps its exact name: one created before the project was
    // renamed (`agentbus-*` trees of team-machine) carries the old prefix.
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("worktree path has no name")?;
    let root = path.parent().context("worktree path has no root")?;
    // git can retain a registration after external deletion. remove only this
    // absent tree's registration; a lock or live branch holder refuses recovery.
    // a prune after the directory went missing drops git's registration while
    // the ledger still says Active. that leaves no index behind, so there is
    // no staged source to preserve and no registration left to remove: only
    // skip the release when git no longer names the path.
    if managed.lifecycle == ManagedLifecycle::Active || Path::new(&managed.git_dir).exists() {
        let _lock = service.lock()?;
        if service
            .inspect_worktree(&managed.managed_worktree_id)
            .ok()
            .as_ref()
            != Some(&managed)
        {
            bail!("managed worktree changed during recovery; its registration was kept");
        }
        if fs::symlink_metadata(path).is_ok() {
            bail!("worktree path appeared during recovery");
        }
        // the admin dir holds the worktree's index. a missing directory can
        // still have staged source in it, so keep that registration rather
        // than discarding its last copy. a missing admin dir or absent index
        // file holds no staged entries (diff-index against a missing index
        // compares HEAD to an empty index and always fails), so recovery
        // proceeds from the recorded source below.
        if !matches!(
            fs::symlink_metadata(Path::new(&managed.git_dir).join("index")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            git(
                service.repo_root(),
                &[
                    "--git-dir",
                    &managed.git_dir,
                    "diff-index",
                    "--cached",
                    "--quiet",
                    "HEAD",
                    "--",
                ],
            )
            .context(
                "missing worktree has staged source or an unreadable index; registration kept",
            )?;
        }
        if git_registers_path(service.repo_root(), path)? {
            git(
                service.repo_root(),
                &["worktree", "remove", &path.to_string_lossy()],
            )
            .context("cannot release missing worktree registration")?;
        }
    }
    let on_branch = source == branch;
    let receipt = service.create_worktree(crate::git_operations::CreateWorktree {
        slug: Some(name.to_string()),
        directory: Some(name.to_string()),
        branch: if on_branch {
            managed.branch.clone()
        } else {
            String::new()
        },
        existing_branch: on_branch,
        base_ref: Some(source.to_owned()),
        creator_session: Some(record.id.clone()),
        request_id: session::mint_launch_token(),
        detach: !on_branch,
        root: Some(root.to_path_buf()),
        ..Default::default()
    })?;
    if !matches!(
        receipt.state,
        crate::git_operations::OperationState::Succeeded
            | crate::git_operations::OperationState::Running
    ) {
        bail!(
            "worktree recovery ended {:?}: {:?}",
            receipt.state,
            receipt.recovery_instructions
        );
    }
    // the relaunch continues on the hydrated checkout without waiting on
    // the dependency install, like any other launch.
    let recovered = service.inspect_worktree(
        receipt
            .worktree_id
            .as_deref()
            .context("recovery has no worktree id")?,
    )?;
    if Path::new(&recovered.canonical_path) != path {
        bail!(
            "original worktree path changed during recovery; preserved recovered source at {}",
            recovered.canonical_path
        );
    }
    // a recreate on the same branch, or at the archive's own pinned head,
    // continues the same committed lineage, so retained scratch (probes, captures) comes back with the tree instead of
    // stranding the session without it. strictly additive: nothing present is
    // ever overwritten, and anything unproven stays note-only. runs before
    // the setup kick below, so the install reconciles the restored tree.
    let restored = if on_branch || branch_lost_head {
        restore_relaunch_working_files(&managed, path)
    } else {
        0
    };
    // unlike `tm git worktree add`, no caller follows this path, so without an
    // explicit kick the recreated tree's pending install sits dormant
    // forever: resumed sessions found node_modules missing with no install
    // coming (t-mw1iveld-18oq0). restart it detached; the resume never fails
    // for a kick that fails.
    let setup_note = restart_setup_for_recovered_tree(&service, path, &recovered);
    let archive_note = match (archived_files, restored) {
        (Some(entry), count) if count > 0 => format!(
            " Recovered {count} working files from {entry}/tree; anything else you need is still there."
        ),
        (Some(entry), _) => format!(
            " Its uncommitted working files are preserved in {entry}/tree and were not restored; copy what you need from there."
        ),
        (None, _) => String::new(),
    };
    Ok(Some(format!(
        "{} Recreated your removed managed worktree at {} from {}. Your session and native conversation continue.{archive_note}{setup_note}",
        RECOVERY_NOTE_MARKER,
        path.display(),
        source
    )))
}

/// Opening line of the relaunch recovery note. A native resume drops its
/// first prompt by design, so the note also stages as pending context; this
/// marker lets that staging be recognized (and stale copies cleared) without
/// touching idle-start deferred prompts.
pub(crate) const RECOVERY_NOTE_MARKER: &str = "[team-machine] Worktree recovery.";

pub(crate) fn is_recovery_note(note: &str) -> bool {
    note.starts_with(RECOVERY_NOTE_MARKER)
        || note.starts_with("[team-machine] Recreated your removed managed worktree")
}

/// Copy retained working files from the retired generation back into a
/// recreated tree. Custody is the ledger receipt plus the retirement marker:
/// the entry must retain files, sit in `.archive`, and name this exact
/// worktree id; the caller additionally requires the same branch. `.trash`
/// entries stay note-only even when they retain files: that bin is where
/// explicit discards land, and an auto-restore must not resurrect what the
/// owner deliberately removed.
/// Strictly additive: only paths absent in the new tree are copied (tracked
/// files are already there, possibly newer), symlinks replicate as symlinks
/// without descending, and every per-file failure only skips. Returns the
/// restored count; 0 keeps the existing note-only behavior.
fn restore_relaunch_working_files(managed: &ManagedWorktree, path: &Path) -> usize {
    let tree = (|| -> Option<PathBuf> {
        let receipt = managed.retirement.as_ref()?;
        if !receipt.retains_files {
            return None;
        }
        let entry = Path::new(&receipt.entry_path);
        let bin = entry.parent()?;
        if bin.file_name().and_then(|name| name.to_str()) != Some(".archive") {
            return None;
        }
        if !is_trash_entry(entry, bin) {
            return None;
        }
        let marker = trash_marker(entry)?;
        if marker.worktree_id.as_deref() != Some(managed.managed_worktree_id.as_str()) {
            return None;
        }
        let tree = entry.join("tree");
        if !tree.is_dir() {
            return None;
        }
        Some(tree)
    })();
    let Some(tree) = tree else {
        return 0;
    };
    let mut restored = 0usize;
    let mut failed = 0usize;
    let mut stack = vec![tree.clone()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                failed += 1;
                continue;
            }
        };
        for entry in entries {
            let src = match entry {
                Ok(entry) => entry.path(),
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            let rel = match src.strip_prefix(&tree) {
                Ok(relative) => relative,
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            let file_type = match fs::symlink_metadata(&src) {
                Ok(meta) => meta.file_type(),
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            if file_type.is_dir() {
                stack.push(src);
                continue;
            }
            let dst = path.join(rel);
            // present means the fresh checkout (or a concurrent setup) owns
            // it now; retained files never overwrite.
            if fs::symlink_metadata(&dst).is_ok() {
                continue;
            }
            if let Some(parent) = dst.parent()
                && fs::create_dir_all(parent).is_err()
            {
                failed += 1;
                continue;
            }
            let ok = if file_type.is_symlink() {
                fs::read_link(&src)
                    .ok()
                    .and_then(|target| std::os::unix::fs::symlink(&target, &dst).ok())
                    .is_some()
            } else if file_type.is_file() {
                // the destination was just proven absent on a tree nothing
                // else writes yet; creation races resolve to setup, which
                // runs after this restore and reconciles what it finds.
                fs::copy(&src, &dst).is_ok()
            } else {
                // sockets, fifos, devices: never meaningful to restore.
                failed += 1;
                continue;
            };
            if ok {
                restored += 1;
            } else {
                failed += 1;
            }
        }
    }
    if failed > 0 {
        tracing::warn!(
            path = %path.display(),
            entry = %tree.parent().map(|entry| entry.display().to_string()).unwrap_or_default(),
            restored,
            failed,
            "relaunch restore skipped files it could not copy; the archive keeps them"
        );
    }
    restored
}

/// Restart a just-recreated tree's pending dependency install the way `tm
/// worktree add` does: detached, so the install outlives the relaunch. The
/// returned suffix names the restart for the recovery note; it is empty when
/// no install is pending or the kick failed (warned, never fatal to resume).
fn restart_setup_for_recovered_tree(
    service: &GitOperations,
    path: &Path,
    recovered: &ManagedWorktree,
) -> String {
    let Some(pending) = recovered.pending_setup.as_ref() else {
        return String::new();
    };
    if let Err(error) = crate::commands::worktree::start_background_setup(
        service,
        path,
        &recovered.managed_worktree_id,
    ) {
        tracing::warn!(
            path = %path.display(),
            worktree_id = %recovered.managed_worktree_id,
            %error,
            "relaunch recreated the worktree but its dependency install did not restart; run `tm git worktree add` on the tree"
        );
        return String::new();
    }
    format!(
        " Its dependency install restarted in the background; `tm git worktree add {}` waits for it.",
        pending.slug
    )
}

/// The active managed worktree rooted at `path` on this machine: the one kind
/// of tree an existing session may be relocated into. Reads the ledger only;
/// the caller prepared the tree with `tm git worktree add` and the launch that
/// follows attaches to it like any other.
pub fn active_managed_root(path: &Path) -> Result<ManagedWorktree> {
    let canonical = fs::canonicalize(path)
        .with_context(|| format!("workspace {} does not exist", path.display()))?;
    let service = open_for_path(&canonical)?
        .with_context(|| format!("{} is not inside a git checkout", canonical.display()))?;
    let managed = service.find_managed_by_path(&canonical)?.with_context(|| {
        format!(
            "{} is not the root of a tree `tm git worktree` manages; prepare it with `tm git worktree add` first",
            canonical.display()
        )
    })?;
    if managed.lifecycle != ManagedLifecycle::Active {
        bail!(
            "managed worktree {} is {:?}, not active",
            canonical.display(),
            managed.lifecycle
        );
    }
    if crate::machine::this_machine_id().as_deref() != Some(managed.machine_id.as_str()) {
        bail!(
            "managed worktree {} belongs to machine {}, not this one",
            canonical.display(),
            managed.machine_id
        );
    }
    Ok(managed)
}

/// a launch runs only in a tree whose creation finished. a planned tree is a
/// checkout still being written, or one a killed creator left half made, and
/// a session started there reads missing and truncated files as its own state.
/// a path tm does not manage is not this gate's concern.
pub fn require_finished_tree(path: &Path) -> Result<()> {
    if inside_primary_checkout(path) {
        return Ok(());
    }
    let Some(service) = open_for_path(path)? else {
        return Ok(());
    };
    let Some(managed) = service.find_managed_by_path(path)? else {
        return Ok(());
    };
    // a held creation lock is a creator still writing the tree, usually a
    // launch already underway there, not a tree to retire.
    if managed.lifecycle == ManagedLifecycle::Planned
        && let Ok(receipt) = service.inspect_operation(&managed.creation_operation)
    {
        let creation = service.creation_lock_path(&receipt.request_id)?;
        if crate::disk_cache::MaintenanceLock::try_acquire(&creation)?.is_none() {
            bail!(
                "managed worktree {} is still being created by {}; a launch there is already underway, so wait for it instead of launching again or removing the tree",
                managed.canonical_path,
                managed
                    .creator_session
                    .as_deref()
                    .unwrap_or(&managed.creator_actor)
            );
        }
    }
    if matches!(
        managed.lifecycle,
        ManagedLifecycle::Planned | ManagedLifecycle::NeedsRecovery
    ) {
        bail!(
            "managed worktree {} is {:?}: its creation never finished, so no session may start there; retire it with `tm git worktree remove {}` and create it again",
            managed.canonical_path,
            managed.lifecycle,
            managed.canonical_path
        );
    }
    Ok(())
}

/// release only the authenticated actor's durable attachment. this is not a
/// removal: grace, creator custody and all resources stay untouched, and only
/// the tm lock naming this actor is released.
pub fn release_own_attachment(path: &Path) -> Result<ManagedWorktree> {
    release_own_attachment_as(path, || {
        crate::authorization::local_actor_for_cwd(now_ms(), path)
    })
}

/// the verified actor may live on another machine: its owner machine vouched
/// for it through `worktree-authority`, so the holder is matched by session id.
pub(crate) fn release_own_attachment_as(
    path: &Path,
    verify_actor: impl FnOnce() -> Result<crate::authorization::Actor>,
) -> Result<ManagedWorktree> {
    let service = open_for_path(path)?.context("path is not a managed worktree")?;
    let _lock = service.lock()?;
    let mut managed = service
        .find_managed_by_path(path)?
        .context("path is not a managed worktree")?;
    let actor = verify_actor()?;
    if actor.kind != crate::authorization::ActorKind::AgentSession
        || !crate::session_id::is_canonical(&actor.id)
        || managed.machine_id != service.machine_id()
    {
        bail!("attachment release requires an authenticated session and a tree on this machine");
    }
    let actor_machine = actor
        .machine_id
        .clone()
        .filter(|machine| {
            !machine.is_empty() && !machine.bytes().any(|b| b == b'@' || b.is_ascii_control())
        })
        .context("attachment release requires the verified session's owner machine")?;
    enforce_explicit_release(&actor, &managed)?;
    if managed.lifecycle != ManagedLifecycle::Active
        || service.existing_worktree_source(path)? != managed
    {
        bail!("managed worktree identity is not current and active; attachment preserved");
    }
    // do not use is_caller: it includes shell children acting for a parent.
    // releasing an attachment must never release another session's claim.
    let qualified = format!("{}@{actor_machine}", actor.id);
    let before = managed.attached_sessions.len();
    managed
        .attached_sessions
        .retain(|holder| holder != &actor.id && holder != &qualified);
    if managed.attached_sessions.len() != before {
        managed.ownership_version = managed
            .ownership_version
            .checked_add(1)
            .context("worktree ownership version exhausted")?;
        managed.updated_at_ms = now_ms();
        service.persist_managed(&managed)?;
    }
    // the tm lock names the session that created or adopted the tree. once
    // that session releases its own claim the lock only misreports it as a
    // holder, so a remaining attachment, not the lock, keeps other owners.
    if let Some(reason) = lock_reason(path)?
        && let Some(holder) = reason.strip_prefix(LOCK_REASON_PREFIX)
        && (holder == actor.id || holder == qualified)
    {
        unlock_tm_lock(path, holder, "owner released attachment")?;
    }
    Ok(managed)
}

pub fn attach_session(path: &Path, session_id: &str) -> Result<()> {
    if inside_primary_checkout(path) {
        return Ok(());
    }
    let Some(service) = open_for_path(path)? else {
        return Ok(());
    };
    // the ledger is written atomically, so an unlocked read answers whether
    // this path is managed. a primary checkout never is, and a launch there
    // must not wait on a repository lock another operation holds.
    if service.find_managed_by_path(path)?.is_none() {
        return Ok(());
    }
    let _lock = service.lock()?;
    let Some(mut managed) = service.find_managed_by_path(path)? else {
        return Ok(());
    };
    if managed.lifecycle != ManagedLifecycle::Active {
        bail!("session attachment requires an active worktree; retirement claims are unchanged");
    }
    let cleared_exit = managed.session_ended_at_ms.take().is_some();
    let new_attachment = !managed.attached_sessions.iter().any(|id| id == session_id);
    if new_attachment {
        managed.attached_sessions.push(session_id.to_string());
    }
    if cleared_exit || new_attachment {
        service.persist_managed(&managed)?;
    }
    lock_tree(path, session_id)?;
    Ok(())
}

// the caller attaches first so it owns the tree's git lock: the worker's exit
// unlocks only a lock it owns, so the tree stays locked while the caller lives.
pub fn attach_launch(path: &Path, session_id: &str, caller: Option<&str>) -> Result<()> {
    if let Some(caller) = caller.filter(|id| crate::session_id::is_canonical(id))
        && !inside_primary_checkout(path)
        && let Some(service) = open_for_path(path)?
        && service.find_managed_by_path(path)?.is_some()
    {
        let local = crate::machine::this_machine_id();
        let owner = if session::load_record(caller).ok().is_some_and(|record| {
            record.machine_id == local && session::is_record_live_fresh(&record)
        }) {
            caller.to_string()
        } else {
            let fleet = FleetSessions::load().context("cannot verify remote worktree owner")?;
            let machine = fleet
                .sessions
                .iter()
                .find(|row| row.id == caller && row.live)
                .and_then(|row| row.machine_id.as_deref())
                .filter(|machine| !machine.is_empty() && !machine.contains('@'))
                .context("cannot verify remote worktree owner's machine")?;
            format!("{caller}@{machine}")
        };
        attach_session(path, &owner)?;
    }
    attach_session(path, session_id)
}

fn configured_exit_idle() -> Result<Duration> {
    let config = Config::load()?;
    config
        .worktree
        .exit_idle
        .as_deref()
        .map_or(Ok(Duration::ZERO), |value| {
            crate::timeutil::parse_duration_ms(value)
                .map(Duration::from_millis)
                .context("invalid worktree.exit_idle")
        })
}

/// Marks a session whose stop is the first half of a resume into the same
/// tree: its exit must leave the managed tree attached, or the stop archives
/// the working files the replacement is about to continue in. Dropping the
/// guard ends the marker.
pub struct RelaunchHold {
    path: PathBuf,
}

/// evidence only: no implicit adoption, persistent hold, or new cleanup lane.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct SuccessorCustody {
    trees: Vec<CustodyTree>,
    #[serde(skip)]
    allow_published: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CustodyTree {
    repository: PathBuf,
    path: PathBuf,
    managed: Option<ManagedWorktree>,
    lock: Option<String>,
}

impl CustodyTree {
    fn can_release_on_stop(&self, remotes: &drift::RemoteRefs) -> Result<bool> {
        if self
            .managed
            .as_ref()
            .is_some_and(|managed| managed.lifecycle != ManagedLifecycle::Active)
        {
            return Ok(false);
        }
        let service = open_for_custody(&self.repository)?;
        let source = ReleaseSource::read(&service, &self.path)?;
        Ok(source.managed == self.managed
            && source.lock == self.lock
            && !status_is_dirty(&source.status)
            && !nontracked_files_in(&self.path, parse_nontracked(&source.status))?
            && remotes.unpublished_ref_commits(
                &self.path,
                std::str::from_utf8(source.head.trim_ascii_end())?,
            ) == Some(0)
            && source.identity_unchanged(&service, &self.path)?)
    }
}

impl SuccessorCustody {
    pub(crate) fn capture(target: &session::SessionRecord) -> Result<Self> {
        Ok(Self {
            trees: successor_custody_inventory(std::slice::from_ref(target), true)?,
            allow_published: false,
        })
    }

    /// acknowledge a completed adoption, never grant current custody to a dead worker.
    /// the launch inventory fences trees that disappeared as well as later acquisitions.
    pub(crate) fn verify_terminal(
        &self,
        targets: &[session::SessionRecord],
        successor: &crate::git_operations::AdoptionSession,
    ) -> Result<Vec<RepoLock>> {
        let current = successor_custody_inventory(targets, true)?;
        if self.trees.len() != current.len() {
            bail!("terminal respawn source inventory changed; nothing settled");
        }
        let live = LiveSessions::load()?;
        let mut locks = Vec::new();
        let mut repositories = HashSet::new();
        for (before, tree) in self.trees.iter().zip(&current) {
            let source = tree
                .managed
                .as_ref()
                .context("terminal source is not managed")?;
            let original = before
                .managed
                .as_ref()
                .context("launch source was not managed")?;
            if before.repository != tree.repository
                || before.path != tree.path
                || !crate::git_operations::same_worktree_generation(original, source)
                || source.lifecycle != ManagedLifecycle::Active
            {
                bail!("terminal respawn source incarnation changed; nothing settled");
            }
            let service = open_for_custody(&tree.repository)?;
            live.prepare_holders(&tree.path, Some(source))?;
            if repositories.insert(service.repo_root().to_path_buf()) {
                locks.push(service.lock()?);
            }
            if service.existing_worktree_source(&tree.path)? != *source
                || lock_reason(&tree.path)? != tree.lock
            {
                bail!("terminal respawn source changed during verification; nothing settled");
            }
            let finished_at_ms = targets
                .iter()
                .find(|record| record.id == successor.id)
                .and_then(|record| record.finished_at_ms)
                .context("successor has no durable finish")?;
            service.verify_adoption_proof(source, successor, finished_at_ms)?;
            ensure_adoption_cleanup_supported(source)?;
            let retained = source.attached_sessions.iter().any(|holder| {
                holder.split_once('@').is_some_and(|(id, machine)| {
                    !targets.iter().any(|target| target.id == id)
                        && live.adopted_holder_state(id, machine) == HolderState::Live
                })
            });
            if !retained {
                bail!(
                    "terminal respawn source has no verified live retaining owner; nothing settled"
                );
            }
        }
        // do not turn a historical version into permission over later changes.
        if current != successor_custody_inventory(targets, true)? {
            bail!("terminal respawn custody changed during verification; nothing settled");
        }
        Ok(locks)
    }

    pub(crate) fn verify(targets: &[session::SessionRecord], successor: &str) -> Result<Self> {
        Self::verify_inner(targets, successor, false)
    }

    pub(crate) fn verify_for_stop(
        targets: &[session::SessionRecord],
        successor: &str,
    ) -> Result<Self> {
        Self::verify_inner(targets, successor, true)
    }

    fn verify_inner(
        targets: &[session::SessionRecord],
        successor: &str,
        allow_published: bool,
    ) -> Result<Self> {
        let trees = successor_custody_inventory(targets, true)?;
        let live = LiveSessions::load()?;
        let remotes = drift::RemoteRefs::default();
        let staged = crate::session::load_record(successor)
            .ok()
            .and_then(|record| crate::commands::respawn::staged_settlement_hint(&record));
        // name every unadopted tree in one refusal: a holder of several trees
        // otherwise needed one adopt-and-settle round per tree.
        let mut unadopted = Vec::new();
        for tree in &trees {
            let adopted = if let Some(managed) = tree.managed.as_ref() {
                if managed.lifecycle != ManagedLifecycle::Active {
                    bail!(
                        "worktree {} is not active; resolve its transition before successor stop (nothing was stopped)",
                        tree.path.display()
                    );
                }
                live.prepare_holders(&tree.path, Some(managed))?;
                managed
                    .attached_sessions
                    .iter()
                    .any(|holder| {
                        holder.split_once('@').is_some_and(|(id, machine)| {
                            id == successor
                                && live.adopted_holder_state(id, machine) == HolderState::Live
                        })
                    })
                    .then_some(managed)
            } else {
                None
            };
            let Some(managed) = adopted else {
                if !(allow_published && staged.is_none() && tree.can_release_on_stop(&remotes)?) {
                    unadopted.push(tree.path.display().to_string());
                }
                continue;
            };
            ensure_adoption_cleanup_supported(managed)?;
            let service = open_for_custody(&tree.repository)?;
            let _lock = service.lock()?;
            let current = service.existing_worktree_source(&tree.path)?;
            if current != *managed {
                let before = serde_json::to_value(managed)?;
                let after = serde_json::to_value(&current)?;
                let before = before
                    .as_object()
                    .context("invalid managed worktree record")?;
                let after = after
                    .as_object()
                    .context("invalid managed worktree record")?;
                let mut changed: Vec<_> = before
                    .keys()
                    .chain(after.keys())
                    .filter(|key| before.get(*key) != after.get(*key))
                    .map(String::as_str)
                    .collect();
                changed.sort_unstable();
                changed.dedup();
                return Err(CustodyChanged(format!(
                    "worktree {} changed while verifying successor custody ({}; nothing was stopped)",
                    tree.path.display(),
                    changed.join(", ")
                ))
                .into());
            }
            if lock_reason(&tree.path)? != tree.lock {
                return Err(CustodyChanged(format!(
                    "worktree {} changed while verifying successor custody (git worktree lock; nothing was stopped)",
                    tree.path.display()
                ))
                .into());
            }
        }
        if !unadopted.is_empty() {
            if let Some((predecessor, request_id)) = staged {
                bail!(
                    "successor `{successor}` is staged pending custody settlement; finish it with `tm session respawn {predecessor} --settle-request {request_id}` on source machine {} instead of adopting from the staged successor (nothing was stopped; the staged successor holds input until its link commits)",
                    crate::machine::this_machine_id().unwrap_or_default(),
                );
            }
            bail!(
                "successor `{successor}` has no verified custody of {}: run `tm git worktree adopt <path>` --machine {} from that successor for each before stopping the original holder (nothing was stopped)",
                unadopted.join(", "),
                crate::machine::this_machine_id().unwrap_or_default(),
            );
        }
        Ok(Self {
            trees,
            allow_published,
        })
    }

    pub(crate) fn revalidate(
        &self,
        targets: &[session::SessionRecord],
        successor: &str,
    ) -> Result<()> {
        let fresh = Self::verify_inner(targets, successor, self.allow_published)?;
        if self.trees != fresh.trees {
            return Err(CustodyChanged(
                "worktree custody changed during successor transfer; original holders were not stopped; verify adoption and retry".to_string(),
            )
            .into());
        }
        Ok(())
    }
}

/// custody moved between two reads of the same transfer; settling again converges.
#[derive(Debug)]
pub(crate) struct CustodyChanged(String);

impl std::fmt::Display for CustodyChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CustodyChanged {}

/// Trees whose exit release would snapshot ownerless work: dirty or
/// unpublished commits with no other live holder and no open task naming
/// the tree. `tm finish` refuses on these instead of producing another
/// orphan snapshot; `tm stop --successor` already verifies adoption, and
/// the exit release still snapshots whatever the gate lets through.
/// Local first — git status plus local refs, live session rows, the ledger
/// and lock files — so a loaded host or an unreachable remote never strands
/// a finisher: that evidence alone refuses exactly like before. Only a
/// clean tree that still reads unpublished gets one bounded remote read,
/// the shared remote publication check, which fails closed. No process scan,
/// no reaping. Unknown holder evidence keeps the tree (a keeper), exactly
/// like the releaser.
pub(crate) fn finish_custody_blockers(record: &session::SessionRecord) -> Result<Vec<String>> {
    let trees = successor_custody_inventory(std::slice::from_ref(record), false)?;
    if trees.is_empty() {
        return Ok(Vec::new());
    }
    let mounts = crate::windows::configured_local_policy()?.storage_mounts;
    let live = LiveSessions::load()?;
    let mut blockers = Vec::new();
    for tree in &trees {
        // a retirement that moved the root aside left its receipt behind and
        // nothing on disk to lose: git failing in a missing directory reads
        // as dirty, which refused finishers over trees already in .trash.
        // only a tree proven gone counts; a stalled or unmounted volume keeps it.
        if tree_directory(&tree.path, &mounts) == TreeDirectory::Gone {
            continue;
        }
        let dirty = finish_worktree_is_dirty(&tree.path);
        let mut unpublished = locally_unpublished(&tree.path);
        if unpublished && !dirty && drift::unpublished_local_commits(&tree.path) == Some(0) {
            unpublished = false;
        }
        if !dirty && !unpublished {
            continue;
        }
        if tree.managed.as_ref().is_some_and(|managed| {
            scheduled_exit_owner(managed).is_some_and(|owner| owner == record.id)
        }) || finish_tree_kept(&live, tree, &record.id)?
        {
            continue;
        }
        let mut states = Vec::new();
        if dirty {
            states.push("uncommitted changes");
        }
        if unpublished {
            states.push("unpublished commits");
        }
        blockers.push(format!("{} ({})", tree.path.display(), states.join(", ")));
    }
    blockers.sort();
    Ok(blockers)
}

/// Whether anything besides the finisher keeps `tree`: another live session
/// standing in it, a live or unanswerable holder attached to it, a human
/// lock, or an open task naming it. The caller's own shell or child cannot
/// take custody when it exits. The process scan would always see the
/// finisher's own harness, so it is left to exit release.
fn finish_tree_kept(live: &LiveSessions, tree: &CustodyTree, caller: &str) -> Result<bool> {
    if live
        .owners_of(&tree.path)
        .iter()
        .any(|id| !is_caller(id, Some(caller)))
    {
        return Ok(true);
    }
    if task_keeps_tree(
        tree.managed.as_ref().and_then(|m| m.task_id.as_deref()),
        &tree.path,
    ) {
        return Ok(true);
    }
    if human_lock(&tree.path)? {
        return Ok(true);
    }
    let mut holders = Vec::new();
    if let Some(managed) = tree.managed.as_ref() {
        holders.extend(managed.attached_sessions.iter().cloned());
        holders.extend(managed.creator_session.iter().cloned());
    }
    if let Some(holder) = lock_reason(&tree.path)?
        .as_deref()
        .and_then(|reason| reason.strip_prefix(LOCK_REASON_PREFIX).map(str::to_owned))
    {
        holders.push(holder);
    }
    for holder in holders {
        if is_caller_or_child(&holder, caller) {
            continue;
        }
        match live.holder_state(&holder)? {
            HolderState::Live | HolderState::WaitingForPeer => return Ok(true),
            HolderState::Dead => {}
        }
    }
    Ok(false)
}

pub(crate) struct WorktreeHolders {
    pub(crate) in_use: bool,
    // keep adoption serialized with the adapter's cleanup, not just its census.
    _lock: Option<RepoLock>,
}

pub(crate) fn registered_holders(path: &Path, except: Option<&str>) -> Result<WorktreeHolders> {
    let machine = crate::machine::this_machine_id();
    let project = ProjectRecord::derive(path, machine.as_deref());
    if project.git_root.is_none() {
        for ancestor in path.ancestors() {
            if ancestor.join(".git").try_exists()? {
                bail!(
                    "cannot resolve execution workspace ownership for {}",
                    path.display()
                );
            }
        }
        return Ok(WorktreeHolders {
            in_use: false,
            _lock: None,
        });
    }
    let service = GitOperations::resolve(
        project,
        &machine.context("execution workspace ownership needs local machine identity")?,
        "execution-workspace",
    )?;
    let mut holders = WorktreeHolders {
        in_use: false,
        _lock: Some(service.lock()?),
    };
    let Some(managed) = service.find_managed_by_path(path)? else {
        return Ok(holders);
    };
    let live = LiveSessions::load()?;
    live.prepare_holders(path, Some(&managed))?;
    for holder in managed
        .attached_sessions
        .iter()
        .chain(managed.creator_session.iter())
    {
        let id = holder.split_once('@').map_or(holder.as_str(), |(id, _)| id);
        if Some(id) == except {
            continue;
        }
        if live.holder_state(holder)? != HolderState::Dead {
            holders.in_use = true;
            break;
        }
    }
    Ok(holders)
}

pub(crate) fn held_worktree_paths(record: &session::SessionRecord) -> Result<Vec<PathBuf>> {
    let (machine, projects) = custody_projects(std::slice::from_ref(record), false)?;
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for project in projects {
        let service = GitOperations::resolve(project, &machine, "execution-workspace")?;
        if !seen.insert(service.store_path().to_path_buf()) {
            continue;
        }
        for (path, managed) in service.managed_by_canonical_path()? {
            if managed.lifecycle != ManagedLifecycle::Archived
                && managed
                    .attached_sessions
                    .iter()
                    .chain(managed.creator_session.iter())
                    .any(|holder| {
                        holder.split_once('@').map_or(holder.as_str(), |(id, _)| id) == record.id
                    })
            {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

fn finish_gate_git(path: &Path, args: &[&str]) -> Option<String> {
    crate::git::git_output(path, args)
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

// every commit in HEAD but not in `base` already has its patch there:
// `git cherry` marks those `-`, so no `+` line means nothing unlanded.
// an unknown base or no merge base proves nothing and stays unpublished.
fn patch_landed(path: &Path, base: &str) -> bool {
    crate::drift::cherry_landed(path, base, "HEAD")
}

// the remote default branch behind a local-only read: each remote's
// advertised default first, then the `origin/main` land writes to.
fn remote_default_base(path: &Path) -> Option<String> {
    let git = |args: &[&str]| finish_gate_git(path, args);
    for remote in git(&["remote"])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>()
    {
        if let Some(head) = git(&["symbolic-ref", &format!("refs/remotes/{remote}/HEAD")])
            && !head.is_empty()
        {
            return Some(head);
        }
    }
    git(&["rev-parse", "--verify", "refs/remotes/origin/main"])
        .map(|_| "refs/remotes/origin/main".to_string())
}

/// Local-only publication proof for the finish gate: ahead of the locally
/// known upstream, or (with no upstream) HEAD contained in no
/// remote-tracking ref. Never touches the network: a stale upstream ref errs
/// toward unpublished, which only asks the finisher to fetch or push. A
/// repository with no remotes has no publication target, and an unborn HEAD
/// has no commits, so neither is unpublished. `tm run land` cherry-picks onto
/// origin/main under a new sha, so a landed worker reads as ahead with its
/// old sha contained nowhere: patch-ids (`git cherry` with no `+`) prove
/// that case published in both branches below.
fn locally_unpublished(path: &Path) -> bool {
    let git = |args: &[&str]| finish_gate_git(path, args);
    let Ok(head) = crate::git::git_output(path, &["rev-parse", "--verify", "HEAD"]) else {
        return true;
    };
    if !head.status.success() {
        return false;
    }
    let head = String::from_utf8_lossy(&head.stdout);
    let head = head.trim();
    let Some(remotes) = git(&["remote"]) else {
        return true;
    };
    if remotes.is_empty() {
        return false;
    }
    // a local upstream (`git checkout -b` off main records one) says nothing
    // about the remote, so only a remote-tracking upstream proves anything.
    if let Some(upstream) = git(&["rev-parse", "--symbolic-full-name", "@{upstream}"])
        && upstream.starts_with("refs/remotes/")
    {
        let ahead = git(&["rev-list", "--count", &format!("{upstream}..HEAD")])
            .and_then(|count| count.parse::<u64>().ok())
            .is_none_or(|count| count > 0);
        if !ahead {
            return false;
        }
        return !patch_landed(path, &upstream);
    }
    // pushed without a tracking ref still counts as published.
    if git(&["for-each-ref", "--format=%(objectname)", "refs/remotes"])
        .is_some_and(|tips| tips.lines().any(|tip| tip == head))
    {
        return false;
    }
    if git(&["branch", "-r", "--contains", "HEAD"]).is_some_and(|branches| !branches.is_empty()) {
        return false;
    }
    remote_default_base(path).is_none_or(|base| !patch_landed(path, &base))
}

/// Adopt every custody tree of `targets` for `successor`, so a fresh respawn
/// replacement inherits the worktree without a manual `tm git worktree adopt`.
/// Idempotent: an already-adopted tree stays adopted.
pub(crate) fn adopt_successor_for_respawn(
    targets: &[session::SessionRecord],
    successor: &str,
) -> Result<()> {
    let trees = successor_custody_inventory(targets, true)?;
    if trees.is_empty() {
        return Ok(());
    }
    let machine = crate::machine::this_machine_id()
        .context("worktree custody needs local machine identity")?;
    let actor =
        crate::authorization::current_owned_session_actor(successor, &machine, session::now_ms())
            .with_context(|| {
            format!("successor `{successor}` is not a live local session for worktree adoption")
        })?;
    for tree in &trees {
        let service = open_for_custody(&tree.repository)?;
        let owner = actor.clone();
        service
            .adopt_existing(&tree.path, |_| Ok(owner.clone()))
            .with_context(|| {
                format!("adopt {} for successor `{successor}`", tree.path.display())
            })?;
    }
    Ok(())
}

pub(crate) fn adopt_trees_for_remote_successor(
    targets: &[session::SessionRecord],
    successor: &str,
    machine: &str,
    authority: &crate::commands::control_verbs::SuccessorAuthority<'_>,
) -> Result<()> {
    let holder = format!("{successor}@{machine}");
    let remotes = drift::RemoteRefs::default();
    for tree in successor_custody_inventory(targets, true)? {
        if tree
            .managed
            .as_ref()
            .is_some_and(|managed| managed.attached_sessions.contains(&holder))
        {
            continue;
        }
        if tree.can_release_on_stop(&remotes)? {
            continue;
        }
        let service = open_for_custody(&tree.repository)?;
        service
            .adopt_existing(&tree.path, |source| {
                let actor = authority(source, successor, machine)?;
                anyhow::ensure!(
                    actor.id == successor && actor.machine_id.as_deref() == Some(machine),
                    "authority response does not match the successor's owner"
                );
                Ok(actor)
            })
            .with_context(|| {
                format!(
                    "adopt {} for successor `{successor}` (nothing was stopped)",
                    tree.path.display()
                )
            })?;
    }
    Ok(())
}

fn open_for_custody(path: &Path) -> Result<GitOperations> {
    let machine = crate::machine::this_machine_id()
        .context("worktree custody needs local machine identity")?;
    GitOperations::resolve(
        ProjectRecord::derive_for_inventory(path, Some(&machine)),
        &machine,
        "successor-custody",
    )
}

/// whether a custody tree's directory is on disk. `Gone` needs a definite
/// NotFound for the tree under a parent that answers as a directory, and the
/// tree not sitting under a configured storage mount that is currently
/// unmounted: the same NotFound for an absent ancestor, or for a child of the
/// empty mountpoint directory an unmount leaves behind on Linux, or any other
/// error is `Unknown` (the volume may return with unpublished work) and keeps
/// the tree. Mountpoints are configuration (`storage_mounts`), so a volume the
/// host does not declare cannot be told from an ordinary empty directory.
#[derive(Debug, PartialEq, Eq)]
enum TreeDirectory {
    Present,
    Gone,
    Unknown,
}

fn tree_directory(path: &Path, storage_mounts: &[PathBuf]) -> TreeDirectory {
    match fs::symlink_metadata(path) {
        Ok(_) => TreeDirectory::Present,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match path.parent().map(fs::metadata) {
                Some(Ok(parent))
                    if parent.is_dir()
                        && tm_machine::storage::ensure_destination_mounts(path, storage_mounts)
                            .is_ok() =>
                {
                    TreeDirectory::Gone
                }
                _ => TreeDirectory::Unknown,
            }
        }
        Err(_) => TreeDirectory::Unknown,
    }
}

fn custody_projects(
    targets: &[session::SessionRecord],
    strict: bool,
) -> Result<(String, Vec<ProjectRecord>)> {
    let machine = crate::machine::this_machine_id()
        .context("worktree custody needs local machine identity")?;
    let mut projects = if strict {
        crate::projects::configured_projects_present(Some(&machine))?
    } else {
        crate::projects::configured_projects_reachable(Some(&machine))?
    };
    for project in crate::projects::inventory(targets, Some(&machine)) {
        if project.git_root.is_some()
            && !projects.iter().any(|p| p.project_id == project.project_id)
        {
            projects.push(project);
        }
    }
    Ok((machine, projects))
}

/// use the existing project, git-registration and preferred-ledger readers.
/// cwd alone misses trees a session explicitly retained elsewhere. malformed
/// inventory refuses rather than treating an unreadable claim as no claim.
/// a successor handoff is `strict` because it moves custody on that inventory.
/// a finish is not: it only refuses on work it can see, so a configured
/// project on a stalled volume is skipped with a note instead of trapping the
/// session (its own project always comes from `inventory(targets)` below).
fn successor_custody_inventory(
    targets: &[session::SessionRecord],
    strict: bool,
) -> Result<Vec<CustodyTree>> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let (machine, projects) = custody_projects(targets, strict)?;
    let mut seen = HashSet::new();
    let mut trees = Vec::new();
    let remotes = drift::RemoteRefs::default();
    let live = LiveSessions::load()?;
    let mounts = crate::windows::configured_local_policy()?.storage_mounts;
    let target_paths: Vec<_> = targets
        .iter()
        .map(|target| fs::canonicalize(&target.cwd).unwrap_or_else(|_| PathBuf::from(&target.cwd)))
        .collect();
    let mut creator_matches = HashMap::new();
    let inventory_started = std::time::Instant::now();
    let mut project_ms = Vec::new();
    for project in projects {
        let project_started = std::time::Instant::now();
        let project_name = project.name.clone();
        let service = GitOperations::resolve(project.clone(), &machine, "successor-custody")?;
        if !seen.insert(service.store_path().to_path_buf()) {
            continue;
        }
        let mut ledger = service.managed_by_canonical_path()?;
        // a deleted checkout git calls prunable holds no custody; skipping it
        // keeps one stale admin entry from blocking a respawn handoff.
        let registered: HashMap<_, _> =
            crate::worktrees::linked_worktree_registrations(service.repo_root())?.collect();
        let mut paths: HashSet<PathBuf> = ledger.keys().cloned().collect();
        paths.extend(registered.keys().cloned());
        for path in paths {
            if path == service.repo_root() {
                continue;
            }
            // old retirement receipts do not own a new incarnation at a path.
            let managed = ledger
                .remove(&path)
                .filter(|m| m.lifecycle != ManagedLifecycle::Archived);
            if managed.is_none() && !registered.contains_key(&path) {
                continue;
            }
            let lock = registered.get(&path).cloned().flatten();
            let explicit_holder = target_paths.iter().any(|cwd| cwd.starts_with(&path))
                || targets.iter().any(|target| {
                    lock.as_deref()
                        .and_then(|reason| reason.strip_prefix(LOCK_REASON_PREFIX))
                        .is_some_and(|holder| is_caller(holder, Some(&target.id)))
                        || managed.as_ref().is_some_and(|m| {
                            m.attached_sessions
                                .iter()
                                .any(|holder| is_caller(holder, Some(&target.id)))
                        })
                });
            let creator_target = !explicit_holder
                && managed
                    .as_ref()
                    .and_then(|managed| managed.creator_session.as_ref())
                    .is_some_and(|creator| {
                        *creator_matches.entry(creator.clone()).or_insert_with(|| {
                            targets
                                .iter()
                                .any(|target| is_caller(creator, Some(&target.id)))
                                || session::load_record_readonly(creator).ok().is_some_and(
                                    |record| {
                                        record.parent_id.as_deref().is_some_and(|parent| {
                                            targets.iter().any(|target| parent == target.id)
                                        })
                                    },
                                )
                        })
                    });
            if (!explicit_holder && !creator_target) || paths_equal(&path, service.repo_root()) {
                continue;
            }
            let directory = tree_directory(&path, &mounts);
            // a tree whose directory is positively gone holds no work on disk to
            // carry. git calls a locked admin entry prunable never, so a
            // holder's lock keeps a vanished tree in the registry; adopting it
            // fails on canonicalize and aborts the respawn after the successor
            // launched, stranding its staged prompt (s183493 -> s191772).
            if directory == TreeDirectory::Gone {
                continue;
            }
            if directory == TreeDirectory::Unknown {
                // a creator-only tree has no work to read here; a holder's tree
                // may sit on a volume that returns with unpublished work, so a
                // handoff refuses before it launches rather than at adoption.
                if !explicit_holder {
                    continue;
                }
                if strict {
                    bail!(
                        "cannot prove worktree {} is gone (its directory is unreachable, not deleted); \
                         nothing was launched or stopped",
                        path.display()
                    );
                }
            }
            // creator-only custody protects work at stake, just as release_hold
            // does. clean, published trees do not acquire a new retention rule.
            let creator_holder = if creator_target && let Some(managed) = managed.as_ref() {
                // a stale creator record can outlive the git registration and
                // leave a directory with a dangling .git file. custody cannot
                // transfer that checkout, and its remaining files stay in place.
                if !registered.contains_key(&path)
                    && Path::new(&managed.git_dir).is_absolute()
                    && matches!(
                        fs::symlink_metadata(&managed.git_dir),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound
                    )
                {
                    continue;
                }
                live.prepare_holders(&path, Some(managed))?;
                let observation = ReleaseObservation::read_with(&service, &path, &remotes)
                    .with_context(|| format!("observe creator worktree {}", path.display()))?;
                !unwritten_creation(&service, &path, managed, &observation)
                    && (observation.dirty() || observation.unpublished)
                    && creator_dependency_holder(managed, &live, None, now_ms())?.is_some_and(
                        |(holder, _)| {
                            targets
                                .iter()
                                .any(|target| is_caller(&holder, Some(&target.id)))
                        },
                    )
            } else {
                false
            };
            if explicit_holder || creator_holder {
                trees.push(CustodyTree {
                    repository: service.repo_root().to_path_buf(),
                    path,
                    managed,
                    lock,
                });
            }
        }
        project_ms.push(format!(
            "{project_name}={}",
            project_started.elapsed().as_millis()
        ));
    }
    tracing::info!(
        session = targets[0].id.as_str(),
        projects = project_ms.join(" "),
        elapsed_ms = inventory_started.elapsed().as_millis(),
        "custody inventory phases",
    );
    trees.sort_by(|a, b| (&a.repository, &a.path).cmp(&(&b.repository, &b.path)));
    Ok(trees)
}

fn unwritten_creation(
    service: &GitOperations,
    path: &Path,
    managed: &ManagedWorktree,
    observation: &ReleaseObservation,
) -> bool {
    if managed.lifecycle != ManagedLifecycle::Planned || observation.unpublished {
        return false;
    }
    let Ok(_creation) = idle_creation_fence(service, managed) else {
        return false;
    };
    service
        .inspect_operation(&managed.creation_operation)
        .is_ok_and(|receipt| {
            matches!(
                receipt.state,
                crate::git_operations::OperationState::Planned
                    | crate::git_operations::OperationState::Running
                    | crate::git_operations::OperationState::NeedsRecovery
            ) && receipt.post.is_none()
        })
        && observation.source.managed.as_ref() == Some(managed)
        && observation.source.head.trim_ascii_end() == managed.created_head.as_bytes()
        && observation
            .source
            .status
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .all(|entry| entry.len() > 3 && entry[..2] == *b" D")
        && service.verify_planned_registration(managed).is_ok()
        && observation.unchanged(service, path).unwrap_or(false)
}

impl RelaunchHold {
    pub fn take(session_id: &str) -> Result<Self> {
        let path = relaunch_hold_path(session_id)?;
        crate::paths::atomic_write_private(&path, b"")?;
        Ok(Self { path })
    }
}

impl Drop for RelaunchHold {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn relaunch_hold_path(session_id: &str) -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?
        .join("worktree-relaunch-holds")
        .join(session_id))
}

// a respawn that died before dropping its guard must not hold the tree for
// the replacement's whole life, so a marker only counts while it is recent.
fn relaunch_hold_active(session_id: &str) -> bool {
    const MAX_AGE: Duration = Duration::from_secs(30 * 60);
    relaunch_hold_path(session_id)
        .ok()
        .and_then(|path| fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < MAX_AGE)
}

pub fn on_session_exit(session_id: &str, cwd: &Path) -> Result<Option<ReleaseReport>> {
    if relaunch_hold_active(session_id) || crate::session_move::cloud_publish_withheld(session_id) {
        return Ok(None);
    }
    if let Err(error) = crate::execution_target::park_unused_tree(cwd, None) {
        tracing::warn!(session_id, %error, "could not park execution workspace after session exit");
    }
    release_on_exit(session_id, cwd, false, &drift::RemoteRefs::default(), None)
}

pub fn on_explicit_remove(session_id: &str, cwd: &Path) -> Result<Option<ReleaseReport>> {
    if is_isolated_state_dir() {
        if is_disallowed_isolated_path(cwd) {
            bail!(
                "isolated state directory cannot remove worktree under login worktree root: {}",
                cwd.display()
            );
        }
        if !path_owned_by_active_state(cwd)? {
            bail!(
                "isolated state directory can only remove worktrees recorded in its ledger or managed roots: {}",
                cwd.display()
            );
        }
    }
    // return once recovery custody is durable and the source is detached;
    // the existing sweep scans and deletes retired output independently.
    if let Some(report) =
        release_on_exit(session_id, cwd, true, &drift::RemoteRefs::default(), None)?
    {
        return Ok(Some(report));
    }
    // a registered tree tm did not create (a script's raw `git worktree add`)
    // gets the sweep's unmanaged release: kept while anything holds it,
    // snapshotted when dirty or unpublished, removed when clean and published.
    if open_for_path(cwd)?.is_none() {
        return Ok(None);
    }
    if is_primary_path(cwd) {
        bail!("refusing to remove the primary checkout {}", cwd.display());
    }
    // only the root of a linked worktree; a directory inside a checkout or a
    // tree is tracked content, never a tree to remove
    if !is_linked_worktree_root(cwd) {
        bail!("{} is not the root of a git worktree", cwd.display());
    }
    release_unmanaged(cwd, session_id, false).map(Some)
}

type RemoteVerifier<'a> = &'a dyn Fn(&ManagedWorktree) -> Result<crate::authorization::Actor>;

/// Remote requests carry a verifier which re-reads the session's authority on
/// its owning machine. Only current managed trees enter this route.
pub(crate) fn on_remote_remove(
    session_id: &str,
    owner_machine: &str,
    cwd: &Path,
    verify: RemoteVerifier<'_>,
) -> Result<ReleaseReport> {
    // a session naming its own machine is a local caller: its record is readable
    // here, so its own harness standing in the tree is recognized as its own.
    let caller = if crate::machine::this_machine_id().as_deref() == Some(owner_machine) {
        session_id.to_string()
    } else {
        format!("{session_id}@{owner_machine}")
    };
    release_on_exit(
        &caller,
        cwd,
        true,
        &drift::RemoteRefs::default(),
        Some(verify),
    )?
    .context("path is not a current managed worktree")
}

/// Open the repository owning a missing worktree path through its retirement
/// receipt. A post-rename source has no live git under it, so the normal
/// open fails; the receipt's trash marker beside the missing path names the
/// owning repository, the ledger record re-validates the marker, and the
/// receipt re-validates the entry, exactly like the trash drain resolves its
/// registry. Returns the service, the record, and the entry dir, or `None`
/// when the path still exists or nothing links it to a pending retirement.
/// Missing, changed, mismatched, and symlink paths stay `None`: the marker
/// must name this path, the record must be pending for this worktree, and
/// the receipt must name this entry.
fn open_service_for_missing_source(
    cwd: &Path,
) -> Result<Option<(GitOperations, ManagedWorktree, PathBuf)>> {
    // a live git path resolves through its own repository; a missing source or
    // a non-git husk left after a landed rename resolves through its receipt.
    // symlink metadata, so a link is never followed here.
    let source_present = match fs::symlink_metadata(cwd) {
        Ok(meta) if meta.file_type().is_symlink() => return Ok(None),
        Ok(_) => true,
        Err(_) => false,
    };
    let Some(parent) = cwd.parent() else {
        return Ok(None);
    };
    let Some(name) = cwd.file_name() else {
        return Ok(None);
    };
    // the stored paths are canonical spellings; the caller may hand either.
    let canonical_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let queries = [cwd.to_path_buf(), canonical_parent.join(name)];
    for trash_name in [".trash", ".archive"] {
        let entries = match fs::read_dir(parent.join(trash_name)) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for child in entries.filter_map(|entry| entry.ok()) {
            let entry = child.path();
            if !plain_directory(&entry) {
                continue;
            }
            let Some(marker) = trash_marker(&entry) else {
                continue;
            };
            if !queries
                .iter()
                .any(|query| query.to_string_lossy() == marker.original_path)
            {
                continue;
            }
            // the entry must sit directly beside the missing path: its
            // retirement dir is the missing path's parent, never a marker
            // reached across directories.
            if retirement_worktree_root_from_entry(&entry).as_deref() != Some(parent)
                && retirement_worktree_root_from_entry(&entry).as_deref()
                    != Some(canonical_parent.as_path())
            {
                continue;
            }
            let Some(repo) = marker.repository_path.as_deref() else {
                continue;
            };
            let Ok(Some(service)) = open_for_path(Path::new(repo)) else {
                continue;
            };
            let Ok(Some(record)) = service.find_managed_by_path(cwd) else {
                continue;
            };
            if record.lifecycle != ManagedLifecycle::ArchivePending {
                continue;
            }
            if marker.worktree_id.as_deref() != Some(record.managed_worktree_id.as_str()) {
                continue;
            }
            if marker.original_path != record.canonical_path {
                continue;
            }
            let Some(receipt) = record.retirement.as_ref() else {
                continue;
            };
            let receipt_entry = Path::new(&receipt.entry_path);
            if receipt_entry != entry && !paths_equal(receipt_entry, &entry) {
                continue;
            }
            if source_present && !retirement_entry_landed(&entry) {
                continue;
            }
            return Ok(Some((service, record, entry)));
        }
    }
    Ok(None)
}

/// Retire a record whose tree and git registration are both gone (a tree
/// moved or deleted by hand, or a creation that died before `git worktree
/// add` registered it). Nothing is left to snapshot or hold, so only the
/// record changes; a path git still registers, or one that exists again, is
/// left for the normal release. A live creation holds the mutation lock from
/// planning through registration, so a planned record seen unregistered under
/// the lock has no creator left. Explicit removes only.
pub fn retire_vanished(
    service: &GitOperations,
    session_id: &str,
    path: &Path,
) -> Result<Option<ReleaseReport>> {
    let Some(found) = service.find_managed_by_path(path)? else {
        return Ok(None);
    };
    if is_isolated_state_dir()
        && (is_disallowed_isolated_path(path) || !record_belongs_to_active_state(&found))
    {
        bail!(
            "isolated state directory cannot retire unowned worktree record: {}",
            path.display()
        );
    }
    let actor = crate::authorization::local_actor_for_cwd(now_ms(), service.repo_root())?;
    if actor.kind == crate::authorization::ActorKind::AgentSession
        && actor.id == session_id
        && actor.machine_id.as_deref() == Some(found.machine_id.as_str())
    {
        enforce_explicit_release(&actor, &found)?;
    }
    let _lock = service.lock()?;
    let Some(managed) = service.find_managed_by_path(path)? else {
        return Ok(None);
    };
    let report = retire_vanished_locked(service, managed, path, true)?;
    if let Some(row) = report
        .as_ref()
        .filter(|row| row.action == ReleaseAction::Removed)
    {
        log_release(row, session_id, "explicit remove of a vanished tree");
    }
    Ok(report)
}

fn retire_vanished_locked(
    service: &GitOperations,
    mut managed: ManagedWorktree,
    path: &Path,
    apply: bool,
) -> Result<Option<ReleaseReport>> {
    let archived = managed.lifecycle == ManagedLifecycle::Archived;
    if !(archived
        || matches!(
            managed.lifecycle,
            ManagedLifecycle::Planned | ManagedLifecycle::Active | ManagedLifecycle::NeedsRecovery
        ))
        || !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    if git_registers(service.repo_root(), path)? {
        return Ok(Some(kept_report(
            path,
            Some(&managed),
            "tree is gone but git still registers it; run `git worktree prune` in the repository, then remove again",
        )));
    }
    // a concurrent cleanup already archived the record: nothing left to write.
    if archived {
        return Ok(Some(ReleaseReport {
            path: managed.canonical_path.clone(),
            worktree_id: Some(managed.managed_worktree_id.clone()),
            action: ReleaseAction::Removed,
            detail: "tree and git registration were already gone; record already archived".into(),
        }));
    }
    let _creation = interrupted_creation(&managed)
        .then(|| idle_creation_fence(service, &managed))
        .transpose()?;
    if !apply {
        return Ok(Some(ReleaseReport {
            path: managed.canonical_path.clone(),
            worktree_id: Some(managed.managed_worktree_id.clone()),
            action: ReleaseAction::Removed,
            detail: "dry-run: directory and Git registration gone; would retire creation record"
                .into(),
        }));
    }
    managed.lifecycle = ManagedLifecycle::Archived;
    managed.attached_sessions.clear();
    managed.updated_at_ms = now_ms();
    service.persist_managed(&managed)?;
    Ok(Some(ReleaseReport {
        path: managed.canonical_path.clone(),
        worktree_id: Some(managed.managed_worktree_id.clone()),
        action: ReleaseAction::Removed,
        detail: "tree and git registration were already gone; record retired".into(),
    }))
}

fn interrupted_creation(managed: &ManagedWorktree) -> bool {
    matches!(
        managed.lifecycle,
        ManagedLifecycle::Planned | ManagedLifecycle::NeedsRecovery
    )
}

fn idle_creation_fence(
    service: &GitOperations,
    managed: &ManagedWorktree,
) -> Result<crate::disk_cache::MaintenanceLock> {
    let receipt = service.inspect_operation(&managed.creation_operation)?;
    anyhow::ensure!(
        receipt.kind == crate::git_operations::OperationKind::CreateWorktree
            && receipt.worktree_id.as_deref() == Some(managed.managed_worktree_id.as_str())
            && receipt.project_id == managed.project_id
            && receipt.machine_id == managed.machine_id
            && managed.machine_id == service.machine_id(),
        "interrupted creation does not match its receipt",
    );
    crate::disk_cache::MaintenanceLock::try_acquire(
        &service.creation_lock_path(&receipt.request_id)?,
    )?
    .context("worktree creation is still running")
}

fn git_registers(repo: &Path, path: &Path) -> Result<bool> {
    let output = crate::git::git_output(repo, &["worktree", "list", "--porcelain"])
        .with_context(|| format!("list git worktrees of {}", repo.display()))?;
    if !output.status.success() {
        bail!(
            "git worktree list failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|listed| Path::new(listed) == path))
}

/// Resume an interrupted retirement whose source is already gone. The normal
/// flow cannot open, observe, or reconcile a missing path, so this re-reads
/// the marker-selected record under the mutation lock and runs the same
/// resume, with the same receipt, holder, and race fences; the resume's
/// moved branch moves and deletes nothing, it only records the finish.
/// Explicit removes still authorize; the drift reconcile is skipped because
/// there is no live source to reconcile, and it only ever patches active
/// records. Returns `None` when no pending retirement owns the path, which
/// is today's behavior for paths no repository owns.
fn release_missing_source(
    session_id: &str,
    cwd: &Path,
    explicit: bool,
    found: (GitOperations, ManagedWorktree, PathBuf),
) -> Result<Option<ReleaseReport>> {
    let (service, found_record, _entry) = found;
    if explicit {
        authorize_explicit_release(&service, session_id, cwd)?;
    }
    let live = LiveSessions::load()?;
    live.prepare_holders(cwd, Some(&found_record))?;
    let resume_marker = pre_read_resume_marker(&found_record);
    let _lock = service.lock()?;
    let Some(mut initial) = service.find_managed_by_path(cwd)? else {
        return Ok(None);
    };
    if initial != found_record {
        return Ok(Some(kept_report(
            cwd,
            Some(&initial),
            "worktree changed while checking release evidence",
        )));
    }
    if initial.lifecycle != ManagedLifecycle::ArchivePending {
        return Ok(Some(kept_report(
            cwd,
            Some(&initial),
            "registry lifecycle does not authorize release",
        )));
    }
    if !explicit {
        initial
            .attached_sessions
            .retain(|id| !is_caller(id, Some(session_id)));
        service.persist_managed(&initial)?;
    }
    // a grant revoked while this waited for the lock refuses here.
    if explicit {
        authorize_explicit_release(&service, session_id, cwd)?;
    }
    let Some(managed) = service.find_managed_by_path(cwd)? else {
        return Ok(None);
    };
    let reason = if explicit {
        "explicit remove"
    } else {
        "session exit"
    };
    let resumed = resume_archive_pending_locked(
        &service,
        &managed,
        session_id,
        &live,
        explicit.then_some(session_id),
        false,
        None,
        resume_marker.as_ref(),
    );
    let report = resumed.unwrap_or_else(|| {
        kept_report(
            cwd,
            Some(&managed),
            "registry lifecycle does not authorize release",
        )
    });
    if report.action == ReleaseAction::Kept {
        record_release(&report, session_id, reason);
    } else {
        log_release(&report, session_id, reason);
    }
    Ok(Some(report))
}

fn release_on_exit(
    session_id: &str,
    cwd: &Path,
    explicit: bool,
    remotes: &drift::RemoteRefs,
    remote_verify: Option<RemoteVerifier<'_>>,
) -> Result<Option<ReleaseReport>> {
    let Some(service) = open_for_path(cwd)? else {
        if remote_verify.is_some() {
            bail!("remote removal requires a current managed worktree");
        }
        // a post-rename source is missing, so the normal open fails before
        // the resume. recover through the retirement receipt when one owns
        // this path; anything else is not a managed tree.
        let found = open_service_for_missing_source(cwd)?;
        let Some(found) = found else {
            return Ok(None);
        };
        return release_missing_source(session_id, cwd, explicit, found);
    };
    // an unmanaged path (a primary checkout) has nothing to release, so the
    // exit returns before waiting on a lock another operation holds. the
    // atomic ledger write makes this unlocked read safe; a managed path is
    // read again under the lock. one ledger read serves the planned check too.
    let unlocked = if let Some(verify) = remote_verify {
        let managed = service
            .find_managed_by_path(cwd)?
            .context("path is not a managed worktree")?;
        if managed.lifecycle != ManagedLifecycle::Active
            || service.existing_worktree_source(cwd)? != managed
        {
            bail!("remote removal requires a current active managed worktree");
        }
        let actor = verify(&managed)?;
        enforce_explicit_release(&actor, &managed)?;
        Some(managed)
    } else if explicit {
        reconcile_for_explicit_remove(&service, session_id, cwd)?
    } else {
        // sweeps and session exits reconcile stale identity as an explicit
        // remove does, so a drifted project_id cannot strand a dead tree.
        service
            .reconcile_managed_source(cwd, |_| Ok(()))?
            .and_then(|plan| plan.recorded)
    };
    let Some(unlocked) = unlocked else {
        return Ok(None);
    };
    // an archived record with its directory still on disk is a stale record:
    // the retirement already ran, so the directory is an unmanaged worktree
    // and releases under the same holds and snapshot rules as any other.
    if explicit && unlocked.lifecycle == ManagedLifecycle::Archived {
        return Ok(None);
    }
    if explicit && unlocked.lifecycle == ManagedLifecycle::Planned {
        return release_terminal_planned(&service, session_id, cwd, &unlocked).map(Some);
    }
    if explicit && unlocked.lifecycle == ManagedLifecycle::NeedsRecovery {
        return release_failed_creation(&service, session_id, cwd, &unlocked).map(Some);
    }
    let initial = if explicit {
        unlocked
    } else {
        let _lock = service.lock()?;
        let Some(mut initial) = service.find_managed_by_path(cwd)? else {
            return Ok(None);
        };
        if initial.lifecycle != ManagedLifecycle::Active
            && initial.lifecycle != ManagedLifecycle::ArchivePending
        {
            return Ok(Some(kept_report(
                cwd,
                Some(&initial),
                "registry lifecycle does not authorize release",
            )));
        }
        initial
            .attached_sessions
            .retain(|id| !is_caller(id, Some(session_id)));
        initial.session_ended_at_ms = Some(now_ms());
        service.persist_managed(&initial)?;
        if initial.lifecycle == ManagedLifecycle::Active && !configured_exit_idle()?.is_zero() {
            if scheduled_exit_owner(&initial).is_none() {
                schedule_exit_release(&service, &initial, None)?;
            }
            return Ok(Some(kept_report(cwd, Some(&initial), "session exit grace")));
        }
        initial
    };
    let live = LiveSessions::load()?;
    live.prepare_holders(cwd, Some(&initial))?;
    let reason = if explicit {
        "explicit remove"
    } else {
        "session exit"
    };
    // check holds before the full observation and remote publication query;
    // the hold under the lock still decides with the work at stake counted.
    if initial.lifecycle == ManagedLifecycle::Active
        && let Hold::Held(detail) = release_hold(
            cwd,
            Some(&initial),
            &live,
            &ProcessPins::load(),
            explicit.then_some(session_id),
        )?
    {
        if detail == OWN_PROCESSES_HOLD {
            let _lock = service.lock()?;
            if service.inspect_worktree(&initial.managed_worktree_id)? != initial {
                return Ok(Some(kept_report(
                    cwd,
                    Some(&initial),
                    "worktree changed while checking release evidence",
                )));
            }
            schedule_exit_release(&service, &initial, Some(session_id))?;
        }
        let report = kept_report(cwd, Some(&initial), &detail);
        record_release(&report, session_id, reason);
        return Ok(Some(report));
    }
    let _execution_lock = if explicit && initial.lifecycle == ManagedLifecycle::Active {
        crate::execution_target::finish_removed_tree(cwd, Some(session_id))?
    } else {
        None
    };
    let observation = ReleaseObservation::read_with(&service, cwd, remotes)?;
    if observation.source.managed.as_ref() != Some(&initial) {
        return Ok(Some(kept_report(
            cwd,
            Some(&initial),
            "worktree changed while checking release evidence",
        )));
    }
    // a pending receipt superseded by a new incarnation owns its trash entry
    // only. the live tree releases as unmanaged below; resuming the receipt
    // against it would keep the new tree forever on identity mismatch.
    if explicit && initial.lifecycle == ManagedLifecycle::ArchivePending {
        let live_git_dir = String::from_utf8_lossy(&observation.source.git_dir);
        if GitOperations::superseded_pending_receipt(&initial, Path::new(live_git_dir.trim())) {
            return Ok(None);
        }
    }
    // the retirement marker can block on a stalled volume, so an interrupted
    // record reads it before the lock; the resume revalidates under the lock.
    let resume_marker = (initial.lifecycle != ManagedLifecycle::Active)
        .then(|| pre_read_resume_marker(&initial))
        .flatten();
    let lock = service.lock()?;
    if !observation.identity_unchanged(&service, cwd)? {
        return Ok(Some(kept_report(
            cwd,
            Some(&initial),
            "worktree changed while checking release evidence",
        )));
    }
    // a grant revoked while this waited for the lock refuses here.
    if let Some(verify) = remote_verify {
        let managed = service
            .find_managed_by_path(cwd)?
            .context("managed worktree disappeared")?;
        let actor = verify(&managed)?;
        enforce_explicit_release(&actor, &managed)?;
    } else if explicit {
        authorize_explicit_release(&service, session_id, cwd)?;
    }
    let Some(managed) = service.find_managed_by_path(cwd)? else {
        return Ok(None);
    };
    // an explicit refusal leaves the owner's durable claim intact; implicit
    // exit detached its claim above, and the hold never counts the caller.
    let report = release_unattached_observed(
        &service,
        &managed,
        session_id,
        cwd,
        false,
        &live,
        ReleaseAuthority {
            owner: explicit.then_some(session_id),
            clean_only: !explicit && Config::load()?.worktree.dirty_idle.is_none(),
            ..Default::default()
        },
        &observation,
        resume_marker.as_ref(),
        Some(lock),
    )?;
    // these run in the wrapper or the CLI, so a keep is a one-off decision
    // worth recording, unlike the sweep's every-tick keeps.
    if report.action == ReleaseAction::Kept {
        record_release(&report, session_id, reason);
    } else {
        log_release(&report, session_id, reason);
    }
    Ok(Some(report))
}

// explicit removal alone may retire a verified interrupted creation. keep
// the creation fence through the preserving rename; a sweep cannot infer it.
fn release_terminal_planned(
    service: &GitOperations,
    session_id: &str,
    cwd: &Path,
    managed: &ManagedWorktree,
) -> Result<ReleaseReport> {
    let _creation = match service
        .lock_interrupted_creation(managed, crate::git_operations::PlannedCreationUse::Retire)
    {
        Ok(lock) => lock,
        Err(error) => return Ok(kept_report(cwd, Some(managed), &format!("{error:#}"))),
    };
    let live = LiveSessions::load()?;
    live.prepare_holders(cwd, Some(managed))?;
    let observation = ReleaseObservation::read(service, cwd)?;
    let _lock = service.lock()?;
    authorize_explicit_release(service, session_id, cwd)?;
    if observation.source.managed.as_ref() != Some(managed)
        || !observation.unchanged(service, cwd)?
    {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "planned worktree changed during release",
        ));
    }
    // a planned receipt can outlive creation while its branch advances. only
    // release needs to accept that progress: adoption still verifies the exact
    // creation base before publishing an interrupted checkout as active.
    let head = String::from_utf8(observation.source.head.clone())?;
    let head = head.trim();
    if observation.unpublished
        && head != managed.created_head
        && git(
            cwd,
            &["merge-base", "--is-ancestor", &managed.created_head, head],
        )
        .is_err()
    {
        return Ok(kept_report(
            cwd,
            Some(managed),
            &format!(
                "planned checkout has unpublished HEAD {head} outside recorded creation base {}; publish or recover its commits before retrying tm git worktree remove",
                managed.created_head
            ),
        ));
    }
    // borrow the observed HEAD for verification without rewriting provenance.
    // this retains the jail, git registration and branch checks. an unfinished
    // checkout (missing or truncated files from a killed creator) is the usual
    // reason to retire, and the retirement archives every file as it stands.
    let mut release_source = managed.clone();
    release_source.created_head = head.into();
    if let Err(error) = service.verify_planned_registration(&release_source) {
        return Ok(kept_report(cwd, Some(managed), &format!("{error:#}")));
    }
    // resolve old attachments through the same liveness evidence as active
    // trees. never reap a process to manufacture exclusive creation ownership.
    let pins = ProcessPins::load();
    if pins.pins(cwd) {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "planned worktree has holders or unknown process ownership",
        ));
    }
    if let Hold::Held(detail) = release_hold(
        cwd,
        Some(managed),
        &live,
        &pins,
        // the creator removing its own dead creation is not a foreign live
        // owner. any other live or unknown creator still holds the tree.
        Some(session_id),
    )? {
        return Ok(kept_report(cwd, Some(managed), &detail));
    }
    if !observation.unchanged(service, cwd)? {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "planned worktree changed during release",
        ));
    }
    let mut detached = managed.clone();
    detached.attached_sessions.clear();
    service.persist_managed(&detached)?;
    let common = git_common_dir(cwd).and_then(|common| primary_checkout(&common));
    let entry = retire_created_worktree_locked(service, &detached, &managed.creation_operation)?;
    drop_retired_registration(common.as_deref());
    let report = ReleaseReport {
        path: managed.canonical_path.clone(),
        worktree_id: Some(managed.managed_worktree_id.clone()),
        action: ReleaseAction::Preserved,
        detail: format!("interrupted creation preserved at {}", entry.display()),
    };
    log_release(&report, session_id, "explicit remove interrupted creation");
    Ok(report)
}

// the retired path is gone, so prune drops the registration that would
// otherwise keep its branch checked out until the next sweep.
fn drop_retired_registration(common: Option<&Path>) {
    if let Some(common) = common {
        let _ = git(common, &["worktree", "prune"]);
        crate::worktrees::invalidate_worktree_list_cache(common);
    }
}

// explicit removal retires a tree whose creation failed after registering it
// (a checkout that timed out leaves only missing files). nothing authored
// exists: HEAD is still the creation base and the only changes are deletions
// of tracked files. the retirement preserves the tree, so no file is lost.
fn release_failed_creation(
    service: &GitOperations,
    session_id: &str,
    cwd: &Path,
    managed: &ManagedWorktree,
) -> Result<ReleaseReport> {
    let receipt = service.inspect_operation(&managed.creation_operation)?;
    if receipt.kind != crate::git_operations::OperationKind::CreateWorktree
        || receipt.worktree_id.as_deref() != Some(managed.managed_worktree_id.as_str())
        || matches!(
            receipt.state,
            crate::git_operations::OperationState::Planned
                | crate::git_operations::OperationState::Running
        )
    {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "registry lifecycle does not authorize release",
        ));
    }
    // a free creation lock proves no creator is still writing the tree.
    let Some(_creation) = crate::disk_cache::MaintenanceLock::try_acquire(
        &service.creation_lock_path(&receipt.request_id)?,
    )?
    else {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "worktree creation is still running; retain its checkout",
        ));
    };
    let live = LiveSessions::load()?;
    live.prepare_holders(cwd, Some(managed))?;
    let observation = ReleaseObservation::read(service, cwd)?;
    let _lock = service.lock()?;
    authorize_explicit_release(service, session_id, cwd)?;
    let current = service.inspect_worktree(&managed.managed_worktree_id)?;
    if current != *managed
        || service.inspect_operation(&managed.creation_operation)? != receipt
        || observation.source.managed.as_ref() != Some(managed)
        || !observation.unchanged(service, cwd)?
    {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "worktree changed while checking release evidence",
        ));
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
        .context("failed creation status")?;
    let authored = !output.status.success()
        || output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .any(|entry| !(entry.len() > 3 && entry[..2] == *b" D"));
    let head = String::from_utf8(observation.source.head.clone())?;
    let head = head.trim();
    let untouched = !authored && head == managed.created_head;
    // a tree whose creation rollback failed may have been used afterward: it
    // retires like any finished tree once it is clean and its HEAD is on a remote.
    let finished = !untouched && !observation.dirty() && !observation.unpublished;
    if !untouched && !finished {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "failed creation holds unpublished or uncommitted work; keep it for recovery",
        ));
    }
    // verify the recorded branch and registration even when HEAD is unchanged.
    // a published checkout may have advanced beyond its creation base.
    let mut release_source = managed.clone();
    release_source.created_head = head.into();
    if let Err(error) = service.verify_planned_registration(&release_source) {
        return Ok(kept_report(cwd, Some(managed), &format!("{error:#}")));
    }
    let pins = ProcessPins::load();
    if pins.pins(cwd) {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "failed creation has holders or unknown process ownership",
        ));
    }
    let live = live.reloaded()?;
    if let Hold::Held(detail) = release_hold(
        cwd,
        Some(managed),
        &live,
        &pins,
        // the creator removing its own dead creation is not a foreign live
        // owner. any other live or unknown creator still holds the tree.
        Some(session_id),
    )? {
        return Ok(kept_report(cwd, Some(managed), &detail));
    }
    if !observation.unchanged(service, cwd)? {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "worktree changed while checking release evidence",
        ));
    }
    let mut planned = managed.clone();
    planned.lifecycle = ManagedLifecycle::Planned;
    planned.attached_sessions.clear();
    service.persist_managed(&planned)?;
    let common = git_common_dir(cwd).and_then(|common| primary_checkout(&common));
    let entry = match retire_created_worktree_locked(service, &planned, &managed.creation_operation)
    {
        Ok(entry) => entry,
        Err(error) => {
            let restored = service.inspect_worktree(&managed.managed_worktree_id)?;
            if restored == planned {
                service.persist_managed(managed)?;
            }
            return Err(error);
        }
    };
    drop_retired_registration(common.as_deref());
    let report = ReleaseReport {
        path: managed.canonical_path.clone(),
        worktree_id: Some(managed.managed_worktree_id.clone()),
        action: ReleaseAction::Preserved,
        detail: format!("failed creation preserved at {}", entry.display()),
    };
    log_release(&report, session_id, "explicit remove failed creation");
    Ok(report)
}

/// an agent session removing its machine's tree must hold workspace write on
/// it; a denied grant or a wrong bearer refuses the removal. other callers (a
/// person's CLI) carry no agent authority to check.
// stale registry identity must not strand an owner's tree: reconcile it to
// the live source before the release reads anything, so the rest of the path
// sees current identity. records whose transition never finished defer to
// the lifecycle gate, which keeps the tree with its reason.
fn reconcile_for_explicit_remove(
    service: &GitOperations,
    session_id: &str,
    cwd: &Path,
) -> Result<Option<ManagedWorktree>> {
    let actor = crate::authorization::local_actor_for_cwd(now_ms(), cwd)?;
    reconcile_for_explicit_remove_as(service, &actor, session_id, cwd)
}

fn reconcile_for_explicit_remove_as(
    service: &GitOperations,
    actor: &crate::authorization::Actor,
    session_id: &str,
    cwd: &Path,
) -> Result<Option<ManagedWorktree>> {
    let agent = actor.kind == crate::authorization::ActorKind::AgentSession
        && actor.id == session_id
        && crate::session_id::is_canonical(&actor.id);
    // a refused lifecycle defers to the lifecycle gate below, which keeps the
    // tree and names the state; every other outcome leaves current identity
    // for the release to read.
    let Some(plan) = service.reconcile_managed_source(cwd, |candidate| {
        if !agent {
            // a human or foreign actor releases under holds, never grants.
            return Ok(());
        }
        if actor.machine_id.as_deref() != Some(candidate.machine_id.as_str()) {
            return Ok(());
        }
        enforce_explicit_release(actor, candidate)
    })?
    else {
        return Ok(None);
    };
    // the reconciled source is also the authorization identity. a retired
    // receipt can govern no live tree, so authorize its fresh incarnation,
    // while returning the original receipt to the lifecycle gate.
    if agent && actor.machine_id.as_deref() == Some(plan.source.machine_id.as_str()) {
        enforce_explicit_release(actor, &plan.source)?;
    }
    Ok(plan.recorded)
}

fn authorize_explicit_release(service: &GitOperations, session_id: &str, cwd: &Path) -> Result<()> {
    let actor = crate::authorization::local_actor_for_cwd(now_ms(), cwd)?;
    authorize_explicit_release_as(service, &actor, session_id, cwd)
}

fn authorize_explicit_release_as(
    service: &GitOperations,
    actor: &crate::authorization::Actor,
    session_id: &str,
    cwd: &Path,
) -> Result<()> {
    if actor.kind != crate::authorization::ActorKind::AgentSession
        || actor.id != session_id
        || !crate::session_id::is_canonical(&actor.id)
        || service.find_managed_by_path(cwd)?.is_none()
    {
        return Ok(());
    }
    let managed = match service.existing_worktree_source(cwd) {
        Ok(managed) => managed,
        Err(first) => {
            // interrupted creation and retirement keep their stored authority.
            // the lifecycle path must prove the transition before mutation.
            match service.find_managed_by_path(cwd)? {
                Some(record)
                    if matches!(
                        record.lifecycle,
                        ManagedLifecycle::ArchivePending
                            | ManagedLifecycle::Planned
                            | ManagedLifecycle::NeedsRecovery
                    ) =>
                {
                    record
                }
                _ => return Err(first),
            }
        }
    };
    if actor.machine_id.as_deref() != Some(managed.machine_id.as_str()) {
        return Ok(());
    }
    enforce_explicit_release(actor, &managed)
}

fn enforce_explicit_release(
    actor: &crate::authorization::Actor,
    managed: &ManagedWorktree,
) -> Result<()> {
    crate::authorization::enforce(
        actor,
        crate::authorization::Action::WorkspaceWrite,
        &crate::authorization::Resource::worktree(
            &managed.managed_worktree_id,
            Some(managed.project_id.clone()),
            Some(managed.machine_id.clone()),
        ),
        now_ms(),
    )
    .map_err(|decision| anyhow::anyhow!("explicit worktree release denied: {}", decision.reason))?;
    Ok(())
}

/// What a release may do with a tree.
#[derive(Debug, PartialEq, Eq)]
enum Hold {
    Free,
    Held(String),
}

/// Whether anything still uses `path`: the one predicate every deleter and
/// releaser asks (session exit, explicit remove, task close, archive, prune
/// and the daemon sweep), so none of them decides "in use" its own way.
///
/// Held by: a live session standing in the tree, a git lock, an open task, a
/// live or recently seen session holding its lock or attached to it, the
/// live creator (or the creator's parent while dirty or unpublished work is at
/// stake), and any live process with its cwd or an open file
/// under it (checked last, with path-scoped process inspection). A path
/// quoted in some session's text is never a hold: naming a tree is not using
/// it, and the census and cleanup tools that name every tree could otherwise
/// never release one. What keeps work safe once the tree is free is the
/// release's own step: dirty or unpublished content is snapshotted, and
/// untracked files archived, before the tree moves.
///
/// `caller` is the session releasing its own tree; its own cwd, lock,
/// attachment and creation never hold against it.
///
fn release_hold(
    path: &Path,
    managed: Option<&ManagedWorktree>,
    live: &LiveSessions,
    pins: &ProcessPins,
    caller: Option<&str>,
) -> Result<Hold> {
    release_hold_with_idle(path, managed, live, pins, caller, false)
}

fn release_hold_with_idle(
    path: &Path,
    managed: Option<&ManagedWorktree>,
    live: &LiveSessions,
    pins: &ProcessPins,
    caller: Option<&str>,
    idle_expired: bool,
) -> Result<Hold> {
    // this process's own fds never appear in the scan below. step out of a
    // staging directory before removal tries to delete it.
    crate::worktree_hydrate::leave_hydration_cwd(path);
    let owners: Vec<_> = live
        .owners_of(path)
        .into_iter()
        .filter(|id| !same_session(id, caller))
        .collect();
    if !owners.is_empty() {
        return Ok(Hold::Held(format!("live sessions: {}", owners.join(", "))));
    }
    if caller.is_none()
        && let Some(ended) = managed.and_then(|m| m.session_ended_at_ms)
        && Duration::from_millis(now_ms().saturating_sub(ended)) < configured_exit_idle()?
    {
        return Ok(Hold::Held("session exit grace".into()));
    }
    if human_lock(path)? {
        // the canonical retirement writer marks its own intermediate state
        // with the literal `archive pending` lock before persisting the
        // pending receipt, so an interrupted retirement carries that mark
        // instead of an owner lock. only a ledger `ArchivePending` record
        // resumes through this hold, and the resume re-validated its receipt
        // before and re-checks its lock after, so any other non-tm lock
        // still holds here.
        let own_pending_mark = managed
            .is_some_and(|m| m.lifecycle == ManagedLifecycle::ArchivePending)
            && lock_reason(path)?.as_deref() == Some("archive pending");
        if !own_pending_mark {
            return Ok(Hold::Held("human git worktree lock".into()));
        }
    }
    if idle_expired {
        return Ok(pins.hold_detail(path).map_or(Hold::Free, Hold::Held));
    }
    if task_keeps_tree(managed.and_then(|m| m.task_id.as_deref()), path) {
        return Ok(Hold::Held("open task still owns this tree".into()));
    }
    let now = now_ms();
    let lock_holder = lock_reason(path)?
        .and_then(|reason| reason.strip_prefix(LOCK_REASON_PREFIX).map(str::to_owned));
    let holders = lock_holder
        .iter()
        .map(|holder| (holder, "locked by"))
        .chain(
            managed
                .into_iter()
                .flat_map(|m| m.attached_sessions.iter())
                .map(|holder| (holder, "attached to")),
        );
    for (holder, claim) in holders {
        if same_session(holder, caller) {
            continue;
        }
        match live.holder_state(holder)? {
            HolderState::Live | HolderState::WaitingForPeer => {
                return Ok(Hold::Held(format!(
                    "{claim} live or recently seen session {holder}"
                )));
            }
            HolderState::Dead => {}
        }
    }
    if let Some(managed) = managed {
        // published commits do not mean the creator relinquished its checkout.
        let detail = creator_dependency_holder(managed, live, caller, now)?;
        if let Some((_, detail)) = detail {
            return Ok(Hold::Held(detail));
        }
    }
    if let Some(mut detail) = pins.hold_detail_for(path, caller) {
        if detail == OWN_PROCESSES_HOLD {
            return Ok(Hold::Held(detail));
        }
        let stopped_setup = managed.is_some_and(stop_own_setup);
        if reap_safe_holders(path, pins) || stopped_setup {
            let Some(remaining) = ProcessPins::load().hold_detail_for(path, caller) else {
                return Ok(Hold::Free);
            };
            detail = remaining;
        }
        return Ok(Hold::Held(detail));
    }
    Ok(Hold::Free)
}

/// End the process shapes a tree's own lifecycle leaves behind, so an
/// orphan of its own making never blocks its own removal: an ssh control master
/// (`ssh: <path> [mux]`) a fetch or push left behind once its parent exited
/// (ppid 1) — git-lfs's own socket (`lfs.sock`) and git's default
/// `ControlPath` (`cm-<hash>`) both end in `[mux]`, so this matches the
/// shape rather than one socket name. An xcodebuildmcp daemon
/// (`.../xcodebuildmcp/.../build/daemon.js`, always ppid 1) serves the
/// workspace it was started in and idles ten minutes after its last call, so
/// a finished capture's daemon holds the tree that long; it counts when its
/// cwd is the tree or inside it. Attribution is `ps -eo pid,ppid,args`
/// first, matching cwd second (path-scoped inspection), exactly as any other
/// reap on this machine; anything not matching both stays untouched.
/// A process of a finished session that outlived it (ppid 1, `TM_SESSION`
/// proving that session owns it, its record no longer live) and holds the
/// tree is that session's leftover too, so a stray `bash` or sim helper in
/// the tree no longer keeps it; a live session's processes are never touched.
/// Returns whether it attempted to end anything, so the caller knows to
/// re-check the hold rather than whether that attempt actually freed it.
fn reap_safe_holders(path: &Path, pins: &ProcessPins) -> bool {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut ps_cmd = Command::new("ps");
    ps_cmd.args(["-eo", "pid=,ppid=,args="]).current_dir("/");
    let Ok(ps) = ps_cmd.output() else {
        return false;
    };
    if !ps.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&ps.stdout);
    // (pid, cwd may be inside the tree, start identity read before any attribution)
    let mut candidates: Vec<(u32, bool, Option<u64>)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let mut fields = trimmed.split_whitespace();
        let Some(pid_s) = fields.next() else { continue };
        let Some(ppid_s) = fields.next() else {
            continue;
        };
        let Ok(pid) = pid_s.parse::<u32>() else {
            continue;
        };
        let after_pid = trimmed[pid_s.len()..].trim_start();
        let args = after_pid[ppid_s.len()..].trim_start();
        let is_ssh_mux = ppid_s == "1" && args.starts_with("ssh: ") && args.contains("[mux]");
        let is_xcodebuildmcp_daemon =
            ppid_s == "1" && args.contains("/xcodebuildmcp/") && args.contains("/build/daemon.js");
        if is_ssh_mux || is_xcodebuildmcp_daemon {
            candidates.push((
                pid,
                is_xcodebuildmcp_daemon,
                crate::session_resources::process_start_ms(pid),
            ));
        }
    }
    let known: Vec<u32> = candidates.iter().map(|(pid, _, _)| *pid).collect();
    for (pid, start_ms) in finished_session_orphans(&canonical, pins, &text) {
        if !known.contains(&pid) {
            candidates.push((pid, true, Some(start_ms)));
        }
    }
    if candidates.is_empty() {
        return false;
    }
    let pids: Vec<u32> = candidates.iter().map(|(pid, _, _)| *pid).collect();
    let cwds = crate::local_servers::cwd_for_pids(&pids);
    let mut reaped = false;
    for (pid, inside_counts, start_ms) in candidates {
        let Some(cwd) = cwds.get(&pid) else { continue };
        let cwd_path = fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
        let held = if inside_counts {
            cwd_path.starts_with(&canonical)
        } else {
            cwd_path == canonical
        };
        if !held {
            continue;
        }
        crate::session_resources::terminate_validated(pid, start_ms);
        reaped = true;
    }
    reaped
}

/// pids holding `tree` that were reparented to init (`ps` text lists
/// `pid ppid args`) and belong to a session whose record is positively ended
/// or absent, with the start identity read before attribution so the signal
/// path can refuse a recycled pid. an unreadable record keeps the process.
fn finished_session_orphans(tree: &Path, pins: &ProcessPins, ps_text: &str) -> Vec<(u32, u64)> {
    let Ok(held) = pins.paths_for(tree) else {
        return Vec::new();
    };
    let orphans: std::collections::HashSet<u32> = ps_text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            (fields.next()? == "1").then_some(pid)
        })
        .collect();
    let mut found = Vec::new();
    for pin in held {
        let Ok(pid) = pin.pid.parse::<u32>() else {
            continue;
        };
        if !orphans.contains(&pid) || found.iter().any(|(seen, _)| *seen == pid) {
            continue;
        }
        let Some(start_ms) = crate::session_resources::process_start_ms(pid) else {
            continue;
        };
        let Some(session) = crate::process_env::process_claimed_session(pid) else {
            continue;
        };
        if !crate::session_id::is_canonical(&session) {
            continue;
        }
        let finished = match session::load_record_readonly(&session) {
            Ok(record) => !session::is_record_live_fresh(&record),
            Err(error) => error.downcast_ref::<session::SessionNotFound>().is_some(),
        };
        if finished && crate::process_env::process_is_owned_by_session(pid, &session) {
            found.push((pid, start_ms));
        }
    }
    found
}

/// Stop the dependency setup this tree's own creation left running
/// (`<tm> worktree _setup <worktree id> --project ...`) and everything it
/// started, so its install never blocks the tree's own removal. Only a
/// process whose argv names this exact worktree id is the tree's setup; the
/// pending-setup record says whether one can still be running. Returns
/// whether it attempted to end anything.
fn stop_own_setup(managed: &ManagedWorktree) -> bool {
    if managed.pending_setup.is_none() {
        return false;
    }
    let mut ps_cmd = Command::new("ps");
    ps_cmd
        .args(["-eo", "pid=,args="])
        .current_dir("/")
        .stdout(Stdio::piped());
    let Ok(ps) = crate::session_resources::run_command_with_timeout(ps_cmd, Duration::from_secs(5))
    else {
        return false;
    };
    if !ps.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&ps.stdout);
    let roots: Vec<u32> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, args) = line.split_once(char::is_whitespace)?;
            let argv: Vec<&str> = args.split_whitespace().collect();
            let executable = Path::new(argv.first()?).file_name()?.to_str()?;
            let own = matches!(executable, "tm" | "tm-agent")
                && argv.get(1..4)
                    == Some(&["worktree", "_setup", managed.managed_worktree_id.as_str()][..]);
            own.then(|| pid.parse().ok()).flatten()
        })
        .collect();
    if roots.is_empty() {
        return false;
    }
    let Ok(parents) = process_parents() else {
        return false;
    };
    // leaf-first: a setup shell leads its own process group, so ending only
    // the tm process would orphan the install that holds the tree.
    let mut doomed: Vec<u32> = parents
        .keys()
        .copied()
        .filter(|&pid| !roots.contains(&pid) && pins_descend_from(&[pid], &parents, &roots))
        .collect();
    doomed.sort_by_key(|&pid| std::cmp::Reverse(ancestor_depth(pid, &parents)));
    for pid in doomed.into_iter().chain(roots) {
        let start_ms = crate::session_resources::process_start_ms(pid);
        crate::session_resources::terminate_validated(pid, start_ms);
    }
    true
}

fn ancestor_depth(mut pid: u32, parents: &std::collections::HashMap<u32, u32>) -> usize {
    let mut depth = 0;
    while let Some(&parent) = parents.get(&pid) {
        if parent == pid || parent == 0 || depth > parents.len() {
            break;
        }
        pid = parent;
        depth += 1;
    }
    depth
}

/// the releasing session, bare or qualified with this machine.
/// a holder is the caller under its bare id or `<id>@<machine>`: session ids
/// are unique fleet-wide, and a session that adopted a peer's tree holds it as
/// `<id>@<its own machine>`. a turnless shell the caller runs (`tm exec` on
/// the tree's machine) is the caller too: `tm git worktree add` from that shell
/// attaches the shell and its agent, and the shell still running the agent's
/// `tm git worktree remove` is the agent.
fn is_caller(holder: &str, caller: Option<&str>) -> bool {
    let Some(caller) = caller else {
        return false;
    };
    match (holder.split_once('@'), caller.split_once('@')) {
        (Some(_), Some(_)) => holder == caller,
        (None, Some((id, _))) => holder == id,
        // another machine's session record is not readable here.
        (Some((id, _)), None) => id == caller,
        (None, None) => holder == caller || crate::commands::worktree::tree_owner(holder) == caller,
    }
}

fn same_session(holder: &str, caller: Option<&str>) -> bool {
    caller.is_some_and(|caller| {
        holder.split('@').next() == caller.split('@').next() && is_caller(holder, Some(caller))
    })
}

fn is_caller_or_child(holder: &str, caller: &str) -> bool {
    if is_caller(holder, Some(caller)) {
        return true;
    }
    if holder.contains('@') {
        return false;
    }
    session::load_record(holder)
        .ok()
        .is_some_and(|record| record.parent_id.as_deref() == Some(caller))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct PendingExitRelease {
    path: String,
    repository: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<String>,
}

fn schedule_exit_release(
    service: &GitOperations,
    managed: &ManagedWorktree,
    session: Option<&str>,
) -> Result<()> {
    let pending = PendingExitRelease {
        path: managed.canonical_path.clone(),
        repository: git_common_dir(service.repo_root())
            .and_then(|common| primary_checkout(&common))
            .unwrap_or_else(|| service.repo_root().to_path_buf()),
        session: session.map(str::to_owned),
    };
    crate::paths::atomic_write_private(
        &pending_exit_release_path(&managed.managed_worktree_id)?,
        &serde_json::to_vec(&pending)?,
    )
}

fn pending_exit_release_path(id: &str) -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?
        .join("worktree-exit-releases")
        .join(format!("{id}.json")))
}

fn scheduled_exit_owner(managed: &ManagedWorktree) -> Option<String> {
    let entry = pending_exit_release_path(&managed.managed_worktree_id).ok()?;
    let pending: PendingExitRelease = serde_json::from_slice(&fs::read(entry).ok()?).ok()?;
    pending
        .session
        .filter(|_| pending.path == managed.canonical_path)
}

fn complete_exit_release(
    service: &GitOperations,
    managed: &ManagedWorktree,
    entry: &Path,
    pending: &PendingExitRelease,
) -> Result<()> {
    let _lock = service.lock()?;
    let current = service.inspect_worktree(&managed.managed_worktree_id)?;
    if current.session_ended_at_ms == managed.session_ended_at_ms
        && &serde_json::from_slice::<PendingExitRelease>(&fs::read(entry)?)? == pending
    {
        fs::remove_file(entry)?;
    }
    Ok(())
}

// exit deadlines use the existing release path on the maintenance tick, without
// making every finished session wait for the much slower repository-wide sweep.
fn release_due_exits(entry: &Path) -> Result<SweepReport> {
    let mut report = SweepReport::default();
    let pending: PendingExitRelease = serde_json::from_slice(&fs::read(entry)?)?;
    if let Some(owner) = pending.session.as_deref()
        && session::load_record_readonly(owner)
            .is_ok_and(|record| session::is_record_live_fresh(&record))
    {
        return Ok(report);
    }
    let Some(service) = open_for_path(&pending.repository)? else {
        return Ok(report);
    };
    let path = Path::new(&pending.path);
    let Some(managed) = service.find_managed_by_path(path)? else {
        fs::remove_file(entry)?;
        return Ok(report);
    };
    let owner = pending.session.as_deref();
    if managed.lifecycle != ManagedLifecycle::Active
        || pending_exit_release_path(&managed.managed_worktree_id)? != entry
        || (owner.is_none() && managed.session_ended_at_ms.is_none())
        || !path.is_dir()
    {
        complete_exit_release(&service, &managed, entry, &pending)?;
        return Ok(report);
    }
    let grace = configured_exit_idle()?.as_millis() as u64;
    if managed
        .session_ended_at_ms
        .is_some_and(|ended| now_ms().saturating_sub(ended) < grace)
    {
        return Ok(report);
    }
    let live = LiveSessions::load()?;
    let _execution_lock = if let Some(owner) = owner {
        live.prepare_holders(path, Some(&managed))?;
        if let Hold::Held(_) = release_hold(
            path,
            Some(&managed),
            &live,
            &ProcessPins::load(),
            Some(owner),
        )? {
            return Ok(report);
        }
        crate::execution_target::finish_removed_tree(path, Some(owner))?
    } else {
        None
    };
    let row = release_unattached_with_live(
        &service,
        &managed,
        owner.unwrap_or("session exit grace"),
        path,
        false,
        ReleaseEvidence {
            live: &live,
            remotes: &drift::RemoteRefs::default(),
        },
        ReleaseAuthority {
            owner,
            clean_only: owner.is_none() && Config::load()?.worktree.dirty_idle.is_none(),
            ..Default::default()
        },
    )?;
    if row.action != ReleaseAction::Kept {
        log_release(&row, "session exit grace", "session exit grace elapsed");
    }
    report.rows.push(row);
    complete_exit_release(&service, &managed, entry, &pending)?;
    Ok(report)
}

const RETIRED_CHECK_TREE_PREFIX: &str = ".tm-retired-check-tree-";

fn retired_entry_marker(entry: &Path) -> Option<(u64, Option<TrashMarker>)> {
    if let Some(marker) = trash_marker(entry) {
        return Some((marker.trashed_at_ms, Some(marker)));
    }
    legacy_trash_marker(entry).map(|marker| (marker.trashed_at_ms, None))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct RetirementInventory {
    retired_count: usize,
    recovery_count: usize,
    recent_retired: Vec<RetirementInfo>,
    recent_recoveries: Vec<RetirementInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RetirementInfo {
    path: String,
    entry: PathBuf,
    retired_at_ms: u64,
}

pub(crate) fn retirement_inventory() -> Result<RetirementInventory> {
    let mut result = RetirementInventory::default();
    for root in configured_worktree_roots()? {
        for directory in [
            ".trash",
            ".archive",
            ".held",
            ".trash/.held",
            ".archive/.held",
        ] {
            let bin = root.join(directory);
            let entries = match fs::read_dir(&bin) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).with_context(|| format!("read {}", bin.display())),
            };
            for entry in entries.filter_map(std::result::Result::ok) {
                if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let entry = entry.path();
                let Some(marker) = trash_marker(&entry) else {
                    continue;
                };
                let item = RetirementInfo {
                    path: marker.original_path,
                    entry,
                    retired_at_ms: marker.trashed_at_ms,
                };
                if directory == ".trash" {
                    result.retired_count += 1;
                    result.recent_retired.push(item);
                } else {
                    result.recovery_count += 1;
                    result.recent_recoveries.push(item);
                }
            }
        }
    }
    for entries in [&mut result.recent_retired, &mut result.recent_recoveries] {
        entries.sort_by(|a, b| {
            b.retired_at_ms
                .cmp(&a.retired_at_ms)
                .then_with(|| a.entry.cmp(&b.entry))
        });
        entries.truncate(20);
    }
    Ok(result)
}

fn path_modified_ms(path: &Path) -> Option<u64> {
    fs::symlink_metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|age| age.as_millis() as u64)
}

fn retired_check_tree_candidates(root: &Path) -> impl Iterator<Item = (String, u64)> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with(RETIRED_CHECK_TREE_PREFIX) || !file.file_type().ok()?.is_dir() {
                return None;
            }
            Some((name.into_owned(), path_modified_ms(&file.path())?))
        })
}

/// one fence per retired entry, beside it in its bin. the delete child inherits
/// it, so a long delete blocks only its own entry, never the other entries, the
/// sweep or `prune --entry`. never unlink a held fence's inode except once its
/// entry is gone.
fn entry_fence_path(entry: &Path) -> PathBuf {
    let name = entry.file_name().unwrap_or_default().to_string_lossy();
    entry.with_file_name(format!(".drain.{name}.lock"))
}

fn try_entry_fence(entry: &Path) -> Result<Option<crate::disk_cache::MaintenanceLock>> {
    crate::disk_cache::MaintenanceLock::try_acquire(&entry_fence_path(entry))
}

/// called while holding the entry's fence: nothing will lock a gone entry again.
fn forget_gone_entry_fence(entry: &Path) {
    if fs::symlink_metadata(entry).is_err() {
        let _ = fs::remove_file(entry_fence_path(entry));
    }
}

/// fences left by entries removed some other way.
fn drop_stale_entry_fences(bin: &Path) {
    let Ok(files) = fs::read_dir(bin) else {
        return;
    };
    for file in files.flatten() {
        let file_name = file.file_name();
        let Some(entry) = file_name
            .to_str()
            .and_then(|name| name.strip_prefix(".drain."))
            .and_then(|name| name.strip_suffix(".lock"))
        else {
            continue;
        };
        if entry.is_empty() || fs::symlink_metadata(bin.join(entry)).is_ok() {
            continue;
        }
        if let Ok(Some(_fence)) = crate::disk_cache::MaintenanceLock::try_acquire(&file.path()) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// drain one receipted retirement, without entering the worktree sweep or
/// compacting young/held entries. keep the root fence across preview and apply.
pub fn prune_retired_entry(entry: &Path, apply: bool) -> Result<SweepReport> {
    prune_retired_entry_scoped(entry, apply, false)
}

fn prune_retired_entry_scoped(entry: &Path, apply: bool, compact: bool) -> Result<SweepReport> {
    prune_retired_entry_with_deadline(entry, apply, compact, None, false)
}

fn prune_retired_entry_with_deadline(
    entry: &Path,
    apply: bool,
    compact: bool,
    delete_deadline_secs: Option<u64>,
    parallel: bool,
) -> Result<SweepReport> {
    anyhow::ensure!(
        entry.is_absolute(),
        "retirement entry must be an absolute path"
    );
    anyhow::ensure!(
        !entry.components().any(|part| matches!(
            part,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )),
        "retirement entry must not contain . or .."
    );
    anyhow::ensure!(
        !is_disallowed_isolated_path(entry),
        "isolated state directory cannot prune retirement entry under login worktree root: {}",
        entry.display()
    );
    let bin = entry.parent().context("retirement entry has no bin")?;
    let archive = match bin.file_name().and_then(|name| name.to_str()) {
        Some(".archive") => true,
        Some(".trash") => false,
        _ => bail!("entry must be directly inside .archive or .trash"),
    };
    anyhow::ensure!(
        is_trash_entry(entry, bin),
        "entry must be a plain directory with a valid v2 retirement marker"
    );
    // the entry's own fence: a drain busy with other entries never blocks it.
    let lock = try_entry_fence(entry)?
        .context("retirement entry is being drained elsewhere; entry preserved")?;
    let marker = trash_marker(entry).context("retirement marker changed; entry preserved")?;
    let pins = ProcessPins::load();
    if let Ok(service) = open_retired_entry_repository(&marker, entry)
        && let Some(row) = reconcile_superseded_marker(&service, &marker, entry, &pins, apply)?
    {
        if apply {
            forget_gone_entry_fence(entry);
        }
        return Ok(SweepReport {
            rows: vec![row],
            ..SweepReport::default()
        });
    }
    // a deleted repository leaves nothing to observe; the drain below decides
    // that case from the expiry window alone, and a record missing from a live
    // repository also on that repository's proof of the source. an unreadable
    // record keeps the entry instead of failing with ENOENT.
    let kept_unconfirmed = |error: &anyhow::Error| SweepReport {
        rows: vec![ReleaseReport {
            path: entry.to_string_lossy().into_owned(),
            worktree_id: marker.worktree_id.clone(),
            action: ReleaseAction::Kept,
            detail: format!("trash; registry could not confirm retirement: {error:#}"),
        }],
        ..SweepReport::default()
    };
    let mut record_missing = false;
    let observed = match open_retired_entry_repository(&marker, entry) {
        Ok(service) => match retired_trash_record(&service, &marker, entry) {
            Ok(record) => {
                if !record_belongs_to_active_state(&record) {
                    return Ok(SweepReport {
                        rows: vec![ReleaseReport {
                            path: entry.to_string_lossy().into_owned(),
                            worktree_id: marker.worktree_id.clone(),
                            action: ReleaseAction::Kept,
                            detail: "isolated state directory does not own this retirement record"
                                .into(),
                        }],
                        ..SweepReport::default()
                    });
                }
                Some((service, record))
            }
            Err(error) if is_not_found_error(&error) || compact => {
                return Ok(kept_unconfirmed(&error));
            }
            Err(error) => return Err(error),
        },
        Err(error) if error.is::<RepositoryGone>() => None,
        Err(error) if error.is::<RegistryRecordMissing>() => {
            record_missing = true;
            None
        }
        Err(error) if compact => {
            return Ok(kept_unconfirmed(&error));
        }
        Err(error) => return Err(error),
    };
    let config = Config::load()?.worktree;
    let expire_ms = config.archive_expire_ms();
    let trash_expire_ms = config.trash_expire_ms();
    let mut capacity = retirement_capacity(crate::disk_cache::sampled_idle);
    let remotes = drift::RemoteRefs::default();
    let mut report = SweepReport::default();
    drain_retired_entries(
        &mut report,
        &mut capacity,
        &mut |_, _| Err(std::io::Error::other("dry run never deletes")),
        &pins,
        bin,
        expire_ms,
        trash_expire_ms,
        archive,
        vec![entry.to_path_buf()],
        &remotes,
        DrainMode::Plan,
    );
    let eligible = report
        .rows
        .iter()
        .any(|row| row.action == ReleaseAction::Removed);
    if !eligible && report.rows.is_empty() {
        report.rows.push(ReleaseReport {
            path: entry.to_string_lossy().into_owned(),
            worktree_id: marker.worktree_id.clone(),
            action: ReleaseAction::Kept,
            detail: "trash; recovery grace has not expired".into(),
        });
    }
    if !apply || !eligible {
        // an unconfirmed orphan stays whole until its source is proven.
        if apply
            && compact
            && !record_missing
            && config.cleanup_batch_size != 0
            && pins
                .declared_detail(&[entry, Path::new(&marker.original_path)])
                .is_none()
        {
            let result = strip_retired_output(
                entry,
                &marker,
                &pins,
                &mut capacity,
                &mut |command| {
                    run_retirement_command(command, &lock, delete_deadline_secs, parallel)
                },
                !archive,
            );
            match result {
                Ok(Some(row)) => report.rows.push(row),
                Err(row) => {
                    report.retry_cleanup = true;
                    report.rows.push(row);
                }
                Ok(None) => {}
            }
        }
        return Ok(report);
    }
    for row in &report.rows {
        eprintln!("plan\t{:?}\t{}\t{}", row.action, row.path, row.detail);
    }
    let current = trash_marker(entry).context("retirement marker disappeared after preview")?;
    let unchanged = match &observed {
        Some((service, record)) => retired_trash_record(service, &current, entry)? == *record,
        None => true,
    };
    anyhow::ensure!(
        current == marker && unchanged,
        "retirement changed after preview; entry preserved"
    );
    let planned = std::collections::HashSet::from([entry.to_string_lossy().into_owned()]);
    report.rows.clear();
    report.retry_cleanup = !drain_retired_entries(
        &mut report,
        &mut capacity,
        &mut |_, command| {
            if config.cleanup_batch_size == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "maintenance batch complete; entry preserved",
                ));
            }
            run_retirement_command(command, &lock, delete_deadline_secs, parallel)
        },
        &pins,
        bin,
        expire_ms,
        trash_expire_ms,
        archive,
        vec![entry.to_path_buf()],
        &remotes,
        DrainMode::Only(&planned),
    );
    forget_gone_entry_fence(entry);
    Ok(report)
}

/// The sweep over one drift snapshot. Split from the scan so tests run the
/// real pass, trash included, without scanning the checkout around them.
#[cfg(test)]
fn sweep_with_snapshot(
    snapshot: &drift::DriftSnapshot,
    apply: bool,
    apply_unmanaged: bool,
) -> Result<SweepReport> {
    sweep_with_snapshot_scoped(
        snapshot,
        apply,
        apply_unmanaged,
        DrainMode::Delete,
        crate::disk_cache::sampled_idle,
        true,
    )
}

fn broken_owned_worktrees(snapshot: &drift::DriftSnapshot, live: &LiveSessions) -> Vec<String> {
    let mut broken_owned = Vec::new();
    for error in &snapshot.errors {
        let path = Path::new(&error.path);
        let mut owners = live.owners_of(path);
        let managed = error
            .repository_root
            .as_deref()
            .context("scan did not retain the repository path")
            .and_then(|root| open_retirement_repository(Path::new(root)))
            .and_then(|service| service.find_managed_by_path(path));
        match managed {
            Ok(Some(managed)) => {
                let prepared = live.prepare_holders(path, Some(&managed)).is_ok();
                for holder in managed
                    .attached_sessions
                    .iter()
                    .chain(managed.creator_session.iter())
                {
                    if (!prepared || !matches!(live.holder_state(holder), Ok(HolderState::Dead)))
                        && !owners.contains(holder)
                    {
                        owners.push(holder.clone());
                    }
                }
            }
            Ok(None) => {}
            Err(error) => owners.push(format!("ownership unavailable: {error:#}")),
        }
        if !owners.is_empty() {
            broken_owned.push(format!(
                "{}: {} ({})",
                error.path,
                error.error,
                owners.join(", ")
            ));
        }
    }
    broken_owned
}

fn sweep_with_snapshot_scoped(
    snapshot: &drift::DriftSnapshot,
    apply: bool,
    apply_unmanaged: bool,
    drain: DrainMode<'_>,
    mut idle: impl FnMut() -> Option<f64>,
    maintenance: bool,
) -> Result<SweepReport> {
    let config = Config::load()?;
    let exit_idle = configured_exit_idle()?;
    let clean_idle = idle_duration_ms(config.worktree.clean_idle.as_deref())?;
    let dirty_idle = idle_duration_ms(config.worktree.dirty_idle.as_deref())?;
    let clean_only = config.worktree.dirty_idle.is_none() && !apply_unmanaged;
    phase("reading live worktree holders");
    let live = LiveSessions::load()?;
    // cache a scoped scan for each tree that reaches the process guard;
    // a due tree is checked again with a fresh pass before it moves.
    let screen_pins = ProcessPins::load();
    let remotes = drift::RemoteRefs::default();
    let now_ms = now_ms();
    let mut report = SweepReport::default();
    for error in &snapshot.errors {
        let owners = live.owners_of(Path::new(&error.path));
        tracing::warn!(path = %error.path, error = %error.error, live_sessions = ?owners,
            "worktree scan failed; tree kept for repair");
    }
    // the first, unlocked look at each row reads one ledger index per
    // repository; a per-row ledger read was the sweep's main cost (hundreds of
    // rows times hundreds of records). the lookups under the lock below stay
    // fresh reads, so a ledger change mid-sweep still skips the row.
    let mut ledgers: std::collections::HashMap<
        PathBuf,
        std::collections::HashMap<PathBuf, ManagedWorktree>,
    > = std::collections::HashMap::new();
    // every repository the rows open, for the legacy trash migration below:
    // a v1 marker names no repository, so the ledgers already read for this
    // snapshot are the only registries it can match without new discovery.
    let mut services: std::collections::HashMap<PathBuf, GitOperations> =
        std::collections::HashMap::new();
    let mut extra_roots = Vec::new();

    let mut sorted_rows: Vec<&WorktreeDrift> = snapshot.rows.iter().collect();
    sorted_rows.sort_by(|a, b| a.path.cmp(&b.path));
    for row in sorted_rows {
        let path = Path::new(&row.path);
        if is_disallowed_isolated_path(path) {
            continue;
        }
        phase(&format!("reading worktree registry for {}", path.display()));
        let Ok(Some(service)) = open_for_path(path) else {
            continue;
        };
        services
            .entry(service.store_path().to_path_buf())
            .or_insert_with(|| service.clone());
        let ledger = match ledgers.entry(service.store_path().to_path_buf()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                if apply {
                    let expire = config
                        .worktree
                        .archive_expire_ms()
                        .max(config.worktree.trash_expire_ms());
                    match service.prune_archived_managed(expire, now_ms) {
                        Ok(removed) if removed > 0 => {
                            tracing::info!(removed, "pruned archived worktree receipts")
                        }
                        Err(error) => {
                            tracing::warn!("prune archived worktree receipts: {error:#}")
                        }
                        _ => {}
                    }
                }
                let ledger = service.managed_by_canonical_path()?;
                for root in extra_retirement_roots_from_records(
                    ledger
                        .values()
                        .filter(|managed| record_belongs_to_active_state(managed)),
                ) {
                    if !is_disallowed_isolated_path(&root) && !extra_roots.contains(&root) {
                        extra_roots.push(root);
                    }
                }
                // a post-rename source has no row: the scan only sees live
                // checkouts, and its row cannot open a repository. finalize
                // stranded pending retirements once per opened repository,
                // under the same resume and fences as any release.
                let stranded: Vec<ManagedWorktree> = ledger
                    .values()
                    .filter(|managed| {
                        if !maintenance
                            || managed.lifecycle != ManagedLifecycle::ArchivePending
                            || !record_belongs_to_active_state(managed)
                        {
                            return false;
                        }
                        let path = Path::new(&managed.canonical_path);
                        fs::symlink_metadata(path).is_err()
                            || open_for_path(path).ok().flatten().is_none()
                            || service.receipt_retired_at(managed, path)
                    })
                    .cloned()
                    .collect();
                let may_resume = apply && !stranded.is_empty();
                resume_stranded_retirements(&service, &live, &mut report, stranded, apply)?;
                // a resume may persist a new receipt; do not retain its
                // pre-mutation index for the row scan.
                entry.insert(if may_resume {
                    service.managed_by_canonical_path()?
                } else {
                    ledger
                })
            }
        };
        if is_primary(row) {
            continue;
        }
        let initial = ledger
            .get(&fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
            .cloned();
        if initial
            .as_ref()
            .is_some_and(|managed| !record_belongs_to_active_state(managed))
        {
            continue;
        }
        // a retired receipt (archived, or pending and superseded by a new
        // incarnation) owns its retirement entry only. a live tree at its
        // path is a husk the retirement left behind (or a hand-made reuse of the
        // slug) and releases as one, as `release_unmanaged` already reads it.
        let husk = initial.as_ref().is_some_and(|m| {
            m.lifecycle == ManagedLifecycle::Archived || service.receipt_retired_at(m, path)
        });
        let initial = initial.filter(|_| !husk);
        // a young tree with no ownership claims cannot reach a release this pass.
        // screen it locally before preparing any fleet reads.
        if path.exists()
            && lock_reason(path)?.is_none()
            && initial.as_ref().is_none_or(|m| {
                m.creator_session.is_none() && m.attached_sessions.is_empty() && m.task_id.is_none()
            })
        {
            let clean = !row.dirty.is_dirty() && row.unpublished_local_commits == Some(0);
            let ended = initial
                .as_ref()
                .and_then(|m| m.session_ended_at_ms)
                .filter(|_| clean);
            let idle_base = ended
                .or(row.last_owner_at_ms)
                .or_else(|| initial.as_ref().map(|m| m.updated_at_ms))
                .or_else(|| dir_mtime_ms(path));
            let grace = if ended.is_some() {
                exit_idle.as_millis() as u64
            } else if clean {
                clean_idle
            } else {
                dirty_idle
            };
            if idle_base.is_none_or(|at| now_ms.saturating_sub(at) <= grace) {
                continue;
            }
        }
        let mut idle_base_ms = row
            .last_owner_at_ms
            .or_else(|| initial.as_ref().map(|m| m.updated_at_ms))
            .or_else(|| dir_mtime_ms(path));
        let mut source = None;
        let mut idle_expired = false;
        if let Some(managed) = initial
            .as_ref()
            .filter(|m| m.lifecycle == ManagedLifecycle::Active || interrupted_creation(m))
            && let Some(last_use) = row
                .last_owner_at_ms
                .max(Some(managed.created_at_ms))
                .max(managed.session_ended_at_ms)
                .max(dir_mtime_ms(path))
                .filter(|at| now_ms.saturating_sub(*at) > dirty_idle)
            && path.is_dir()
        {
            let observed = ReleaseSource::read(&service, path)?;
            if observed.managed != initial {
                continue;
            }
            idle_base_ms = Some(last_use).max(observed.last_write_ms(path));
            idle_expired = idle_base_ms.is_some_and(|at| now_ms.saturating_sub(at) > dirty_idle);
            source = Some(observed);
        }
        if !idle_expired {
            phase(&format!("checking session holders for {}", path.display()));
            live.prepare_holders(path, initial.as_ref())?;
        }
        // the retirement marker can block on a stalled volume, so an
        // interrupted row reads it before the lock; the resume below
        // revalidates the receipt under the lock before trusting it.
        let resume_marker = initial
            .as_ref()
            .filter(|managed| apply && managed.lifecycle == ManagedLifecycle::ArchivePending)
            .and_then(pre_read_resume_marker);
        phase(&format!(
            "waiting for the repository lock for {}",
            path.display()
        ));
        // a dry run only reads; queueing it behind every repository holder
        // left prune planning silent for minutes.
        let _lock = apply.then(|| service.lock()).transpose()?;
        phase(&format!("checking release holds for {}", path.display()));
        // the index only screens rows. candidates reread the ledger before
        // mutating below; held and young trees do not rebuild it per row.
        let managed = match initial {
            Some(managed)
                if managed.lifecycle == ManagedLifecycle::Active
                    || (idle_expired && interrupted_creation(&managed)) =>
            {
                // holder checks can reap abandoned setup processes. refresh
                // this exact record first; a full path-selection read still
                // fences retirement below, including new path incarnations.
                if apply && service.inspect_worktree(&managed.managed_worktree_id)? != managed {
                    ledgers.remove(service.store_path());
                    continue;
                }
                Some(managed)
            }
            Some(managed) if managed.lifecycle == ManagedLifecycle::ArchivePending => {
                // an interrupted retirement resumes under the same lock and
                // hold checks as any release; anything unresumable stays kept.
                // a dry run never resumes: it renames and persists.
                if !apply {
                    report
                        .rows
                        .push(kept_report(path, Some(&managed), DRY_RUN_RESUME_DETAIL));
                    continue;
                }
                ledgers.remove(service.store_path());
                if service.find_managed_by_path(path)?.as_ref() != Some(&managed) {
                    continue;
                }
                let owner = row.last_owner_session_id.as_deref().unwrap_or("sweep");
                let resumed = resume_archive_pending_locked(
                    &service,
                    &managed,
                    owner,
                    &live,
                    None,
                    false,
                    None,
                    resume_marker.as_ref(),
                );
                let resumed = resumed.unwrap_or_else(|| {
                    kept_report(
                        path,
                        Some(&managed),
                        "registry lifecycle does not authorize release",
                    )
                });
                if !matches!(resumed.action, ReleaseAction::Kept) {
                    log_release(
                        &resumed,
                        owner,
                        "managed sweep, resumed interrupted retirement",
                    );
                }
                report.rows.push(resumed);
                continue;
            }
            Some(managed) => {
                report.rows.push(kept_report(
                    path,
                    Some(&managed),
                    "registry lifecycle does not authorize release",
                ));
                continue;
            }
            None => None,
        };
        let unmanaged = managed.is_none();
        if clean_only && unmanaged {
            continue;
        }
        // A hand-made tree is proven work the same way a managed one is, but
        // the daemon sweep only acts on the strict proof below (clean,
        // published, idle past the long grace, snapshot first). Anything
        // weaker stays an explicit `prune --all` decision. a husk of a retired
        // record is not hand-made: its retirement already snapshotted the head,
        // so it takes the dirty grace and a snapshot like a managed tree.
        let unmanaged_strict = unmanaged && !apply_unmanaged && !husk;
        let lock_holder = lock_reason(path)?
            .and_then(|reason| reason.strip_prefix(LOCK_REASON_PREFIX).map(str::to_string));
        let published = row.unpublished_local_commits == Some(0);
        let clean = !row.dirty.is_dirty() && published;
        match release_hold_with_idle(
            path,
            managed.as_ref(),
            &live,
            &screen_pins,
            None,
            idle_expired,
        )? {
            Hold::Held(detail) => {
                report
                    .rows
                    .push(kept_report(path, managed.as_ref(), &detail));
                continue;
            }
            Hold::Free => {}
        };
        let Some(idle_base_ms) = idle_base_ms else {
            continue;
        };
        let idle = Duration::from_millis(now_ms.saturating_sub(idle_base_ms));
        if !path.exists() {
            // `git worktree prune` only means anything inside the repository
            // that registered the tree. The tree's own parent is `~/.worktrees`,
            // which is not a repo, so running it there prunes nothing at all.
            if apply {
                ledgers.remove(service.store_path());
                if service.find_managed_by_path(path)? != managed {
                    continue;
                }
                if let Hold::Held(detail) = release_hold(
                    path,
                    managed.as_ref(),
                    &live.reloaded()?,
                    &ProcessPins::load(),
                    None,
                )? {
                    report
                        .rows
                        .push(kept_report(path, managed.as_ref(), &detail));
                    continue;
                }
                if path.exists() {
                    continue;
                }
                let _ = git(service.repo_root(), &["worktree", "prune"]);
            }
            let pruned = ReleaseReport {
                path: row.path.clone(),
                worktree_id: managed.as_ref().map(|m| m.managed_worktree_id.clone()),
                action: ReleaseAction::Pruned,
                detail: "directory gone".into(),
            };
            if apply {
                log_release(
                    &pruned,
                    row.last_owner_session_id.as_deref().unwrap_or("sweep"),
                    "directory gone, prune registration",
                );
            }
            report.rows.push(pruned);
            continue;
        }
        let due = if idle_expired {
            true
        } else if unmanaged_strict {
            // never on a lock claim, never on unpublished work: only a clean
            // tree idle past the long grace whose commits the remote is asked
            // for again here. The scan reports zero unpublished commits for a
            // checkout with no remotes, which reads as published; that door
            // counts all of its history as unpublished, so trusting the row
            // alone would remove local-only commits on a timer. A stale lock
            // from a dead session still pins the tree; `prune --all` is the
            // escape hatch that releases it. The clean grace, not the dirty
            // one: a clean published tree holds nothing to lose, and hand-made
            // proof trees (7 GB each) filled the host while they
            // waited out a day.
            lock_holder.is_none() && clean && idle.as_millis() > u128::from(clean_idle)
        } else if clean {
            managed
                .as_ref()
                .and_then(|m| m.session_ended_at_ms)
                .map_or(idle.as_millis() > u128::from(clean_idle), |ended| {
                    now_ms.saturating_sub(ended) >= exit_idle.as_millis() as u64
                })
        } else {
            idle.as_millis() > u128::from(dirty_idle)
        };
        if !due {
            continue;
        }
        let source = match source {
            Some(source) => source,
            None => ReleaseSource::read(&service, path)?,
        };
        if source.managed != managed {
            continue;
        }
        drop(_lock);
        let observation = ReleaseObservation::from_source(source, path, &remotes);
        let lock = apply.then(|| service.lock()).transpose()?;
        if clean_only && !observation.clean_for_automatic_release() {
            continue;
        }
        if !observation.identity_unchanged(&service, path)?
            || (idle_expired
                && observation
                    .source
                    .last_write_ms(path)
                    .is_some_and(|at| now_ms.saturating_sub(at) <= dirty_idle))
        {
            report.rows.push(kept_report(
                path,
                managed.as_ref(),
                "worktree changed while checking release evidence",
            ));
            continue;
        }
        if unmanaged_strict && observation.unpublished {
            continue;
        }
        let creation = if let Some(managed) = managed.as_ref().filter(|m| interrupted_creation(m)) {
            match idle_creation_fence(&service, managed) {
                Ok(fence) => Some(fence),
                Err(error) => {
                    report
                        .rows
                        .push(kept_report(path, Some(managed), &format!("{error:#}")));
                    continue;
                }
            }
        } else {
            None
        };
        if creation.is_some()
            && let Some(managed) = &managed
        {
            let mut observed_creation = managed.clone();
            observed_creation.created_head = String::from_utf8_lossy(&observation.source.head)
                .trim()
                .into();
            if let Err(error) = service.verify_planned_registration(&observed_creation) {
                report
                    .rows
                    .push(kept_report(path, Some(managed), &format!("{error:#}")));
                continue;
            }
        }
        // releases recheck fresh holders under this lock. an unlock or a dry
        // run has no such release, so it still needs its own fresh check.
        if (!apply || lock_holder.is_some())
            && let Hold::Held(detail) = release_hold_with_idle(
                path,
                managed.as_ref(),
                &live.reloaded()?,
                &ProcessPins::load(),
                None,
                idle_expired,
            )?
        {
            report
                .rows
                .push(kept_report(path, managed.as_ref(), &detail));
            continue;
        }
        // no repository index survives a possible unlock, snapshot or move.
        // source identity and live holders were rechecked under this lock.
        if apply {
            ledgers.remove(service.store_path());
        }
        if !idle_expired && let Some(holder) = lock_holder.as_deref() {
            if apply {
                unlock_if_ours(path, "sweep", &live)?;
                // another machine may have claimed the lock after the scan.
                if lock_reason(path)?.is_some() {
                    continue;
                }
            }
            report.rows.push(ReleaseReport {
                path: row.path.clone(),
                worktree_id: managed.as_ref().map(|m| m.managed_worktree_id.clone()),
                action: ReleaseAction::Unlocked,
                detail: if apply {
                    format!("released stale lock for {holder}")
                } else {
                    format!("would release stale lock for {holder}")
                },
            });
        }
        let owner = lock_holder
            .as_deref()
            .or(row.last_owner_session_id.as_deref())
            .unwrap_or("sweep");
        let clean = !observation.dirty() && !observation.unpublished;
        let reason = if idle_expired {
            format!(
                "managed worktree idle for {}h; holder and task claims expired",
                idle.as_secs() / 3600
            )
        } else if clean {
            format!("clean and published, idle for {}m", idle.as_secs() / 60)
        } else {
            format!("dirty or unpublished, idle for {}h", idle.as_secs() / 3600)
        };
        if apply {
            let release = match &managed {
                Some(m) => {
                    let release = release_unattached_observed(
                        &service,
                        m,
                        owner,
                        path,
                        !clean,
                        &live,
                        ReleaseAuthority {
                            idle_expired,
                            clean_only,
                            ..Default::default()
                        },
                        &observation,
                        resume_marker.as_ref(),
                        lock,
                    )?;
                    log_release(&release, owner, &reason);
                    release
                }
                None => release_unmanaged_locked(
                    path,
                    owner,
                    unmanaged_strict || !clean,
                    &live,
                    &observation,
                    lock,
                )?,
            };
            report.rows.push(release);
        } else {
            report.rows.push(ReleaseReport {
                path: row.path.clone(),
                worktree_id: managed.as_ref().map(|m| m.managed_worktree_id.clone()),
                action: if clean {
                    ReleaseAction::Removed
                } else {
                    ReleaseAction::Preserved
                },
                detail: format!("dry-run: {reason}; would snapshot and retire"),
            });
        }
    }

    if apply {
        let broken_owned = broken_owned_worktrees(snapshot, &live);
        if !broken_owned.is_empty() {
            let mut request = crate::commands::alert::AlertRequest {
                require_coordinator: true,
                title: "Held worktree needs repair".into(),
                message: format!(
                    "The worktree scan could not inspect these trees with holders or unknown ownership; they were kept for repair:\n{}",
                    broken_owned.join("\n")
                ),
                tier: crate::commands::alert::AlertTier::Strong,
                severity: Some(crate::commands::alert::AlertSeverity::Warn),
                machine: None,
                session_id: None,
                session_label: None,
                project: None,
                reference: None,
            };
            let outcome = crate::commands::alert::deliver(&mut request, false);
            if let Some(error) = outcome.error {
                tracing::warn!(%error, "held worktree repair alert delivery failed");
            }
        }
    }

    if maintenance && apply_unmanaged {
        report_unregistered(&mut report, &snapshot.rows);
    }

    if maintenance && apply {
        // first, so the drain below deletes what the migration just
        // receipted on this same pass. dry runs never migrate: the transition
        // writes the ledger.
        migrate_legacy_trash(
            &mut report,
            &mut retirement_capacity(&mut idle),
            &services,
            &extra_roots,
        );
        if let Some(days) = config.worktree.recovery_expire_days {
            expire_recovery_refs(
                snapshot
                    .rows
                    .iter()
                    .map(|row| (row.path.as_str(), row.last_owner_session_id.as_deref())),
                days,
                now_ms,
                &mut report,
            );
        }
        // last, so a long delete never delays reclaiming trees. extra roots
        // come from retirement receipts already loaded for this snapshot.
        report.drain_roots.clone_from(&extra_roots);
        empty_trash_scoped(&mut report, idle, &extra_roots, drain);
    } else if maintenance {
        // the dry run lists the expired entries the apply drain deletes.
        plan_expired_retirements(&mut report, idle, &extra_roots);
    }
    Ok(report)
}

pub fn on_task_closed(task_id: &str, cwd: &Path) -> Result<Vec<ReleaseReport>> {
    let Some(service) = open_for_path(cwd)? else {
        return Ok(Vec::new());
    };
    let mut reports = Vec::new();
    for managed in service.list_managed()? {
        if managed.task_id.as_deref() != Some(task_id) {
            continue;
        }
        if managed.lifecycle != ManagedLifecycle::Active {
            continue;
        }
        let path = PathBuf::from(&managed.canonical_path);
        let report = release_unattached(&service, &managed, "task-closed", &path, false)?;
        if report.action == ReleaseAction::Kept {
            record_release(&report, task_id, "task closed");
        } else {
            log_release(&report, task_id, "task closed");
        }
        reports.push(report);
    }
    Ok(reports)
}

pub(crate) struct ArchiveReleaseEvidence {
    live: LiveSessions,
    observation: ReleaseObservation,
    resume_marker: Option<ResumeMarkerRead>,
}

pub(crate) fn prepare_archive_release(
    service: &GitOperations,
    managed: &ManagedWorktree,
) -> Result<ArchiveReleaseEvidence> {
    let path = Path::new(&managed.canonical_path);
    let live = LiveSessions::load()?;
    live.prepare_holders(path, Some(managed))?;
    let observation = ReleaseObservation::read(service, path)?;
    // the retirement marker can block on a stalled volume, so an interrupted
    // record reads it here, before the lock the release takes below.
    let resume_marker = (managed.lifecycle != ManagedLifecycle::Active)
        .then(|| pre_read_resume_marker(managed))
        .flatten();
    Ok(ArchiveReleaseEvidence {
        live,
        observation,
        resume_marker,
    })
}

pub(crate) fn archive_release_locked(
    service: &GitOperations,
    managed: &ManagedWorktree,
    evidence: &ArchiveReleaseEvidence,
) -> Result<ReleaseReport> {
    let path = Path::new(&managed.canonical_path);
    if !evidence.observation.unchanged(service, path)? {
        return Ok(kept_report(
            path,
            Some(managed),
            "worktree changed while checking archive evidence",
        ));
    }
    release_unattached_observed(
        service,
        managed,
        "archive",
        path,
        true,
        &evidence.live,
        ReleaseAuthority {
            owner: None,
            keep_branch: true,
            ..Default::default()
        },
        &evidence.observation,
        evidence.resume_marker.as_ref(),
        None,
    )
}

// deployed daemons coexist with already-running wrappers. older cleanup
// cannot understand the qualified claim, so it must not own this root when
// that claim is published. enumerate read-only and probe only relevant rows.
pub(crate) fn ensure_adoption_cleanup_supported(managed: &ManagedWorktree) -> Result<()> {
    let root = fs::canonicalize(&managed.canonical_path)?;
    let records = session::list_stored_live_records(session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: true,
    })?;
    for record in records {
        let attached = managed.creator_session.as_deref() == Some(record.id.as_str())
            || managed.attached_sessions.iter().any(|owner| {
                owner == &record.id || owner.split_once('@').is_some_and(|(id, _)| id == record.id)
            });
        let in_root = fs::canonicalize(&record.cwd).is_ok_and(|cwd| cwd.starts_with(&root));
        if (attached || in_root)
            && session::is_record_live_fresh(&record)
            && record.wrapper_protocol_version.is_none_or(|version| {
                !(session::WRAPPER_PROTOCOL_ADOPTED_OWNERS..=session::WRAPPER_PROTOCOL_CURRENT)
                    .contains(&version)
            })
        {
            bail!(
                "worktree adoption refused: live wrapper {} uses cleanup without qualified owner support; preserve it until it is relaunched with the current binary",
                record.id
            );
        }
    }
    Ok(())
}

fn release_unattached(
    service: &GitOperations,
    managed: &ManagedWorktree,
    session_id: &str,
    cwd: &Path,
    force_preserve: bool,
) -> Result<ReleaseReport> {
    let live = LiveSessions::load()?;
    let remotes = drift::RemoteRefs::default();
    release_unattached_with_live(
        service,
        managed,
        session_id,
        cwd,
        force_preserve,
        ReleaseEvidence {
            live: &live,
            remotes: &remotes,
        },
        ReleaseAuthority {
            clean_only: Config::load()?.worktree.dirty_idle.is_none(),
            ..Default::default()
        },
    )
}

#[derive(Clone, Copy, Default)]
struct ReleaseAuthority<'a> {
    owner: Option<&'a str>,
    keep_branch: bool,
    idle_expired: bool,
    clean_only: bool,
}

#[derive(Clone, Copy)]
struct ReleaseEvidence<'a> {
    live: &'a LiveSessions,
    remotes: &'a drift::RemoteRefs,
}

fn release_unattached_with_live(
    service: &GitOperations,
    managed: &ManagedWorktree,
    session_id: &str,
    cwd: &Path,
    force_preserve: bool,
    evidence: ReleaseEvidence<'_>,
    authority: ReleaseAuthority<'_>,
) -> Result<ReleaseReport> {
    let ReleaseEvidence { live, remotes } = evidence;
    live.prepare_holders(cwd, Some(managed))?;
    let observation = ReleaseObservation::read_with(service, cwd, remotes)?;
    if observation.source.managed.as_ref() != Some(managed) {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "worktree changed while checking release evidence",
        ));
    }
    // the retirement marker can block on a stalled volume, so an interrupted
    // record reads it before the lock; the resume revalidates under the lock.
    let resume_marker = (managed.lifecycle != ManagedLifecycle::Active)
        .then(|| pre_read_resume_marker(managed))
        .flatten();
    let lock = service.lock()?;
    if !observation.identity_unchanged(service, cwd)? {
        return Ok(kept_report(
            cwd,
            Some(managed),
            "worktree changed while checking release evidence",
        ));
    }
    release_unattached_observed(
        service,
        managed,
        session_id,
        cwd,
        force_preserve,
        live,
        authority,
        &observation,
        resume_marker.as_ref(),
        Some(lock),
    )
}

/// the caller holds the repository lock and prepared `live` outside it. the
/// retirement marker also arrives pre-read outside the lock (`None` when the
/// row looked active before locking); a resume without its pre-read keeps the
/// tree as changed. dirt and untracked files come from the observation, so the
/// lock covers no whole-tree scan. a caller that owns its guard passes it as
/// `lock` and the retirement releases it for the moved tree's scan; a caller
/// whose lock sits further up passes `None` and keeps it throughout.
#[allow(clippy::too_many_arguments)]
fn release_unattached_observed(
    service: &GitOperations,
    managed: &ManagedWorktree,
    session_id: &str,
    cwd: &Path,
    force_preserve: bool,
    live: &LiveSessions,
    authority: ReleaseAuthority<'_>,
    observation: &ReleaseObservation,
    resume_marker: Option<&ResumeMarkerRead>,
    lock: Option<RepoLock>,
) -> Result<ReleaseReport> {
    let interrupted = authority.idle_expired && interrupted_creation(managed);
    if managed.lifecycle != ManagedLifecycle::Active && !interrupted {
        if let Some(resumed) = resume_archive_pending_locked(
            service,
            managed,
            session_id,
            live,
            authority.owner,
            authority.keep_branch,
            Some(observation),
            resume_marker,
        ) {
            return Ok(resumed);
        }
        return Ok(kept_report(
            cwd,
            Some(managed),
            "registry lifecycle does not authorize release",
        ));
    }
    let ReleaseAuthority {
        owner: explicit_owner,
        keep_branch,
        idle_expired,
        clean_only,
    } = authority;
    let dirty = observation.dirty();
    let unpublished = observation.unpublished;
    if clean_only && !observation.clean_for_automatic_release() {
        return Ok(kept_report(cwd, Some(managed), "local work remains"));
    }
    // retirement pins the index as well when the owner releases it or the sweep expires the claim.
    let archive_on_request = (explicit_owner.is_some() || idle_expired) && (dirty || unpublished);
    let live = live.reloaded()?;
    match release_hold_with_idle(
        cwd,
        Some(managed),
        &live,
        &ProcessPins::load(),
        explicit_owner,
        idle_expired,
    )? {
        Hold::Held(detail) => {
            if detail == OWN_PROCESSES_HOLD {
                schedule_exit_release(service, managed, explicit_owner)?;
            }
            return Ok(kept_report(cwd, Some(managed), &detail));
        }
        Hold::Free => {}
    }
    let retains_files = observation.retains_files(cwd)?;
    let mut preserved_refs = Vec::new();
    if dirty || unpublished || force_preserve {
        // The ref this actually writes. Naming any other one in the report is
        // worse than saying nothing: the snapshot exists to be found again.
        let refname = format!("refs/recovery/worktrees/{}", managed.managed_worktree_id);
        phase("snapshotting worktree changes");
        let snapshot_ref = match recovery::preserve_tracked_worktree(
            &managed.canonical_path,
            &format!("worktrees/{}", managed.managed_worktree_id),
            "managed worktree release",
        ) {
            PreserveOutcome::Preserved { refname, .. } => Some(refname),
            PreserveOutcome::Clean => None,
            PreserveOutcome::Error { error } => {
                return Ok(ReleaseReport {
                    path: managed.canonical_path.clone(),
                    worktree_id: Some(managed.managed_worktree_id.clone()),
                    action: ReleaseAction::Kept,
                    detail: format!("preserve failed: {error}"),
                });
            }
        };
        // a clean unpublished tree has no dirt snapshot. pin its HEAD before
        // returning Preserved, and report the recovery ref actually written.
        let recorded_ref = match snapshot_ref {
            Some(snapshot) => Some(snapshot),
            None if unpublished => {
                let head_ref = format!("{refname}-head");
                if let Err(error) = pin_head(cwd, &head_ref) {
                    return Ok(ReleaseReport {
                        path: managed.canonical_path.clone(),
                        worktree_id: Some(managed.managed_worktree_id.clone()),
                        action: ReleaseAction::Kept,
                        detail: format!("could not pin HEAD to {head_ref}: {error:#}"),
                    });
                }
                Some(head_ref)
            }
            None => None,
        };
        preserved_refs.extend(recorded_ref.clone());
        // the snapshot holds working bytes only; archiving drops the index, so
        // staged state keeps the tree attached until someone releases it.
        let keep_staged = dirty && !archive_on_request && worktree_has_staged_changes(cwd);
        if keep_staged
            || ((dirty || unpublished) && !force_preserve && !retains_files && !archive_on_request)
        {
            let Some(recorded_ref) = recorded_ref else {
                return Ok(ReleaseReport {
                    path: managed.canonical_path.clone(),
                    worktree_id: Some(managed.managed_worktree_id.clone()),
                    action: ReleaseAction::Kept,
                    detail: "worktree changed during preservation; tree kept".into(),
                });
            };
            let report = ReleaseReport {
                path: managed.canonical_path.clone(),
                worktree_id: Some(managed.managed_worktree_id.clone()),
                action: ReleaseAction::Preserved,
                detail: format!("snapshotted to {recorded_ref}; tree kept until sweep"),
            };
            log_release(
                &report,
                session_id,
                "dirty/unpublished past grace, snapshotted",
            );
            return Ok(report);
        }
    }
    if !idle_expired {
        unlock_if_ours(cwd, session_id, &live).ok();
    }
    // a tree that became dirty since the observation moves with its edit and
    // keeps its archive window (finish_retirement); only a human lock stops it.
    if !force_preserve && !retains_files && human_lock(cwd)? {
        return Ok(ReleaseReport {
            path: managed.canonical_path.clone(),
            worktree_id: Some(managed.managed_worktree_id.clone()),
            action: ReleaseAction::Kept,
            detail: "worktree became locked after the removal decision".into(),
        });
    }
    let repo = git_common_dir(cwd)
        .and_then(|common| primary_checkout(&common))
        .context("find primary checkout before moving worktree")?;
    if clean_only
        && (observation.source.head != ReleaseSource::read_git(cwd, &["rev-parse", "HEAD"])?
            || !ReleaseSource::read_status(cwd)?.is_empty())
    {
        return Ok(kept_report(cwd, Some(managed), "local work remains"));
    }
    // retire source atomically before discarding regenerable ignored output.
    // the sweep expires the recovery files later.
    let archive_files = retains_files || dirty || unpublished;
    let mut retired = managed.clone();
    retired.safety_refs.extend(preserved_refs);
    let destination = if interrupted {
        begin_retirement_locked(service, &retired, true)
            .and_then(|moved| finish_retirement(service, moved, false, lock))
    } else {
        retire_worktree_observed(
            service,
            &retired,
            archive_files,
            !dirty && !unpublished,
            lock,
        )
    };
    let destination = match destination {
        Ok(destination) => destination,
        Err(error) => {
            return Ok(ReleaseReport {
                path: managed.canonical_path.clone(),
                worktree_id: Some(managed.managed_worktree_id.clone()),
                action: ReleaseAction::Kept,
                detail: format!("git worktree remove failed: {error:#}"),
            });
        }
    };
    // The registered path is gone, so prune drops the registration.
    phase("pruning retired worktree registration");
    let _ = git(&repo, &["worktree", "prune"]);
    if !keep_branch && !interrupted && !managed.branch.is_empty() && managed.branch != "HEAD" {
        phase("deleting the retired merged branch");
        let _ = git(&repo, &["branch", "-d", &managed.branch]);
    }
    crate::worktrees::invalidate_worktree_list_cache(&repo);
    Ok(ReleaseReport {
        path: managed.canonical_path.clone(),
        worktree_id: Some(managed.managed_worktree_id.clone()),
        action: ReleaseAction::Removed,
        detail: retired_detail(service, &managed.managed_worktree_id, &destination),
    })
}

// a creator owns its tree even when its cwd, lock and attachment are elsewhere.
// after an interrupted helper exits, its unfinished tree belongs to its current
// live parent for the exit grace, unless that parent is a plain shell: a shell
// is a terminal that launched something, never a session that resumes a
// helper's work, so it holds nothing it did not create itself.
fn creator_dependency_holder(
    managed: &ManagedWorktree,
    live: &LiveSessions,
    caller: Option<&str>,
    now: u64,
) -> Result<Option<(String, String)>> {
    let Some(creator) = managed.creator_session.as_deref() else {
        return Ok(None);
    };
    if matches!(
        live.holder_state(creator)?,
        HolderState::Live | HolderState::WaitingForPeer
    ) {
        return Ok((!same_session(creator, caller)).then(|| {
            (
                creator.to_string(),
                format!("created by live or recently seen session {creator}"),
            )
        }));
    }
    let Ok(record) = session::load_record(creator) else {
        return Ok(None);
    };
    let engine = crate::config_engine::current_runtime_global_snapshot()?;
    let grace = engine
        .engine
        .as_ref()
        .and_then(|engine| engine.value.worktree.creator_exit_grace_secs)
        .unwrap_or(0);
    if record.finished_at_ms.is_some()
        || record
            .exited_at_ms
            .is_some_and(|at| now.saturating_sub(at) >= u64::from(grace) * 1000)
    {
        return Ok(None);
    }
    let Some(parent) = record.parent_id.as_deref() else {
        return Ok(None);
    };
    if same_session(parent, caller) || parent == creator {
        return Ok(None);
    }
    if session::load_record(parent).is_ok_and(|parent| !parent.harness.has_conversation_turns()) {
        return Ok(None);
    }
    if matches!(
        live.holder_state(parent)?,
        HolderState::Live | HolderState::WaitingForPeer
    ) {
        return Ok(Some((
            parent.to_string(),
            format!("unfinished creator {creator}; current parent {parent} still owns this tree"),
        )));
    }
    Ok(None)
}

/// Release a registered worktree tm did not create. Same proof as the managed
/// path (no live session, no lock, clean and published, or a snapshot first),
/// reached both by the daemon's strict unmanaged sweep (`apply_unmanaged`
/// false, the long grace) and by an explicit `prune --all`.
///
/// [`release_hold`] decides use under the lock, as for every release. No
/// managed record is written: adopting the tree would rewrite
/// history about who created it, and the removal needs no record.
fn release_unmanaged(path: &Path, session_id: &str, force_preserve: bool) -> Result<ReleaseReport> {
    let service = open_for_path(path)?.context("worktree repository is unavailable")?;
    let live = LiveSessions::load()?;
    live.prepare_holders(path, None)?;
    if let Hold::Held(detail) = release_hold(path, None, &live, &ProcessPins::load(), None)? {
        return Ok(kept_report(path, None, &format!("unmanaged; {detail}")));
    }
    let _execution_lock = crate::execution_target::finish_removed_tree(path, Some(session_id))?;
    let observation = ReleaseObservation::read(&service, path)?;
    let lock = service.lock()?;
    if !observation.identity_unchanged(&service, path)? {
        return Ok(kept_report(
            path,
            observation.source.managed.as_ref(),
            "worktree changed while checking release evidence",
        ));
    }
    // adoption may have registered this root after the caller's inventory read.
    // the record was unmanaged before the lock, so no marker was pre-read: a
    // freshly adopted interrupted retirement keeps the tree as changed and
    // resumes on the next pass. a pending receipt a new incarnation superseded
    // owns its trash entry only, so the live tree stays on the unmanaged path.
    let live_git_dir = String::from_utf8_lossy(&observation.source.git_dir);
    let live_git_dir = Path::new(live_git_dir.trim());
    if let Some(managed) = service
        .find_managed_by_path(path)?
        .filter(|managed| !GitOperations::receipt_retired(managed, live_git_dir))
    {
        return release_unattached_observed(
            &service,
            &managed,
            session_id,
            path,
            force_preserve,
            &live,
            ReleaseAuthority::default(),
            &observation,
            None,
            Some(lock),
        );
    }
    release_unmanaged_locked(
        path,
        session_id,
        force_preserve,
        &live,
        &observation,
        Some(lock),
    )
}

// sweep callers already hold the same repository lock as adoption.
fn release_unmanaged_locked(
    path: &Path,
    session_id: &str,
    force_preserve: bool,
    live: &LiveSessions,
    observation: &ReleaseObservation,
    lock: Option<RepoLock>,
) -> Result<ReleaseReport> {
    let display = path.to_string_lossy().into_owned();
    let live = live.reloaded()?;
    match release_hold(path, None, &live, &ProcessPins::load(), None)? {
        Hold::Held(detail) => return Ok(kept_report(path, None, &format!("unmanaged; {detail}"))),
        Hold::Free => {}
    }
    let retains_files = observation.retains_files(path)?;
    let dirty = observation.dirty();
    let unpublished = observation.unpublished;
    let mut preserved_refs = Vec::new();
    if dirty || unpublished || force_preserve {
        let name = format!("worktrees/unmanaged-{}", unmanaged_slug(path));
        let refname = format!("refs/recovery/{name}");
        let snapshot_ref = match recovery::preserve_tracked_worktree(
            &display,
            &name,
            "unmanaged worktree release",
        ) {
            PreserveOutcome::Preserved { refname, .. } => Some(refname),
            PreserveOutcome::Clean => None,
            PreserveOutcome::Error { error } => {
                return Ok(ReleaseReport {
                    path: display,
                    worktree_id: None,
                    action: ReleaseAction::Kept,
                    detail: format!("preserve failed: {error}"),
                });
            }
        };
        // a clean tree with unpublished commits has nothing to snapshot, so
        // its HEAD is pinned instead; the report names the ref actually written
        let recorded_ref = match snapshot_ref {
            Some(snapshot) => snapshot,
            None if unpublished => {
                let head_ref = format!("{refname}-head");
                if let Err(error) = pin_head(path, &head_ref) {
                    return Ok(ReleaseReport {
                        path: display,
                        worktree_id: None,
                        action: ReleaseAction::Kept,
                        detail: format!("unmanaged; could not pin HEAD to {head_ref}: {error:#}"),
                    });
                }
                head_ref
            }
            None => String::new(),
        };
        if !recorded_ref.is_empty() {
            preserved_refs.push(recorded_ref.clone());
        }
        // the snapshot holds working bytes only; archiving drops the index.
        let keep_staged = dirty && worktree_has_staged_changes(path);
        if keep_staged || ((dirty || unpublished) && !force_preserve && !retains_files) {
            let report = ReleaseReport {
                path: display,
                worktree_id: None,
                action: ReleaseAction::Preserved,
                detail: format!("unmanaged; snapshotted to {recorded_ref}; tree kept until sweep"),
            };
            log_release(
                &report,
                session_id,
                "unmanaged dirty/unpublished past grace, snapshotted",
            );
            return Ok(report);
        }
    }
    unlock_if_ours(path, session_id, &live).ok();
    // Read before removal: afterwards there is no tree to ask.
    let branch = current_branch(path).filter(|name| !name.is_empty());
    if !force_preserve && !retains_files {
        // the rename below checks nothing. a tree that became dirty since the
        // observation moves with its edit and keeps its archive window
        // (finish_retirement), so only a human lock is checked here.
        if human_lock(path)? {
            return Ok(ReleaseReport {
                path: display,
                worktree_id: None,
                action: ReleaseAction::Kept,
                detail: "unmanaged; git worktree remove failed: worktree is locked".into(),
            });
        }
    }
    let repo = git_common_dir(path)
        .and_then(|common| primary_checkout(&common))
        .context("find primary checkout before moving worktree")?;
    // the sweep deletes the trash entry later
    let service = open_for_path(path)?.context("worktree repository is unavailable")?;
    // a retired receipt never governs the live tree. an archived one already
    // resolves to a fresh source below, while a pending one a new incarnation
    // superseded retires under its own synthesized source, leaving the old
    // receipt and its entry for the trash drain.
    let mut managed = match service.superseding_release_source(path)? {
        Some(superseding) => superseding,
        None => service.existing_worktree_source(path)?,
    };
    managed.safety_refs.extend(preserved_refs);
    let archive_files = retains_files || dirty || unpublished;
    // one identity derivation, retired directly. the tail holds the
    // repository lock and fenced the live tree above, so re-deriving inside
    // the observed retire adds no safety: worse, a second synthesis mints a
    // different random id whenever the deterministic record file already
    // exists, refusing a removal that was already decided.
    let retired = begin_retirement_locked(&service, &managed, archive_files)
        .and_then(|moved| finish_retirement(&service, moved, false, lock));
    let destination = match retired {
        Ok(destination) => destination,
        Err(error) => {
            return Ok(ReleaseReport {
                path: display,
                worktree_id: None,
                action: ReleaseAction::Kept,
                detail: format!("unmanaged; git worktree remove failed: {error:#}"),
            });
        }
    };
    let _ = git(&repo, &["worktree", "prune"]);
    if let Some(branch) = branch {
        let _ = git(&repo, &["branch", "-d", &branch]);
    }
    crate::worktrees::invalidate_worktree_list_cache(&repo);
    let removed = ReleaseReport {
        path: display,
        worktree_id: None,
        action: ReleaseAction::Removed,
        detail: format!(
            "unmanaged; {}",
            retired_detail(&service, &managed.managed_worktree_id, &destination)
        ),
    };
    log_release(&removed, session_id, "unmanaged worktree release");
    Ok(removed)
}

/// Directory names are user input; refnames are not. Keep what git allows and
/// flatten the rest, so the snapshot ref always writes.
fn unmanaged_slug(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("tree");
    let mut slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    while slug.contains("..") {
        slug = slug.replace("..", "-");
    }
    let slug = slug.trim_matches(['-', '.']);
    if slug.is_empty() {
        "tree".to_string()
    } else {
        slug.to_string()
    }
}

/// Pin HEAD under `refs/recovery/` before removing a tree whose commits no
/// remote holds and whose working tree wrote no snapshot. The dirt snapshot's
/// commit has `-p HEAD`, so a dirty tree already pins its chain — this is for
/// the clean tree that wrote no ref. A detached HEAD has no branch to survive
/// on; without this its commits dangle and gc takes them.
fn pin_head(path: &Path, refname: &str) -> Result<()> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(path)
        .args(["rev-parse", "HEAD"])
        .output()
        .context("git rev-parse HEAD")?;
    if !output.status.success() {
        bail!(
            "git rev-parse HEAD failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.is_empty() {
        bail!("git resolved HEAD to an empty id");
    }
    git(path, &["update-ref", refname, &sha])
}

fn current_branch(path: &Path) -> Option<String> {
    Command::new("git")
        .args(["-C"])
        .arg(path)
        .args(["branch", "--show-current"])
        .output()
        .ok()
        .and_then(|output| {
            if output.status.success() {
                Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
            } else {
                None
            }
        })
}

fn dir_mtime_ms(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_millis() as u64)
}

/// one lazy file-holder snapshot includes open files and cwd records. inspection
/// failures conservatively hold every tree, with the failure in the report.
/// macos runs the entitled /usr/sbin/lsof, which alone can describe files in
/// sip data vaults and across uids that public libproc withholds with eperm.
struct ProcessPins {
    declared: OnceLock<std::result::Result<Vec<PathBuf>, String>>,
    snapshot: OnceLock<std::result::Result<ProcessSnapshot, String>>,
    paths: Mutex<std::collections::HashMap<PathBuf, std::result::Result<Vec<ProcessPin>, String>>>,
}

#[derive(Clone)]
struct ProcessSnapshot {
    pins: Vec<ProcessPin>,
    inaccessible_mounts: Vec<PathBuf>,
}

impl ProcessSnapshot {
    fn paths_for(&self, path: &Path) -> std::result::Result<Vec<ProcessPin>, String> {
        if let Some(mount) = self
            .inaccessible_mounts
            .iter()
            .find(|mount| path.starts_with(mount) || mount.starts_with(path))
        {
            return Err(format!("lsof could not inspect mount {}", mount.display()));
        }
        Ok(self
            .pins
            .iter()
            .filter(|pin| pin.path.starts_with(path))
            .cloned()
            .collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcessPin {
    pid: String,
    command: String,
    path: PathBuf,
}

/// serialize holder snapshots so concurrent removals do not contend on kernel
/// file tables. a failed scan retains the tree and reports the error.
static PROCESS_SCAN_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl ProcessPins {
    fn load() -> Self {
        Self {
            // unit tests have no task authority to ask
            declared: if cfg!(test) {
                OnceLock::from(Ok(Vec::new()))
            } else {
                OnceLock::new()
            },
            snapshot: OnceLock::new(),
            paths: Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn scan() -> std::result::Result<ProcessSnapshot, String> {
        phase("waiting for process inspection");
        let _gate = PROCESS_SCAN_GATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        #[cfg(target_os = "macos")]
        let program = Path::new("/usr/sbin/lsof");
        #[cfg(not(target_os = "macos"))]
        let program = Path::new("lsof");
        phase("inspecting process files and cwd (5s deadline)");
        // a loaded host can stall the host-wide scan past the first deadline
        // (t-mvhsomeo-x390). a timeout says nothing about holders, so rerun it
        // once with a longer deadline; any other failure still holds the tree.
        let mut snapshot = match Self::scan_with(program, Duration::from_secs(5)) {
            Err(error) if error.contains("timed out") => {
                phase("process inspection timed out; retrying (30s deadline)");
                Self::scan_with(program, Duration::from_secs(30))?
            }
            result => result?,
        };
        if !snapshot.pins.iter().any(|pin| pin.command == "git") {
            return Ok(snapshot);
        }
        let owners: Vec<u32> = [
            Some(std::process::id()),
            crate::serve::ServeInfo::load()
                .ok()
                .and_then(|info| info.verified_pid()),
        ]
        .into_iter()
        .flatten()
        .collect();
        let parents = process_parents()?;
        snapshot.pins = without_own_git_readers(snapshot.pins, &parents, &owners);
        Ok(snapshot)
    }

    fn scan_with(program: &Path, budget: Duration) -> std::result::Result<ProcessSnapshot, String> {
        Self::scan_with_runner(program, budget, Self::scan_files)
    }

    fn scan_with_runner(
        program: &Path,
        budget: Duration,
        runner: impl Fn(&Path, &[&str], Instant) -> std::result::Result<ProcessSnapshot, String> + Sync,
    ) -> std::result::Result<ProcessSnapshot, String> {
        #[cfg(target_os = "macos")]
        {
            // -X bypasses vm traversal and cwd inspection; the other scan
            // selects only cwd, thread cwd and mappings. run the disjoint
            // inspections together under the same deadline, rather than one
            // unrestricted walk through all host process resources.
            let deadline = Instant::now() + budget;
            let (files, special) = std::thread::scope(|scope| {
                let files = scope.spawn(|| runner(program, &["-X"], deadline));
                let special = runner(program, &["-d", "cwd,twd,txt"], deadline);
                (files.join(), special)
            });
            let mut snapshot =
                files.map_err(|_| "file holder inspection panicked".to_string())??;
            let special = special?;
            snapshot.pins.extend(special.pins);
            snapshot
                .inaccessible_mounts
                .extend(special.inaccessible_mounts);
            let mut seen = std::collections::HashSet::new();
            snapshot
                .pins
                .retain(|pin| seen.insert((pin.pid.clone(), pin.path.clone())));
            Ok(snapshot)
        }
        #[cfg(not(target_os = "macos"))]
        {
            // on linux -X skips tcp/udp inspection but retains cwd and mappings.
            // lsof lists every renamed thread as its own process with every
            // mapping, which made the walk 45-60s on a Linux builder (12k threads,
            // load 60+) and outlasted both deadlines (t-mw53opgv-1vrb0). -K i
            // reports each process once; threads that unshared their cwd or fd
            // table are read from /proc below, which takes under 1s.
            let deadline = Instant::now() + budget;
            let mut snapshot = runner(program, &["-X", "-K", "i"], deadline)?;
            snapshot.pins.extend(thread_only_pins(deadline)?);
            Ok(snapshot)
        }
    }

    fn scan_files(
        program: &Path,
        selection: &[&str],
        deadline: Instant,
    ) -> std::result::Result<ProcessSnapshot, String> {
        let mut cmd = Command::new(program);
        // numeric uids avoid directory-service lookups. our own process-group
        // deadline replaces lsof's forked stat-timeout helpers (-O).
        cmd.args(["-Fpcn", "-n", "-P", "-l", "-O", "-p"])
            .arg(format!("^{}", std::process::id()))
            .args(selection);
        cmd.current_dir("/");
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| "process inspection timed out".to_string())?;
        Self::inspect_output(
            crate::session_resources::run_command_with_timeout(cmd, remaining)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::TimedOut, error)),
        )
    }

    fn inspect_output(
        output: std::io::Result<std::process::Output>,
    ) -> std::result::Result<ProcessSnapshot, String> {
        let output = output.map_err(|error| format!("could not run lsof: {error}"))?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        // mount warnings leave only those paths uncertain. unknown diagnostics
        // and unsuccessful scans still hold every tree.
        let mut inaccessible_mounts = Vec::new();
        let known_warnings = stderr.lines().all(|line| {
            if line.trim() == "Output information may be incomplete." {
                return !inaccessible_mounts.is_empty();
            }
            let Some((filesystem, mount)) = line
                .strip_prefix("lsof: WARNING: can't stat() ")
                .and_then(|warning| warning.split_once(" file system "))
            else {
                return false;
            };
            let mount = Path::new(mount);
            if filesystem.is_empty()
                || !mount.is_absolute()
                || mount
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
            {
                return false;
            }
            inaccessible_mounts
                .push(fs::canonicalize(mount).unwrap_or_else(|_| mount.to_path_buf()));
            true
        });
        if !output.status.success() || !known_warnings {
            return Err(format!(
                "lsof status {}; stderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(ProcessSnapshot {
            pins: parse_lsof_paths(&String::from_utf8_lossy(&output.stdout)),
            inaccessible_mounts,
        })
    }

    fn paths_for(&self, path: &Path) -> std::result::Result<Vec<ProcessPin>, String> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.paths
            .lock()
            .unwrap()
            .entry(canonical.clone())
            .or_insert_with(|| {
                self.snapshot
                    .get_or_init(Self::scan)
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|snapshot| snapshot.paths_for(&canonical))
            })
            .clone()
    }

    fn holder(&self, path: &Path) -> std::result::Result<Option<ProcessPin>, String> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(self
            .paths_for(&canonical)?
            .into_iter()
            .find(|open| open.path.starts_with(&canonical)))
    }

    /// an open task's text names one of `entries` or a path inside it: the
    /// entry stays until the task finishes or lets go. an unreadable task
    /// store retains it too.
    fn declared_detail(&self, entries: &[&Path]) -> Option<String> {
        let declared = self.declared.get_or_init(|| {
            crate::task_custody::open_task_paths().map_err(|error| format!("{error:#}"))
        });
        match declared {
            Err(error) => Some(format!("open task custody unreadable; retaining: {error}")),
            Ok(declared) => entries.iter().find_map(|entry| {
                crate::task_custody::declared_inside(declared, entry)
                    .map(|named| format!("an open task declares {}", named.display()))
            }),
        }
    }

    fn hold_detail(&self, path: &Path) -> Option<String> {
        self.hold_detail_for(path, None)
    }

    fn hold_detail_for(&self, path: &Path, caller: Option<&str>) -> Option<String> {
        match self.release_pins(path) {
            Ok(pins) if pins.is_empty() => None,
            Ok(pins) => Some(Self::foreign_pin(&pins, caller).map_or_else(
                || OWN_PROCESSES_HOLD.into(),
                |open| {
                    format!(
                        "process PID {} ({}) holds files or cwd at {}",
                        open.pid,
                        open.command,
                        open.path.display()
                    )
                },
            )),
            Err(error) => Some(format!(
                "process inspection failed; retaining tree: {error}"
            )),
        }
    }

    /// Like [`Self::holder`], except a launcher's own hydration staging
    /// directory does not keep a completed tree. `pins` stays on `holder`,
    /// so a planned tree still refuses removal while creation is copying.
    fn release_pins(&self, path: &Path) -> std::result::Result<Vec<ProcessPin>, String> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let pins = self.paths_for(&canonical)?;
        let mut ownership = None;
        Ok(pins
            .into_iter()
            .filter(|open| {
                open.path.starts_with(&canonical)
                    && !launcher_hydration_handle(open, &canonical, &mut ownership)
            })
            .collect())
    }

    fn pins(&self, path: &Path) -> bool {
        !matches!(self.holder(path), Ok(None))
    }

    fn foreign_pin<'a>(pins: &'a [ProcessPin], caller: Option<&str>) -> Option<&'a ProcessPin> {
        let Some(session) = caller.filter(|id| !id.contains('@')) else {
            return pins.first();
        };
        let Ok(record) = session::load_record_readonly(session) else {
            return pins.first();
        };
        if !session::is_record_live_fresh(&record) {
            return pins.first();
        }
        let Ok(parents) = process_parents() else {
            return pins.first();
        };
        let roots = [record.pid, record.wrapper_pid.unwrap_or(record.pid)];
        // a keepalive like caffeinate can outlive or detach from the harness; its env still names the session.
        pins.iter().find(|pin| {
            !pin.pid.parse().is_ok_and(|pid| {
                (parents.contains_key(&pid) && pins_descend_from(&[pid], &parents, &roots))
                    || crate::process_env::process_is_owned_by_session(pid, session)
            })
        })
    }
}

/// A `tm` / `tm-agent` pin on a hydration staging directory is this
/// launcher's own handle, left after the copy. It does not mean someone is
/// using the tree. The process that holds the tree's setup lock is still
/// copying (`worktree add` does that inline, `_setup` does it in the
/// background); that pin keeps the tree. argv is not ownership.
fn launcher_hydration_handle(
    pin: &ProcessPin,
    tree: &Path,
    ownership: &mut Option<crate::git_operations::SetupLockState>,
) -> bool {
    if !matches!(pin.command.as_str(), "tm" | "tm-agent" | "team-machine") {
        return false;
    }
    if !crate::worktree_hydrate::path_is_hydration_staging(&pin.path) {
        return false;
    }
    let ownership = ownership.get_or_insert_with(|| crate::git_operations::setup_lock_state(tree));
    match *ownership {
        crate::git_operations::SetupLockState::Free => true,
        crate::git_operations::SetupLockState::Unknown
        | crate::git_operations::SetupLockState::Held { pid: None } => false,
        crate::git_operations::SetupLockState::Held { pid: Some(owner) } => {
            let Ok(pid) = pin.pid.parse() else {
                return false;
            };
            !pin_is_setup_owner(pid, owner)
        }
    }
}

/// `owner` holds the setup lock. a pin of that process, or of a child when
/// the parent table is readable, is the copy still running.
fn pin_is_setup_owner(pin_pid: u32, owner: u32) -> bool {
    if pin_pid == owner {
        return true;
    }
    let Ok(parents) = process_parents() else {
        return true;
    };
    if parents.is_empty() {
        return true;
    }
    let mut pid = pin_pid;
    for _ in 0..parents.len() + 1 {
        match parents.get(&pid) {
            Some(&parent) if parent != pid && parent != 0 => {
                if parent == owner {
                    return true;
                }
                pid = parent;
            }
            _ => return false,
        }
    }
    false
}

/// Drop `git` processes this tm process or the local daemon started: the
/// daemon's status and remote scans re-enter every tree, so counting them made
/// each removal find a fresh holder (t-muzgbnd3). they are tm's own readers,
/// and a removed tree only ends their read.
fn without_own_git_readers(
    pins: Vec<ProcessPin>,
    parents: &std::collections::HashMap<u32, u32>,
    owners: &[u32],
) -> Vec<ProcessPin> {
    pins.into_iter()
        .filter(|pin| {
            pin.command != "git"
                || !pin
                    .pid
                    .parse::<u32>()
                    .ok()
                    .and_then(|pid| parents.get(&pid))
                    .is_some_and(|parent| owners.contains(parent))
        })
        .collect()
}

/// paths a non-leader thread holds that its process does not. threads
/// normally share one cwd and fd table, but unshare(CLONE_FS) and
/// unshare(CLONE_FILES) give a thread its own, and `lsof -K i` reads only the
/// leader's. unreadable entries (exited tasks, other users' processes) are
/// skipped, as lsof reports them without a path.
#[cfg(not(target_os = "macos"))]
fn thread_only_pins(deadline: Instant) -> std::result::Result<Vec<ProcessPin>, String> {
    fn links(dir: &Path) -> std::collections::HashMap<String, PathBuf> {
        let mut found = std::collections::HashMap::new();
        for name in ["cwd", "root"] {
            if let Ok(target) = fs::read_link(dir.join(name)) {
                found.insert(name.to_owned(), target);
            }
        }
        for fd in fs::read_dir(dir.join("fd")).into_iter().flatten().flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                found.insert(format!("fd/{}", fd.file_name().to_string_lossy()), target);
            }
        }
        found
    }
    let own = std::process::id().to_string();
    let mut out = Vec::new();
    let processes =
        fs::read_dir("/proc").map_err(|error| format!("could not read /proc: {error}"))?;
    for process in processes.flatten() {
        let pid = process.file_name().to_string_lossy().into_owned();
        if pid == own || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if Instant::now() > deadline {
            return Err("process inspection timed out".to_string());
        }
        let Ok(tasks) = fs::read_dir(process.path().join("task")) else {
            continue;
        };
        let held = links(&process.path());
        let command = fs::read_to_string(process.path().join("comm"))
            .unwrap_or_default()
            .trim_end()
            .to_owned();
        if command == "watchman" || command == "mutagen" {
            continue;
        }
        for task in tasks
            .flatten()
            .filter(|task| task.file_name() != pid.as_str())
        {
            for (name, path) in links(&task.path()) {
                if held.get(&name) == Some(&path)
                    || !path.starts_with("/")
                    || path.starts_with("/dev/")
                {
                    continue;
                }
                out.push(ProcessPin {
                    pid: pid.clone(),
                    command: command.clone(),
                    path: fs::canonicalize(&path).unwrap_or(path),
                });
            }
        }
    }
    Ok(out)
}

fn process_parents() -> std::result::Result<std::collections::HashMap<u32, u32>, String> {
    let mut cmd = Command::new("ps");
    cmd.args(["-eo", "pid=,ppid="])
        .current_dir("/")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = crate::session_resources::run_command_with_timeout(cmd, Duration::from_secs(5))
        .map_err(|error| format!("process ancestry inspection failed: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "process ancestry inspection failed: {}",
            output.status
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect())
}

/// Whether every holder is one of `roots` or descends from one.
fn pins_descend_from(
    holders: &[u32],
    parents: &std::collections::HashMap<u32, u32>,
    roots: &[u32],
) -> bool {
    !holders.is_empty()
        && !roots.is_empty()
        && holders.iter().all(|&holder| {
            let mut pid = holder;
            // a pid table is a forest; the bound only guards a corrupt read.
            for _ in 0..parents.len() + 1 {
                if roots.contains(&pid) {
                    return true;
                }
                match parents.get(&pid) {
                    Some(&parent) if parent != pid && parent != 0 => pid = parent,
                    _ => return false,
                }
            }
            false
        })
}

/// keep every holder of each path once, excluding this process and shared watchers:
/// telling the caller's own processes apart needs all of them. each name is
/// canonicalized once, so repeated fds do not multiply filesystem work.
/// every `n` line counts, whatever its `f` type: cwd, twd (per-thread cwd),
/// txt (mapped executable) and open files all pin the tree.
fn parse_lsof_paths(text: &str) -> Vec<ProcessPin> {
    let own = std::process::id().to_string();
    let mut pid = "";
    let mut command = "";
    let mut seen = std::collections::HashSet::new();
    let mut canonical: std::collections::HashMap<&str, PathBuf> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = value;
            command = "";
            continue;
        }
        if let Some(value) = line.strip_prefix('c') {
            command = value;
            continue;
        }
        let Some(name) = line.strip_prefix('n') else {
            continue;
        };
        if pid == own || command == "watchman" || command == "mutagen" {
            continue;
        }
        if !name.starts_with('/') || name.starts_with("/dev/") || !seen.insert((pid, name)) {
            continue;
        }
        let path = canonical
            .entry(name)
            .or_insert_with(|| fs::canonicalize(name).unwrap_or_else(|_| PathBuf::from(name)))
            .clone();
        out.push(ProcessPin {
            pid: pid.to_owned(),
            command: command.to_owned(),
            path,
        });
    }
    out
}

/// Entries under `~/.worktrees` no drift row covers. Report-only, always: some
/// are plain files, some standalone clones, some worktrees whose registration
/// is gone, and none of them admit the clean/published proof removal needs.
fn report_unregistered(report: &mut SweepReport, rows: &[WorktreeDrift]) {
    let mut registered = std::collections::HashSet::new();
    for row in rows {
        let path = PathBuf::from(&row.path);
        registered.insert(fs::canonicalize(&path).unwrap_or(path));
    }
    let Ok(root) = managed_worktree_root() else {
        return;
    };
    let trash = root.join(".trash");
    let entries = fs::read_dir(&root)
        .map(|entries| entries.collect::<Vec<_>>())
        .unwrap_or_default();
    let mut orphans: Vec<(String, String)> = Vec::new();
    for entry in entries.into_iter().flatten() {
        let path = entry.path();
        // background deletes waiting on the sweep, not an orphan.
        if path == trash || path == root.join(".archive") {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if registered.contains(&canonical) {
            continue;
        }
        // A live registered worktree in a project this scan did not cover is
        // not an orphan; it needs a scan that sees its project.
        let Some(detail) = classify_unregistered(&path) else {
            continue;
        };
        orphans.push((path.to_string_lossy().into_owned(), detail));
    }
    orphans.sort();
    for (path, detail) in orphans {
        report.rows.push(ReleaseReport {
            path,
            worktree_id: None,
            action: ReleaseAction::Kept,
            detail,
        });
    }
}

/// None means a registered worktree the scan missed, not an orphan.
fn classify_unregistered(path: &Path) -> Option<String> {
    let dotgit = path.join(".git");
    if dotgit.is_file() {
        let content = fs::read_to_string(&dotgit).unwrap_or_default();
        let admin = content.strip_prefix("gitdir:").map(str::trim).unwrap_or("");
        if !admin.is_empty() {
            let admin_path = PathBuf::from(admin);
            let admin_path = if admin_path.is_absolute() {
                admin_path
            } else {
                path.join(admin_path)
            };
            if admin_path.is_dir() {
                return None;
            }
            return Some(
                "worktree registration gone (admin dir missing); inspect then remove by hand"
                    .into(),
            );
        }
        return Some("unreadable .git pointer; inspect then remove by hand".into());
    }
    if dotgit.is_dir() {
        return Some("standalone clone, not a worktree; remove by hand".into());
    }
    if path.is_symlink() {
        return Some("symlink, not a worktree; remove by hand".into());
    }
    if path.is_file() {
        return Some("file, not a worktree; remove by hand".into());
    }
    if path.is_dir() {
        return Some("not a git worktree; remove by hand".into());
    }
    Some("not a worktree; remove by hand".into())
}

/// Recovery refs live in the repository, not the worktree, so this walks one
/// path per REPOSITORY. Keying on the worktree path instead did nothing useful:
/// every tree of a repo shares one ref namespace, and only the first row was
/// ever visited.
fn expire_recovery_refs<'a>(
    paths: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    days: u64,
    now_ms: u64,
    report: &mut SweepReport,
) {
    let cutoff = now_ms.saturating_sub(days.saturating_mul(24 * 60 * 60 * 1000));
    let mut seen: Vec<PathBuf> = Vec::new();
    for (path_text, owner) in paths {
        let path = Path::new(path_text);
        let Some(common) = git_common_dir(path) else {
            continue;
        };
        if seen.contains(&common) {
            continue;
        }
        seen.push(common);
        let archived_refs = match crate::git_operations::list_managed_for_repo(path) {
            Ok(managed) => managed
                .into_iter()
                // an archive's refs live as long as the archive itself.
                .filter(|managed| {
                    managed.retirement.as_ref().is_some_and(|receipt| {
                        receipt.retains_files && Path::new(&receipt.entry_path).exists()
                    })
                })
                .flat_map(|managed| {
                    let prefix = format!("refs/recovery/worktrees/{}", managed.managed_worktree_id);
                    managed
                        .safety_refs
                        .into_iter()
                        .chain([prefix.clone(), format!("{prefix}-head")])
                })
                .collect::<std::collections::HashSet<_>>(),
            Err(_) => continue,
        };
        let Ok(output) = Command::new("git")
            .args(["-C"])
            .arg(path)
            .args([
                "for-each-ref",
                "--format=%(refname)%09%(committerdate:unix)",
                "refs/recovery",
            ])
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let Some((refname, stamp)) = line.split_once('\t') else {
                continue;
            };
            if archived_refs.contains(refname) {
                continue;
            }
            let Ok(secs) = stamp.parse::<u64>() else {
                continue;
            };
            let ms = secs.saturating_mul(1000);
            if ms > cutoff {
                continue;
            }
            let _ = git(path, &["update-ref", "-d", refname]);
            let expired = ReleaseReport {
                path: path_text.to_owned(),
                worktree_id: None,
                action: ReleaseAction::Pruned,
                detail: format!("expired {refname}"),
            };
            log_release(
                &expired,
                owner.unwrap_or("sweep"),
                "recovery ref past expiry",
            );
            report.rows.push(expired);
        }
    }
}

/// The worktree to act on. `git worktree lock`/`unlock` take the worktree as an
/// argument and do not default to the current directory: without it git prints
/// its usage and exits 129, which every caller of these two discards, so no
/// managed tree was ever locked and no stale lock was ever released. Measured
/// 2026-09-15: `git worktree list --porcelain` reported 0 locked trees across 38
/// in a repo running managed workers.
fn worktree_argument(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn lock_tree(path: &Path, session_id: &str) -> Result<()> {
    // any existing lock wins, ours or a human's: re-locking would rewrite the
    // reason a person put there.
    match lock_reason(path)? {
        Some(_) => Ok(()),
        None => {
            let target = worktree_argument(path);
            git(
                path,
                &[
                    "worktree",
                    "lock",
                    "--reason",
                    &format!("{LOCK_REASON_PREFIX}{session_id}"),
                    &target,
                ],
            )
        }
    }
}

/// `live` is the caller's snapshot: its fleet view is fetched at most once, so
/// a sweep over many trees locked by ended sessions asks the fleet once, not
/// once per tree.
fn unlock_if_ours(path: &Path, session_id: &str, live: &LiveSessions) -> Result<()> {
    let Some(reason) = lock_reason(path)? else {
        return Ok(());
    };
    let Some(holder) = reason.strip_prefix(LOCK_REASON_PREFIX) else {
        return Ok(());
    };
    if holder == session_id || (session_id.contains('@') && is_caller(holder, Some(session_id))) {
        return unlock_tm_lock(path, holder, "owner released lock");
    }
    // another session's claim stays while it is live or within the peer grace.
    if matches!(
        live.holder_state(holder)?,
        HolderState::Live | HolderState::WaitingForPeer
    ) {
        return Ok(());
    }
    unlock_tm_lock(path, holder, "holder ended")
}

fn unlock_tm_lock(path: &Path, holder: &str, reason: &str) -> Result<()> {
    let target = worktree_argument(path);
    git(path, &["worktree", "unlock", &target])?;
    log_release(
        &ReleaseReport {
            path: target,
            worktree_id: None,
            action: ReleaseAction::Unlocked,
            detail: "released tm lock".into(),
        },
        holder,
        reason,
    );
    Ok(())
}

/// every lock reason in `repo`'s worktree list, keyed by the listed path.
/// one bounded git call and no filesystem access to the trees themselves, so a
/// hung volume holding some of them cannot stall the caller.
fn lock_reasons(repo: &Path) -> Result<HashMap<PathBuf, String>> {
    let output = crate::git::git_output(repo, &["worktree", "list", "--porcelain"])?;
    if !output.status.success() {
        return Ok(HashMap::new());
    }
    let mut reasons = HashMap::new();
    let mut current: Option<PathBuf> = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(rest));
        } else if let Some(current) = &current {
            if line == "locked" {
                reasons.insert(current.clone(), String::new());
            } else if let Some(rest) = line.strip_prefix("locked ") {
                reasons.insert(current.clone(), rest.to_string());
            }
        }
    }
    Ok(reasons)
}

pub fn lock_reason(path: &Path) -> Result<Option<String>> {
    let reasons = lock_reasons(path)?;
    if let Some(reason) = reasons.get(path) {
        return Ok(Some(reason.clone()));
    }
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Ok(reasons.iter().find_map(|(listed, reason)| {
        (fs::canonicalize(listed).unwrap_or_else(|_| listed.clone()) == canonical)
            .then(|| reason.clone())
    }))
}

fn human_lock(path: &Path) -> Result<bool> {
    Ok(match lock_reason(path)? {
        Some(reason) => !reason.starts_with(LOCK_REASON_PREFIX),
        None => false,
    })
}

/// the repository a retirement marker names, with the reason when it cannot be
/// opened: a bare "unavailable" hid whether git timed out, the path moved, or
/// the machine identity was missing.
fn open_retirement_repository(path: &Path) -> Result<GitOperations> {
    let machine = crate::machine::this_machine_id().context("machine identity unavailable")?;
    let project = ProjectRecord::derive(path, Some(&machine));
    if project.git_root.is_none() {
        bail!("git could not read repository {}", path.display());
    }
    GitOperations::resolve(project, &machine, "worktree-lifecycle")
        .with_context(|| format!("open registry of {}", path.display()))
}

// a marker's path can outlive its volume. resolve a missing location through
// the registered project and exact retired receipt, never the repo basename.
// returned services contain no cached authorization: callers reread the
// receipt under the repository lock before stripping or deleting anything.
fn open_retired_entry_repository(marker: &TrashMarker, entry: &Path) -> Result<GitOperations> {
    let path = Path::new(
        marker
            .repository_path
            .as_deref()
            .context("legacy trash has no repository")?,
    );
    // following links: a symlink to a deleted checkout is a missing repository
    let path_missing = match fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        _ => {
            let service = open_retirement_repository(path)?;
            let repo_mismatch = marker
                .repo_id
                .as_deref()
                .is_some_and(|expected| expected != service.repo_id());
            let record_missing = marker
                .worktree_id
                .as_deref()
                .is_some_and(|id| is_record_missing(&service, id));
            if !repo_mismatch && !record_missing {
                return Ok(service);
            }
            false
        }
    };
    let machine = crate::machine::this_machine_id().context("machine identity unavailable")?;
    let mut found: Option<GitOperations> = None;
    // the catalog supplies candidate locations only. each candidate's current
    // identity and exact ledger receipt still have to prove ownership.
    for candidate in crate::projects::configured_projects(Some(&machine)) {
        let project =
            ProjectRecord::derive_for_inventory(Path::new(&candidate.cwd), Some(&machine));
        if project.git_root.is_none() {
            continue;
        }
        let project_id = project.project_id.clone();
        let service = GitOperations::resolve(project, &machine, "worktree-lifecycle")?;
        let record = match retired_trash_registry_record(&service, marker, entry) {
            Ok(record) => record,
            Err(_) => match superseded_archived_record(&service, marker, entry) {
                Ok(Some(record)) => record,
                _ => continue,
            },
        };
        if record.project_id != project_id || record.machine_id != machine {
            continue;
        }
        if let Some(known) = &found {
            if known.store_path() != service.store_path() {
                bail!("multiple repository registries confirm this retirement; kept for repair");
            }
        } else {
            found = Some(service);
        }
    }
    if let Some(service) = found {
        return Ok(service);
    }
    if path_missing {
        Err(anyhow::Error::new(RepositoryGone(path.to_path_buf())))
    } else {
        Err(anyhow::Error::new(RegistryRecordMissing {
            repository: path.to_path_buf(),
            worktree_id: marker.worktree_id.clone(),
        }))
    }
}

/// the marker's repository is deleted and no registered project holds the
/// retirement receipt, so nothing can salvage or confirm the entry.
#[derive(Debug)]
struct RepositoryGone(PathBuf);

impl std::fmt::Display for RepositoryGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "repository {} is missing; no registered project confirms the exact retired record and receipt",
            self.0.display()
        )
    }
}

impl std::error::Error for RepositoryGone {}

/// the marker's repository still exists on disk, but the worktree record is
/// absent (or belongs to a replaced checkout) and no registered project holds
/// it; the entry never falls through to age deletion, only to the marker
/// repository's proof that its source is clean and published.
#[derive(Debug)]
struct RegistryRecordMissing {
    repository: PathBuf,
    worktree_id: Option<String>,
}

impl std::fmt::Display for RegistryRecordMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "repository {} does not hold retirement record {}; no registered project confirms custody",
            self.repository.display(),
            self.worktree_id.as_deref().unwrap_or("<unknown>")
        )
    }
}

impl std::error::Error for RegistryRecordMissing {}

fn open_for_path(path: &Path) -> Result<Option<GitOperations>> {
    let machine = crate::machine::this_machine_id();
    let project = ProjectRecord::derive(path, machine.as_deref());
    if project.git_root.is_none() {
        return Ok(None);
    }
    let Some(machine_id) = machine else {
        return Ok(None);
    };
    match GitOperations::open(project, &machine_id, "worktree-lifecycle") {
        Ok(service) => Ok(Some(service)),
        Err(_) => Ok(None),
    }
}

fn task_keeps_tree(task_id: Option<&str>, cwd: &Path) -> bool {
    let Some(task_id) = task_id.filter(|id| !id.is_empty()) else {
        return false;
    };
    let dir = tasks::project_dir_for_cwd(cwd);
    match tasks::load_record(&dir, task_id) {
        Ok(record) => matches!(
            record.status,
            TaskStatus::Open | TaskStatus::InProgress | TaskStatus::Blocked
        ),
        Err(_) => false,
    }
}

/// Every live session on this machine with its canonical cwd, listed ONCE.
///
/// The sweep asks "is anyone inside this tree" for every worktree it sees, and
/// there are around a hundred of them on this Mac. Re-listing sessions per row
/// turned that into a hundred full scans of the session directory per sweep.
struct LiveSessions {
    rows: Vec<(String, PathBuf)>,
    /// `None` once a read fails: holder checks treat that as unknown, never
    /// as proof that a remote holder ended.
    fleet: OnceLock<Option<FleetSessions>>,
    /// rows the owning machine answered for holders the snapshot lacked,
    /// gathered per tree: one sweep checks many trees against one snapshot.
    owner_rows: Mutex<Vec<FleetSession>>,
}

fn kept_report(path: &Path, managed: Option<&ManagedWorktree>, detail: &str) -> ReleaseReport {
    ReleaseReport {
        path: path.to_string_lossy().into_owned(),
        worktree_id: managed.map(|m| m.managed_worktree_id.clone()),
        action: ReleaseAction::Kept,
        detail: detail.to_owned(),
    }
}

// remote evidence is scoped to this attempt. the complete source observation
// fences adoption, dirt and head changes before any locked release mutation.
#[derive(PartialEq, Eq)]
struct ReleaseSource {
    managed: Option<ManagedWorktree>,
    lock: Option<String>,
    head: Vec<u8>,
    status: Vec<u8>,
    git_dir: Vec<u8>,
    common_dir: Vec<u8>,
    head_ref: Vec<u8>,
}

impl ReleaseSource {
    fn read_git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
        let output =
            crate::git_operations::run_git_with_timeout(path, args, Duration::from_secs(30))?;
        if !output.status.success() {
            bail!(
                "cannot observe release source: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output.stdout)
    }

    fn read(service: &GitOperations, path: &Path) -> Result<Self> {
        let read_git = |args: &[&str]| Self::read_git(path, args);
        Ok(Self {
            managed: service.find_managed_by_path(path)?,
            lock: lock_reason(path)?,
            head: read_git(&["rev-parse", "HEAD"])?,
            status: Self::read_status(path)?,
            git_dir: read_git(&["rev-parse", "--path-format=absolute", "--git-dir"])?,
            common_dir: read_git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?,
            head_ref: read_git(&["rev-parse", "--symbolic-full-name", "HEAD"])?,
        })
    }

    fn read_status(path: &Path) -> Result<Vec<u8>> {
        Self::read_git(
            path,
            &[
                "status",
                "--porcelain",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
            ],
        )
    }

    fn last_write_ms(&self, path: &Path) -> Option<u64> {
        use std::os::unix::ffi::OsStrExt;

        let git_dir = Path::new(std::ffi::OsStr::from_bytes(self.git_dir.trim_ascii_end()));
        let mut latest = dir_mtime_ms(path);
        for name in ["HEAD", "logs/HEAD", "index"] {
            latest = latest.max(dir_mtime_ms(&git_dir.join(name)));
        }
        let mut entries = self.status.split(|byte| *byte == 0);
        while let Some(entry) = entries.next().filter(|entry| entry.len() > 3) {
            let relative = Path::new(std::ffi::OsStr::from_bytes(&entry[3..]));
            for candidate in relative
                .ancestors()
                .take_while(|name| !name.as_os_str().is_empty())
            {
                if let Some(at) = fs::symlink_metadata(path.join(candidate))
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                {
                    latest = latest.max(Some(at.as_millis() as u64));
                    break;
                }
            }
            if matches!(entry[0], b'R' | b'C') {
                entries.next();
            }
        }
        latest
    }

    fn identity_unchanged(&self, service: &GitOperations, path: &Path) -> Result<bool> {
        if !is_linked_worktree_root(path) {
            return Ok(false);
        }
        let read_git = |args: &[&str]| Self::read_git(path, args);
        Ok(self.managed == service.find_managed_by_path(path)?
            && self.lock == lock_reason(path)?
            && self.head == read_git(&["rev-parse", "HEAD"])?
            && self.git_dir == read_git(&["rev-parse", "--path-format=absolute", "--git-dir"])?
            && self.common_dir
                == read_git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?
            && self.head_ref == read_git(&["rev-parse", "--symbolic-full-name", "HEAD"])?)
    }

    fn unchanged(&self, service: &GitOperations, path: &Path) -> Result<bool> {
        if !is_linked_worktree_root(path) {
            return Ok(false);
        }
        let current = Self::read(service, path)?;
        Ok(self.managed == current.managed
            && self.lock == current.lock
            && self.head == current.head
            && self.status == current.status
            && self.git_dir == current.git_dir
            && self.common_dir == current.common_dir
            && self.head_ref == current.head_ref)
    }
}

struct ReleaseObservation {
    source: ReleaseSource,
    unpublished: bool,
}

impl ReleaseObservation {
    fn read(service: &GitOperations, path: &Path) -> Result<Self> {
        Self::read_with(service, path, &drift::RemoteRefs::default())
    }

    fn read_with(
        service: &GitOperations,
        path: &Path,
        remotes: &drift::RemoteRefs,
    ) -> Result<Self> {
        phase("checking release evidence");
        let source = ReleaseSource::read(service, path)?;
        Ok(Self {
            unpublished: remotes
                .unpublished_ref_commits(path, "HEAD")
                .is_none_or(|count| count > 0),
            source,
        })
    }

    fn from_source(source: ReleaseSource, path: &Path, remotes: &drift::RemoteRefs) -> Self {
        Self {
            unpublished: remotes
                .unpublished_ref_commits(path, "HEAD")
                .is_none_or(|count| count > 0),
            source,
        }
    }

    fn unchanged(&self, service: &GitOperations, path: &Path) -> Result<bool> {
        self.source.unchanged(service, path)
    }

    /// the fence for a release that reads its dirt and untracked files from
    /// this observation: it re-reads identity, lock and head under the
    /// repository lock but not the status, whose whole-tree scan took minutes
    /// on large trees. an edit after the observation reaches the moved tree,
    /// which `finish_retirement` classifies.
    fn identity_unchanged(&self, service: &GitOperations, path: &Path) -> Result<bool> {
        self.source.identity_unchanged(service, path)
    }

    fn dirty(&self) -> bool {
        status_is_dirty(&self.source.status)
    }

    fn clean_for_automatic_release(&self) -> bool {
        self.source.status.is_empty() && !self.unpublished
    }

    fn retains_files(&self, path: &Path) -> Result<bool> {
        nontracked_files_in(path, parse_nontracked(&self.source.status))
    }
}

#[derive(Clone, Default, Deserialize)]
struct FleetSessions {
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    sessions: Vec<FleetSession>,
}

#[derive(Clone, Deserialize)]
struct FleetSession {
    id: String,
    machine_id: Option<String>,
    live: bool,
    liveness: Option<crate::fleet::Liveness>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HolderState {
    Live,
    Dead,
    WaitingForPeer,
}

impl FleetSessions {
    /// the daemon already serves this same projected view to `tm list --all`.
    /// a failed read is uncertainty, never proof that a holder ended.
    fn load() -> Option<Self> {
        phase("reading fleet worktree holders (15s deadline)");
        if crate::cloud_outbox::reads_fleet_projection() {
            crate::commands::federated::DaemonClient::load()
                .and_then(|client| {
                    client.get_json_with_timeout(
                        "/api/fleet/snapshot?kind=all&ended=true",
                        Duration::from_secs(15),
                    )
                })
                .ok()
        } else {
            let client = crate::commands::federated::DaemonClient::load_fleet().ok()?;
            // bounded like the cloud snapshot, never every archive on the
            // coordinator. the window still holds every live session, so a
            // missing row stays proof the holder is not live.
            let sessions: Vec<FleetSession> = client
                .get_json_with_timeout(
                    &format!(
                        "/api/sessions?all=true&ended=false&recent_exited={}&kind=all",
                        crate::fleet::MAX_SESSIONS_PER_MACHINE
                    ),
                    Duration::from_secs(15),
                )
                .ok()?;
            Some(Self {
                truncated: false,
                sessions,
            })
        }
    }

    /// an ended session ages out of the snapshot, so an adopted holder's
    /// missing row would wait forever. its owning machine still answers for
    /// it, this one included once the record leaves its files; only that
    /// answer, for that machine, stands in for the row. an unreachable owner
    /// leaves the holder unknown; cleanup never waits the client's two-minute
    /// default on it.
    fn owner_row(id: &str, machine: Option<&str>) -> Option<FleetSession> {
        phase(&format!("reading worktree holder {id} (15s deadline)"));
        crate::commands::federated::DaemonClient::load_for_session(id)
            .and_then(|client| {
                client.get_json_with_timeout::<FleetSession>(
                    &crate::commands::federated::session_path(id, ""),
                    Duration::from_secs(15),
                )
            })
            .ok()
            .filter(|row| {
                row.id == id
                    && machine.is_none_or(|machine| row.machine_id.as_deref() == Some(machine))
                    && (machine.is_some()
                        || row.liveness.as_ref().is_some_and(|liveness| {
                            liveness.source == crate::fleet::LivenessSource::LocalSocket
                                && liveness.projection_complete
                        }))
            })
    }

    fn has(&self, id: &str, machine: &str) -> bool {
        self.sessions.iter().any(|row| {
            row.id == id
                && row.machine_id.as_deref() == Some(machine)
                && row
                    .liveness
                    .as_ref()
                    .is_some_and(|liveness| liveness.projection_complete)
        })
    }
}

/// Resolve the authoritative owner machine for a non-adopted holder: the
/// projected row's machine, a move record, the stored record's machine, or
/// the minting prefix (unless local). A moved session keeps its original
/// id, so its record's machine id wins over the prefix, which is only a
/// lookup for missing records. Shared by the prefetch and the check so both
/// ask the same owner.
fn holder_owner(
    projected: Option<&FleetSession>,
    stored: Option<&session::SessionRecord>,
    session_id: &str,
) -> Option<String> {
    let mut owner = projected
        .and_then(|row| row.machine_id.clone())
        .or_else(|| crate::session_move::moved_owner(session_id))
        .or_else(|| stored.and_then(|row| row.machine_id.clone()));
    if owner.is_none() {
        // a missing local record may have moved away. the minting prefix
        // can find a remote peer, but cannot prove that a local id died.
        let local = crate::machine::this_machine_id();
        owner = session::owner_machine_for_session_id(session_id)
            .filter(|candidate| Some(candidate) != local.as_ref());
    }
    owner
}

impl LiveSessions {
    fn prepare_holders(&self, path: &Path, managed: Option<&ManagedWorktree>) -> Result<()> {
        let mut holders = managed
            .map(|m| m.attached_sessions.clone())
            .unwrap_or_default();
        if let Some(creator) = managed.and_then(|m| m.creator_session.as_ref()) {
            holders.push(creator.clone());
            if let Ok(record) = session::load_record(creator)
                && let Some(parent) = record.parent_id
            {
                holders.push(parent);
            }
        }
        if let Some(lock) = lock_reason(path)?
            && let Some(holder) = lock.strip_prefix(LOCK_REASON_PREFIX)
        {
            holders.push(holder.to_owned());
        }
        if holders.iter().any(|holder| {
            let id = holder.split_once('@').map_or(holder.as_str(), |(id, _)| id);
            crate::session_id::is_canonical(id) && !self.rows.iter().any(|(local, _)| local == id)
        }) {
            self.fleet.get_or_init(FleetSessions::load);
            self.add_owner_rows(&holders, FleetSessions::owner_row);
        }
        Ok(())
    }

    /// ask owners for this tree's holders the snapshot lacks, adopted and
    /// plain: an ended remote session ages out of the snapshot, so without
    /// its owner's answer the tree would wait out the full grace. a failed
    /// snapshot read leaves every holder unknown, so nothing is asked.
    fn add_owner_rows(
        &self,
        holders: &[String],
        lookup: impl Fn(&str, Option<&str>) -> Option<FleetSession>,
    ) {
        let Some(fleet) = self.fleet.get().and_then(Option::as_ref) else {
            return;
        };
        let Ok(mut owner_rows) = self.owner_rows.lock() else {
            return;
        };
        for (id, machine) in holders.iter().filter_map(|holder| holder.split_once('@')) {
            let known =
                |row: &FleetSession| row.id == id && row.machine_id.as_deref() == Some(machine);
            if !crate::session_id::is_canonical(id)
                || fleet.has(id, machine)
                || owner_rows.iter().any(known)
            {
                continue;
            }
            if let Some(row) = lookup(id, Some(machine)) {
                owner_rows.push(row);
            }
        }
        for holder in holders.iter().filter(|holder| !holder.contains('@')) {
            let id = holder.as_str();
            if !crate::session_id::is_canonical(id)
                || self.rows.iter().any(|(local, _)| local == id)
            {
                continue;
            }
            let projected = fleet.sessions.iter().find(|row| row.id == id);
            if projected.is_some_and(|row| row.live) {
                continue;
            }
            let stored = session::load_record(id).ok();
            if stored.as_ref().is_some_and(session::is_record_live_fresh) {
                continue;
            }
            let owner = holder_owner(projected, stored.as_ref(), id);
            if owner.as_ref() == crate::machine::this_machine_id().as_ref() && owner.is_some() {
                continue;
            }
            let known = |row: &FleetSession| {
                row.id == id
                    && owner
                        .as_ref()
                        .is_none_or(|owner| row.machine_id.as_ref() == Some(owner))
            };
            if owner.as_ref().is_some_and(|owner| fleet.has(id, owner))
                || owner_rows.iter().any(known)
            {
                continue;
            }
            if let Some(row) = lookup(id, owner.as_deref()) {
                owner_rows.push(row);
            }
        }
    }

    fn load() -> Result<Self> {
        phase("reading local worktree holders");
        // cleanup observes ownership; archiving here can replace a newer
        // completion record with an earlier archive during revalidation.
        let records = session::list_stored_live_records(ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })?;
        Ok(Self {
            rows: records
                .into_iter()
                .filter(session::is_record_live_fresh)
                .map(|record| {
                    let cwd = PathBuf::from(&record.cwd);
                    let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
                    (record.id, cwd)
                })
                .collect(),
            fleet: OnceLock::new(),
            owner_rows: Mutex::default(),
        })
    }

    /// this machine's live rows read again under the repository lock, added to
    /// the earlier read, with the fleet view prepared outside it: a session
    /// that started in the tree since the first read holds it, one that ended
    /// since still does for this pass, and no remote read happens under the
    /// lock.
    fn reloaded(&self) -> Result<Self> {
        let mut fresh = Self::load()?;
        for row in &self.rows {
            if !fresh.rows.contains(row) {
                fresh.rows.push(row.clone());
            }
        }
        if let Some(fleet) = self.fleet.get() {
            let _ = fresh.fleet.set(fleet.clone());
        }
        if let (Ok(mut fresh_rows), Ok(rows)) = (fresh.owner_rows.lock(), self.owner_rows.lock()) {
            fresh_rows.clone_from(&rows);
        }
        Ok(fresh)
    }

    fn holder_state(&self, session_id: &str) -> Result<HolderState> {
        if let Some((id, machine)) = session_id.split_once('@') {
            return Ok(self.adopted_holder_state(id, machine));
        }
        if self.rows.iter().any(|(id, _)| id == session_id) {
            return Ok(HolderState::Live);
        }
        if !crate::session_id::is_canonical(session_id) {
            return Ok(HolderState::WaitingForPeer);
        }
        let stored = session::load_record(session_id).ok();
        if stored.as_ref().is_some_and(session::is_record_live_fresh) {
            return Ok(HolderState::Live);
        }
        let empty = FleetSessions::default();
        let fleet = self.fleet.get().and_then(Option::as_ref).unwrap_or(&empty);
        let projected = fleet.sessions.iter().find(|row| row.id == session_id);
        let owner = holder_owner(projected, stored.as_ref(), session_id).or_else(|| {
            self.owner_rows
                .lock()
                .ok()?
                .iter()
                .find(|row| row.id == session_id)?
                .machine_id
                .clone()
        });
        if projected.is_some_and(|row| row.live) {
            return Ok(HolderState::Live);
        }
        // the source still has its old local record while a move is in flight.
        // its stopped socket is not proof that the target has stopped too.
        if crate::session_move::cloud_publish_withheld(session_id) {
            return Ok(HolderState::WaitingForPeer);
        }
        // an ended record for the resolved owner releases a stale claim even
        // with incomplete fleet projection. a source record cannot establish
        // that a different projected or moved owner ended. the socket and
        // in-flight move guards above retain live or transferring holders.
        if stored.as_ref().is_some_and(|row| {
            row.machine_id.is_some()
                && row.machine_id == owner
                && (row.exited_at_ms.is_some() || row.state == crate::state::State::Exited)
        }) {
            return Ok(HolderState::Dead);
        }
        // a prefetched owner answer decides when the snapshot cannot: an
        // ended remote session ages out of the snapshot, but its owner still
        // reports dead with a complete projection, releasing the tree
        // without waiting for it to reappear in the fleet snapshot. anything
        // less than a complete dead verdict leaves the tree held.
        if let Some(owner_id) = owner.as_deref()
            && let Ok(rows) = self.owner_rows.lock()
            && let Some((row, liveness)) = projected
                .filter(|row| row.machine_id.as_deref() == Some(owner_id))
                .into_iter()
                .chain(rows.iter().filter(|row| {
                    row.id == session_id && row.machine_id.as_deref() == Some(owner_id)
                }))
                .find_map(|row| {
                    let liveness = row
                        .liveness
                        .as_ref()
                        .filter(|l| l.projection_complete && !fleet.truncated)?;
                    Some((row, liveness))
                })
        {
            match (row.live, liveness.state) {
                (true, crate::fleet::LivenessState::Live | crate::fleet::LivenessState::Fresh) => {
                    return Ok(HolderState::Live);
                }
                (false, crate::fleet::LivenessState::Dead) => return Ok(HolderState::Dead),
                _ => {}
            }
        }
        Ok(HolderState::WaitingForPeer)
    }

    // an adopted owner binds a session to its authoritative machine, not its
    // minting prefix. silence, a missing row, or a move never proves its death.
    fn adopted_holder_state(&self, id: &str, machine: &str) -> HolderState {
        if !crate::session_id::is_canonical(id) || machine.is_empty() || machine.contains('@') {
            return HolderState::WaitingForPeer;
        }
        if self.rows.iter().any(|(local, _)| local == id)
            || self
                .fleet
                .get()
                .and_then(Option::as_ref)
                .is_some_and(|fleet| fleet.sessions.iter().any(|row| row.id == id && row.live))
        {
            return HolderState::Live;
        }
        // a local record decides. one no longer in this machine's files is
        // answered by this machine's own view, carried as a fleet row below.
        if crate::machine::this_machine_id().as_deref() == Some(machine)
            && let Ok(record) = session::load_record(id)
        {
            if record.machine_id.as_deref() != Some(machine) {
                return HolderState::WaitingForPeer;
            }
            if session::is_record_live_fresh(&record) {
                return HolderState::Live;
            }
            return if record.exited_at_ms.is_some() || record.state == crate::state::State::Exited {
                HolderState::Dead
            } else {
                HolderState::WaitingForPeer
            };
        }
        let Some(fleet) = self.fleet.get().and_then(Option::as_ref) else {
            return HolderState::WaitingForPeer;
        };
        let matches =
            |row: &&FleetSession| row.id == id && row.machine_id.as_deref() == Some(machine);
        let owner_rows = self.owner_rows.lock().ok();
        let Some((row, liveness)) = fleet
            .sessions
            .iter()
            .find(matches)
            .into_iter()
            .chain(
                owner_rows
                    .as_ref()
                    .into_iter()
                    .flat_map(|rows| rows.iter().filter(matches)),
            )
            .find_map(|row| {
                let liveness = row
                    .liveness
                    .as_ref()
                    .filter(|l| l.projection_complete && !fleet.truncated)?;
                Some((row, liveness))
            })
        else {
            return HolderState::WaitingForPeer;
        };
        match (row.live, liveness.state) {
            (true, crate::fleet::LivenessState::Live | crate::fleet::LivenessState::Fresh) => {
                HolderState::Live
            }
            (false, crate::fleet::LivenessState::Dead) => HolderState::Dead,
            _ => HolderState::WaitingForPeer,
        }
    }

    /// Live sessions whose cwd is the tree or inside it. A session that merely
    /// ran here once does not count; only a live cwd pins a tree.
    fn owners_of(&self, path: &Path) -> Vec<String> {
        self.owners_of_path(path).cloned().collect()
    }

    fn holds_path(&self, path: &Path) -> bool {
        self.owners_of_path(path).next().is_some()
    }

    fn owners_of_path(&self, path: &Path) -> impl Iterator<Item = &String> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.rows
            .iter()
            .filter(move |(_, cwd)| cwd.starts_with(&canonical))
            .map(|(id, _)| id)
    }
}

/// whether the index differs from HEAD. an unreadable index counts as staged.
fn worktree_has_staged_changes(path: &Path) -> bool {
    Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-C"])
        .arg(path)
        .arg("--no-optional-locks")
        .args(["diff", "--cached", "--quiet"])
        .status()
        .map(|status| !status.success())
        .unwrap_or(true)
}

fn worktree_is_dirty(path: &Path) -> bool {
    // t-mv9nldpn-1yqd0: the release path runs this in the tree; it must
    // never take index.lock: a plain status rewrites the index, failing
    // a concurrent rebase's picks. the flag precedes the subcommand;
    // the env covers git children.
    Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-C"])
        .arg(path)
        .arg("--no-optional-locks")
        .args(["status", "--porcelain"])
        .output()
        .map(|output| !output.status.success() || !output.stdout.is_empty())
        .unwrap_or(true)
}

pub(crate) fn finish_worktree_is_dirty(path: &Path) -> bool {
    let output = crate::git::git_output(
        path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    );
    let Ok(output) = output else { return true };
    if !output.status.success() {
        return true;
    }
    let mut unstaged_modified = Vec::new();
    for row in output.stdout.split(|byte| *byte == 0) {
        if row.is_empty() {
            continue;
        }
        if let Some(relative) = row.strip_prefix(b"?? ") {
            let Ok(name) = std::str::from_utf8(relative) else {
                return true;
            };
            if !crate::activity::is_generated_agy_plugin_file(&path.join(name), relative) {
                return true;
            }
            continue;
        }
        if let Some(relative) = row.strip_prefix(b" M ")
            && let Ok(name) = std::str::from_utf8(relative)
        {
            unstaged_modified.push(name);
            continue;
        }
        return true;
    }
    if unstaged_modified.is_empty() {
        return false;
    }
    // --no-optional-locks leaves stat/smudge mismatches unrefreshed in the index;
    // verify actual content against HEAD so unchanged regenerations read clean.
    let mut args = vec!["diff", "--quiet", "HEAD", "--"];
    args.extend(unstaged_modified);
    !crate::git::git_output(path, &args).is_ok_and(|output| output.status.success())
}

/// Genuinely untracked work only: gitignored build and dependency output
/// (node_modules, dist, target, ...) is reproducible and does not justify the
/// archive window below. A tree whose only non-clean
/// content is ignored caches releases to `.trash` (source kept for its grace)
/// instead of `.archive` (kept `worktree.archive_expire_hours`).
///
/// However, ignored files matching configured `evidence_globs` (such as
/// captures or proof files under `scripts/tmp/*`) represent non-regenerable
/// evidence and force retention under `.archive`.
fn worktree_has_nontracked_files(path: &Path) -> Result<bool> {
    nontracked_files_in(path, nontracked_entries(path)?)
}

/// whether a porcelain status (any variant with `-z`) lists a change, an
/// untracked file or a conflict; ignored rows alone do not count, as with
/// `worktree_is_dirty`.
fn status_is_dirty(status: &[u8]) -> bool {
    status
        .split(|byte| *byte == 0)
        .any(|row| row.len() >= 3 && !row.starts_with(b"!! "))
}

fn nontracked_files_in(path: &Path, entries: (bool, Vec<String>)) -> Result<bool> {
    let (has_untracked, ignored_paths) = entries;
    if has_untracked {
        return Ok(true);
    }
    if ignored_paths.is_empty() {
        return Ok(false);
    }
    let config = Config::load_for_cwd(path)?;
    // git collapses a wholly ignored directory to one `dir/` entry, so a
    // descendant glob (`scripts/tmp/*.webp`) never names the entry itself.
    // match through the collapsed entry instead of enumerating it: the same
    // prefix check the archive strip uses, with no directory walk.
    let globs = &config.worktree.evidence_globs;
    Ok(ignored_paths
        .iter()
        .any(|ignored| may_hold_evidence(ignored, globs)))
}

/// whether the tree has untracked files, and its ignored entries as git
/// reports them (a wholly ignored directory is one `dir/` entry).
fn nontracked_entries(path: &Path) -> Result<(bool, Vec<String>)> {
    let output = crate::recovery::git_checked(
        path,
        &["status", "--porcelain=v1", "-z", "--ignored=matching"],
        None,
    )?;
    Ok(parse_nontracked(&output.stdout))
}

/// the ignored entries of an archived tree. the sweep may already have pruned
/// its admin directory, so this reads it as a work tree of the repository's
/// common dir and pinned retirement head. an empty index would misclassify
/// force-added tracked files under ignored directories as disposable output.
fn archived_ignored_entries(repository: &Path, tree: &Path, head: &str) -> Result<Vec<String>> {
    Ok(parse_nontracked(&archived_status(repository, tree, head, None)?).1)
}

const LFS_POINTER_MAX_BYTES: u64 = 1024;

/// whether a materialized file is exactly the LFS object its committed pointer names.
fn lfs_object_matches(repository: &Path, blob: &str, file: &Path, len: u64) -> Result<bool> {
    let pointer = crate::recovery::git_checked(repository, &["cat-file", "blob", blob], None)?;
    let Ok(pointer) = std::str::from_utf8(&pointer.stdout) else {
        return Ok(false);
    };
    if !pointer.starts_with("version https://git-lfs.github.com/spec/v1\n") {
        return Ok(false);
    }
    let field = |key: &str| pointer.lines().find_map(|line| line.strip_prefix(key));
    let (Some(oid), Some(size)) = (field("oid sha256:"), field("size ")) else {
        return Ok(false);
    };
    if size.parse::<u64>().ok() != Some(len) {
        return Ok(false);
    }
    let mut hash =
        crate::crypto::HashWriter(aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256));
    std::io::copy(&mut fs::File::open(file)?, &mut hash)?;
    Ok(crate::crypto::hex(hash.0.finish().as_ref()) == oid)
}

/// record every reconstructible path before deleting bytes, including partial batches.
fn restorable_source_paths(
    repository: &Path,
    entry: &Path,
    head: &str,
    deadline: Option<Instant>,
) -> Result<Vec<String>> {
    let tree = entry.join("tree");
    let status = archived_status(repository, &tree, head, deadline)?;
    let compacted = compacted_source_paths(&tree)?;
    let (source, _) =
        archived_unchanged_source(repository, &tree, head, &status, &compacted, deadline)?;
    let manifest_path = entry.join(ARCHIVE_SOURCE_PATHS_FILE);
    let existing = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    let known: HashSet<&[u8]> = existing.split(|byte| *byte == 0).collect();
    let mut manifest = existing.clone();
    for path in &source {
        if !known.contains(path.as_bytes()) {
            manifest.extend_from_slice(path.as_bytes());
            manifest.push(0);
        }
    }
    crate::paths::atomic_write_private(&manifest_path, &manifest)?;
    fs::File::open(entry)?.sync_all()?;
    Ok(source)
}

/// missing manifest entries were removed after raw blob verification, rather
/// than deleted by the owner. existing paths still require a fresh byte proof.
fn compacted_source_paths(tree: &Path) -> Result<HashSet<Vec<u8>>> {
    let manifest = tree
        .parent()
        .context("archive tree has no entry")?
        .join(ARCHIVE_SOURCE_PATHS_FILE);
    let bytes = match fs::read(manifest) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error.into()),
    };
    let mut missing = HashSet::new();
    for path in bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let relative = std::str::from_utf8(path)?;
        match fs::symlink_metadata(tree.join(relative)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.insert(path.to_vec());
            }
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
    }
    Ok(missing)
}

/// prove raw working bytes equal pinned blobs, bypassing clean filters and EOL
/// normalization. links, submodules and materialized LFS payloads stay in custody.
fn archived_unchanged_source(
    repository: &Path,
    tree: &Path,
    head: &str,
    status: &[u8],
    compacted: &HashSet<Vec<u8>>,
    deadline: Option<Instant>,
) -> Result<(Vec<String>, bool)> {
    let changed: HashSet<&[u8]> = status
        .split(|byte| *byte == 0)
        .filter(|row| row.len() >= 3 && row[1] != b' ')
        .map(|row| &row[3..])
        .collect();
    let tracked = crate::worktree_hydrate::sized_tree_listing(
        repository,
        &["ls-tree", "-r", "-l", "-z", head],
        crate::git_operations::git_budget(),
    )?;
    let mut total = 0;
    let mut candidates = Vec::new();
    let mut paths = Vec::new();
    for row in tracked
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            bail!("retired source compaction budget elapsed");
        }
        // status already proves links and gitlinks; only file bytes need hashing.
        if !(row.starts_with(b"100644 blob ") || row.starts_with(b"100755 blob ")) {
            continue;
        }
        total += 1;
        let tab = row
            .iter()
            .position(|byte| *byte == b'\t')
            .context("tracked archive entry has no pathname")?;
        let path = &row[tab + 1..];
        if compacted.contains(path) {
            total -= 1;
            continue;
        }
        if changed.contains(path) {
            continue;
        }
        let metadata = std::str::from_utf8(&row[..tab])?;
        let fields: Vec<_> = metadata.split_ascii_whitespace().collect();
        let oid = fields
            .get(2)
            .context("tracked archive entry has no blob")?
            .to_string();
        let size: u64 = fields
            .get(3)
            .context("tracked archive entry has no size")?
            .parse()?;
        let path = String::from_utf8(path.to_vec()).context("tracked archive path is not UTF-8")?;
        let file = fs::symlink_metadata(tree.join(&path))?;
        // materialized LFS files usually differ in size from their pointers;
        // avoid reading those payloads at all. equal sizes still require hashing.
        if file.is_file() && file.len() == size {
            candidates.push((path, oid));
        } else if file.is_file()
            && size <= LFS_POINTER_MAX_BYTES
            && lfs_object_matches(repository, &oid, &tree.join(&path), file.len())?
        {
            paths.push(path);
        }
    }
    for batch in candidates.chunks(128) {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(repository)
            .args(["hash-object", "--no-filters", "--"])
            .args(batch.iter().map(|(path, _)| tree.join(path)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = match deadline {
            Some(d) => {
                let left = d
                    .checked_duration_since(Instant::now())
                    .context("retired source compaction budget elapsed")?;
                crate::session_resources::run_command_with_timeout(command, left)
                    .context("hash raw archived source")?
            }
            None => command.output().context("hash raw archived source")?,
        };
        if !output.status.success() {
            bail!(
                "raw archive hash failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let hashes: Vec<_> = output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|hash| !hash.is_empty())
            .collect();
        if hashes.len() != batch.len() {
            bail!("raw archive hash returned an incomplete batch");
        }
        for ((path, oid), hash) in batch.iter().zip(hashes) {
            if hash == oid.as_bytes() {
                paths.push(path.clone());
            }
        }
    }
    let complete = paths.len() == total;
    Ok((paths, complete))
}

fn archived_status(
    repository: &Path,
    tree: &Path,
    head: &str,
    deadline: Option<Instant>,
) -> Result<Vec<u8>> {
    // a full-tree status is minutes of one core; a quiet measurement must not share the host with it.
    if crate::windows::quiet_active() {
        bail!("archived tree scan deferred for a quiet window");
    }
    let common = git_common_dir(repository).context("archive repository is unavailable")?;
    let index = crate::recovery::TemporaryGitIndex::create("archive-strip")?;
    crate::recovery::git_checked(repository, &["read-tree", head], Some(&index.index_path()))?;
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .arg("--git-dir")
        .arg(&common)
        .arg("--work-tree")
        .arg(tree)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--ignored=matching",
            "--untracked-files=all",
            "--ignore-submodules=none",
            "--no-renames",
        ])
        .env("GIT_INDEX_FILE", index.index_path())
        .current_dir(tree)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = match deadline {
        Some(d) => {
            let left = d
                .checked_duration_since(Instant::now())
                .context("retired source compaction budget elapsed")?;
            crate::session_resources::run_command_with_timeout(command, left)
                .context("run git status in the archived tree")?
        }
        None => command
            .output()
            .context("run git status in the archived tree")?,
    };
    if !output.status.success() {
        bail!(
            "git status failed in {}: {}",
            tree.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

/// an entry whose registry receipt is gone: only the marker's own repository,
/// still carrying the identity the marker recorded and the entry's recovery
/// head, can salvage its source.
fn orphan_retired_repository(marker: &TrashMarker) -> Result<(GitOperations, &str)> {
    let (Some(repository), Some(repo_id), Some(worktree_id)) = (
        marker.repository_path.as_deref(),
        marker.repo_id.as_deref(),
        marker.worktree_id.as_deref(),
    ) else {
        bail!("marker names no repository identity and worktree");
    };
    let service = open_retirement_repository(Path::new(repository))?;
    anyhow::ensure!(
        service.repo_id() == repo_id,
        "repository {repository} is no longer the one that retired this entry"
    );
    let head = format!("refs/recovery/worktrees/{worktree_id}-head^{{commit}}");
    crate::recovery::git_checked(service.repo_root(), &["rev-parse", "--verify", &head], None)
        .context("recovery head is missing")?;
    Ok((service, worktree_id))
}

// compare against HEAD, not a dirt snapshot: retained edits must survive even
// when their snapshot happens to match the archived working bytes.
fn retired_source_head_if_clean(
    service: &GitOperations,
    managed: &ManagedWorktree,
    entry: &Path,
) -> Result<Option<String>> {
    let index_ref = format!(
        "refs/recovery/worktrees/{}-index",
        managed.managed_worktree_id
    );
    if managed.safety_refs.contains(&index_ref) {
        return Ok(None);
    }
    let tree = entry.join("tree");
    if !plain_directory(&tree) {
        return Ok(None);
    }
    let head = format!(
        "refs/recovery/worktrees/{}-head",
        managed.managed_worktree_id
    );
    let head = crate::recovery::git_checked(
        service.repo_root(),
        &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
        None,
    )?;
    let head = String::from_utf8(head.stdout)?.trim().to_string();
    let status = archived_status(service.repo_root(), &tree, &head, None)?;
    let compacted = compacted_source_paths(&tree)?;
    if status
        .split(|byte| *byte == 0)
        // status compares the temporary index to the primary checkout's HEAD.
        // its staged column can differ simply because that checkout advanced;
        // only untracked files and differences from our pinned index matter.
        .any(|row| {
            row.starts_with(b"?? ")
                || (row.len() >= 3
                    && row[1] != b' '
                    && !row.starts_with(b"!! ")
                    && !(row[1] == b'D' && compacted.contains(&row[3..])))
        })
    {
        return Ok(None);
    }
    // the whole-entry shortcut needs the same byte proof as compaction:
    // porcelain cleanliness alone can hide unique filtered working bytes.
    if !archived_unchanged_source(service.repo_root(), &tree, &head, &status, &compacted, None)?.1 {
        return Ok(None);
    }
    let globs = Config::load_for_cwd(service.repo_root())?
        .worktree
        .evidence_globs;
    let (_, ignored) = parse_nontracked(&status);
    if ignored.iter().any(|path| may_hold_evidence(path, &globs)) {
        return Ok(None);
    }
    Ok(Some(head))
}

fn is_pushed_salvage_receipt(receipt: &str) -> bool {
    let mut words = receipt.split_whitespace();
    matches!(
        (words.next(), words.next(), words.next()),
        (Some(branch), Some(tip), None)
            if branch.starts_with("tm/salvage-")
                && (40..=64).contains(&tip.len())
                && tip.bytes().all(|b| b.is_ascii_hexdigit())
    )
}

/// the failure marker must not recreate an entry another deleter already removed.
fn record_salvage_failure(entry: &Path, error: &anyhow::Error) {
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(is_cleanup_deferral)
        || !entry.is_dir()
    {
        return;
    }
    if let Err(write_error) = crate::paths::atomic_write_private(
        &entry.join(ARCHIVE_SALVAGE_FAILED_FILE),
        format!("{error:#}").as_bytes(),
    ) {
        tracing::warn!(entry = %entry.display(), %write_error, "could not record salvage failure");
    }
}

/// push the retired tree's uncommitted tracked and untracked source to a
/// `tm/salvage-*` branch on origin and record it on the owning task.
fn salvage_retired_source(
    service: &GitOperations,
    worktree_id: &str,
    task_id: Option<&str>,
    original_path: &str,
    entry: &Path,
) -> Result<()> {
    let receipt_path = entry.join(ARCHIVE_SALVAGE_FILE);
    let receipt = fs::read_to_string(&receipt_path).unwrap_or_default();
    if is_pushed_salvage_receipt(&receipt) {
        return Ok(());
    }
    let tree = entry.join("tree");
    if !plain_directory(&tree) {
        return Ok(());
    }
    let window = retirement_window(true)?;
    let repository = service.repo_root();
    let base = crate::recovery::git_checked(
        repository,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/recovery/worktrees/{worktree_id}-head^{{commit}}"),
        ],
        None,
    )?;
    let base = String::from_utf8(base.stdout)?.trim().to_string();
    let published =
        drift::RemoteRefs::default().unpublished_ref_commits(repository, &base) == Some(0);
    if receipt.trim() == "clean" && published {
        return Ok(());
    }
    // paths compaction already removed equal the base; the snapshot keeps them.
    let mut skips = tempfile::NamedTempFile::new()?;
    for path in compacted_source_paths(&tree)? {
        skips.write_all(&path)?;
        skips.write_all(&[0])?;
    }
    skips.flush()?;
    let worker_dir = tempfile::tempdir()?;
    let worker = worker_dir.path().join("fleet-sync-realign.ts");
    fs::write(
        &worker,
        include_bytes!("../scripts/fleet/sync/fleet-sync-realign.ts"),
    )?;
    fs::write(
        worker_dir.path().join("fetch.ts"),
        include_bytes!("../scripts/fleet/sync/fetch.ts"),
    )?;
    let label = entry
        .file_name()
        .map(|name| crate::git_operations::slug_for_path(&name.to_string_lossy()))
        .unwrap_or_default();
    let mut command = Command::new(crate::commands::cloud_writer::bun_program());
    command
        .arg(&worker)
        .arg("--salvage-tree")
        .arg(repository)
        .arg(&tree)
        .arg(&base)
        .arg(&label)
        .arg(skips.path())
        .arg(if published {
            "published"
        } else {
            "unpublished"
        })
        .env(
            "GIT_SSH_COMMAND",
            git_ssh_with_options(
                &["-C".as_ref(), repository.as_os_str()],
                SshProfile::FleetSync,
            ),
        );
    let output = window.output_within(command, |_| {}, Some(SALVAGE_BUDGET))?;
    if !output.status.success() {
        bail!(
            "salvage push failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let outcome = String::from_utf8(output.stdout)?.trim().to_string();
    anyhow::ensure!(
        outcome == "clean" || is_pushed_salvage_receipt(&outcome),
        "invalid salvage receipt"
    );
    crate::paths::atomic_write_private(&receipt_path, outcome.as_bytes())?;
    fs::File::open(entry)?.sync_all()?;
    if outcome != "clean"
        && let Some(task_id) = task_id
    {
        let mut words = outcome.split_whitespace();
        let branch = words.next().unwrap_or_default();
        let tip = words.next().unwrap_or_default();
        let noted = crate::tasks::locate_for_read(repository, task_id).and_then(|(dir, id)| {
            crate::tasks::apply_patch(
                &dir,
                &id,
                crate::tasks::TaskPatch {
                    note: Some(format!(
                        "Uncommitted source of the removed worktree {original_path} is commit {tip} on origin branch {branch}."
                    )),
                    ..Default::default()
                },
            )
        });
        if let Err(error) = noted {
            tracing::warn!(%task_id, %error, "salvage branch not recorded on the task");
        }
    }
    Ok(())
}

fn parse_nontracked(stdout: &[u8]) -> (bool, Vec<String>) {
    let mut has_untracked = false;
    let mut ignored_paths = Vec::new();
    for entry in stdout.split(|byte| *byte == 0) {
        if entry.starts_with(b"?? ") {
            has_untracked = true;
        } else if let Some(rel) = entry.strip_prefix(b"!! ")
            && let Ok(s) = std::str::from_utf8(rel)
        {
            ignored_paths.push(s.to_string());
        }
    }
    (has_untracked, ignored_paths)
}

fn names_evidence(ignored: &str, glob: &str) -> bool {
    let trimmed = ignored.trim_end_matches('/');
    ignored == glob
        || trimmed == glob
        || (glob.ends_with('/') && ignored.starts_with(glob))
        || (!glob.contains('*') && ignored.starts_with(&format!("{glob}/")))
        || crate::worktree_hydrate::glob_match(ignored, glob)
        || crate::worktree_hydrate::glob_match(trimmed, glob)
}

/// an ignored entry may hold evidence when a glob names it, or, for a
/// directory, when their literal prefixes overlap before any wildcard.
fn may_hold_evidence(ignored: &str, globs: &[String]) -> bool {
    globs.iter().any(|glob| {
        let literal_prefix = glob.split(['*', '?']).next().unwrap_or_default();
        names_evidence(ignored, glob)
            || (ignored.ends_with('/')
                && (literal_prefix.starts_with(ignored) || ignored.starts_with(literal_prefix)))
    })
}

fn regenerable_ignored_entries(ignored: Vec<String>, globs: &[String]) -> Vec<String> {
    ignored
        .into_iter()
        .filter(|path| !may_hold_evidence(path, globs))
        .collect()
}

/// Does this tree hold commits no reachable remote has?
///
/// The release rules need "can this work be recovered from the remote", and
/// `drift` already answers that by asking the remote itself. This is the only
/// caller that needs it for a single tree, so it borrows that answer rather than
/// growing a second one: a `@{upstream}` check here read every ordinary managed
/// tree as unpublished, because its branch is `tm/<slug>` and nobody pushes it
/// under that name. Agents commit in the tree and push to `origin/main`. So a
/// finished tree took the 24-hour dirty path instead of the one-hour clean one,
/// and `tm git worktree remove` kept a tree whose work was fully published, telling
/// Claude Code's WorktreeRemove hook it had failed.
///
/// An unanswerable remote counts as unpublished, which keeps a tree that could
/// have gone. That is the safe direction.
fn unpublished_commits(path: &Path) -> bool {
    drift::unpublished_local_commits(path).is_none_or(|count| count > 0)
}

fn is_primary(row: &WorktreeDrift) -> bool {
    is_primary_path(Path::new(&row.path))
}

/// the primary checkout or a directory inside it. managed trees live under the
/// worktree jail, so no ledger record names such a path, and a lookup would
/// only make an unrelated unreadable record refuse the launch.
fn inside_primary_checkout(path: &Path) -> bool {
    let Some(primary) = git_common_dir(path).and_then(|common| primary_checkout(&common)) else {
        return false;
    };
    match (fs::canonicalize(path), fs::canonicalize(primary)) {
        (Ok(path), Ok(primary)) => path.starts_with(primary),
        _ => false,
    }
}

fn is_primary_path(path: &Path) -> bool {
    git_common_dir(path)
        .and_then(|common| primary_checkout(&common))
        .is_some_and(|primary| paths_equal(&primary, path))
}

/// `path` is listed by `git worktree list` as a worktree other than the first
/// (primary) entry.
fn is_linked_worktree_root(path: &Path) -> bool {
    let Ok(output) = crate::git::git_output(path, &["worktree", "list", "--porcelain"]) else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .skip(1)
        .any(|listed| paths_equal(Path::new(listed), path))
}

pub(crate) fn git_common_dir(path: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(path)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if dir.is_empty() {
        None
    } else {
        Some(PathBuf::from(dir))
    }
}

pub(crate) fn primary_checkout(common_dir: &Path) -> Option<PathBuf> {
    let repo = if common_dir.ends_with(".git") {
        common_dir.parent()?
    } else {
        common_dir
    };
    crate::git::primary_worktree(repo)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    fs::canonicalize(a).ok() == fs::canonicalize(b).ok()
}

fn git(path: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(path)
        .args(args)
        .output()
        .with_context(|| format!("git {args:?} in {}", path.display()))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// whether git still lists `path` as a worktree of the repository at `repo`.
/// a missing directory never resolves, so the path is matched by its raw
/// spelling and by its parent-canonicalized spelling, the same two spellings
/// a missing source resolves through elsewhere. an unlisted path has no
/// registration left to remove; releasing it again only fails.
fn git_registers_path(repo: &Path, path: &Path) -> Result<bool> {
    let output = Command::new("git")
        .args(["-C"])
        .arg(repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .with_context(|| format!("list git worktrees in {}", repo.display()))?;
    if !output.status.success() {
        bail!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let raw = path.to_string_lossy().into_owned();
    let mut queries = vec![raw];
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canonical) = fs::canonicalize(parent)
    {
        queries.push(canonical.join(name).to_string_lossy().into_owned());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|registered| queries.iter().any(|query| query == registered)))
}

fn idle_duration_ms(raw: Option<&str>) -> Result<u64> {
    raw.map_or(Ok(u64::MAX), timeutil::parse_duration_ms)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_ok(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-C"])
            .arg(dir)
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed in {}", dir.display());
    }

    #[test]
    fn moved_worktree_restores_staged_and_unstaged_source_privately() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir(&source).unwrap();
        git_ok(&source, &["init", "-q"]);
        git_ok(&source, &["config", "user.name", "Move fixture"]);
        git_ok(&source, &["config", "user.email", "move@fixture.invalid"]);
        fs::write(source.join("tracked"), "head").unwrap();
        fs::write(source.join("removed"), "old").unwrap();
        fs::write(source.join(".gitignore"), "cache\n").unwrap();
        git_ok(&source, &["add", "."]);
        git_ok(&source, &["commit", "-qm", "initial"]);
        git_ok(dir.path(), &["clone", "-q", "source", "target"]);
        let head = move_git(&source, &["rev-parse", "HEAD"], None).unwrap();
        fs::write(source.join("tracked"), "staged").unwrap();
        git_ok(&source, &["add", "tracked"]);
        fs::remove_file(source.join("removed")).unwrap();
        fs::write(source.join("tracked"), "working").unwrap();
        fs::write(source.join("untracked"), [0, 1, 255]).unwrap();
        fs::write(source.join("cache"), "generated").unwrap();
        let original = move_trees(&source).unwrap();
        let mut moved = MovedWorktree {
            branch: move_git(&source, &["branch", "--show-current"], None).unwrap(),
            head: MovedWorktreeHead::Commit(head.clone()),
            subdir: PathBuf::new(),
            execution: None,
        };
        moved.capture_changes(&source, true).unwrap();
        let wire = serde_json::to_value(&moved).unwrap();
        assert!(wire["head"].is_object());
        let copied: MovedWorktree = serde_json::from_value(wire).unwrap();
        let MovedWorktreeHead::Snapshot(copied) = copied.head else {
            panic!("dirty worktree must carry a snapshot");
        };
        // the target starts with just the published head and cannot see the source's extra objects.
        copied.restore(&target).unwrap();
        copied.restore(&target).unwrap();
        assert_eq!(move_trees(&target).unwrap(), original);
        assert_eq!(move_trees(&source).unwrap(), original);
        assert_eq!(
            move_git(&target, &["rev-parse", "HEAD"], None).unwrap(),
            head
        );
        assert!(!target.join("cache").exists());
        fs::write(target.join("tracked"), "target edit").unwrap();
        assert!(copied.restore(&target).is_err());
        assert_eq!(fs::read(target.join("tracked")).unwrap(), b"target edit");
    }

    fn register_fixture_primary(repo: &Path) {
        let config = crate::paths::config_dir().unwrap();
        fs::create_dir_all(&config).unwrap();
        if !config.join("defaults.yaml").exists() {
            fs::write(
                config.join("defaults.yaml"),
                "worktree:
  clean_idle: 1h
  dirty_idle: 24h
  recovery_expire_days: 30
  archive_expire_hours: 1
  trash_expire_hours: 1
",
            )
            .unwrap();
        }
        if !config.join("engine.yaml").exists() {
            fs::write(config.join("engine.yaml"), "schema: 1\n").unwrap();
        }
        let mut projects = crate::config_engine::runtime_global_engine()
            .unwrap()
            .projects;
        let repo = fs::canonicalize(repo).unwrap();
        if !projects.roots.contains(&repo) {
            projects.roots.push(repo);
        }
        // keep ownership separate from the policy files individual tests replace.
        let overlays = config.join("engine.d");
        fs::create_dir_all(&overlays).unwrap();
        fs::write(
            overlays.join("00-fixture-projects.yaml"),
            serde_json::to_vec(&serde_json::json!({ "projects": projects })).unwrap(),
        )
        .unwrap();
        crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
    }

    fn init_fixture_repo(repo: &Path) {
        git_ok(repo, &["init", "-q"]);
        register_fixture_primary(repo);
    }

    fn drift_row(path: &Path) -> drift::WorktreeDrift {
        drift::WorktreeDrift {
            machine_id: "test".into(),
            project_id: "test".into(),
            project_name: "test".into(),
            worktree_id: "test".into(),
            path: path.to_string_lossy().into_owned(),
            branch: None,
            detached_head: false,
            head: "seed".into(),
            upstream: None,
            ahead: Some(0),
            behind: Some(0),
            diverged: false,
            unpublished_local_commits: Some(0),
            unpublished_commits: Vec::new(),
            unpublished_commits_truncated: false,
            remote_refs_fetched_at_ms: None,
            dirty: drift::DriftDirtySummary::default(),
            files: Vec::new(),
            paths_truncated: false,
            live_owner_session_ids: Vec::new(),
            last_owner_session_id: None,
            last_owner_at_ms: None,
            orphaned: false,
            shared: false,
        }
    }

    fn drift_snapshot(
        rows: Vec<drift::WorktreeDrift>,
        computed_at_ms: u64,
    ) -> drift::DriftSnapshot {
        drift::DriftSnapshot {
            scan_id: "test".into(),
            machine_id: "test".into(),
            machine_label: "test".into(),
            computed_at_ms,
            complete: true,
            project_count: 0,
            worktree_count: 0,
            drifted_count: 0,
            orphaned_count: 0,
            shared_count: 0,
            paths_truncated_count: 0,
            rows,
            errors: Vec::new(),
        }
    }

    /// Release keeps a tree with uncommitted work, and removes a clean one whose
    /// commits the remote already has.
    ///
    /// This is the rule that stands between the sweep and somebody's unpushed
    /// work, so it is worth a real repository rather than a unit stub: the
    /// decision reads `git status` and asks the remote which commits it holds.
    /// The two clean cases are the two ways an ordinary managed tree ends, and
    /// neither one ever pushes the `tm/<slug>` branch under its own name.
    #[test]
    fn release_preserves_dirty_work_and_removes_a_published_clean_tree() {
        // `~/.worktrees` is where managed trees land, so the test needs its own
        // HOME before anything creates one.
        let (_home, _root, repo) = pending_repo();

        let dirty =
            crate::commands::worktree::ensure(&repo, "dirty", None, Some("HEAD"), false, false)
                .expect("create dirty tree");
        let dirty_path = PathBuf::from(&dirty.managed.canonical_path);
        fs::write(dirty_path.join("README.md"), "unsaved\n").unwrap();
        let service = crate::commands::worktree::open_service(&repo).expect("open service");
        let mut pending = service
            .inspect_worktree(&dirty.managed.managed_worktree_id)
            .expect("record");
        pending.lifecycle = ManagedLifecycle::ArchivePending;
        service.persist_managed(&pending).unwrap();
        assert!(attach_session(&dirty_path, "late-holder").is_err());
        assert_eq!(
            service
                .inspect_worktree(&pending.managed_worktree_id)
                .unwrap(),
            pending,
            "a late launch must not mutate a retirement's claims"
        );
        pending.lifecycle = ManagedLifecycle::Active;
        service.persist_managed(&pending).unwrap();
        let report = on_session_exit("session-dirty", &dirty_path)
            .expect("release dirty")
            .expect("dirty tree is managed");
        assert_eq!(report.action, ReleaseAction::Preserved, "{report:?}");
        assert!(
            dirty_path.is_dir(),
            "a tree holding uncommitted work must survive release"
        );
        let snapshot = format!(
            "refs/recovery/worktrees/{}",
            dirty.managed.managed_worktree_id
        );
        assert!(report.detail.contains(&snapshot), "{report:?}");
        git_ok(
            &repo,
            &["cat-file", "-e", &format!("{snapshot}^{{commit}}")],
        );

        // p54451: a clean tree a detached run still stands in outlives the
        // session that made it, and goes once that run ends.
        let held =
            crate::commands::worktree::ensure(&repo, "held", None, Some("HEAD"), false, false)
                .expect("create held tree");
        let held_path = PathBuf::from(&held.managed.canonical_path);
        attach_session(&held_path, "session-held").expect("attach exiting session");
        let mut run = Command::new("bash")
            .args(["-c", "printf 'ready\\n'; read -r gate"])
            .current_dir(&held_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn a detached run in the tree");
        let mut ready = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(run.stdout.take().unwrap()),
            &mut ready,
        )
        .unwrap();
        assert_eq!(ready, "ready\n");
        assert!(ProcessPins::load().pins(&held_path));
        let unknown = on_session_exit("session-held", &held_path)
            .expect("release with unknown lock holder")
            .expect("held tree is managed");
        assert_eq!(unknown.action, ReleaseAction::Kept, "{unknown:?}");
        assert!(unknown.detail.contains("session-held"), "{unknown:?}");
        git_ok(
            &held_path,
            &["worktree", "unlock", &held_path.to_string_lossy()],
        );
        let report = on_session_exit("session-held", &held_path)
            .expect("release held")
            .expect("held tree is managed");
        run.kill().ok();
        run.wait().ok();
        assert_eq!(report.action, ReleaseAction::Kept, "{report:?}");
        assert!(
            report
                .detail
                .contains(&format!("process PID {} (", run.id())),
            "the kept report must identify the live holder: {report:?}"
        );
        assert!(
            report
                .detail
                .contains(&held_path.to_string_lossy().to_string()),
            "the kept report must identify the held path: {report:?}"
        );
        assert!(
            open_for_path(&held_path)
                .unwrap()
                .unwrap()
                .find_managed_by_path(&held_path)
                .unwrap()
                .unwrap()
                .attached_sessions
                .is_empty(),
            "an implicit exit detaches its claim even when a process retains the tree"
        );
        assert!(
            held_path.is_dir(),
            "a tree a process stands in survives release"
        );
        let report = on_session_exit("session-held", &held_path)
            .expect("release held again")
            .expect("held tree is managed");
        assert_eq!(report.action, ReleaseAction::Removed, "{report:?}");

        // nothing was done in this one, so its base commit is the whole of it
        // and the remote already has that.
        let clean =
            crate::commands::worktree::ensure(&repo, "clean", None, Some("HEAD"), false, false)
                .expect("create clean tree");
        let clean_path = PathBuf::from(&clean.managed.canonical_path);
        fs::write(repo.join(".git/info/exclude"), ".tm-execution.json\n").unwrap();
        let marker = clean_path.join(".tm-execution.json");
        fs::write(&marker, r#"{"target":"fixture","state":"live"}"#).unwrap();
        let report = on_session_exit("session-clean", &clean_path)
            .expect("release clean tree with a remote workspace")
            .expect("clean tree is managed");
        assert_eq!(report.action, ReleaseAction::Kept, "{report:?}");
        assert!(marker.is_file());
        fs::write(&marker, r#"{"target":"fixture","state":"finished"}"#).unwrap();
        let report = on_session_exit("session-clean", &clean_path)
            .expect("release clean")
            .expect("clean tree is managed");
        assert_eq!(report.action, ReleaseAction::Removed, "{report:?}");
        assert!(!clean_path.exists(), "a published clean tree is removed");
        let registrations = git_stdout(&repo, &["worktree", "list", "--porcelain"]);
        assert!(
            !registrations.contains(&clean.managed.canonical_path),
            "stale registration after remove: {registrations}"
        );
        assert!(registrations.contains(&dirty.managed.canonical_path));
        assert!(
            git(
                &repo,
                &[
                    "show-ref",
                    "--verify",
                    &format!("refs/heads/{}", clean.managed.branch)
                ]
            )
            .is_err(),
            "the removed tree's merged branch is deleted"
        );

        // the ordinary finish: commit in the tree, push it to the branch the
        // work belongs on, and leave `tm/landed` with no upstream of its own.
        let landed =
            crate::commands::worktree::ensure(&repo, "landed", None, Some("HEAD"), false, false)
                .expect("create landed tree");
        let landed_path = PathBuf::from(&landed.managed.canonical_path);
        fs::write(landed_path.join("landed.txt"), "shipped\n").unwrap();
        git_ok(&landed_path, &["add", "landed.txt"]);
        git_ok(&landed_path, &["commit", "-qm", "land it"]);
        git_ok(
            &landed_path,
            &["push", "-q", "origin", "HEAD:refs/heads/main"],
        );
        let report = on_session_exit("session-landed", &landed_path)
            .expect("release landed")
            .expect("landed tree is managed");
        assert_eq!(report.action, ReleaseAction::Removed, "{report:?}");
        assert!(
            !landed_path.exists(),
            "work pushed to main is published, whatever the local branch is called"
        );
    }

    #[test]
    fn retirement_waits_for_dependency_writer_even_without_a_path_pin() {
        let (_home, _root, repo) = pending_repo();
        let created = crate::commands::worktree::ensure(
            &repo,
            "retire-dependencies",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let managed = created.managed;
        let path = Path::new(&managed.canonical_path);
        let service = open_for_path(path).unwrap().unwrap();
        let id = &managed.managed_worktree_id;
        let setup = service.worktree_setup_status(path).unwrap();
        let writer = service
            .admit_dependency_write(path, id, setup.generation.as_deref())
            .unwrap();

        let lock = service.lock().unwrap();
        let blocked = begin_retirement_locked(&service, &managed, false)
            .err()
            .expect("dependency writer must keep the checkout");
        assert!(blocked.to_string().contains("dependency setup or write"));
        assert_eq!(
            service.inspect_worktree(id).unwrap().lifecycle,
            ManagedLifecycle::Active
        );
        assert!(path.is_dir());

        drop(writer);
        let moved = begin_retirement_locked(&service, &managed, false).unwrap();
        assert!(moved.dest.join("tree").is_dir());
        assert!(!path.exists());
        finish_retirement(&service, moved, false, Some(lock)).unwrap();
    }

    /// A crash after the retirement rename leaves `ArchivePending` with the
    /// source already moved aside. A relaunch must finalize that stranded
    /// receipt the way the sweep does and recover the tree, instead of
    /// refusing through the whole window.
    #[test]
    fn relaunch_finalizes_pending_retirement_with_missing_source() {
        let (_home, _root, repo) = pending_repo();
        let created = crate::commands::worktree::ensure(
            &repo,
            "pending-relaunch",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let branch = git_stdout(&path, &["symbolic-ref", "HEAD"]);
        let head = git_stdout(&path, &["rev-parse", "HEAD"]);
        // strand exactly what a crash after the rename aside leaves behind:
        // pending receipt persisted, source moved into the entry, finish never
        // recorded. dropping the move releases the finalizer fence.
        let service = open_for_path(&path).unwrap().unwrap();
        let managed = service.find_managed_by_path(&path).unwrap().unwrap();
        // an older pending record at the same path has rank 1, so once the
        // current pending retirement finalizes to Archived (rank 0), reloading
        // by path instead of worktree id would pick the older record and abort
        // recovery.
        let mut stale = managed.clone();
        stale.managed_worktree_id = "wt_000000000000000000000000".to_string();
        stale.lifecycle = ManagedLifecycle::ArchivePending;
        stale.updated_at_ms = 0;
        service.persist_managed(&stale).unwrap();
        let moved = {
            let _lock = service.lock().unwrap();
            begin_retirement_locked(&service, &managed, false).unwrap()
        };
        drop(moved);
        assert!(!path.exists());
        let record: session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "resume-pending-owner", "pid": 1, "command": ["codex"],
            "cwd": path, "config_context": repo, "scope": "repo-pending-relaunch",
            "harness": "codex", "runner": "codex", "state": "exited",
            "started_at_ms": 1, "socket_path": "/tmp/pending-owner.sock",
            "pty_log_path": "/tmp/pending-owner.log", "events_path": "/tmp/pending-owner.events", "summary_path": "/tmp/pending-owner.md"
        })).unwrap();
        let recovered = recover_relaunch_worktree(&record).unwrap();
        assert_eq!(recovered.cwd, path, "{:?}", recovered.note);
        assert!(path.is_dir());
        assert_eq!(git_stdout(&path, &["symbolic-ref", "HEAD"]), branch);
        assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), head);
        let service = open_for_path(&path).unwrap().unwrap();
        let current = service.find_managed_by_path(&path).unwrap().unwrap();
        assert_eq!(current.lifecycle, ManagedLifecycle::Active);
        assert_ne!(current.managed_worktree_id, managed.managed_worktree_id);
        assert_eq!(
            service
                .inspect_worktree(&managed.managed_worktree_id)
                .unwrap()
                .lifecycle,
            ManagedLifecycle::Archived
        );

        // An active missing tree whose admin dir has no index file (or was
        // pruned) must also recover instead of failing diff-index against an
        // empty index.
        fs::remove_dir_all(&path).unwrap();
        let _ = fs::remove_file(Path::new(&current.git_dir).join("index"));
        let recovered = recover_relaunch_worktree(&record).unwrap();
        assert_eq!(recovered.cwd, path, "{:?}", recovered.note);
        assert!(path.is_dir());
    }

    /// Relaunch restore copies only paths absent in the new tree from a proven
    /// archive entry, and stays at zero for every custody failure
    /// (t-mw1iveld-18oq0 follow-up: retained scratch must come back, newer
    /// files must never be overwritten).
    #[test]
    fn relaunch_restore_copies_only_absent_files_from_a_proven_archive() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join(".archive");
        let entry = bin.join("tree-1-123");
        let tree = entry.join("tree");
        fs::create_dir_all(tree.join("scripts/tmp")).unwrap();
        fs::write(tree.join("scripts/tmp/probe.ts"), "probe\n").unwrap();
        fs::write(tree.join("kept.txt"), "old\n").unwrap();
        std::os::unix::fs::symlink("kept.txt", tree.join("link.txt")).unwrap();
        fs::write(
            entry.join(".tm-trash"),
            serde_json::json!({
                "version": 2, "worktree_id": "wt_restore1",
                "original_path": "/tmp/orig", "trashed_at_ms": 1,
                "pid": 1, "repository_path": "/tmp/repo",
            })
            .to_string(),
        )
        .unwrap();
        let target = root.path().join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("kept.txt"), "newer\n").unwrap();
        let record = |entry_path: &std::path::Path, retains: bool| {
            serde_json::from_value::<ManagedWorktree>(serde_json::json!({
                "managed_worktree_id": "wt_restore1", "repo_id": "r",
                "project_id": "p", "machine_id": "m",
                "canonical_path": "/tmp/orig", "git_dir": "/tmp/g",
                "branch": "tm/x", "requested_base": "abc", "created_head": "abc",
                "creator_actor": "t", "creation_operation": "op",
                "lifecycle": "archived", "ownership_version": 1,
                "created_at_ms": 1, "updated_at_ms": 1,
                "retirement": {
                    "entry_path": entry_path.to_string_lossy(),
                    "retains_files": retains, "prepared_at_ms": 1,
                },
            }))
            .unwrap()
        };
        let managed = record(&entry, true);
        assert_eq!(restore_relaunch_working_files(&managed, &target), 2);
        assert_eq!(
            fs::read(target.join("scripts/tmp/probe.ts")).unwrap(),
            b"probe\n"
        );
        assert_eq!(fs::read(target.join("kept.txt")).unwrap(), b"newer\n");
        assert_eq!(
            fs::read_link(target.join("link.txt")).unwrap(),
            PathBuf::from("kept.txt")
        );
        assert_eq!(
            restore_relaunch_working_files(&managed, &target),
            0,
            "a second run restores nothing: everything is present now"
        );
        // custody failures stay at zero: no retained files, a trash bin
        // entry, a marker naming another worktree, a missing tree.
        assert_eq!(
            restore_relaunch_working_files(&record(&entry, false), &target),
            0
        );
        let trash_bin = root.path().join(".trash");
        let trash_entry = trash_bin.join("tree-1-123");
        fs::create_dir_all(trash_entry.join("tree")).unwrap();
        fs::copy(entry.join(".tm-trash"), trash_entry.join(".tm-trash")).unwrap();
        assert_eq!(
            restore_relaunch_working_files(&record(&trash_entry, true), &target),
            0
        );
        fs::write(
            entry.join(".tm-trash"),
            serde_json::json!({
                "version": 2, "worktree_id": "wt_other",
                "original_path": "/tmp/orig", "trashed_at_ms": 1,
                "pid": 1, "repository_path": "/tmp/repo",
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(restore_relaunch_working_files(&managed, &target), 0);
        assert_eq!(
            restore_relaunch_working_files(&record(&bin.join("tree-absent-1"), true), &target),
            0
        );
    }

    /// End to end through relaunch recovery: a dirty tree with an untracked
    /// probe retires, then recovers with the probe restored, the tracked file
    /// at HEAD (the dirty version never clobbers it), and the note saying
    /// what came back.
    #[test]
    fn relaunch_recover_restores_retained_scratch_without_clobbering() {
        let (_home, _root, repo) = pending_repo();
        let created = crate::commands::worktree::ensure(
            &repo,
            "pending-restore",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        fs::write(path.join("README.md"), "dirty\n").unwrap();
        fs::create_dir_all(path.join("scripts/tmp")).unwrap();
        fs::write(path.join("scripts/tmp/probe.ts"), "probe\n").unwrap();
        let service = open_for_path(&path).unwrap().unwrap();
        let managed = service.find_managed_by_path(&path).unwrap().unwrap();
        let moved = {
            let _lock = service.lock().unwrap();
            // retained from the start, the way the sweep retires a dirty
            // tree: the entry lands in .archive (an explicit discard lands
            // in .trash and must stay note-only).
            begin_retirement_locked(&service, &managed, true).unwrap()
        };
        // complete the retirement the way the sweep does (the victim's
        // archive finished normally): the dirty tree keeps its retained
        // receipt instead of the crash-interrupted default.
        finish_retirement(&service, moved, false, None).unwrap();
        assert!(!path.exists());
        let record: session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "resume-restore-owner", "pid": 1, "command": ["codex"],
            "cwd": path, "config_context": repo, "scope": "repo-pending-restore",
            "harness": "codex", "runner": "codex", "state": "exited",
            "started_at_ms": 1, "socket_path": "/tmp/restore-owner.sock",
            "pty_log_path": "/tmp/restore-owner.log", "events_path": "/tmp/restore-owner.events", "summary_path": "/tmp/restore-owner.md"
        })).unwrap();
        let recovered = recover_relaunch_worktree(&record).unwrap();
        assert_eq!(recovered.cwd, path, "{:?}", recovered.note);
        assert!(path.is_dir());
        assert_eq!(
            fs::read(path.join("scripts/tmp/probe.ts")).unwrap(),
            b"probe\n"
        );
        assert_eq!(fs::read(path.join("README.md")).unwrap(), b"seed\n");
        let note = recovered.note.expect("recreate names its source");
        assert!(note.contains("Recovered 1 working file"), "{note}");
    }

    /// An agent that switched branches inside its tree leaves the registered
    /// branch behind the archived HEAD. Relaunch must recreate at the archive's
    /// pinned head, not the stale branch tip, and restore only its scratch.
    #[test]
    fn relaunch_recreates_at_the_archived_head_after_a_branch_switch() {
        let (_home, _root, repo) = pending_repo();
        let created = crate::commands::worktree::ensure(
            &repo,
            "pending-switched",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        git(&path, &["switch", "-c", "tm/switched-away"]).unwrap();
        fs::write(path.join("final.txt"), "final\n").unwrap();
        git(&path, &["add", "final.txt"]).unwrap();
        git(&path, &["commit", "-m", "final"]).unwrap();
        fs::create_dir_all(path.join("scripts/tmp")).unwrap();
        fs::write(path.join("scripts/tmp/probe.ts"), "probe\n").unwrap();
        let service = open_for_path(&path).unwrap().unwrap();
        let managed = service.find_managed_by_path(&path).unwrap().unwrap();
        let moved = {
            let _lock = service.lock().unwrap();
            begin_retirement_locked(&service, &managed, true).unwrap()
        };
        finish_retirement(&service, moved, false, None).unwrap();
        assert!(!path.exists());
        let record: session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "resume-switched-owner", "pid": 1, "command": ["codex"],
            "cwd": path, "config_context": repo, "scope": "repo-pending-switched",
            "harness": "codex", "runner": "codex", "state": "exited",
            "started_at_ms": 1, "socket_path": "/tmp/switched-owner.sock",
            "pty_log_path": "/tmp/switched-owner.log", "events_path": "/tmp/switched-owner.events", "summary_path": "/tmp/switched-owner.md"
        })).unwrap();
        let recovered = recover_relaunch_worktree(&record).unwrap();
        assert_eq!(recovered.cwd, path, "{:?}", recovered.note);
        assert_eq!(fs::read(path.join("final.txt")).unwrap(), b"final\n");
        assert_eq!(
            fs::read(path.join("scripts/tmp/probe.ts")).unwrap(),
            b"probe\n"
        );
    }

    /// An interrupted retirement whose rename landed owns its entry only. A
    /// husk recreated at the source path must not strand the receipt: the
    /// finish is recorded and the husk is left for an ordinary release.
    #[test]
    fn pending_retirement_finalizes_when_a_husk_reoccupies_the_source() {
        let (_home, _root, repo) = pending_repo();
        let created = crate::commands::worktree::ensure(
            &repo,
            "pending-husk",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let service = open_for_path(&path).unwrap().unwrap();
        let managed = service.find_managed_by_path(&path).unwrap().unwrap();
        let moved = {
            let _lock = service.lock().unwrap();
            begin_retirement_locked(&service, &managed, false).unwrap()
        };
        drop(moved);
        fs::create_dir_all(path.join("husk")).unwrap();
        let record: session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "resume-husk-owner", "pid": 1, "command": ["codex"],
            "cwd": path, "config_context": repo, "scope": "repo-pending-husk",
            "harness": "codex", "runner": "codex", "state": "exited",
            "started_at_ms": 1, "socket_path": "/tmp/husk-owner.sock",
            "pty_log_path": "/tmp/husk-owner.log", "events_path": "/tmp/husk-owner.events", "summary_path": "/tmp/husk-owner.md"
        })).unwrap();
        let managed = service.find_managed_by_path(&path).unwrap().unwrap();
        let finished =
            finalize_pending_retirement_for_relaunch(&service, &record, &managed, Duration::ZERO)
                .unwrap();
        assert_eq!(finished.lifecycle, ManagedLifecycle::Archived);
        assert!(path.join("husk").is_dir());

        // Reset to ArchivePending and verify both on_session_exit and the
        // sweep finalize a landed pending retirement when a non-git husk sits
        // at the source path.
        service.persist_managed(&managed).unwrap();
        let exited = on_session_exit("resume-husk-owner", &path)
            .unwrap()
            .expect("landed pending retirement resolves through receipt");
        assert_eq!(exited.action, ReleaseAction::Removed);
        assert_eq!(
            service
                .inspect_worktree(&managed.managed_worktree_id)
                .unwrap()
                .lifecycle,
            ManagedLifecycle::Archived
        );

        service.persist_managed(&managed).unwrap();
        let snapshot = drift_snapshot(vec![drift_row(&repo)], now_ms());
        sweep_with_snapshot(&snapshot, true, false).unwrap();
        assert_eq!(
            service
                .inspect_worktree(&managed.managed_worktree_id)
                .unwrap()
                .lifecycle,
            ManagedLifecycle::Archived
        );
        assert!(path.join("husk").is_dir());
    }

    /// A pending receipt whose path gained a new incarnation owns its trash
    /// entry only: the new tree is not managed, retiring it leaves the old
    /// receipt visible to the sweep, and the sweep finalizes it so its entry
    /// drains instead of being shadowed by the new incarnation's record.
    #[test]
    fn superseded_pending_receipt_neither_governs_nor_hides() {
        let (_home, _root, repo) = pending_repo();
        let created =
            crate::commands::worktree::ensure(&repo, "reused", None, Some("HEAD"), false, true)
                .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let service = open_for_path(&path).unwrap().unwrap();
        let old = service.find_managed_by_path(&path).unwrap().unwrap();
        let moved = {
            let _lock = service.lock().unwrap();
            begin_retirement_locked(&service, &old, false).unwrap()
        };
        drop(moved);
        // the retired tree's registration follows it into the entry.
        let entry = PathBuf::from(
            service
                .inspect_worktree(&old.managed_worktree_id)
                .unwrap()
                .retirement
                .unwrap()
                .entry_path,
        );
        fs::write(
            Path::new(&old.git_dir).join("gitdir"),
            format!("{}\n", entry.join("tree").join(".git").display()),
        )
        .unwrap();
        // the new incarnation has its own admin directory, as a recreated
        // tree does once the old registration is kept by its lock.
        let other = path.with_file_name("repo-reused-next");
        git_ok(
            &repo,
            &["worktree", "add", "--detach", &other.to_string_lossy()],
        );
        fs::rename(&other, &path).unwrap();
        let admin = PathBuf::from(git_stdout(
            &path,
            &["rev-parse", "--path-format=absolute", "--git-dir"],
        ));
        fs::write(
            admin.join("gitdir"),
            format!("{}\n", path.join(".git").display()),
        )
        .unwrap();
        fs::write(path.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();

        let status = service.worktree_setup_status(&path).unwrap_err();
        assert!(
            format!("{status:#}").contains("not a managed worktree"),
            "{status:#}"
        );

        let removed = release_unmanaged(&path, "reuse-owner", false).unwrap();
        assert_eq!(removed.action, ReleaseAction::Removed, "{removed:?}");
        let pending = service.find_managed_by_path(&path).unwrap().unwrap();
        assert_eq!(pending.managed_worktree_id, old.managed_worktree_id);
        assert_eq!(pending.lifecycle, ManagedLifecycle::ArchivePending);

        let snapshot = drift_snapshot(vec![drift_row(&repo)], now_ms());
        sweep_with_snapshot(&snapshot, true, false).unwrap();
        let finished = service.inspect_worktree(&old.managed_worktree_id).unwrap();
        assert_eq!(finished.lifecycle, ManagedLifecycle::Archived);
    }

    /// A tree whose git metadata was recreated has no index file. Retiring it
    /// must treat that as an empty index, not fail the copy.
    #[test]
    fn retirement_of_a_tree_without_an_index_file_proceeds() {
        let (_home, _root, repo) = pending_repo();
        let created =
            crate::commands::worktree::ensure(&repo, "no-index", None, Some("HEAD"), false, true)
                .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let index = git_stdout(
            &path,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        );
        fs::remove_file(&index).unwrap();
        match crate::recovery::preserve_tracked_worktree(
            &path.to_string_lossy(),
            "s-no-index",
            "probe",
        ) {
            crate::recovery::PreserveOutcome::Preserved { commit, .. } => {
                let files = git_stdout(&repo, &["ls-tree", "--name-only", &commit]);
                assert!(
                    !files.trim().is_empty(),
                    "preserve_tracked_worktree without an index file must seed from HEAD, not write an empty tree"
                );
            }
            other => panic!("expected Preserved, got {other:?}"),
        }
        git(
            &path,
            &[
                "worktree",
                "lock",
                "--reason",
                "team-machine:s-lapsed",
                &created.managed.canonical_path,
            ],
        )
        .unwrap();
        let live = LiveSessions {
            rows: vec![("s-lapsed".to_string(), repo.clone())],
            fleet: {
                let lock = OnceLock::new();
                let _ = lock.set(None);
                lock
            },
            owner_rows: Mutex::default(),
        };
        unlock_if_ours(&path, "sweep", &live).unwrap();
        assert_eq!(
            lock_reason(&path).unwrap().as_deref(),
            Some("team-machine:s-lapsed"),
            "a live holder's lock stays even when the tree is idle"
        );
        let service = open_for_path(&path).unwrap().unwrap();
        unlock_if_ours(&path, "s-lapsed", &live).unwrap();
        let managed = service.find_managed_by_path(&path).unwrap().unwrap();
        let moved = {
            let _lock = service.lock().unwrap();
            begin_retirement_locked(&service, &managed, true).unwrap()
        };
        assert!(!path.exists());
        assert!(
            !moved
                .pending
                .safety_refs
                .iter()
                .any(|refname| refname.ends_with("-index")),
            "missing index file must not record a bogus empty-tree *-index safety ref"
        );
        let head_ref = format!(
            "refs/recovery/worktrees/{}-head",
            managed.managed_worktree_id
        );
        assert!(
            restorable_source_paths(&repo, &moved.dest, &head_ref, Some(Instant::now())).is_err(),
            "expired compaction deadline must bound restorable_source_paths"
        );
        drop(moved);
    }

    /// A crash between the pending-receipt write and the rename aside leaves an
    /// `ArchivePending` record with its entry prepared and its source still
    /// standing. The real strand: the owner's `team-machine:` lock is still on
    /// the tree, and every release refuses the non-active lifecycle, so the
    /// verified clean tree sits on disk forever.
    fn pending_repo() -> (crate::machine::TempStateHome, tempfile::TempDir, PathBuf) {
        let home = crate::machine::TempStateHome::new();
        let root = tempfile::tempdir().expect("temp root");
        let repo = seeded_repo(root.path());
        (home, root, repo)
    }

    #[test]
    fn move_recreates_published_worktree_under_target_root_with_execution_record() {
        let (_home, fixture, repo) = pending_repo();
        let source = crate::commands::worktree::ensure(
            &repo,
            "move-source",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let source = PathBuf::from(source.managed.canonical_path);
        fs::write(source.join("work.txt"), "published work\n").unwrap();
        git_ok(&source, &["add", "work.txt"]);
        git_ok(&source, &["commit", "-qm", "work"]);
        git_ok(&source, &["push", "-q", "origin", "HEAD"]);
        fs::write(repo.join(".git/info/exclude"), ".tm-execution.json\n").unwrap();
        let execution = serde_json::json!({"target": "fixture", "state": "finished", "remote": "/builder/original-tree", "owner": "original-owner"});
        fs::write(
            source.join(".tm-execution.json"),
            serde_json::to_vec(&execution).unwrap(),
        )
        .unwrap();
        let transfer = move_worktree(&source).unwrap().unwrap();
        let transfer: MovedWorktree =
            serde_json::from_slice(&serde_json::to_vec(&transfer).unwrap()).unwrap();
        let target = fixture.path().join("target");
        git_ok(
            fixture.path(),
            &[
                "clone",
                "-q",
                "-b",
                "main",
                &fixture.path().join("origin.git").to_string_lossy(),
                &target.to_string_lossy(),
            ],
        );
        register_fixture_primary(&target);
        let planned = moved_worktree_path(&target, "session-moving", &transfer).unwrap();
        assert_eq!(
            planned.as_os_str(),
            managed_worktree_root()
                .unwrap()
                .join("target-move-session-moving")
                .as_os_str()
        );
        assert!(!planned.exists());
        let moved = recreate_moved_worktree(&target, "session-moving", &transfer).unwrap();
        assert_eq!(moved, planned);
        assert_eq!(
            fs::read_to_string(moved.join("work.txt")).unwrap(),
            "published work\n"
        );
        assert_eq!(git_stdout(&moved, &["rev-parse", "HEAD"]), transfer.base());
        assert_eq!(
            git_stdout(&moved, &["branch", "--show-current"]),
            transfer.branch
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &fs::read(moved.join(".tm-execution.json")).unwrap()
            )
            .unwrap(),
            execution
        );
        assert_eq!(
            recreate_moved_worktree(&target, "session-moving", &transfer).unwrap(),
            moved
        );
    }

    #[test]
    fn process_pins_reports_holder_and_excludes_self_and_shared_watchers() {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("tree");
        let other = root.path().join("tree-other");
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&other).unwrap();
        let canonical = fs::canonicalize(&tree).unwrap();
        let text = format!(
            "p{}\ncself\nn{}\np11\ncwatchman\nn{}\np13\ncmutagen\nn{}\np12\ncnode\nn{}\n",
            std::process::id(),
            tree.display(),
            tree.display(),
            tree.display(),
            tree.display()
        );
        let pins = ProcessPins {
            declared: OnceLock::from(Ok(Vec::new())),
            snapshot: OnceLock::new(),
            paths: Mutex::new(std::collections::HashMap::from([
                (canonical.clone(), Ok(parse_lsof_paths(&text))),
                (fs::canonicalize(&other).unwrap(), Ok(Vec::new())),
            ])),
        };
        assert_eq!(
            pins.hold_detail(&tree),
            Some(format!(
                "process PID 12 (node) holds files or cwd at {}",
                canonical.display()
            ))
        );
        assert_eq!(pins.hold_detail(&other), None);
        let excluded = format!(
            "p{}\ncself\nn{}\np11\ncwatchman\nn{}\np13\ncmutagen\nn{}\n",
            std::process::id(),
            tree.display(),
            tree.display(),
            tree.display()
        );
        let pins = ProcessPins {
            declared: OnceLock::from(Ok(Vec::new())),
            snapshot: OnceLock::new(),
            paths: Mutex::new(std::collections::HashMap::from([(
                canonical,
                Ok(parse_lsof_paths(&excluded)),
            )])),
        };
        assert!(!pins.pins(&tree));
    }

    /// A session record the sweep reads as live: its control socket answers
    /// probes. The record is aged past the startup grace so the sweep counts
    /// it live only through the socket, and the server reports each probe
    /// over the returned channel instead of joining a thread the sweep may
    /// never contact.
    #[cfg(unix)]
    fn live_session(
        id: &str,
        cwd: PathBuf,
    ) -> (
        crate::session::SessionRecord,
        crate::session::SessionGuard,
        std::sync::mpsc::Receiver<()>,
    ) {
        live_session_with(id, cwd, crate::harness::Harness::Codex)
    }

    #[cfg(unix)]
    fn live_session_with(
        id: &str,
        cwd: PathBuf,
        harness: crate::harness::Harness,
    ) -> (
        crate::session::SessionRecord,
        crate::session::SessionGuard,
        std::sync::mpsc::Receiver<()>,
    ) {
        // the guard stays alive in the caller: dropping it unlinks the
        // control socket, which is how a crashed session reads as
        // unreachable.
        let (mut record, guard) = crate::session::create_record_full(
            id.to_string(),
            std::process::id(),
            &[std::ffi::OsString::from("tm")],
            cwd,
            "repo".to_string(),
            harness,
            crate::session::SessionKind::Worker,
            crate::session::SessionBinding {
                permissions: Some("global:test".to_string()),
                ..Default::default()
            },
            None,
        )
        .expect("create live session record");
        // a live wrapper opens its event log before serving control probes.
        crate::events::EventLog::create(record.events_path.clone())
            .expect("publish readable live fixture events");
        record.started_at_ms = record.started_at_ms.saturating_sub(120_000);
        let live_path = crate::paths::record_path(&record.id).expect("live record path");
        crate::session::write_record_at(&live_path, &record).expect("age test record");
        let listener = std::os::unix::net::UnixListener::bind(&record.socket_path)
            .expect("bind live control socket");
        let (served_tx, served_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            // every release reads live rows again, one probe per release
            for _ in 0..64 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut line = String::new();
                let _ = std::io::BufReader::new(stream.try_clone().expect("clone"))
                    .read_line(&mut line);
                let _ = stream.write_all(b"ok\n");
                let _ = served_tx.send(());
            }
        });
        (record, guard, served_rx)
    }

    /// The sweep must contact a live owner's socket during the pass; fail
    /// fast instead of hanging when it does not.
    #[cfg(unix)]
    fn expect_probed(served: &std::sync::mpsc::Receiver<()>, id: &str) {
        served
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect(&format!("the sweep must probe live session {id}"));
    }

    #[test]
    #[cfg(unix)]
    fn execution_finish_preserves_registered_cotenant_outside_tree() {
        use std::os::unix::fs::PermissionsExt;

        let (_home, root, repo) = pending_repo();
        let adapter = root.path().join("adapter");
        fs::write(
            &adapter,
            "#!/bin/sh\nprintf invoked > adapter-called\nexit 73\n",
        )
        .unwrap();
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            crate::paths::state_dir()
                .unwrap()
                .join("config/engine.d/50-execution-fixture.yaml"),
            serde_json::to_vec(&serde_json::json!({
                "execution_targets": {"shared-fixture": {"label": "fixture", "adapter": adapter}}
            }))
            .unwrap(),
        )
        .unwrap();
        crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
        let created = crate::commands::worktree::ensure(
            &repo,
            "shared-execution",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let (mut finisher, finisher_guard, _) = live_session("s201", path.clone());
        let (mut holder, holder_guard, _) = live_session("s202", repo.clone());
        finisher.execution_target = Some(crate::execution_target::Binding {
            id: "shared-fixture".into(),
            adapter,
            config: serde_json::Value::Null,
            state: serde_json::Value::Null,
        });
        fs::write(
            path.join(".tm-execution.json"),
            r#"{"target":"shared-fixture","state":"live"}"#,
        )
        .unwrap();
        fs::write(path.join("README.md"), "cotenant edits\n").unwrap();
        let service = open_for_path(&path).unwrap().unwrap();
        let mut managed = service.find_managed_by_path(&path).unwrap().unwrap();
        managed.creator_session = Some(finisher.id.clone());
        let qualified = format!("{}@{}", holder.id, holder.machine_id.as_ref().unwrap());
        for attachment in [&holder.id, &qualified] {
            managed.attached_sessions = vec![attachment.clone()];
            service.persist_managed(&managed).unwrap();
            drop(crate::execution_target::finish(&finisher).unwrap());
            assert!(!path.join("adapter-called").exists());
            assert_eq!(
                fs::read(path.join("README.md")).unwrap(),
                b"cotenant edits\n"
            );
        }

        let holders = registered_holders(&path, Some(&finisher.id)).unwrap();
        assert!(holders.in_use);
        assert!(service.try_lock().unwrap().is_none());
        drop(holders);
        assert!(service.try_lock().unwrap().is_some());

        drop(finisher_guard);
        finisher.state = crate::state::State::Exited;
        finisher.exited_at_ms = Some(now_ms());
        session::write_record_at(&crate::paths::record_path(&finisher.id).unwrap(), &finisher)
            .unwrap();
        assert!(held_worktree_paths(&holder).unwrap().contains(&path));
        assert!(!registered_holders(&path, Some(&holder.id)).unwrap().in_use);
        assert!(crate::execution_target::finish(&holder).is_err());
        assert_eq!(fs::read(path.join("adapter-called")).unwrap(), b"invoked");
        fs::remove_file(path.join("adapter-called")).unwrap();

        drop(holder_guard);
        holder.state = crate::state::State::Exited;
        holder.exited_at_ms = Some(now_ms());
        session::write_record_at(&crate::paths::record_path(&holder.id).unwrap(), &holder).unwrap();
        assert!(crate::execution_target::finish(&finisher).is_err());
        assert_eq!(fs::read(path.join("adapter-called")).unwrap(), b"invoked");
        assert_eq!(
            fs::read(path.join("README.md")).unwrap(),
            b"cotenant edits\n"
        );
        fs::remove_file(path.join("adapter-called")).unwrap();

        managed.attached_sessions = vec![format!("{}@mc-unreachable", holder.id)];
        service.persist_managed(&managed).unwrap();
        drop(crate::execution_target::finish(&finisher).unwrap());
        assert!(!path.join("adapter-called").exists());

        let ledger = service
            .store_path()
            .join("worktrees")
            .join(format!("{}.json", managed.managed_worktree_id));
        fs::write(&ledger, "{").unwrap();
        assert!(crate::execution_target::finish(&finisher).is_err());
        assert!(!path.join("adapter-called").exists());
        assert_eq!(
            fs::read(path.join("README.md")).unwrap(),
            b"cotenant edits\n"
        );
        service.persist_managed(&managed).unwrap();
        let git_marker = fs::read(path.join(".git")).unwrap();
        fs::write(path.join(".git"), "invalid git directory\n").unwrap();
        assert!(registered_holders(&path, Some(&finisher.id)).is_err());
        assert!(!path.join("adapter-called").exists());
        fs::write(path.join(".git"), git_marker).unwrap();
    }

    /// The daemon sweep's strict unmanaged proof: a clean published tree idle
    /// past the clean grace (1h) is removed, while dirty, unpublished,
    /// locked, recently touched, and live-cwd trees are kept. Temp HOME, real
    /// repository, the real daemon pass (managed-only, applying).
    #[cfg(unix)]
    #[test]
    fn sweep_removes_only_strict_proof_unmanaged_trees() {
        // record reads validate the id: the sync listing silently drops
        // anything that is not a canonical session id.
        let pid = std::process::id();
        let holder_id = format!("ab-holder-{pid}");
        let cwd_id = format!("ab-cwdowner-{pid}");
        let holder_id = holder_id.as_str();
        let cwd_id = cwd_id.as_str();
        let (_home, root, repo) = pending_repo();

        // hand-made trees: plain `git worktree add`, no managed record.
        let tree = |name: &str| {
            let path = root.path().join(name);
            git_ok(
                &repo,
                &[
                    "worktree",
                    "add",
                    &path.to_string_lossy(),
                    "-b",
                    &format!("br-{name}"),
                ],
            );
            path
        };
        let old = tree("old-clean");
        let hours = tree("hours-clean");
        let dirty = tree("dirty");
        fs::write(dirty.join("scratch.txt"), "unsaved\n").unwrap();
        let unpub = tree("unpub");
        fs::write(unpub.join("mine.txt"), "mine\n").unwrap();
        git_ok(&unpub, &["add", "mine.txt"]);
        git_ok(&unpub, &["commit", "-qm", "mine"]);
        let locked = tree("locked");
        let recent = tree("recent");
        let cwd_live = tree("cwd-live");
        for branch in [
            "br-old-clean",
            "br-hours-clean",
            "br-dirty",
            "br-locked",
            "br-recent",
            "br-cwd-live",
        ] {
            git_ok(&repo, &["merge", "-q", "--ff-only", branch]);
        }
        git_ok(&repo, &["push", "-q", "origin", "HEAD:refs/heads/main"]);

        // a live lock holder elsewhere and a live session standing in its tree.
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let (_holder, _holder_guard, holder_probed) = live_session(holder_id, elsewhere.clone());
        lock_tree(&locked, holder_id).expect("lock the tree");
        let (_cwd_owner, _cwd_guard, cwd_probed) = live_session(cwd_id, cwd_live.clone());
        let service = crate::commands::worktree::open_service(&repo).unwrap();
        let created = crate::commands::worktree::ensure(
            &repo,
            "idle-live-creator",
            None,
            Some("HEAD"),
            false,
            false,
        )
        .unwrap();
        let managed_live = PathBuf::from(&created.managed.canonical_path);
        {
            let _lock = service.lock().unwrap();
            let mut record = service
                .inspect_worktree(&created.managed.managed_worktree_id)
                .unwrap();
            record.creator_session = Some(holder_id.to_owned());
            service.persist_managed(&record).unwrap();
        }
        lock_tree(&managed_live, holder_id).unwrap();

        let old_ms = now_ms().saturating_sub(26 * 60 * 60 * 1000);
        let hours_ms = now_ms().saturating_sub(2 * 60 * 60 * 1000);
        let row = |path: &Path, dirty_total: usize, unpub_count: u32, owner_at: u64| {
            drift::WorktreeDrift {
                unpublished_local_commits: Some(unpub_count),
                dirty: drift::DriftDirtySummary {
                    total: dirty_total,
                    untracked: dirty_total,
                    ..Default::default()
                },
                last_owner_session_id: Some("gone".to_string()),
                last_owner_at_ms: Some(owner_at),
                ..drift_row(path)
            }
        };
        let now = now_ms();
        let snapshot = drift_snapshot(
            vec![
                row(&old, 0, 0, old_ms),
                row(&hours, 0, 0, hours_ms),
                row(&dirty, 1, 0, old_ms),
                row(&unpub, 0, 1, old_ms),
                row(&locked, 0, 0, old_ms),
                row(&recent, 0, 0, now),
                row(&cwd_live, 0, 0, old_ms),
                row(&managed_live, 0, 0, old_ms),
            ],
            now,
        );

        // a dry run names the one removal and touches nothing.
        let dry = sweep_with_snapshot(&snapshot, false, false).expect("dry run");
        assert!(
            dry.rows.iter().any(
                |row| row.path == old.to_string_lossy() && row.action == ReleaseAction::Removed
            ),
            "dry run names the strict-proof removal: {dry:?}"
        );
        assert!(old.is_dir(), "a dry run removes nothing");
        expect_probed(&holder_probed, holder_id);
        expect_probed(&cwd_probed, cwd_id);

        // fresh sockets for the applying pass under the same ids.
        for id in [holder_id, cwd_id] {
            let _ = fs::remove_file(crate::paths::record_path(id).expect("live record path"));
            let _ = fs::remove_file(
                crate::paths::sessions_dir()
                    .expect("sessions dir")
                    .join(crate::paths::socket_file_name(id)),
            );
        }
        let (_holder, _holder_guard, holder_probed) = live_session(holder_id, elsewhere.clone());
        let (_cwd_owner, _cwd_guard, cwd_probed) = live_session(cwd_id, cwd_live.clone());
        let report = sweep_with_snapshot(&snapshot, true, false).expect("sweep");
        expect_probed(&holder_probed, holder_id);
        expect_probed(&cwd_probed, cwd_id);
        assert!(
            report.rows.iter().any(
                |row| row.path == old.to_string_lossy() && row.action == ReleaseAction::Removed
            ),
            "the strict-proof tree is removed: {report:?}"
        );
        assert!(!old.exists(), "the removed tree is gone");
        assert!(
            !hours.exists(),
            "a clean published tree past the clean grace is gone: {report:?}"
        );
        assert!(
            ref_missing(&repo, "refs/recovery/worktrees/unmanaged-old-clean"),
            "a clean tree writes no snapshot ref: {report:?}"
        );
        assert!(
            git(&repo, &["show-ref", "--verify", "refs/heads/br-old-clean"]).is_err(),
            "the removed tree's merged branch is deleted"
        );
        for (kept, why) in [
            (&dirty, "dirty work keeps the tree"),
            (&unpub, "unpublished commits keep the tree"),
            (&locked, "a lock keeps the tree"),
            (&recent, "a recent touch keeps the tree"),
            (&cwd_live, "a live cwd keeps the tree"),
            (
                &managed_live,
                "a live creator and lock keep an idle managed tree",
            ),
        ] {
            assert!(kept.is_dir(), "{why}: {}", kept.display());
            assert!(
                report.rows.iter().all(|row| {
                    row.path != kept.to_string_lossy() || row.action != ReleaseAction::Removed
                }),
                "{why}, but the sweep removed it: {report:?}"
            );
        }
        assert!(
            lock_reason(&locked).expect("read lock").is_some(),
            "the surviving lock is left alone"
        );
    }

    fn git_stdout(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-C"])
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed in {}",
            dir.display()
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn ref_missing(dir: &Path, refname: &str) -> bool {
        Command::new("git")
            .args(["-C"])
            .arg(dir)
            .args(["rev-parse", "--verify", "--quiet", refname])
            .output()
            .map(|output| !output.status.success())
            .unwrap_or(true)
    }

    fn seeded_repo(root: &Path) -> PathBuf {
        let origin = root.join("origin.git");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&origin)
            .status()
            .expect("init bare");
        init_fixture_repo(&repo);
        git_ok(&repo, &["config", "user.email", "t@t.test"]);
        git_ok(&repo, &["config", "user.name", "T"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "seed\n").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-qm", "seed"]);
        git_ok(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git_ok(&repo, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
        repo
    }

    #[test]
    fn incomplete_creation_with_authored_files_keeps_custody() {
        let _home = crate::machine::TempStateHome::new();
        let root = tempfile::tempdir().unwrap();
        let repo = seeded_repo(root.path());
        let created = crate::commands::worktree::ensure(
            &repo,
            "unfinished-custody",
            None,
            Some("HEAD"),
            false,
            false,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let service = open_for_custody(&repo).unwrap();
        let mut managed = created.managed;
        managed.lifecycle = ManagedLifecycle::Planned;
        service.persist_managed(&managed).unwrap();
        let receipt_path = service
            .store_path()
            .join("operations")
            .join(format!("{}.json", managed.creation_operation));
        let mut receipt: crate::git_operations::OperationReceipt =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        receipt.state = crate::git_operations::OperationState::Running;
        receipt.post = None;
        fs::write(receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        fs::remove_file(path.join("README.md")).unwrap();
        let observe = || {
            ReleaseObservation::read_with(&service, &path, &drift::RemoteRefs::default()).unwrap()
        };
        assert!(unwritten_creation(&service, &path, &managed, &observe()));
        fs::write(path.join("draft"), "authored work").unwrap();
        assert!(!unwritten_creation(&service, &path, &managed, &observe()));
        assert_eq!(fs::read(path.join("draft")).unwrap(), b"authored work");
    }

    #[cfg(unix)]
    #[test]
    fn handoff_custody_ignores_creator_tree_with_missing_git_registration() {
        let _home = crate::machine::TempStateHome::new();
        let root = tempfile::tempdir().unwrap();
        let repo = seeded_repo(root.path());
        let (target, _guard, _) = live_session("s-predecessor", repo.clone());
        let service = open_for_custody(&repo).unwrap();
        let create = |slug| {
            let created =
                crate::commands::worktree::ensure(&repo, slug, None, Some("HEAD"), false, false)
                    .unwrap();
            let mut managed = created.managed;
            managed.creator_session = Some(target.id.clone());
            service.persist_managed(&managed).unwrap();
            fs::write(Path::new(&managed.canonical_path).join("draft"), slug).unwrap();
            managed
        };
        let intact = create("intact");
        let orphaned = create("orphaned");
        fs::remove_dir_all(&orphaned.git_dir).unwrap();
        assert!(git(Path::new(&orphaned.canonical_path), &["rev-parse", "HEAD"]).is_err());

        let custody = SuccessorCustody::capture(&target).unwrap();
        assert_eq!(custody.trees.len(), 1);
        assert_eq!(custody.trees[0].managed.as_ref(), Some(&intact));
        assert_eq!(
            fs::read(Path::new(&orphaned.canonical_path).join("draft")).unwrap(),
            b"orphaned"
        );
    }

    #[test]
    fn cloud_off_fleet_load_keeps_omitted_online_holder_waiting_while_owner_row_and_complete_snapshot_decide()
     {
        use std::io::Write;
        let _home = crate::machine::TempStateHome::new();
        let _machine = crate::machine::Machine::load_or_init().expect("init local machine");
        let tree = tempfile::tempdir().expect("holder tree");
        init_fixture_repo(tree.path());
        for id in ["s103", "s104", "s105", "s106"] {
            crate::session_move::set_owner(id, "mc-peer", None).unwrap();
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        std::fs::write(
            crate::paths::serve_info_path().expect("serve.info path"),
            serde_json::to_vec(&crate::serve::ServeInfo {
                pid: std::process::id(),
                addr: listener.local_addr().expect("fixture addr").to_string(),
                token: None,
                isolated: false,
            })
            .expect("serve.info json"),
        )
        .expect("write serve.info");

        std::thread::spawn(move || {
            let (mut stream, _) = crate::test_loopback::accept_http_request(
                &listener,
                &format!(
                    "GET /api/sessions?all=true&ended=false&recent_exited={}&kind=all ",
                    crate::fleet::MAX_SESSIONS_PER_MACHINE
                ),
            );
            let sessions = serde_json::to_vec(&serde_json::json!([
                {
                    "id": "s101",
                    "machine_id": "mc-peer",
                    "live": false,
                    "liveness": crate::fleet::Liveness::local(false, 1_000),
                },
                {
                    "id": "s102",
                    "machine_id": "mc-peer",
                    "live": true,
                    "liveness": crate::fleet::Liveness::local(true, 1_000),
                },
                {
                    "id": "s103",
                    "machine_id": "mc-peer",
                    "live": false,
                    "liveness": null,
                },
                {
                    "id": "s106",
                    "machine_id": "mc-peer",
                    "live": false,
                    "liveness": null,
                }
            ]))
            .unwrap();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                sessions.len()
            );
            let _ = stream.write_all(&sessions);

            let (mut stream, _) =
                crate::test_loopback::accept_http_request(&listener, "GET /api/sessions/s103 ");
            let owner_dead = serde_json::to_vec(&serde_json::json!({
                "id": "s103",
                "machine_id": "mc-peer",
                "live": false,
                "liveness": crate::fleet::Liveness::local(false, 1_000),
            }))
            .unwrap();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                owner_dead.len()
            );
            let _ = stream.write_all(&owner_dead);

            let (mut stream, _) =
                crate::test_loopback::accept_http_request(&listener, "GET /api/sessions/s104 ");
            let owner_live = serde_json::to_vec(&serde_json::json!({
                "id": "s104",
                "machine_id": "mc-peer",
                "live": true,
                "liveness": crate::fleet::Liveness::local(true, 1_000),
            }))
            .unwrap();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                owner_live.len()
            );
            let _ = stream.write_all(&owner_live);

            let (mut stream, _) =
                crate::test_loopback::accept_http_request(&listener, "GET /api/sessions/s105 ");
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            );

            let (mut stream, _) =
                crate::test_loopback::accept_http_request(&listener, "GET /api/sessions/s106 ");
            let mirrored_fallback = serde_json::to_vec(&serde_json::json!({
                "id": "s106",
                "machine_id": "mc-peer",
                "live": false,
                "liveness": null,
            }))
            .unwrap();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                mirrored_fallback.len()
            );
            let _ = stream.write_all(&mirrored_fallback);

            let (mut stream, _) = crate::test_loopback::accept_http_request(
                &listener,
                &format!(
                    "GET /api/sessions?all=true&ended=false&recent_exited={}&kind=all ",
                    crate::fleet::MAX_SESSIONS_PER_MACHINE
                ),
            );
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                sessions.len()
            );
            let _ = stream.write_all(&sessions);
        });

        let fleet = FleetSessions::load().expect("cloud-off fleet load");
        let live = LiveSessions {
            rows: Vec::new(),
            fleet: {
                let lock = OnceLock::new();
                let _ = lock.set(Some(fleet));
                lock
            },
            owner_rows: Mutex::default(),
        };
        let holders = vec![
            "s101".to_string(),
            "s102".to_string(),
            "s103@mc-peer".to_string(),
            "s104@mc-peer".to_string(),
            "s105@mc-peer".to_string(),
            "s106@mc-peer".to_string(),
        ];
        live.add_owner_rows(&holders, FleetSessions::owner_row);

        // Omitted holder or unprobed mirrored offline row on peer with projection_state: None -> WaitingForPeer (never Dead).
        for id in ["s105", "s105@mc-peer", "s106", "s106@mc-peer"] {
            assert_eq!(
                live.holder_state(id).unwrap(),
                HolderState::WaitingForPeer,
                "holder {id} must stay WaitingForPeer without authoritative complete owner liveness"
            );
        }

        // Explicit complete dead/live rows in /api/sessions or /api/sessions/{id} resolve authoritatively.
        assert_eq!(live.holder_state("s101").unwrap(), HolderState::Dead);
        assert_eq!(live.holder_state("s102").unwrap(), HolderState::Live);
        assert_eq!(live.holder_state("s103").unwrap(), HolderState::Dead);
        assert_eq!(
            live.holder_state("s103@mc-peer").unwrap(),
            HolderState::Dead
        );
        assert_eq!(live.holder_state("s104").unwrap(), HolderState::Live);
        assert_eq!(
            live.holder_state("s104@mc-peer").unwrap(),
            HolderState::Live
        );
        assert_eq!(
            live.holder_state("s102@old-machine").unwrap(),
            HolderState::Live
        );

        // An omitted holder is not an authoritative dead verdict.
        let complete_control = LiveSessions {
            rows: Vec::new(),
            fleet: {
                let lock = OnceLock::new();
                let _ = lock.set(Some(FleetSessions {
                    truncated: false,
                    sessions: Vec::new(),
                }));
                lock
            },
            owner_rows: Mutex::default(),
        };
        assert_eq!(
            complete_control.holder_state("s105").unwrap(),
            HolderState::WaitingForPeer
        );
        complete_control.add_owner_rows(&["s107".to_string()], |id, machine| {
            assert_eq!(id, "s107");
            assert_eq!(machine, None);
            Some(FleetSession {
                id: id.to_string(),
                machine_id: Some("mc-peer".to_string()),
                live: false,
                liveness: Some(crate::fleet::Liveness::local(false, 1_000)),
            })
        });
        assert_eq!(
            complete_control.holder_state("s107").unwrap(),
            HolderState::Dead
        );
        let root = tempfile::tempdir().unwrap();
        let repo = seeded_repo(root.path());
        let created = crate::commands::worktree::ensure(
            &repo,
            "remote-holder",
            None,
            Some("HEAD"),
            false,
            false,
        )
        .unwrap();
        let path = Path::new(&created.managed.canonical_path);
        attach_launch(path, "s999", Some("s102")).unwrap();
        let service = crate::commands::worktree::open_service(&repo).unwrap();
        let attached = service
            .inspect_worktree(&created.managed.managed_worktree_id)
            .unwrap();
        assert!(
            attached
                .attached_sessions
                .contains(&"s102@mc-peer".to_string())
        );
        assert_eq!(
            lock_reason(path).unwrap().as_deref(),
            Some("team-machine:s102@mc-peer")
        );
        git(path, &["worktree", "unlock", &path.to_string_lossy()]).unwrap();
        for holder in ["s105", "s105@mc-peer"] {
            let mut managed = created.managed.clone();
            managed.attached_sessions = vec![holder.to_string()];
            assert!(
                matches!(
                    release_hold(
                        path,
                        Some(&managed),
                        &complete_control,
                        &ProcessPins::load(),
                        None
                    )
                    .unwrap(),
                    Hold::Held(_)
                ),
                "an unknown remote holder must keep a clean tree: {holder}"
            );
            managed.attached_sessions.clear();
            managed.creator_session = Some(holder.to_string());
            assert!(
                matches!(
                    release_hold(
                        path,
                        Some(&managed),
                        &complete_control,
                        &ProcessPins::load(),
                        None
                    )
                    .unwrap(),
                    Hold::Held(_)
                ),
                "an unknown remote creator must keep a clean tree: {holder}"
            );
        }
    }

    /// A branch pushed to a remote with a narrow fetch refspec leaves no
    /// remote-tracking ref behind, so the local proofs read it as unpublished
    /// even with an upstream configured; the remote listing settles it.
    #[test]
    fn pushed_branch_on_a_narrow_refspec_remote_is_published() {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("origin.git");
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        git_ok(root.path(), &["init", "-q", "--bare", "origin.git"]);
        git_ok(&work, &["init", "-q", "-b", "main"]);
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.test"];
        let commit = |message: &str| {
            let mut args = identity.to_vec();
            args.extend([
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                message,
            ]);
            git_ok(&work, &args);
        };
        git_ok(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git_ok(
            &work,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/main:refs/remotes/origin/main",
            ],
        );
        commit("base");
        git_ok(&work, &["push", "-q", "origin", "main"]);
        git_ok(&work, &["fetch", "-q", "origin"]);
        git_ok(
            &work,
            &["switch", "-q", "-c", "tm/work", "--track", "origin/main"],
        );
        commit("work");
        assert!(locally_unpublished(&work));
        assert!(drift::unpublished_local_commits(&work) != Some(0));
        git_ok(&work, &["push", "-q", "-u", "origin", "tm/work"]);
        assert!(
            locally_unpublished(&work),
            "the narrow refspec stores no tracking ref"
        );
        assert!(drift::unpublished_local_commits(&work) == Some(0));
        commit("more");
        assert!(drift::unpublished_local_commits(&work) != Some(0));
    }

    #[cfg(unix)]
    #[test]
    fn finishing_worker_respects_live_parent_worktree_custody() {
        let _home = crate::machine::TempStateHome::new();
        let root = tempfile::tempdir().unwrap();
        let repo = seeded_repo(root.path());
        let created = crate::commands::worktree::ensure(
            &repo,
            "parent-custody",
            None,
            Some("HEAD"),
            false,
            false,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let (parent, _parent_guard, _) = live_session("s-parent-custody", repo.clone());
        let (mut child, _child_guard, _) = live_session("s-child-custody", path.clone());
        child.parent_id = Some(parent.id.clone());
        crate::session::write_record_at(&crate::paths::record_path(&child.id).unwrap(), &child)
            .unwrap();
        let (mut helper, _helper_guard, _) = live_session("s-helper-custody", repo.clone());
        helper.parent_id = Some(child.id.clone());
        crate::session::write_record_at(&crate::paths::record_path(&helper.id).unwrap(), &helper)
            .unwrap();
        let live = LiveSessions::load().unwrap();
        let mut managed = created.managed;
        managed.creator_session = Some(parent.id.clone());
        managed.attached_sessions = vec![parent.id.clone(), child.id.clone()];
        let mut tree = CustodyTree {
            repository: repo,
            path: path.clone(),
            managed: Some(managed),
            lock: None,
        };
        assert!(finish_tree_kept(&live, &tree, &child.id).unwrap());
        assert!(matches!(
            release_hold(
                &path,
                tree.managed.as_ref(),
                &live,
                &ProcessPins::load(),
                Some(&child.id)
            )
            .unwrap(),
            Hold::Held(_)
        ));
        let managed = tree.managed.as_mut().unwrap();
        managed.creator_session = Some(child.id.clone());
        managed.attached_sessions = vec![child.id.clone(), helper.id.clone()];
        assert!(!finish_tree_kept(&live, &tree, &child.id).unwrap());
    }

    #[test]
    fn remote_successor_acquires_custody_only_with_owner_authority() {
        use crate::authorization::{Action, Actor, ActorGrant, ActorKind};
        use crate::config_engine::{PermissionScope, RelationshipScope};

        let _home = crate::machine::TempStateHome::new();
        let root = tempfile::tempdir().unwrap();
        let repo = seeded_repo(root.path());
        let created = crate::commands::worktree::ensure(
            &repo,
            "remote-successor",
            None,
            Some("HEAD"),
            false,
            false,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        fs::write(path.join("untracked"), "authored work").unwrap();
        let (target, _guard, _) = live_session("s-predecessor", path.clone());
        let targets = [target];
        let successor = "s123";
        let peer = "mc-peer";
        let service = open_for_custody(&repo).unwrap();

        let authority = |_: &ManagedWorktree, id: &str, machine: &str| {
            let mut actor = Actor::unprivileged(ActorKind::AgentSession, id, session::now_ms());
            actor.machine_id = Some(machine.into());
            Ok(actor)
        };
        let read = || service.existing_worktree_source(&path).unwrap();
        let before = read();
        assert!(adopt_trees_for_remote_successor(&targets, successor, peer, &authority).is_err());
        assert_eq!(read(), before);

        let granted = |source: &ManagedWorktree, id: &str, machine: &str| {
            let mut actor = authority(source, id, machine)?;
            actor.grants.push(ActorGrant {
                action: Action::WorkspaceWrite.as_str().into(),
                scope: PermissionScope::Relationship(RelationshipScope::Network),
            });
            Ok(actor)
        };
        adopt_trees_for_remote_successor(&targets, successor, peer, &granted).unwrap();
        let after = read();
        assert!(
            after
                .attached_sessions
                .contains(&format!("{successor}@{peer}"))
        );
        assert_eq!(after.ownership_version, before.ownership_version + 1);
        assert_eq!(
            fs::read_to_string(path.join("untracked")).unwrap(),
            "authored work"
        );
        adopt_trees_for_remote_successor(&targets, successor, peer, &authority).unwrap();
        assert_eq!(read(), after);
    }

    /// a locked registered tree whose directory is gone under a present parent
    /// holds nothing to carry, but one whose parent is gone too may sit on an
    /// unmounted volume that returns with unpublished work, so it is never
    /// proven gone: a handoff refuses before launch and a finish keeps it.
    #[cfg(unix)]
    #[test]
    fn custody_inventory_skips_a_vanished_tree_but_not_an_absent_volume() {
        let _home = crate::machine::TempStateHome::new();
        let root = tempfile::tempdir().expect("temp root");
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_fixture_repo(&repo);
        git_ok(&repo, &["config", "user.email", "t@t.test"]);
        git_ok(&repo, &["config", "user.name", "T"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "seed\n").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-qm", "seed"]);
        let volume = root.path().join("volume");
        let vanished = volume.join("vanished");
        let stranded = volume.join("nested").join("stranded");
        fs::create_dir_all(stranded.parent().unwrap()).unwrap();
        let holder = "s-custody-holder";
        for tree in [&vanished, &stranded] {
            git_ok(
                &repo,
                &["worktree", "add", "-q", "--detach", &tree.to_string_lossy()],
            );
            git_ok(
                &repo,
                &[
                    "worktree",
                    "lock",
                    "--reason",
                    &format!("{LOCK_REASON_PREFIX}{holder}"),
                    &tree.to_string_lossy(),
                ],
            );
        }
        let (record, _guard, _probed) = live_session(holder, repo.clone());
        let targets = [record];
        let present = |trees: &[CustodyTree]| -> Vec<PathBuf> {
            trees.iter().map(|tree| tree.path.clone()).collect()
        };
        let canonical = |path: &Path| {
            fs::canonicalize(path.parent().unwrap())
                .unwrap()
                .join(path.file_name().unwrap())
        };
        // both trees stand but belong to the session only by lock: both carried.
        let standing = successor_custody_inventory(&targets, true).unwrap();
        assert_eq!(standing.len(), 2, "{:?}", present(&standing));

        let stranded_path = canonical(&stranded);
        fs::remove_dir_all(&vanished).unwrap();
        let after_delete = successor_custody_inventory(&targets, true).unwrap();
        assert_eq!(
            present(&after_delete),
            vec![stranded_path.clone()],
            "a tree deleted under a present parent is skipped"
        );

        fs::remove_dir_all(volume.join("nested")).unwrap();
        let error = successor_custody_inventory(&targets, true)
            .expect_err("a tree under an absent parent is not proven gone");
        assert!(error.to_string().contains("cannot prove"), "{error:#}");
        let finishing = successor_custody_inventory(&targets, false).unwrap();
        assert_eq!(present(&finishing), vec![stranded_path]);
    }

    /// a child of the empty directory an unmount leaves at a configured mount
    /// point reads Unknown, not Gone; the same child with no mount declared
    /// (or with the volume mounted) is a deleted tree.
    #[cfg(unix)]
    #[test]
    fn tree_under_an_unmounted_storage_mount_is_not_gone() {
        let root = tempfile::tempdir().expect("temp root");
        let mountpoint = root.path().join("mnt");
        fs::create_dir_all(&mountpoint).unwrap();
        let tree = mountpoint.join("tree");
        assert_eq!(tree_directory(&tree, &[]), TreeDirectory::Gone);
        assert_eq!(
            tree_directory(&tree, &[mountpoint]),
            TreeDirectory::Unknown,
            "an empty directory is not the declared mount"
        );
    }

    #[cfg(unix)]
    #[test]
    fn finish_worktree_treats_unchanged_content_filter_rewrite_as_clean() {
        let root = tempfile::tempdir().expect("temp root");
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@e"])
                .args(args)
                .status()
                .expect("git run");
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "filter.smudgetest.clean", "tr A-Z a-z"]);
        git(&["config", "filter.smudgetest.smudge", "tr a-z A-Z"]);
        fs::write(
            repo.join(".gitattributes"),
            "generated.ts filter=smudgetest
",
        )
        .unwrap();
        fs::write(
            repo.join("generated.ts"),
            "export const x = 1;
",
        )
        .unwrap();
        git(&["add", ".gitattributes", "generated.ts"]);
        git(&["commit", "-q", "-m", "init"]);

        // writing clean-form bytes directly creates a size/stat mismatch vs smudged checkout
        // that status --porcelain=v1 flags as unstaged M while diff HEAD sees identical content.
        fs::write(
            repo.join("generated.ts"),
            "export const x = 1;
",
        )
        .unwrap();
        assert!(
            !finish_worktree_is_dirty(&repo),
            "unchanged clean content must not block finish"
        );

        fs::write(
            repo.join("generated.ts"),
            "export const x = 2;
",
        )
        .unwrap();
        assert!(
            finish_worktree_is_dirty(&repo),
            "real content change must still block finish"
        );
    }

    #[test]
    fn orphan_marker_keeps_unproven_entry_and_reconciles_proven_custody() {
        let (_home, root, repo) = pending_repo();
        let created =
            crate::commands::worktree::ensure(&repo, "orphan", None, Some("HEAD"), false, false)
                .expect("create tree");
        let tree = PathBuf::from(&created.managed.canonical_path);
        fs::write(tree.join("evidence.txt"), "keep\n").unwrap();
        on_explicit_remove("session-orphan", &tree)
            .expect("remove")
            .expect("tree is managed");
        let service = crate::commands::worktree::open_service(&repo).expect("open service");
        let record = service
            .inspect_worktree(&created.managed.managed_worktree_id)
            .expect("record");
        let entry = PathBuf::from(&record.retirement.as_ref().expect("receipt").entry_path);
        let worktree_root = entry.parent().unwrap().parent().unwrap();
        let archive = worktree_root.join(".archive");
        fs::create_dir_all(&archive).unwrap();

        // Marker-only orphan whose registry record is missing from an existing repository_path.
        let orphan = archive.join("example-app-orphan-1-1");
        fs::create_dir_all(&orphan).unwrap();
        let old_ts = now_ms().saturating_sub(30 * 24 * 60 * 60 * 1000);
        let orphan_marker = TrashMarker {
            version: TRASH_MARKER_VERSION,
            worktree_id: Some("wt_000000000000000000missing".into()),
            original_path: "/tmp/missing-orphan".into(),
            trashed_at_ms: old_ts,
            pid: 1,
            repository_path: Some(repo.to_string_lossy().into_owned()),
            repo_id: None,
        };
        fs::write(
            orphan.join(TRASH_MARKER_FILE),
            serde_json::to_vec(&orphan_marker).unwrap(),
        )
        .unwrap();

        for apply in [false, true] {
            let report = prune_retired_entry(&orphan, apply).expect("prune must not ENOENT");
            assert_eq!(report.rows.len(), 1, "{report:?}");
            assert_eq!(report.rows[0].action, ReleaseAction::Kept, "{report:?}");
            assert!(orphan.join(TRASH_MARKER_FILE).is_file());
        }
        let sweep_report =
            prune_retired_entry_scoped(&orphan, true, true).expect("sweep unit must keep");
        assert_eq!(sweep_report.rows[0].action, ReleaseAction::Kept);
        assert!(orphan.join(TRASH_MARKER_FILE).is_file());

        // Attached record still refuses explicit prune --entry, while sweep unit keeps cleanly.
        let mut attached = record.clone();
        attached.attached_sessions = vec!["s123".into()];
        service.persist_managed(&attached).unwrap();
        assert!(prune_retired_entry(&entry, true).is_err());
        let attached_sweep =
            prune_retired_entry_scoped(&entry, true, true).expect("sweep unit keeps attached");
        assert_eq!(attached_sweep.rows[0].action, ReleaseAction::Kept);
        service.persist_managed(&record).unwrap();

        // Superseded marker-only orphan pointing to a replaced checkout still reconciles to .held
        // when another registered checkout holds the later Archived receipt.
        let replaced_repo = root.path().join("replaced-repo");
        fs::create_dir_all(&replaced_repo).unwrap();
        git_ok(&replaced_repo, &["init", "-q"]);
        let superseded = archive.join("orphan-superseded-1-1");
        fs::create_dir_all(&superseded).unwrap();
        let superseded_marker = TrashMarker {
            version: TRASH_MARKER_VERSION,
            worktree_id: Some(record.managed_worktree_id.clone()),
            original_path: record.canonical_path.clone(),
            trashed_at_ms: record.retirement.as_ref().unwrap().prepared_at_ms - 1,
            pid: 1,
            repository_path: Some(replaced_repo.to_string_lossy().into_owned()),
            repo_id: Some("replaced-repo-id".into()),
        };
        fs::write(
            superseded.join(TRASH_MARKER_FILE),
            serde_json::to_vec(&superseded_marker).unwrap(),
        )
        .unwrap();
        let reconciled =
            prune_retired_entry(&superseded, true).expect("reconcile via configured project");
        assert_eq!(reconciled.rows[0].action, ReleaseAction::Removed);
        assert!(!superseded.exists());
        assert!(worktree_root.join(".held").is_dir());
    }

    #[test]
    fn expired_archive_rechecks_publication_after_a_salvage_failure() {
        let (_home, root, repo) = pending_repo();
        git_ok(
            &repo,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                &root.path().join("unwritable-origin").to_string_lossy(),
            ],
        );
        let created = crate::commands::worktree::ensure(
            &repo,
            "expired-archive",
            None,
            Some("HEAD"),
            false,
            false,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        fs::write(path.join("local-note.txt"), "owner work\n").unwrap();
        on_explicit_remove("session-expired-archive", &path)
            .unwrap()
            .unwrap();
        let service = crate::commands::worktree::open_service(&repo).unwrap();
        let record = service
            .inspect_worktree(&created.managed.managed_worktree_id)
            .unwrap();
        let entry = PathBuf::from(record.retirement.unwrap().entry_path);
        assert_eq!(entry.parent().unwrap().file_name().unwrap(), ".archive");
        let mut marker = trash_marker(&entry).unwrap();
        marker.trashed_at_ms = now_ms().saturating_sub(7 * 24 * 3_600_000);
        fs::write(
            entry.join(TRASH_MARKER_FILE),
            serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
        fs::write(entry.join(ARCHIVE_SALVAGE_FAILED_FILE), "push refused\n").unwrap();

        let drain = || {
            let mut report = SweepReport::default();
            assert!(drain_retired_entries(
                &mut report,
                &mut |_| true,
                &mut |path, _| Command::new("rm").args(["-rf", "--"]).arg(path).output(),
                &ProcessPins::load(),
                entry.parent().unwrap(),
                3_600_000,
                3_600_000,
                true,
                vec![entry.clone()],
                &drift::RemoteRefs::default(),
                DrainMode::Delete,
            ));
            report
        };
        let note = entry.join("tree/local-note.txt");
        let kept = drain();
        assert_eq!(kept.rows[0].action, ReleaseAction::Kept, "{kept:?}");
        assert_eq!(fs::read_to_string(&note).unwrap(), "owner work\n");

        fs::remove_file(note).unwrap();
        let retired = drain();
        assert_eq!(
            retired.rows[0].action,
            ReleaseAction::Removed,
            "{retired:?}"
        );
        assert!(!entry.exists());
        assert!(!ref_missing(
            &repo,
            &format!(
                "refs/recovery/worktrees/{}-head",
                created.managed.managed_worktree_id
            )
        ));
    }

    #[test]
    fn expired_orphan_entry_drains_only_after_its_source_reaches_origin() {
        let (_home, root, repo) = pending_repo();
        let origin = root.path().join("origin.git");
        git_ok(
            &repo,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                &root.path().join("unwritable-origin").to_string_lossy(),
            ],
        );
        let created = crate::commands::worktree::ensure(
            &repo,
            "orphan-drain",
            None,
            Some("HEAD"),
            false,
            false,
        )
        .unwrap();
        let id = created.managed.managed_worktree_id.clone();
        let path = PathBuf::from(&created.managed.canonical_path);
        fs::write(path.join("work.txt"), "committed\n").unwrap();
        std::os::unix::fs::symlink("work.txt", path.join("work-link")).unwrap();
        git_ok(&path, &["add", "work.txt", "work-link"]);
        git_ok(&path, &["commit", "-qm", "work"]);
        fs::write(path.join("local-note.txt"), "owner work\n").unwrap();
        on_explicit_remove("session-orphan-drain", &path)
            .unwrap()
            .unwrap();
        let service = crate::commands::worktree::open_service(&repo).unwrap();
        let entry = PathBuf::from(
            service
                .inspect_worktree(&id)
                .unwrap()
                .retirement
                .unwrap()
                .entry_path,
        );
        let mut marker = trash_marker(&entry).unwrap();
        assert!(marker.repo_id.is_some());
        marker.trashed_at_ms = now_ms().saturating_sub(7 * 24 * 3_600_000);
        fs::write(
            entry.join(TRASH_MARKER_FILE),
            serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
        // an older age prune dropped the receipt while its entry was still there.
        let aside = entry.with_file_name("aside");
        fs::rename(&entry, &aside).unwrap();
        assert_eq!(service.prune_archived_managed(1, u64::MAX).unwrap(), 1);
        fs::rename(&aside, &entry).unwrap();
        assert!(is_record_missing(&service, &id));

        let drain = |mode: DrainMode<'_>| {
            let mut report = SweepReport::default();
            assert!(drain_retired_entries(
                &mut report,
                &mut |_| true,
                &mut |path, _| Command::new("rm").args(["-rf", "--"]).arg(path).output(),
                &ProcessPins::load(),
                entry.parent().unwrap(),
                3_600_000,
                3_600_000,
                true,
                vec![entry.clone()],
                &drift::RemoteRefs::default(),
                mode,
            ));
            assert_eq!(report.rows.len(), 1, "{report:?}");
            report.rows.remove(0)
        };
        let planned = drain(DrainMode::Plan);
        assert_eq!(planned.action, ReleaseAction::Removed, "{planned:?}");
        assert!(planned.detail.contains("salvages"), "{planned:?}");
        let unsalvaged = drain(DrainMode::Delete);
        assert_eq!(unsalvaged.action, ReleaseAction::Kept, "{unsalvaged:?}");
        assert!(unsalvaged.detail.contains("not salvaged"), "{unsalvaged:?}");
        assert!(entry.join("tree/local-note.txt").is_file());

        git_ok(
            &repo,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                &origin.to_string_lossy(),
            ],
        );
        fs::remove_file(entry.join("tree/local-note.txt")).unwrap();
        fs::write(entry.join(ARCHIVE_SALVAGE_FILE), "clean\n").unwrap();

        let removed = drain(DrainMode::Delete);
        assert_eq!(removed.action, ReleaseAction::Removed, "{removed:?}");
        assert!(!entry.exists());
        let salvaged = git_stdout(
            &origin,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads/tm/salvage-*",
            ],
        );
        assert_eq!(
            git_stdout(&origin, &["show", &format!("{salvaged}:work.txt")]),
            "committed"
        );
    }

    #[test]
    fn salvage_retired_source_honors_existing_receipt() {
        let (_home, fixture, repo) = pending_repo();
        let created = crate::commands::worktree::ensure(
            &repo,
            "salvage-receipt-test",
            None,
            Some("HEAD"),
            false,
            true,
        )
        .unwrap();
        let path = PathBuf::from(&created.managed.canonical_path);
        let service = open_for_path(&path).unwrap().unwrap();
        let entry = fixture.path().join("entry");
        fs::create_dir_all(entry.join("tree")).unwrap();

        let receipt = entry.join(ARCHIVE_SALVAGE_FILE);
        fs::write(&receipt, "").unwrap();
        assert!(
            salvage_retired_source(
                &service,
                &created.managed.managed_worktree_id,
                None,
                &created.managed.canonical_path,
                &entry
            )
            .is_err()
        );

        git_ok(
            &repo,
            &[
                "update-ref",
                &format!(
                    "refs/recovery/worktrees/{}-head",
                    created.managed.managed_worktree_id
                ),
                "HEAD",
            ],
        );
        fs::write(&receipt, "clean\n").unwrap();
        salvage_retired_source(
            &service,
            &created.managed.managed_worktree_id,
            None,
            &created.managed.canonical_path,
            &entry,
        )
        .unwrap();

        fs::write(
            &receipt,
            "tm/salvage-host-repo 0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        salvage_retired_source(
            &service,
            &created.managed.managed_worktree_id,
            None,
            &created.managed.canonical_path,
            &entry,
        )
        .unwrap();
    }
}
