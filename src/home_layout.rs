use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use regex::Regex;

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
#[cfg(not(test))]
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
pub(crate) const ARCHIVE_MISSES: HomeFile = HomeFile("cache/history", "archive-misses");
pub(crate) const RECOVERY_CLAIMS: HomeFile = HomeFile("runtime/sessions", "recovery-claims");
pub(crate) const AGENT_HOLDERS: HomeFile = HomeFile("runtime/agents", "agent-holders");
pub(crate) const SYNC_STORE: HomeFile = HomeFile("state", "sync");

impl HomeFile {
    pub(crate) fn relative(self) -> PathBuf {
        Path::new(self.0).join(self.1)
    }

    fn at(self, root: &Path) -> PathBuf {
        root.join(self.relative())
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
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => ensure!(
                fs::symlink_metadata(&directory)?.is_dir(),
                "{} must be a directory",
                directory.display()
            ),
            Err(err) => return Err(err).with_context(|| format!("create {}", directory.display())),
        }
    }
    Ok(directory)
}

pub(crate) fn prepare_daemon_logs(root: &Path) -> Result<()> {
    for &log in DAEMON_LOGS {
        log.prepare_at(root)?;
    }
    Ok(())
}

pub(crate) fn prepare_writer_readiness(root: &Path) -> Result<PathBuf> {
    let directory = prepare_subdirectory(root, Path::new("runtime/cloud-writer/readiness"))?;
    let name = Regex::new(r"^cloud-writer-[0-9a-f]{40}\.ready(?:\.progress|\.[0-9]+\.next)?$")?;
    // the supervisor owning this home has stopped before its successor starts
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|file| name.is_match(file))
            && entry.file_type()?.is_file()
        {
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
