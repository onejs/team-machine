use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tm_machine::paths::{
    LIVE_LAYOUT_JOURNAL, LIVE_LAYOUT_LOCK, LIVE_LAYOUT_VERSION, LIVE_LAYOUT_VERSION_FILE,
};
use tm_machine::session_id::FileLock;

const MIGRATION: &str = "layout-v1";
const LOGS: &str = "logs";
const CACHE: &str = "cache";
const RUNTIME: &str = "runtime";

#[derive(Clone, Copy)]
pub(crate) struct HomeFile(&'static str, &'static str);

pub(crate) const ARCHIVE_JOURNAL: HomeFile = HomeFile("state/sessions", "archive-journal");
pub(crate) const ARCHIVE_JOURNAL_LOCK: HomeFile =
    HomeFile("runtime/sessions", "archive-journal.lock");
const DAEMON_LOGS: &[HomeFile] = &[
    HomeFile(LOGS, tm_machine::paths::DAEMON_OUT_LOG_FILE),
    HomeFile(LOGS, tm_machine::paths::DAEMON_ERR_LOG_FILE),
];
const TUNNEL_LOG: HomeFile = HomeFile(LOGS, tm_machine::paths::TUNNEL_LOG_FILE);
pub(crate) const ATTACH_LOG: HomeFile = HomeFile(LOGS, "attach.log");
pub(crate) const CLOUD_WRITER_LOG: HomeFile = HomeFile(LOGS, "cloud-writer.log");
pub(crate) const DISK_PROGRESS: HomeFile = HomeFile("cache/disk", "disk-progress.json");
pub(crate) const FLEET_LOOP_LEASES: HomeFile =
    HomeFile("state/fleet-loops", "fleet-loop-leases.json");
pub(crate) const GOVERNOR_ACTIONS: HomeFile = HomeFile("state/governor", "governor-actions");
pub(crate) const GOVERNOR_IDLE_ALERTS: HomeFile =
    HomeFile("state/governor", "governor-idle-alerts.json");
pub(crate) const GOVERNOR_PAUSES: HomeFile = HomeFile("state/governor", "governor-pauses.json");
#[cfg(target_os = "macos")]
pub(crate) const GOVERNOR_QUIET_PRIORITY: HomeFile =
    HomeFile("state/governor", "quiet-priority.json");
pub(crate) const LANE_HEALING: HomeFile = HomeFile("state/lane-healing", "lane-healing.json");
pub(crate) const PLACEMENT_BLOCKERS: HomeFile =
    HomeFile("cache/placement", "placement_blockers.json");
pub(crate) const PROCESS_HYGIENE: HomeFile =
    HomeFile("state/process-hygiene", "process-hygiene.json");
pub(crate) const HOOK_SOCKET: HomeFile = HomeFile(RUNTIME, "hooks.sock");

pub(crate) const SEARCH_INDEX: HomeFile = HomeFile("cache/search", "search.sqlite");
pub(crate) const HISTORY_INDEX: HomeFile = HomeFile("cache/history", "history-index.v3.sqlite");
pub(crate) const RETENTION_INDEX: HomeFile = HomeFile("state/retention", "pty-retention.sqlite");
pub(crate) const PENDING_PTY_LOGS: HomeFile = HomeFile("state/retention", "pty-retention-pending");
pub(crate) const PENDING_SESSION_LOGS: HomeFile =
    HomeFile("state/retention", "session-retention-pending");

const DATABASES: &[HomeFile] = &[SEARCH_INDEX, HISTORY_INDEX, RETENTION_INDEX];
const DATABASE_SUFFIXES: &[&str] = &["", "-wal", "-shm", "-journal"];

#[derive(Deserialize, Serialize)]
struct LiveMove {
    destination: PathBuf,
    device: u64,
    inode: u64,
}

static SERVE_HOME: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn set_serve_home(root: PathBuf) {
    let _ = SERVE_HOME.set(root);
}

pub(crate) struct LivePaths {
    _lock: Option<FileLock>,
    root: PathBuf,
    organized: bool,
}

impl LivePaths {
    pub(crate) fn acquire() -> Result<Self> {
        let root = crate::paths::require_state_dir()?;
        let (lock, organized) = tm_machine::paths::lock_home_layout(&root)?;
        Ok(Self {
            _lock: lock,
            root,
            organized,
        })
    }

    pub(crate) fn path(&self, entry: HomeFile) -> Result<PathBuf> {
        if self.organized {
            entry.prepare_at(&self.root)
        } else {
            Ok(self.root.join(entry.1))
        }
    }

    pub(crate) fn can_cache_database(&self) -> bool {
        // the serve gate keeps the daemon's pathname stable until it exits
        self.organized || SERVE_HOME.get() == Some(&self.root)
    }
}

pub(crate) const ARCHIVE_MISSES: HomeFile = HomeFile("cache/history", "archive-misses");
pub(crate) const RECOVERY_CLAIMS: HomeFile = HomeFile("runtime/sessions", "recovery-claims");

pub(crate) const AGENT_HOLDERS: HomeFile = HomeFile("runtime/agents", "agent-holders");
pub(crate) const SYNC_STORE: HomeFile = HomeFile("state", "sync");

const LIVE_DIRECTORIES: &[HomeFile] = &[
    PENDING_PTY_LOGS,
    PENDING_SESSION_LOGS,
    RECOVERY_CLAIMS,
    AGENT_HOLDERS,
    SYNC_STORE,
    HomeFile("state", "sites"),
    HomeFile(RUNTIME, MIGRATION),
];

const LIVE_FILES: &[HomeFile] = &[
    ARCHIVE_MISSES,
    HomeFile("runtime/daemon", "serve.info"),
    HomeFile("runtime/daemon", "serve.pid"),
    HomeFile("runtime/daemon", "startup.progress"),
    HomeFile("state/sessions", "shutdown-live.json"),
    HomeFile("state/sessions", "reboot-shutdown.json"),
    HomeFile("state/sessions", "latest"),
    HomeFile("runtime/sessions", "recovery-claims.lock"),
    HomeFile("state/layout", tm_machine::paths::LAYOUT_RECEIPT),
];

fn live_targets() -> impl Iterator<Item = (PathBuf, bool)> {
    let database_files = DATABASES.iter().flat_map(|database| {
        DATABASE_SUFFIXES.iter().map(move |suffix| {
            (
                Path::new(database.0).join(format!("{}{suffix}", database.1)),
                false,
            )
        })
    });
    database_files
        .chain(
            LIVE_DIRECTORIES
                .iter()
                .map(|entry| (entry.relative(), true)),
        )
        .chain(LIVE_FILES.iter().map(|entry| (entry.relative(), false)))
        .chain([(
            RETENTION_INDEX.relative().with_extension("init.lock"),
            false,
        )])
}

fn live_moves(root: &Path) -> Result<Vec<LiveMove>> {
    let mut moves = Vec::new();
    for (destination, directory) in live_targets() {
        let legacy = root.join(destination.file_name().context("missing legacy name")?);
        let metadata = match fs::symlink_metadata(&legacy) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", legacy.display()));
            }
        };
        ensure!(
            if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            },
            "unexpected type at {}",
            legacy.display()
        );
        ensure!(
            !exists(&root.join(&destination))?,
            "layout migration would overwrite {}",
            root.join(&destination).display()
        );
        let parent = prepare_subdirectory(
            root,
            destination.parent().context("missing layout directory")?,
        )?;
        ensure!(
            metadata.dev() == fs::metadata(&parent)?.dev(),
            "layout migration would cross filesystems at {}",
            legacy.display()
        );
        moves.push(LiveMove {
            destination,
            device: metadata.dev(),
            inode: metadata.ino(),
        });
    }
    Ok(moves)
}

fn apply_live_move(root: &Path, entry: &LiveMove) -> Result<()> {
    ensure!(
        live_targets().any(|(path, _)| path == entry.destination),
        "unknown migration destination {}",
        entry.destination.display()
    );
    let from = root.join(
        entry
            .destination
            .file_name()
            .context("missing legacy name")?,
    );
    let parent = prepare_subdirectory(
        root,
        entry
            .destination
            .parent()
            .context("missing layout directory")?,
    )?;
    let to = root.join(&entry.destination);
    let same_entry = |meta: &fs::Metadata| (meta.dev(), meta.ino()) == (entry.device, entry.inode);
    match fs::symlink_metadata(&from) {
        Ok(metadata) => {
            ensure!(
                same_entry(&metadata),
                "{} changed during layout migration",
                from.display()
            );
            ensure!(
                crate::worktree_hydrate::exclusive_rename(&from, &to)?,
                "layout migration would overwrite {}",
                to.display()
            );
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            ensure!(
                same_entry(&fs::symlink_metadata(&to)?),
                "{} changed during layout migration",
                to.display()
            );
        }
        Err(error) => return Err(error).with_context(|| format!("inspect {}", from.display())),
    }
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn live_cutover_ready(root: &Path, isolated: bool) -> Result<bool> {
    Ok(!tm_machine::paths::organized_home_at(root)?
        && !exists(&root.join(MIGRATION).join("in-progress.json"))?
        && (isolated || !crate::commands::daemon::layout_rollback_armed()?)
        && !crate::session::legacy_home_writer_is_live()?)
}

pub(crate) fn restart_for_live_layout() -> Result<bool> {
    let root = crate::paths::state_dir()?;
    if crate::daemon_restart::requester_pid().is_some() {
        return Ok(false);
    }
    let move_ready = live_cutover_ready(&root, false)?;
    if move_ready {
        live_moves(&root)?;
    }
    #[cfg(target_os = "macos")]
    let refresh_registration = DAEMON_LOGS.iter().any(|log| root.join(log.1).is_symlink())
        && crate::commands::daemon::layout_log_registration_pending(&root)?;
    #[cfg(target_os = "linux")]
    let refresh_registration = false;
    if !move_ready && !refresh_registration {
        return Ok(false);
    }
    let mut command = std::process::Command::new(crate::paths::installed_binary()?);
    crate::process_env::mark_detached(&mut command);
    let status = command
        .args(["daemon", "restart"])
        .stdin(std::process::Stdio::null())
        .status()
        .context("restart daemon for the home layout")?;
    ensure!(
        status.success(),
        "daemon home layout restart exited {status}"
    );
    Ok(true)
}

pub(crate) fn migrate_live(root: &Path, isolated: bool) -> Result<()> {
    // the serve gate excludes the prior daemon; this lock excludes current
    // binaries that still resolve a legacy database or control file.
    let runtime = prepare_subdirectory(root, Path::new(RUNTIME))?;
    let journal = root.join(LIVE_LAYOUT_JOURNAL);
    let lock_path = root.join(LIVE_LAYOUT_LOCK);
    let _lock = if exists(&journal)? {
        FileLock::acquire(&lock_path)?
    } else if let Some(lock) = FileLock::try_acquire(&lock_path)? {
        lock
    } else {
        return Ok(());
    };
    if tm_machine::paths::organized_home_at(root)? {
        if exists(&journal)? {
            fs::remove_file(journal)?;
        }
        let legacy = root.join("serve.lock");
        if exists(&legacy)?
            && let Some(_legacy_gate) = FileLock::try_acquire(&legacy)?
        {
            retire_legacy_serve_lock(root)?;
        }
        return Ok(());
    }
    let moves: Vec<LiveMove> = match fs::read(&journal) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("read {}", journal.display()))?
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if !live_cutover_ready(root, isolated)? {
                return Ok(());
            }
            let moves = match live_moves(root) {
                Ok(moves) => moves,
                Err(error) => {
                    tracing::warn!("live home layout preflight deferred: {error:#}");
                    return Ok(());
                }
            };
            if root.join(SYNC_STORE.1).exists()
                || DATABASES
                    .iter()
                    .any(|database| root.join(database.1).exists())
            {
                let open = match crate::session_resources::OpenFilesSnapshot::capture() {
                    Ok(open) => open,
                    Err(error) => {
                        tracing::warn!("live home layout writer census deferred: {error:#}");
                        return Ok(());
                    }
                };
                if moves.iter().any(|entry| {
                    entry
                        .destination
                        .file_name()
                        .is_some_and(|name| open.has_open_files_under(&root.join(name)))
                }) {
                    return Ok(());
                }
            }
            tm_machine::paths::atomic_write_private(&journal, &serde_json::to_vec(&moves)?)?;
            fs::File::open(&runtime)?.sync_all()?;
            moves
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", journal.display())),
    };
    for entry in &moves {
        apply_live_move(root, entry)?;
    }
    fs::File::open(root)?.sync_all()?;
    tm_machine::paths::atomic_write_private(
        &root.join(LIVE_LAYOUT_VERSION_FILE),
        LIVE_LAYOUT_VERSION.as_bytes(),
    )?;
    fs::File::open(&runtime)?.sync_all()?;
    fs::remove_file(journal)?;
    retire_legacy_serve_lock(root)
}

fn retire_legacy_serve_lock(root: &Path) -> Result<()> {
    match fs::remove_file(root.join("serve.lock")) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("retire legacy serve lock"),
    }
    Ok(())
}

const RUNTIME_DIRECTORIES: &[HomeFile] = &[
    HomeFile("state/support", "app-feedback"),
    HomeFile(LOGS, "device-logs"),
    GOVERNOR_ACTIONS,
];

const RUNTIME_FILES: &[HomeFile] = &[
    ATTACH_LOG,
    DISK_PROGRESS,
    FLEET_LOOP_LEASES,
    GOVERNOR_IDLE_ALERTS,
    GOVERNOR_PAUSES,
    #[cfg(target_os = "macos")]
    GOVERNOR_QUIET_PRIORITY,
    LANE_HEALING,
    PLACEMENT_BLOCKERS,
    PROCESS_HYGIENE,
];

impl HomeFile {
    pub(crate) fn relative(self) -> PathBuf {
        Path::new(self.0).join(self.1)
    }

    fn at(self, root: &Path) -> PathBuf {
        root.join(self.relative())
    }

    pub(crate) fn versioned_path(self) -> Result<PathBuf> {
        tm_machine::paths::versioned_home_path(&crate::paths::state_dir()?, self.0, self.1)
    }

    pub(crate) fn path(self) -> Result<PathBuf> {
        Ok(self.at(&crate::paths::state_dir()?))
    }

    pub(crate) fn prepare(self) -> Result<PathBuf> {
        self.prepare_at(&crate::paths::require_state_dir()?)
    }

    pub(crate) fn prepare_at(self, root: &Path) -> Result<PathBuf> {
        prepare_subdirectory(root, Path::new(self.0))?;
        Ok(self.at(root))
    }

    pub(crate) fn legacy_path(self) -> Result<PathBuf> {
        Ok(crate::paths::state_dir()?.join(self.1))
    }
}

pub(crate) fn scratch_dir() -> Result<PathBuf> {
    prepare_subdirectory(
        &crate::paths::require_state_dir()?,
        &Path::new(CACHE).join("scratch"),
    )
}

fn prepare_subdirectory(root: &Path, path: &Path) -> Result<PathBuf> {
    let mut directory = root.to_owned();
    for component in path.components() {
        directory.push(component);
        prepare_directory(&directory)?;
    }
    Ok(directory)
}

fn prepare_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            ensure!(
                fs::symlink_metadata(path)?.is_dir(),
                "{} must be a directory",
                path.display()
            );
            Ok(())
        }
        Err(err) => Err(err).with_context(|| format!("create {}", path.display())),
    }
}

fn migrate_runtime_files(root: &Path) -> Result<()> {
    prepare_daemon_logs(root)?;
    migrate_log(root, TUNNEL_LOG)?;
    prepare_archive_journal(root)?;
    for file in RUNTIME_FILES {
        migrate_runtime_entry(root, *file, false)?;
    }
    for dir in RUNTIME_DIRECTORIES {
        migrate_runtime_entry(root, *dir, true)?;
    }
    Ok(())
}

fn migrate_runtime_entry(root: &Path, entry: HomeFile, directory: bool) -> Result<()> {
    migrate_entry(root, &entry.relative(), directory)
}

fn migrate_entry(root: &Path, relative: &Path, directory: bool) -> Result<()> {
    let from = root.join(relative.file_name().context("missing legacy entry name")?);
    let metadata = match fs::symlink_metadata(&from) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("inspect {}", from.display())),
    };
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        tracing::warn!(path = %from.display(), "legacy path has unexpected type; preserved");
        return Ok(());
    }
    prepare_subdirectory(root, relative.parent().context("missing migration folder")?)?;
    let to = root.join(relative);
    if !crate::worktree_hydrate::exclusive_rename(&from, &to)? {
        tracing::warn!(legacy = %from.display(), current = %to.display(), "both layout paths exist; preserved");
    }
    Ok(())
}

pub(crate) fn prepare_daemon_logs(root: &Path) -> Result<()> {
    prepare_subdirectory(root, Path::new(LOGS))?;
    for &log in DAEMON_LOGS {
        migrate_log(root, log)?;
    }
    Ok(())
}

fn migrate_log(root: &Path, log: HomeFile) -> Result<()> {
    let from = root.join(log.1);
    let to = log.prepare_at(root)?;
    if let Ok(original) = fs::symlink_metadata(&from)
        && original.is_file()
    {
        // publish the same append inode at both names before replacing the old
        // name. supervisors can open it throughout the cutover.
        match fs::hard_link(&from, &to) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("move {}", from.display())),
        }
        let current = fs::symlink_metadata(&to)?;
        if current.is_file() && (current.dev(), current.ino()) == (original.dev(), original.ino()) {
            let staging = tempfile::tempdir_in(to.parent().context("missing log folder")?)?;
            let link = staging.path().join("compat");
            symlink(log.relative(), &link)?;
            fs::rename(&link, &from)?;
        } else {
            tracing::warn!(legacy = %from.display(), current = %to.display(), "both log paths exist; preserved");
        }
    }
    for generation in 1..=9 {
        migrate_entry(
            root,
            &Path::new(log.0).join(format!("{}.{generation}", log.1)),
            false,
        )?;
    }
    Ok(())
}

pub(crate) fn prepare_writer_log(root: &Path) -> Result<PathBuf> {
    // the previous writer supervisor has stopped, including its log rotator
    migrate_log(root, CLOUD_WRITER_LOG)?;
    migrate_runtime_entry(root, HomeFile(LOGS, "cloud-writer.log.new"), false)?;
    CLOUD_WRITER_LOG.prepare_at(root)
}

const LEGACY_ARCHIVE_JOURNAL: &str = "../../archive-journal";

fn prepare_archive_journal(root: &Path) -> Result<()> {
    let path = ARCHIVE_JOURNAL.prepare_at(root)?;
    if exists(&path)? {
        return Ok(());
    }
    let legacy = exists(&root.join(ARCHIVE_JOURNAL.1))?
        || legacy_wrapper_is_live(crate::session::WRAPPER_PROTOCOL_RUNTIME_LAYOUT).unwrap_or(true);
    let _lock = FileLock::acquire(&ARCHIVE_JOURNAL_LOCK.prepare_at(root)?)?;
    if legacy && !exists(&path)? {
        // old binaries unlink the journal during rotation, so they must own
        // the real pathname until every old wrapper has exited.
        symlink(LEGACY_ARCHIVE_JOURNAL, path)?;
    }
    Ok(())
}

pub(crate) fn archive_journal_write_path() -> Result<PathBuf> {
    let root = crate::paths::require_state_dir()?;
    let path = ARCHIVE_JOURNAL.prepare_at(&root)?;
    let legacy = root.join(ARCHIVE_JOURNAL.1);
    if !exists(&path)? && exists(&legacy)? {
        symlink(LEGACY_ARCHIVE_JOURNAL, &path)?;
    }
    if is_link_to(&path, Path::new(LEGACY_ARCHIVE_JOURNAL))? {
        return Ok(legacy);
    }
    Ok(path)
}

fn retire_archive_journal(root: &Path) -> Result<()> {
    let _lock = FileLock::acquire(&ARCHIVE_JOURNAL_LOCK.at(root))?;
    let to = ARCHIVE_JOURNAL.at(root);
    if !is_link_to(&to, Path::new(LEGACY_ARCHIVE_JOURNAL))? {
        return Ok(());
    }
    let from = root.join(ARCHIVE_JOURNAL.1);
    match fs::symlink_metadata(&from) {
        Ok(meta) if meta.is_file() => fs::rename(&from, &to)?,
        Ok(_) => bail!(
            "unexpected legacy archive journal type at {}",
            from.display()
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            tm_machine::paths::atomic_write_private(&to, b"")?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn is_link_to(path: &Path, target: &Path) -> Result<bool> {
    match fs::read_link(path) {
        Ok(actual) => Ok(actual == target),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => {
            Ok(false)
        }
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

pub(crate) fn retire_runtime_aliases(isolated: bool) -> Result<()> {
    if crate::daemon_restart::requester_pid().is_some() {
        return Ok(());
    }
    let root = crate::paths::state_dir()?;
    let aliases = [HOOK_SOCKET, TUNNEL_LOG, CLOUD_WRITER_LOG];
    let has_alias = |entry: HomeFile| is_link_to(&root.join(entry.1), &entry.relative());
    let mut removable = Vec::new();
    for entry in aliases.into_iter().chain(DAEMON_LOGS.iter().copied()) {
        if has_alias(entry)? {
            removable.push(entry);
        }
    }
    if removable.is_empty()
        && !is_link_to(
            &ARCHIVE_JOURNAL.at(&root),
            Path::new(LEGACY_ARCHIVE_JOURNAL),
        )?
    {
        return Ok(());
    }
    if legacy_wrapper_is_live(crate::session::WRAPPER_PROTOCOL_RUNTIME_LAYOUT)? {
        return Ok(());
    }
    retire_archive_journal(&root)?;
    let daemon_log = |entry: &HomeFile| DAEMON_LOGS.iter().any(|log| log.1 == entry.1);
    let supervisor_moved = isolated
        || !removable.iter().any(daemon_log)
        || crate::commands::daemon::supervisor_uses_layout_logs(&root)?;
    for entry in removable {
        if !supervisor_moved && daemon_log(&entry) {
            continue;
        }
        let path = root.join(entry.1);
        if has_alias(entry)? {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

pub(crate) fn prepare_writer_readiness(root: &Path) -> Result<PathBuf> {
    let directory = prepare_subdirectory(root, Path::new("runtime/cloud-writer/readiness"))?;
    let name = Regex::new(r"^cloud-writer-[0-9a-f]{40}\.ready(?:\.progress|\.[0-9]+\.next)?$")?;
    // the supervisor owning this home has stopped before its successor starts
    for location in [root, directory.as_path()] {
        for entry in fs::read_dir(location)? {
            let entry = entry?;
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|file| name.is_match(file))
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            match fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(err).with_context(|| format!("remove {}", entry.path().display()));
                }
            }
        }
    }
    Ok(directory)
}

const CONFIG_DIRS: &[&str] = &[
    "profiles",
    "ci-xcode-shims",
    "coordinator/fleet-sync",
    "docs",
    "harness",
    "permissions",
    "principals",
    "providers",
    "runners",
    "scripts",
    "services",
    "teams",
    "workflows",
];
const CONFIG_FILES: &[&str] = &["defaults.yaml"];
const CONFIG_DOCUMENTS: &[&str] = &[
    "ci-runner-labels.json",
    "config.json",
    "daemon-deploy.json",
    "fleet-support.json",
    "fleet-sync-dispositions.json",
    "fleet-sync-salvage.json",
    "fleet-sync.json",
    "history-backup.toml",
    "machine-alerts.json",
    "quiet-host-guard.json",
    "state-retention.toml",
    "tm-cpu-watch.json",
    "worktree-retention.toml",
    "scripts/codex-patch.json",
];

#[derive(Debug, Default, Serialize, Deserialize)]
struct MovePlan {
    moves: Vec<Move>,
    legacy: BTreeMap<PathBuf, String>,
    directories: BTreeSet<PathBuf>,
    managed_sources: BTreeMap<PathBuf, Vec<PathBuf>>,
    #[serde(default)]
    retired: bool,
    #[serde(skip)]
    destinations: BTreeSet<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Move {
    source: PathBuf,
    destination: PathBuf,
}

impl MovePlan {
    fn push(&mut self, root: &Path, source: PathBuf, destination: PathBuf) -> Result<()> {
        ensure!(
            self.destinations.insert(destination.clone()),
            "several inputs would write {}",
            root.join(&destination).display()
        );
        ensure!(
            !exists(&root.join(&destination))?,
            "layout migration would overwrite {}",
            root.join(&destination).display()
        );
        self.moves.push(Move {
            source,
            destination,
        });
        Ok(())
    }

    fn stage(
        &mut self,
        root: &Path,
        staging: &Path,
        destination: PathBuf,
        bytes: &[u8],
    ) -> Result<()> {
        let file = staging.join("new").join(self.moves.len().to_string());
        tm_machine::paths::atomic_write_private(&root.join(&file), bytes)?;
        self.push(root, file, destination)
    }

    fn relates(&mut self, destination: PathBuf, sources: Vec<PathBuf>) {
        self.managed_sources.insert(destination, sources);
    }

    fn remember(&mut self, root: &Path, source: &Path) -> Result<()> {
        self.legacy
            .insert(source.to_owned(), fingerprint(&root.join(source))?);
        Ok(())
    }

    fn copy_config(
        &mut self,
        root: &Path,
        staging: &Path,
        source: &Path,
        destination: PathBuf,
        legacy_paths: &LegacyPaths,
    ) -> Result<()> {
        let from = root.join(source);
        let metadata = fs::symlink_metadata(&from)?;
        if metadata.is_dir() {
            self.directories.insert(source.to_owned());
            for entry in fs::read_dir(&from)? {
                let name = entry?.file_name();
                if CONFIG_DOCUMENTS.contains(&source.join(&name).to_string_lossy().as_ref()) {
                    continue;
                }
                self.copy_config(
                    root,
                    staging,
                    &source.join(&name),
                    destination.join(name),
                    legacy_paths,
                )?;
            }
            return Ok(());
        }
        self.remember(root, source)?;
        let prepared = staging.join("new").join(self.moves.len().to_string());
        let to = root.join(&prepared);
        fs::create_dir_all(to.parent().context("missing staging parent")?)?;
        if exists(&to)? {
            fs::remove_file(&to)?;
        }
        if metadata.is_symlink() {
            let target = fs::read_link(&from)?;
            let original = if target.is_absolute() {
                target
            } else {
                from.parent().context("missing source parent")?.join(target)
            };
            let mut normalized = PathBuf::new();
            for component in original.components() {
                if component == Component::ParentDir {
                    normalized.pop();
                } else {
                    normalized.push(component);
                }
            }
            let target = PathBuf::from(legacy_paths.rehome(&normalized.to_string_lossy()));
            std::os::unix::fs::symlink(target, &to)?;
        } else {
            let bytes = fs::read(&from)?;
            if let Ok(text) = std::str::from_utf8(&bytes) {
                fs::write(&to, legacy_paths.rehome(text))?;
                fs::set_permissions(&to, metadata.permissions())?;
            } else {
                fs::copy(&from, &to)?;
            }
        }
        self.relates(destination.clone(), vec![source.to_owned()]);
        self.push(root, prepared, destination)
    }
}

pub(crate) fn migrate(root: &Path) -> Result<()> {
    ensure!(
        root.is_dir(),
        "missing Team Machine home {}",
        root.display()
    );
    let layout = root.join("config");
    if exists(&layout)? {
        ensure!(
            fs::symlink_metadata(&layout)?.is_dir(),
            "{} must be a directory",
            layout.display()
        );
    }
    let directory = tm_machine::paths::versioned_home_path(root, RUNTIME, MIGRATION)?;
    let staging = directory.strip_prefix(root)?;
    let receipt = config_layout_receipt(root)?;
    let _lock = FileLock::acquire(&directory.join("lock"))?;
    migrate_runtime_files(root)?;
    if exists(&receipt)? {
        let plan: MovePlan = serde_json::from_slice(&fs::read(&receipt)?)?;
        if !plan.retired {
            let root = root.to_owned();
            std::thread::Builder::new()
                .name("config-retirement".into())
                .spawn(move || {
                    if let Err(error) = retire_legacy_config(&root) {
                        tracing::warn!("legacy config retirement deferred: {error:#}");
                    }
                })?;
        }
        return Ok(());
    }

    let journal = directory.join("in-progress.json");
    let plan = match fs::read(&journal) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("read config migration journal")?,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let plan = plan_moves(root, staging)?;
            tm_machine::paths::atomic_write_private(&journal, &serde_json::to_vec_pretty(&plan)?)?;
            plan
        }
        Err(err) => return Err(err).context("read config migration journal"),
    };
    let mut reported = std::time::Instant::now();
    for (index, mv) in plan.moves.iter().enumerate() {
        apply_move(root, mv)?;
        if reported.elapsed().as_secs() >= 1 {
            crate::startup_progress::publish(
                crate::startup_progress::Phase::Starting,
                Some(format!(
                    "migrated {}/{} configuration files",
                    index + 1,
                    plan.moves.len()
                )),
            );
            reported = std::time::Instant::now();
        }
    }
    crate::global_context::migrate_config_ownership(root, &plan.managed_sources, &plan.legacy)?;
    prepare_subdirectory(
        root,
        receipt
            .parent()
            .context("missing config layout folder")?
            .strip_prefix(root)?,
    )?;
    fs::rename(&journal, &receipt).context("publish config migration receipt")?;
    Ok(())
}

fn config_layout_receipt(root: &Path) -> Result<PathBuf> {
    tm_machine::paths::versioned_home_path(root, "state/layout", tm_machine::paths::LAYOUT_RECEIPT)
}

fn retire_legacy_config(root: &Path) -> Result<()> {
    let directory = tm_machine::paths::versioned_home_path(root, RUNTIME, MIGRATION)?;
    let _lock = FileLock::acquire(&directory.join("lock"))?;
    let receipt = config_layout_receipt(root)?;
    let mut plan: MovePlan = serde_json::from_slice(&fs::read(&receipt)?)?;
    if !plan.retired && !legacy_wrapper_is_live(crate::session::WRAPPER_PROTOCOL_CONFIG_LAYOUT)? {
        retire(root, &mut plan)?;
        tm_machine::paths::atomic_write_private(&receipt, &serde_json::to_vec_pretty(&plan)?)?;
    }
    Ok(())
}

fn legacy_wrapper_is_live(protocol: u32) -> Result<bool> {
    Ok(!crate::session::list_records_where_complete(
        crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        |record| record.wrapper_protocol_version.unwrap_or_default() < protocol,
    )?
    .is_empty())
}

fn fingerprint(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        use std::os::unix::ffi::OsStrExt;
        let target = fs::read_link(path)?;
        return Ok(format!(
            "link:{}",
            crate::federation::sha256_hex(target.as_os_str().as_bytes())
        ));
    }
    ensure!(
        metadata.is_file(),
        "{} is not a regular configuration file",
        path.display()
    );
    Ok(crate::federation::sha256_hex(&fs::read(path)?))
}

fn retire(root: &Path, plan: &mut MovePlan) -> Result<()> {
    for (relative, expected) in &plan.legacy {
        let path = root.join(relative);
        if exists(&path)? {
            if fingerprint(&path)? == *expected {
                fs::remove_file(&path)?;
            } else {
                tracing::warn!(
                    "legacy configuration changed after migration and was preserved: {}",
                    path.display()
                );
            }
        }
    }
    let mut directories = plan.directories.iter().collect::<Vec<_>>();
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for relative in directories {
        let path = root.join(relative);
        if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir())
            && fs::read_dir(&path)?.next().is_none()
        {
            fs::remove_dir(&path)?;
        }
    }
    plan.retired = true;
    Ok(())
}

pub(crate) fn legacy_config_path(path: &Path) -> bool {
    path.starts_with("policy.d")
        || path.to_str().is_some_and(|name| {
            CONFIG_DOCUMENTS.contains(&name)
                || matches!(name, "policy.toml" | "scheduled-commands.json")
        })
}

fn plan_moves(root: &Path, staging: &Path) -> Result<MovePlan> {
    let config = Path::new("config");
    let mut plan = MovePlan::default();
    let legacy_paths = LegacyPaths::new(root)?;
    fs::create_dir_all(root.join(config))?;
    for name in CONFIG_DOCUMENTS {
        let source = Path::new(name);
        if !exists(&root.join(source))? {
            continue;
        }
        let text = fs::read_to_string(root.join(source))
            .with_context(|| format!("read legacy configuration {name}"))?;
        let mut document = if name.ends_with(".json") {
            serde_json::from_str::<Value>(&text)
                .with_context(|| format!("parse legacy configuration {name}"))?
        } else {
            serde_json::to_value(
                toml::from_str::<toml::Table>(&text)
                    .with_context(|| format!("parse legacy configuration {name}"))?,
            )?
        };
        if *name == "config.json" {
            move_tunnel_pin(root, staging, &mut plan, &mut document)?;
            if let Some(rules) = document
                .pointer_mut("/inbox/rules")
                .and_then(Value::as_array_mut)
            {
                for rule in rules {
                    if let Some(escalation) =
                        rule.get_mut("escalate").and_then(Value::as_object_mut)
                    {
                        escalation
                            .entry("to")
                            .or_insert(Value::String("lane_manager".into()));
                    }
                }
            }
            if let Some(terminal) = document.get_mut("terminal").and_then(Value::as_object_mut)
                && terminal.get("disk_budget_mb").and_then(Value::as_u64) == Some(0)
            {
                terminal.remove("disk_budget_mb");
            }
        }
        legacy_paths.rehome_values(&mut document);
        let destination = config.join(source.with_extension("yaml"));
        plan.stage(
            root,
            staging,
            destination.clone(),
            serde_yaml::to_string(&document)?.as_bytes(),
        )?;
        plan.relates(destination, vec![source.to_owned()]);
        plan.remember(root, source)?;
    }
    for name in
        CONFIG_DIRS
            .iter()
            .chain(CONFIG_FILES)
            .chain(&["engine.yaml", "engine.yml", "engine.d"])
    {
        let source = Path::new(name);
        if exists(&root.join(source))? {
            let destination = config.join(if *name == "engine.yml" {
                "engine.yaml"
            } else {
                name
            });
            plan.copy_config(root, staging, source, destination, &legacy_paths)?;
        }
    }
    plan_hooks(root, staging, &mut plan, &legacy_paths)?;
    Ok(plan)
}

struct LegacyPaths(Regex);

impl LegacyPaths {
    fn new(root: &Path) -> Result<Self> {
        let root = regex::escape(&root.to_string_lossy());
        Ok(Self(Regex::new(&format!(
            r"(?P<prefix>{root}|(?:~|\$HOME|\$\{{HOME\}})/\.team-machine)/(?P<entry>coordinator/fleet-sync|scripts/codex-patch\.json|[a-zA-Z0-9_.-]+)"
        ))?))
    }

    fn rehome(&self, value: &str) -> String {
        self.0
            .replace_all(value, |matched: &regex::Captures<'_>| {
                let prefix = &matched["prefix"];
                let entry = &matched["entry"];
                if !CONFIG_DOCUMENTS.contains(&entry)
                    && !CONFIG_DIRS.contains(&entry)
                    && !CONFIG_FILES.contains(&entry)
                    && !matches!(entry, "engine.yaml" | "engine.yml" | "engine.d")
                {
                    return matched[0].to_string();
                }
                let entry = if CONFIG_DOCUMENTS.contains(&entry) || entry == "engine.yml" {
                    Path::new(entry)
                        .with_extension("yaml")
                        .to_string_lossy()
                        .into_owned()
                } else {
                    entry.to_string()
                };
                format!("{prefix}/config/{entry}")
            })
            .into_owned()
    }

    fn rehome_values(&self, value: &mut Value) {
        match value {
            Value::String(value) => *value = self.rehome(value),
            Value::Object(fields) => fields
                .values_mut()
                .for_each(|value| self.rehome_values(value)),
            Value::Array(values) => values
                .iter_mut()
                .for_each(|value| self.rehome_values(value)),
            _ => {}
        }
    }
}

fn move_tunnel_pin(
    root: &Path,
    staging: &Path,
    plan: &mut MovePlan,
    document: &mut Value,
) -> Result<()> {
    let Some(tunnel) = document.get_mut("tunnel").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    if let Some(pin) = tunnel.remove("pin") {
        let pin = pin.as_str().context("tunnel PIN must be a string")?;
        if !pin.is_empty() {
            ensure!(
                !tunnel.contains_key("pin_file"),
                "tunnel already specifies a PIN file"
            );
            ensure!(
                !exists(&root.join("secrets/tunnel-pin"))?,
                "layout migration would overwrite the existing tunnel PIN file"
            );
            plan.stage(
                root,
                staging,
                PathBuf::from("secrets/tunnel-pin"),
                pin.as_bytes(),
            )?;
            tunnel.insert("pin_file".into(), Value::String("tunnel-pin".into()));
        }
    }
    Ok(())
}

fn plan_hooks(
    root: &Path,
    staging: &Path,
    plan: &mut MovePlan,
    legacy_paths: &LegacyPaths,
) -> Result<()> {
    let policy = PathBuf::from("policy.toml");
    let schedule = PathBuf::from("scheduled-commands.json");
    let mut sources = Vec::new();
    let mut base = serde_json::json!({ "hooks": [] });
    if exists(&root.join(&policy))? {
        base = tm_policy::hooks::convert_legacy_policy(
            &fs::read_to_string(root.join(&policy)).context("read legacy policy")?,
            "global",
        )?;
        sources.push(policy);
    }
    if exists(&root.join(&schedule))? {
        let text = fs::read_to_string(root.join(&schedule)).context("read legacy schedule")?;
        let commands = crate::scheduled_commands::parse_schedule(&text)?;
        let mut document = serde_json::from_str::<Value>(&text)?;
        let fields = document
            .as_object_mut()
            .context("expected schedule object")?;
        let rows = fields
            .remove("commands")
            .unwrap_or(Value::Array(Vec::new()));
        if !fields.is_empty() {
            base["legacy_schedule_metadata"] = document;
        }
        let entries = base["hooks"]
            .as_array_mut()
            .expect("converted policy has hooks");
        for (command, row) in commands
            .into_iter()
            .zip(rows.as_array().context("expected legacy schedule list")?)
        {
            let mut fields = row
                .as_object()
                .context("expected legacy schedule entry")?
                .clone();
            fields.remove("command");
            fields.remove("every_secs");
            fields.remove("recipient");
            fields.remove("timeout_secs");
            fields.insert(
                "run".into(),
                serde_json::to_value(
                    command
                        .command
                        .iter()
                        .map(|arg| legacy_paths.rehome(arg))
                        .collect::<Vec<_>>(),
                )?,
            );
            fields.insert("cwd".into(), legacy_paths.rehome(&command.cwd).into());
            fields.insert("every".into(), format!("{}s", command.every_secs).into());
            fields.insert("notify".into(), command.recipient.into());
            fields.insert(
                "timeout".into(),
                format!("{}s", command.timeout_secs).into(),
            );
            fields.insert("on".into(), "schedule".into());
            entries.push(Value::Object(fields));
        }
        sources.push(schedule);
    }
    if !sources.is_empty() {
        stage_hooks(
            root,
            staging,
            plan,
            PathBuf::from("config/hooks.yaml"),
            base,
        )?;
        plan.relates(PathBuf::from("config/hooks.yaml"), sources.clone());
        for source in sources {
            plan.remember(root, &source)?;
        }
    }
    let overlays = root.join("policy.d");
    if exists(&overlays)? {
        for entry in fs::read_dir(&overlays)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                let layer = path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .context("invalid policy layer name")?;
                let data =
                    tm_policy::hooks::convert_legacy_policy(&fs::read_to_string(&path)?, layer)?;
                let destination = Path::new("config/hooks.d").join(format!("{layer}.yaml"));
                let source = path.strip_prefix(root)?;
                stage_hooks(root, staging, plan, destination.clone(), data)?;
                plan.relates(destination, vec![source.to_owned()]);
                plan.remember(root, source)?;
            }
        }
        plan.directories.insert(PathBuf::from("policy.d"));
    }
    Ok(())
}

fn stage_hooks(
    root: &Path,
    staging: &Path,
    plan: &mut MovePlan,
    destination: PathBuf,
    document: Value,
) -> Result<()> {
    let yaml = serde_yaml::to_string(&document)?;
    tm_policy::hooks::HookFile::from_value(&destination, document)?;
    plan.stage(root, staging, destination, yaml.as_bytes())
}

fn apply_move(root: &Path, mv: &Move) -> Result<()> {
    let source = root.join(&mv.source);
    let destination = root.join(&mv.destination);
    match (exists(&source)?, exists(&destination)?) {
        (true, false) => {
            fs::create_dir_all(
                destination
                    .parent()
                    .context("missing migration destination parent")?,
            )?;
            fs::rename(&source, &destination)
                .with_context(|| format!("move {} to {}", source.display(), destination.display()))
        }
        (false, true) => Ok(()),
        (true, true) => bail!("layout migration conflict at {}", destination.display()),
        (false, false) => bail!("layout migration lost source {}", source.display()),
    }
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("inspect {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_migration_resumes_an_interrupted_run_and_keeps_links() {
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let config = home.join("config");
        fs::create_dir_all(config.join("engine.d")).unwrap();
        // the fleet's real engine.yaml: a comment and its schema line
        fs::write(
            config.join("engine.yaml"),
            "# settings live in engine.d\nschema: 1\n",
        )
        .unwrap();
        fs::write(
            config.join("engine.d/10-placement.yaml"),
            "schema: 1\nplacement:\n  strategy: capacity\n",
        )
        .unwrap();
        let bin = config.join("scripts/node_modules/.bin");
        fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink("/nonexistent/tool", bin.join("tool")).unwrap();
        // a CI runner names this path as its job hook
        let hook = config.join("scripts/runner-hook.sh");
        fs::write(&hook, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // a run that installed fleet.ts and died before its receipt
        let staging = staging_dir(&config);
        fs::create_dir_all(&staging).unwrap();
        let stale = b"// half a migration\n";
        fs::write(config.join("fleet.ts"), stale).unwrap();
        let journal = TreeJournal {
            touched: vec!["fleet.ts".into()],
            planned: BTreeMap::from([(
                PathBuf::from("fleet.ts"),
                crate::crypto::sha256_hex(stale),
            )]),
            moved_scripts: false,
            original_scripts_inode: None,
        };
        fs::write(staging.join(JOURNAL), serde_json::to_vec(&journal).unwrap()).unwrap();

        migrate_tree(&config).unwrap();

        assert!(exists(&tree_receipt(&config)).unwrap());
        assert!(!exists(&staging).unwrap());
        assert_ne!(fs::read(config.join("fleet.ts")).unwrap(), stale);
        assert!(!exists(&config.join("engine.yaml")).unwrap());
        let mode =
            std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&hook).unwrap().permissions());
        assert_eq!(mode & 0o777, 0o755);
        let parked_link = config.join(".pre-tree/scripts/node_modules/.bin/tool");
        assert!(
            fs::symlink_metadata(parked_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let report = crate::config_engine::load_from_roots(&config, None);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn runtime_home_migration_preserves_open_files_and_resumes_interrupted_moves() {
        {
            use std::io::Write;

            let (_env, home) = crate::test_env::EnvGuard::isolated_home();
            let log = DAEMON_LOGS[0];
            let old_log = home.join(log.1);
            let mut writer = fs::OpenOptions::new()
                .create_new(true)
                .append(true)
                .open(&old_log)
                .unwrap();
            writer.write_all(b"before").unwrap();

            let old_journal = home.join(ARCHIVE_JOURNAL.1);
            fs::write(&old_journal, b"legacy").unwrap();
            migrate_runtime_files(&home).unwrap();
            writer.write_all(b"after").unwrap();
            assert_eq!(fs::read(&old_log).unwrap(), b"beforeafter");
            assert_eq!(fs::read(log.at(&home)).unwrap(), b"beforeafter");

            assert_eq!(archive_journal_write_path().unwrap(), old_journal);
            fs::remove_file(&old_journal).unwrap();
            fs::write(&old_journal, b"rotated").unwrap();
            assert_eq!(fs::read(ARCHIVE_JOURNAL.at(&home)).unwrap(), b"rotated");

            retire_runtime_aliases(true).unwrap();
            assert!(!exists(&old_log).unwrap());
            assert!(!exists(&old_journal).unwrap());
            assert_eq!(
                archive_journal_write_path().unwrap(),
                ARCHIVE_JOURNAL.at(&home)
            );
            assert_eq!(fs::read(log.at(&home)).unwrap(), b"beforeafter");
            assert_eq!(fs::read(ARCHIVE_JOURNAL.at(&home)).unwrap(), b"rotated");
        }

        {
            let (_env, home) = crate::test_env::EnvGuard::isolated_home();
            let root = home.as_path();
            fs::create_dir_all(root.join("config")).unwrap();
            fs::write(
                root.join(tm_machine::paths::LAYOUT_RECEIPT),
                br#"{
            "moves":[], "legacy":{}, "directories":[],
            "managed_sources":{}, "retired":true
        }"#,
            )
            .unwrap();
            for file in RUNTIME_FILES {
                fs::write(root.join(file.1), file.1).unwrap();
            }
            prepare_subdirectory(root, Path::new(LANE_HEALING.0)).unwrap();
            fs::write(root.join(LANE_HEALING.relative()), b"existing state").unwrap();

            migrate(root).unwrap();
            migrate(root).unwrap();

            for file in RUNTIME_FILES {
                let from = root.join(file.1);
                let to = root.join(file.relative());
                if file.1 == LANE_HEALING.1 {
                    assert_eq!(fs::read(&from).unwrap(), file.1.as_bytes());
                    assert_eq!(fs::read(&to).unwrap(), b"existing state");
                } else {
                    assert!(!from.exists());
                    assert_eq!(fs::read(&to).unwrap(), file.1.as_bytes());
                }
            }
        }

        {
            let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
            let root = home.path();
            let runtime = prepare_subdirectory(root, Path::new(RUNTIME)).unwrap();
            let database = root.join(SEARCH_INDEX.1);
            let journal = database.with_extension("sqlite-wal");
            fs::write(&database, b"database").unwrap();
            fs::write(&journal, b"committed transaction").unwrap();
            let moves = live_moves(root).unwrap();
            tm_machine::paths::atomic_write_private(
                &root.join(LIVE_LAYOUT_JOURNAL),
                &serde_json::to_vec(&moves).unwrap(),
            )
            .unwrap();
            fs::rename(&database, SEARCH_INDEX.at(root)).unwrap();

            assert!(LivePaths::acquire().is_err());
            migrate_live(root, true).unwrap();
            migrate_live(root, true).unwrap();

            assert_eq!(fs::read(runtime.join("layout-version")).unwrap(), b"2");
            assert!(!database.exists());
            assert!(!journal.exists());
            let moved = LivePaths::acquire().unwrap().path(SEARCH_INDEX).unwrap();
            assert_eq!(fs::read(&moved).unwrap(), b"database");
            assert_eq!(
                fs::read(moved.with_extension("sqlite-wal")).unwrap(),
                b"committed transaction"
            );
        }
    }

    #[test]
    fn tree_migration_strips_stale_history_backup_overrides_from_settings() {
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let config = home.join("config");
        fs::create_dir_all(config.join("fleet")).unwrap();
        fs::create_dir_all(config.join(PRE_TREE_FOLDER)).unwrap();
        fs::write(
            config.join("fleet/history-backup.yaml"),
            "artifacts:\n  capture:\n    provider_raw: false\n  sync:\n    default_destination: r2\n    enabled: true\n    destinations:\n      r2:\n        remote: r2:example-bucket/agent-history\n        prefix: '{machine_id}/{scope}/{session_id}'\n        max_bytes: 5368709120\n",
        )
        .unwrap();
        fs::write(
            config.join("fleet.ts"),
            "import { defineFleet } from 'team-machine'\nimport historyBackup from './fleet/history-backup.yaml'\nexport default defineFleet({ settings: [historyBackup] })\n",
        )
        .unwrap();
        let migrated_local = serde_json::json!({
            "artifacts": {
                "capture": { "provider_raw": true },
                "sync": {
                    "default_destination": "r2",
                    "enabled": true,
                    "destinations": {
                        "r2": {
                            "remote": "r2:example-bucket",
                            "prefix": "agentbus-logs/{machine_id}/{scope}/{session_id}"
                        }
                    }
                }
            },
            "tunnel": { "auto_start": true }
        });
        fs::write(
            home.join("settings.json"),
            serde_json::to_vec_pretty(&migrated_local).unwrap(),
        )
        .unwrap();
        let receipt = TreeReceipt {
            consumed: vec![
                PathBuf::from("config.yaml"),
                PathBuf::from("history-backup.yaml"),
            ],
            written: vec![
                PathBuf::from("fleet/history-backup.yaml"),
                PathBuf::from("fleet.ts"),
            ],
            hashes: BTreeMap::new(),
            local: migrated_local,
        };
        fs::write(
            tree_receipt(&config),
            serde_json::to_vec_pretty(&receipt).unwrap(),
        )
        .unwrap();

        migrate_tree(&config).unwrap();

        let loaded = crate::config::Config::load().unwrap();
        let destination = &loaded.artifacts.sync.destinations["r2"];
        assert_eq!(destination.remote, "r2:example-bucket/agent-history");
        assert_eq!(destination.prefix, "{machine_id}/{scope}/{session_id}");
        assert_eq!(destination.max_bytes, Some(5_368_709_120));
        assert!(!loaded.artifacts.capture.provider_raw);
        let settings: Value =
            serde_json::from_slice(&fs::read(home.join("settings.json")).unwrap()).unwrap();
        assert!(settings.get("artifacts").is_none());
        assert_eq!(settings["tunnel"]["auto_start"], true);
    }
}

const TREE_MIGRATION: &str = "tree-v1";
/// pre-tree configuration the tree migration converts; any one of them present
/// means the config folder still has the old layout.
/// where the old layout rests after migration, for a rollback to move back
pub(crate) const PRE_TREE_FOLDER: &str = ".pre-tree";

const PRE_TREE_CONFIG: &[&str] = &[
    "engine.yaml",
    "engine.d",
    "runners",
    "providers",
    "permissions",
    "profiles",
    "workflows",
    "hooks.yaml",
    "hooks.d",
    "config.yaml",
    "defaults.yaml",
    "history-backup.yaml",
    "teams",
    "services",
];

/// kept inside the config folder it describes, which the tree never reads
fn tree_receipt(config: &Path) -> PathBuf {
    config.join(format!(".{TREE_MIGRATION}.json"))
}

/// Whether `path` (absolute) still holds exactly what this machine's
/// migration wrote there, which the first context deploy of the converted
/// tree may replace; an edit since keeps the ordinary conflict.
/// an owned file this machine's tree migration moved, unedited, into `.pre-tree/`
pub(crate) fn parked_by_tree_migration(path: &Path, sha256: &str) -> bool {
    let Ok(config) = crate::paths::config_dir() else {
        return false;
    };
    let Ok(relative) = path.strip_prefix(&config) else {
        return false;
    };
    fs::symlink_metadata(path).is_err()
        && fs::read(config.join(PRE_TREE_FOLDER).join(relative))
            .is_ok_and(|bytes| crate::crypto::sha256_hex(&bytes) == sha256)
}

pub(crate) fn migrated_tree_path(path: &Path) -> bool {
    let Ok(root) = crate::paths::home_dir() else {
        return false;
    };
    let config = root.join("config");
    let (Ok(receipt), Ok(relative), Ok(bytes)) = (
        read_receipt(&tree_receipt(&config)),
        path.strip_prefix(&config),
        fs::read(path),
    ) else {
        return false;
    };
    receipt.hashes.get(relative).map(String::as_str)
        == Some(crate::crypto::sha256_hex(&bytes).as_str())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TreeReceipt {
    consumed: Vec<PathBuf>,
    written: Vec<PathBuf>,
    /// what each written file held when the migration wrote it
    #[serde(default)]
    hashes: BTreeMap<PathBuf, String>,
    #[serde(default)]
    local: Value,
}

/// The tree a configuration read should load. Only the daemon (and tests)
/// commit a migration: any other process that finds the old layout (a deploy
/// candidate's preflight, a CI job, the CLI before its daemon restarts) reads a
/// private conversion under the cache and leaves the real folder untouched.
pub(crate) fn readable_tree(config: &Path) -> Result<PathBuf> {
    let legacy = PRE_TREE_CONFIG
        .iter()
        .map(|name| config.join(name))
        .filter(|path| fs::symlink_metadata(path).is_ok())
        .collect::<Vec<_>>();
    if legacy.is_empty() {
        return Ok(config.to_path_buf());
    }
    if cfg!(test) || SERVE_HOME.get().is_some() {
        migrate_tree(config)?;
        return Ok(config.to_path_buf());
    }
    let first = !exists(&tree_receipt(config))?;
    // the preview is keyed by every file it would read
    let mut stamp = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    let mut pending = vec![config.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let mut entries = fs::read_dir(&dir)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') && dir == config && name != PRE_TREE_FOLDER {
                continue;
            }
            if name == "node_modules" {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            stamp.update(path.as_os_str().as_encoded_bytes());
            if meta.is_dir() {
                pending.push(path);
            } else {
                stamp.update(&meta.len().to_le_bytes());
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |time| time.as_nanos());
                stamp.update(&modified.to_le_bytes());
            }
        }
    }
    let key = crate::crypto::hex(&stamp.finish().as_ref()[..10]);
    let preview = crate::paths::home_dir()?
        .join("cache/tree-preview")
        .join(&key);
    if exists(&preview.join("tree"))? {
        return Ok(preview.join("tree"));
    }
    let parent = preview.parent().context("preview folder")?;
    fs::create_dir_all(parent)?;
    let work = tempfile::Builder::new()
        .prefix("build-")
        .tempdir_in(parent)?;
    let tree = work.path().join("tree");
    let source = work.path().join("old");
    fs::create_dir_all(&tree)?;
    fs::create_dir_all(&source)?;
    for entry in fs::read_dir(config)? {
        let entry = entry?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        let old_scripts = first && text == "scripts";
        if text.starts_with('.') || legacy.iter().any(|path| path.ends_with(&name)) || old_scripts {
            continue;
        }
        overlay(&entry.path(), &tree.join(&name))?;
    }
    let parked = config.join(PRE_TREE_FOLDER);
    if exists(&parked)? {
        overlay(&parked, &source)?;
    }
    for path in &legacy {
        overlay(
            path,
            &source.join(path.file_name().context("legacy entry name")?),
        )?;
    }
    if first && exists(&config.join("scripts"))? {
        overlay(&config.join("scripts"), &source.join("scripts"))?;
    }
    let converted = work.path().join("converted");
    let report = convert_legacy(&source, &converted, config)?;
    for relative in &report.written {
        let to = tree.join(relative);
        fs::create_dir_all(to.parent().context("tree folder")?)?;
        fs::rename(converted.join(relative), &to)?;
    }
    fs::create_dir_all(&preview)?;
    match fs::rename(&tree, preview.join("tree")) {
        Ok(()) => {}
        // another reader finished the same preview first
        Err(_) if exists(&preview.join("tree"))? => {}
        Err(error) => return Err(error.into()),
    }
    Ok(preview.join("tree"))
}

/// run the converter over an old layout at `source`, writing the tree to `out`
fn convert_legacy(source: &Path, out: &Path, config: &Path) -> Result<TreeReceipt> {
    let package = crate::scripts::package_dir()?;
    let output = std::process::Command::new(crate::commands::cloud_writer::bun_program())
        .arg("--no-env-file")
        .arg(package.join("src/migrate.ts"))
        .arg("config")
        .arg(source)
        .arg(out)
        .current_dir(&package)
        .output()
        .context("start the tree migration")?;
    ensure!(
        output.status.success(),
        "convert {} into a tree: {}",
        config.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout).context("read the tree migration report")
}

/// Pre-tree `history-backup.yaml` overrode `config.yaml`, so an earlier
/// migration that wrote both left stale `config.yaml` overrides in
/// `settings.json`. Strip migrated leaves the policy defines when they still
/// match what the migration wrote.
fn reconcile_migrated_history_backup(config: &Path, root: &Path, receipt: &Path) -> Result<()> {
    if !exists(receipt)? {
        return Ok(());
    }
    let current = read_receipt(receipt)?;
    let Some(policy) = migrated_history_backup_policy(config, &current)? else {
        return Ok(());
    };
    if !has_overlapping_leaf(&current.local, &policy) {
        return Ok(());
    }
    let _lock = FileLock::acquire(&receipt.with_extension("lock"))?;
    let mut current = read_receipt(receipt)?;
    let Some(policy) = migrated_history_backup_policy(config, &current)? else {
        return Ok(());
    };
    if !has_overlapping_leaf(&current.local, &policy) {
        return Ok(());
    }
    let settings_path = root.join("settings.json");
    let _settings_lock = crate::tree::settings_lock()?;
    let (settings_exists, mut settings) = match fs::read(&settings_path) {
        Ok(bytes) => (
            true,
            serde_json::from_slice::<Value>(&bytes)
                .with_context(|| format!("{} does not parse", settings_path.display()))?,
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => (false, Value::Null),
        Err(error) => return Err(error.into()),
    };
    let (settings_changed, receipt_changed) =
        strip_migrated_overrides(&mut settings, &mut current.local, &policy);
    if settings_exists && settings_changed {
        tm_machine::paths::atomic_write_private(
            &settings_path,
            &serde_json::to_vec_pretty(&settings)?,
        )?;
        crate::tree::forget();
    }
    if receipt_changed {
        tm_machine::paths::atomic_write_private(receipt, &serde_json::to_vec_pretty(&current)?)?;
    }
    Ok(())
}

fn migrated_history_backup_policy(config: &Path, receipt: &TreeReceipt) -> Result<Option<Value>> {
    let fleet = config.join("fleet/history-backup.yaml");
    let parked = config.join(PRE_TREE_FOLDER).join("history-backup.yaml");
    let path = if exists(&fleet)?
        && (receipt
            .written
            .iter()
            .any(|path| path == Path::new("fleet/history-backup.yaml"))
            || exists(&parked)?)
    {
        fleet
    } else if exists(&parked)? {
        parked
    } else {
        return Ok(None);
    };
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let policy: Value =
        serde_yaml::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    Ok(policy.is_object().then_some(policy))
}

fn has_overlapping_leaf(local: &Value, policy: &Value) -> bool {
    match (local, policy) {
        (Value::Object(local), Value::Object(policy)) => policy.iter().any(|(key, value)| {
            local
                .get(key)
                .is_some_and(|existing| has_overlapping_leaf(existing, value))
        }),
        _ => true,
    }
}

fn strip_migrated_overrides(
    settings: &mut Value,
    local: &mut Value,
    policy: &Value,
) -> (bool, bool) {
    let (Some(local_map), Some(policy_map)) = (local.as_object_mut(), policy.as_object()) else {
        return (false, false);
    };
    let mut settings_changed = false;
    let mut local_changed = false;
    let keys: Vec<String> = policy_map
        .keys()
        .filter(|key| local_map.contains_key(*key))
        .cloned()
        .collect();
    for key in keys {
        let policy_child = &policy_map[&key];
        let local_child = local_map.get_mut(&key).expect("checked key");
        if local_child.is_object() && policy_child.is_object() {
            let (child_settings_changed, child_local_changed) =
                match settings.as_object_mut().and_then(|map| map.get_mut(&key)) {
                    Some(settings_child) if settings_child.is_object() => {
                        strip_migrated_overrides(settings_child, local_child, policy_child)
                    }
                    _ => {
                        let mut missing = Value::Null;
                        strip_migrated_overrides(&mut missing, local_child, policy_child)
                    }
                };
            if child_settings_changed {
                settings_changed = true;
                if settings
                    .as_object()
                    .and_then(|map| map.get(&key))
                    .and_then(Value::as_object)
                    .is_some_and(serde_json::Map::is_empty)
                {
                    settings.as_object_mut().expect("object").remove(&key);
                }
            }
            if child_local_changed {
                local_changed = true;
                if local_map
                    .get(&key)
                    .and_then(Value::as_object)
                    .is_some_and(serde_json::Map::is_empty)
                {
                    local_map.remove(&key);
                }
            }
        } else {
            if let Some(settings_map) = settings.as_object_mut()
                && settings_map
                    .get(&key)
                    .is_some_and(|current| current == local_child)
            {
                settings_map.remove(&key);
                settings_changed = true;
            }
            local_map.remove(&key);
            local_changed = true;
        }
    }
    (settings_changed, local_changed)
}

/// Convert this machine's pre-tree configuration into the tree. The old files
/// move intact into `config/.pre-tree/`, from where a rollback moves them back,
/// and `config.yaml` merges into `settings.json`. Principals stay where they
/// are. A tree that does not compile fails the migration and leaves the old
/// layout in place.
pub(crate) fn migrate_tree(config: &Path) -> Result<()> {
    let root = config.parent().context("the config folder has no parent")?;
    let receipt = tree_receipt(config);
    reconcile_migrated_history_backup(config, root, &receipt)?;
    let present = || {
        PRE_TREE_CONFIG
            .iter()
            .map(|name| config.join(name))
            .filter(|path| fs::symlink_metadata(path).is_ok())
            .collect::<Vec<_>>()
    };
    if present().is_empty() && !exists(&staging_dir(config))? {
        return Ok(());
    }
    let _lock = FileLock::acquire(&receipt.with_extension("lock"))?;
    let parked = config.join(PRE_TREE_FOLDER);
    let staging = staging_dir(config);
    recover_tree_migration(config, &staging)?;
    let legacy = present();
    if legacy.is_empty() {
        return Ok(());
    }
    let previous = read_receipt(&receipt)?;
    let first = !exists(&receipt)?;
    // old files can arrive after a migration too (an older writer, a restored
    // backup): the parked layout with them laid over it converts again.
    let source = staging.join("old");
    fs::create_dir_all(&source)?;
    if exists(&parked)? {
        overlay(&parked, &source)?;
    }
    for path in &legacy {
        overlay(
            path,
            &source.join(path.file_name().context("legacy entry name")?),
        )?;
    }
    // before the first migration `scripts/` holds the old overrides; after it,
    // the tree's own scripts
    let scripts = config.join("scripts");
    let original_scripts_inode = if first && exists(&scripts)? {
        overlay(&scripts, &source.join("scripts"))?;
        Some(fs::metadata(&scripts)?.ino())
    } else {
        None
    };
    let moved_scripts = original_scripts_inode.is_some();
    let report = convert_legacy(&source, &staging.join("tree"), config)?;

    // a tree file is replaced only when a migration wrote it and nobody has
    // edited it since
    let unedited = |relative: &Path| -> Result<bool> {
        // the first migration replaces the whole old scripts directory
        if moved_scripts && relative.starts_with("scripts") {
            return Ok(true);
        }
        let path = config.join(relative);
        Ok(!exists(&path)?
            || previous.hashes.get(relative).map(String::as_str)
                == Some(crate::crypto::sha256_hex(&fs::read(&path)?).as_str()))
    };
    let mut retired = previous.written.clone();
    retired.retain(|relative| !report.written.contains(relative));
    for relative in report.written.iter().chain(&retired) {
        if !unedited(relative)? {
            bail!(
                "{} holds a tree file ({}) the old layout would replace; move the old files into {} or edit the tree instead",
                config.display(),
                relative.display(),
                parked.display()
            );
        }
    }
    // this machine's settings are prepared before anything moves, so a
    // settings.json that does not parse stops the migration untouched
    let settings = root.join("settings.json");
    let settings_update = if legacy.iter().any(|path| path.ends_with("config.yaml"))
        && report
            .local
            .as_object()
            .is_some_and(|local| !local.is_empty())
    {
        let mut merged = match fs::read(&settings) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} does not parse", settings.display()))?,
            Err(error) if error.kind() == ErrorKind::NotFound => Value::Object(Default::default()),
            Err(error) => return Err(error.into()),
        };
        crate::tree::merge(&mut merged, report.local.clone());
        Some(serde_json::to_vec_pretty(&merged)?)
    } else {
        None
    };
    let mut planned = BTreeMap::new();
    for relative in &report.written {
        planned.insert(
            relative.clone(),
            crate::crypto::sha256_hex(&fs::read(staging.join("tree").join(relative))?),
        );
    }
    let journal = TreeJournal {
        touched: report
            .written
            .iter()
            .chain(&retired)
            .filter(|path| !(moved_scripts && path.starts_with("scripts")))
            .cloned()
            .collect(),
        planned: planned.clone(),
        moved_scripts,
        original_scripts_inode,
    };
    let parked_scripts = staging.join("scripts");
    if moved_scripts {
        let converted = staging.join("tree/scripts");
        fs::create_dir_all(&converted)?;
        fs::rename(converted, &parked_scripts)?;
    }
    // the journal lands before the first change: an interrupted run is undone,
    // or finished when its receipt already landed
    tm_machine::paths::atomic_write_private(
        &staging.join(JOURNAL),
        &serde_json::to_vec_pretty(&journal)?,
    )?;
    if moved_scripts {
        exchange_directories(&scripts, &parked_scripts)?;
    }
    let backup = staging.join("backup");
    for relative in &journal.touched {
        let to = config.join(relative);
        if exists(&to)? {
            let saved = backup.join(relative);
            fs::create_dir_all(saved.parent().context("backup folder")?)?;
            if retired.contains(relative) {
                fs::rename(&to, &saved)?;
            } else {
                fs::hard_link(&to, &saved)?;
            }
        }
    }
    for relative in &report.written {
        if moved_scripts && relative.starts_with("scripts") {
            continue;
        }
        let to = config.join(relative);
        fs::create_dir_all(to.parent().context("tree folder")?)?;
        fs::rename(staging.join("tree").join(relative), &to)
            .with_context(|| format!("install {}", to.display()))?;
    }
    if let Err(error) = crate::tree::check_tree(config) {
        undo_tree_migration(config, &staging, &journal)?;
        fs::remove_dir_all(&staging)?;
        return Err(error.context(format!(
            "the tree converted from {} does not load; the previous layout is untouched",
            config.display()
        )));
    }
    if let Some(bytes) = settings_update {
        let _lock = crate::tree::settings_lock()?;
        tm_machine::paths::atomic_write_private(&settings, &bytes)?;
    }
    let done = TreeReceipt {
        hashes: planned,
        ..report
    };
    tm_machine::paths::atomic_write_private(&receipt, &serde_json::to_vec_pretty(&done)?)?;
    // the receipt commits the run: the old layout now rests whole in
    // `.pre-tree/`, so an edit to an old path fails loudly instead of doing
    // nothing; a rollback moves it back
    park_tree_migration(config, &staging, &journal)?;
    for path in &legacy {
        overlay(
            path,
            &parked.join(path.file_name().context("legacy entry name")?),
        )?;
        if fs::symlink_metadata(path)?.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    fs::remove_dir_all(&staging)?;
    Ok(())
}

const JOURNAL: &str = "journal.json";

/// what a migration is about to change, written before it changes anything
#[derive(Debug, Serialize, Deserialize)]
struct TreeJournal {
    touched: Vec<PathBuf>,
    planned: BTreeMap<PathBuf, String>,
    moved_scripts: bool,
    #[serde(default)]
    original_scripts_inode: Option<u64>,
}

fn exchange_directories(left: &Path, right: &Path) -> Result<()> {
    let left = std::ffi::CString::new(left.as_os_str().as_bytes())?;
    let right = std::ffi::CString::new(right.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(left.as_ptr(), right.as_ptr(), libc::RENAME_SWAP) };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            left.as_ptr(),
            libc::AT_FDCWD,
            right.as_ptr(),
            libc::RENAME_EXCHANGE,
        ) as i32
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("exchange live and staged scripts");
    }
    Ok(())
}

fn staging_dir(config: &Path) -> PathBuf {
    config.join(format!(".{TREE_MIGRATION}-staging"))
}

fn read_receipt(receipt: &Path) -> Result<TreeReceipt> {
    match fs::read(receipt) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(TreeReceipt::default()),
        Err(error) => Err(error.into()),
    }
}

/// finish or undo a migration a crash interrupted, then clear its staging
fn recover_tree_migration(config: &Path, staging: &Path) -> Result<()> {
    if !exists(staging)? {
        return Ok(());
    }
    if let Ok(bytes) = fs::read(staging.join(JOURNAL)) {
        let journal: TreeJournal = serde_json::from_slice(&bytes)?;
        let committed = read_receipt(&tree_receipt(config))?.hashes == journal.planned;
        if committed {
            park_tree_migration(config, staging, &journal)?;
        } else {
            undo_tree_migration(config, staging, &journal)?;
        }
    }
    fs::remove_dir_all(staging)?;
    Ok(())
}

/// put back what a migration replaced: its own files go, saved ones return
fn undo_tree_migration(config: &Path, staging: &Path, journal: &TreeJournal) -> Result<()> {
    for relative in &journal.touched {
        let path = config.join(relative);
        let saved = staging.join("backup").join(relative);
        if let Some(planned) = journal.planned.get(relative)
            && exists(&path)?
            && !exists(&staging.join("tree").join(relative))?
            && crate::crypto::sha256_hex(&fs::read(&path)?) == *planned
        {
            if exists(&saved)? {
                fs::rename(&saved, &path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
        if exists(&saved)? && !exists(&path)? {
            fs::create_dir_all(path.parent().context("tree folder")?)?;
            fs::rename(&saved, &path)?;
        }
    }
    let scripts = config.join("scripts");
    let parked_scripts = staging.join("scripts");
    if let Some(original_inode) = journal.original_scripts_inode {
        if fs::metadata(&parked_scripts).is_ok_and(|meta| meta.ino() == original_inode) {
            exchange_directories(&scripts, &parked_scripts)?;
        }
    } else if journal.moved_scripts && exists(&parked_scripts)? {
        // the tree's own scripts were only what this run installed
        if exists(&scripts)? && prune_empty(&scripts)? {
            fs::remove_dir(&scripts)?;
        }
        if !exists(&scripts)? {
            fs::rename(parked_scripts, &scripts)?;
        }
    }
    Ok(())
}

/// remove empty folders under `dir`; whether `dir` itself is now empty
fn prune_empty(dir: &Path) -> Result<bool> {
    let mut empty = true;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if fs::symlink_metadata(&path)?.is_dir() && prune_empty(&path)? {
            fs::remove_dir(&path)?;
        } else {
            empty = false;
        }
    }
    Ok(empty)
}

/// a committed run's old scripts rest in `.pre-tree/scripts`
fn park_tree_migration(config: &Path, staging: &Path, journal: &TreeJournal) -> Result<()> {
    let from = staging.join("scripts");
    if !journal.moved_scripts || !exists(&from)? {
        return Ok(());
    }
    let parked = config.join(PRE_TREE_FOLDER);
    fs::create_dir_all(&parked)?;
    if exists(&parked.join("scripts"))? {
        overlay(&from, &parked.join("scripts"))?;
        fs::remove_dir_all(&from)?;
    } else {
        fs::rename(&from, parked.join("scripts"))?;
    }
    Ok(())
}

/// copy `from` onto `to`, replacing files of the same name and keeping the
/// rest; links stay links, and installed dependencies are not configuration
fn overlay(from: &Path, to: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        if fs::symlink_metadata(to).is_ok() {
            fs::remove_file(to)?;
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(fs::read_link(from)?, to)
            .with_context(|| format!("copy link {}", from.display()))?;
    } else if meta.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            if entry.file_name() == "node_modules" {
                continue;
            }
            overlay(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(from, to).with_context(|| format!("copy {}", from.display()))?;
    }
    Ok(())
}
