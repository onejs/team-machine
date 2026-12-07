use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default)]
pub struct Settings {
    pub acknowledgement_secs: u64,
    pub heartbeat_secs: u64,
    pub stale_secs: u64,
    pub retention_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            acknowledgement_secs: 60,
            heartbeat_secs: 5,
            stale_secs: 30,
            retention_secs: 14 * 24 * 3600,
        }
    }
}

pub(crate) fn requested_id() -> Result<Option<String>> {
    let Some(id) = std::env::var_os("TM_EXECUTION_ID") else {
        return Ok(None);
    };
    let id = id
        .into_string()
        .map_err(|_| anyhow::anyhow!("execution id is not UTF-8"))?;
    anyhow::ensure!(
        crate::launch_receipt::is_launch_token(&id),
        "invalid execution id"
    );
    Ok(Some(id))
}

pub(crate) fn settings() -> Result<Settings> {
    let settings = crate::config_engine::runtime_global_engine()?
        .execution
        .receipts
        .clone();
    anyhow::ensure!(
        settings.acknowledgement_secs > 0
            && settings.heartbeat_secs > 0
            && settings.stale_secs >= settings.heartbeat_secs
            && settings.retention_secs > 0,
        "execution.receipts requires positive intervals and stale_secs >= heartbeat_secs"
    );
    Ok(settings)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Accepted,
    Started,
    Running,
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub id: String,
    pub machine: String,
    pub revision: u64,
    pub state: State,
    pub accepted_at_ms: u64,
    pub updated_at_ms: u64,
    pub session_id: Option<String>,
    pub executor_pid: Option<u32>,
    pub executor_started_ms: Option<u64>,
    pub released: bool,
    pub started_at_ms: Option<u64>,
    pub heartbeat_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub error: Option<String>,
    pub output: Option<PathBuf>,
    pub errors: Option<PathBuf>,
    pub output_bytes: Option<u64>,
    pub stale: bool,
    pub expired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<crate::launch_attempt::Requester>,
}

fn path(token: &str) -> Result<PathBuf> {
    crate::launch_attempt::validate_token(token)?;
    Ok(crate::paths::require_state_dir()?
        .join("execution-receipts")
        .join(format!("{token}.json")))
}

fn write(receipt: &Receipt) -> Result<()> {
    crate::paths::atomic_write_private(&path(&receipt.id)?, &serde_json::to_vec(receipt)?)
}

fn read_stored(token: &str) -> Result<Option<Receipt>> {
    let bytes = match std::fs::read(path(token)?) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read execution receipt"),
    };
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub(crate) fn read(token: &str) -> Result<Option<Receipt>> {
    let path = path(token)?;
    let Some(mut receipt) = read_stored(token)? else {
        return Ok(None);
    };
    if matches!(receipt.state, State::Accepted) {
        match crate::launch_attempt::repair(token)? {
            Some(crate::launch_attempt::Attempt::Failed {
                error,
                session_absent: true,
            }) => refuse_accepted(&mut receipt, error)?,
            Some(crate::launch_attempt::Attempt::Abandoned) => refuse_accepted(
                &mut receipt,
                "launch abandoned before execution".to_string(),
            )?,
            // the wrapper published its session and died before its executor
            // recorded a start, so nothing else will ever advance this receipt.
            Some(crate::launch_attempt::Attempt::Started { session_id })
                if crate::session::load_record_readonly(&session_id)
                    .is_ok_and(|record| crate::session::session_has_ended(&record)) =>
            {
                let _lock = crate::launch_attempt::lock_receipt(&path)?;
                receipt = serde_json::from_slice(&std::fs::read(&path)?)?;
                if matches!(receipt.state, State::Accepted) {
                    receipt.session_id = Some(session_id);
                    interrupt(
                        &mut receipt,
                        "execution interrupted before its executor started",
                    )?;
                }
            }
            _ => {}
        }
    }
    if matches!(receipt.state, State::Started | State::Running)
        && receipt.executor_pid.is_some_and(|pid| {
            !crate::session::pid_is_live(pid)
                || receipt
                    .executor_started_ms
                    .zip(crate::windows::process_started_ms(pid))
                    .is_some_and(|(expected, actual)| expected != actual)
        })
    {
        let _lock = crate::launch_attempt::lock_receipt(&path)?;
        receipt = serde_json::from_slice(&std::fs::read(&path)?)?;
        if !matches!(receipt.state, State::Finished) {
            interrupt(
                &mut receipt,
                "execution interrupted: executor disappeared; cleanup is unconfirmed",
            )?;
        }
    }
    let settings = settings()?;
    receipt.expired |= receipt.finished_at_ms.is_some_and(|at| {
        crate::session::now_ms().saturating_sub(at) > settings.retention_secs.saturating_mul(1000)
    });
    receipt.stale = !matches!(receipt.state, State::Finished)
        && crate::session::now_ms().saturating_sub(receipt.updated_at_ms)
            > settings.stale_secs.saturating_mul(1000);
    Ok(Some(receipt))
}

fn refuse_accepted(receipt: &mut Receipt, error: String) -> Result<()> {
    receipt.revision += 1;
    receipt.state = State::Finished;
    receipt.updated_at_ms = crate::session::now_ms();
    receipt.finished_at_ms = Some(receipt.updated_at_ms);
    receipt.error = Some(error);
    receipt.released = true;
    write(receipt)
}

/// finish a receipt whose executor is gone, naming how its session ended so a
/// caller learns the death at once and from the receipt, not from a deadline.
fn interrupt(receipt: &mut Receipt, headline: &str) -> Result<()> {
    let end = receipt
        .session_id
        .as_deref()
        .and_then(|id| session_end(id, receipt));
    receipt.revision += 1;
    receipt.state = State::Finished;
    receipt.updated_at_ms = crate::session::now_ms();
    receipt.finished_at_ms = Some(receipt.updated_at_ms);
    receipt.error = Some(match &end {
        Some(end) => format!("{headline}: {}", end.summary),
        None => headline.to_string(),
    });
    if let Some(end) = end {
        receipt.exit_code = end.exit_code;
        receipt.signal = end.signal;
    }
    retain_output(receipt)?;
    write(receipt)
}

struct SessionEnd {
    exit_code: Option<i32>,
    signal: Option<String>,
    summary: String,
}

const END_TAIL_BYTES: u64 = 2048;

/// how a session ended: its recorded exit, the attributed stop or signal and
/// the last text it printed. a wrapper that vanished recorded none of them,
/// which the summary says outright rather than leaving an unexplained gap.
fn session_end(session_id: &str, receipt: &Receipt) -> Option<SessionEnd> {
    let record = crate::session::load_record_readonly(session_id).ok()?;
    let termination = crate::events::read_termination_attribution(&record.events_path)
        .ok()
        .flatten();
    let signal = match termination.as_ref().map(|end| &end.cause) {
        Some(crate::events::ActionCause::ExternalSignal { signal }) => Some(signal.clone()),
        _ => None,
    };
    let mut summary = match &termination {
        Some(end) => format!(
            "session {session_id} ended: {} by {} ({})",
            end.action, end.actor, end.cause
        ),
        None if record.exit_code.is_some() => {
            format!("session {session_id}'s wrapper disappeared after the child exited")
        }
        None => match record.wrapper_pid {
            Some(pid) => format!(
                "session {session_id} ended: its wrapper (pid {pid}) vanished without recording an exit, so it was killed or crashed"
            ),
            None => format!("session {session_id} ended without recording an exit"),
        },
    };
    match record.exit_code {
        Some(code) => summary.push_str(&format!("; exit code {code}")),
        None => summary.push_str("; no exit code"),
    }
    let sources = [
        ("stderr", receipt.errors.clone()),
        ("stdout", receipt.output.clone()),
        ("terminal", Some(record.pty_log_path.clone())),
    ];
    let tail = sources.iter().find_map(|(label, path)| {
        let text = tail_text(path.as_deref()?)?;
        Some(format!("{label}: {text}"))
    });
    match tail {
        Some(tail) => summary.push_str(&format!("; last output {tail}")),
        None => summary.push_str("; it printed no output"),
    }
    Some(SessionEnd {
        exit_code: record.exit_code,
        signal,
        summary,
    })
}

fn tail_text(path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(END_TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(END_TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    let text = crate::ansi::strip(&String::from_utf8_lossy(&bytes));
    let text = text.trim();
    (!text.is_empty()).then(|| format!("{text:?}"))
}

struct PruneCache {
    directory: PathBuf,
    retention_secs: u64,
    last_scan: SystemTime,
    due: HashMap<OsString, Option<SystemTime>>,
}

pub(crate) fn prune() -> Result<()> {
    let state = crate::paths::require_state_dir()?;
    prune_at(&state, settings()?.retention_secs, SystemTime::now())
}

fn prune_at(state: &Path, retention_secs: u64, scanned_at: SystemTime) -> Result<()> {
    let directory = state.join("execution-receipts");
    if !directory.exists() {
        return Ok(());
    }
    // receipt writes only move the mtime forward. recheck at the earliest
    // possible expiry even if another writer replaced the file since the scan.
    static CACHE: Mutex<Option<PruneCache>> = Mutex::new(None);
    let retention = retention_secs.saturating_mul(1000);
    let purge_after = retention.saturating_mul(4);
    let window = Duration::from_secs(retention_secs);
    let now = scanned_at.duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    if cache.as_ref().is_none_or(|cache| {
        cache.directory != directory
            || cache.retention_secs != retention_secs
            || cache.last_scan > scanned_at
    }) {
        *cache = Some(PruneCache {
            directory: directory.clone(),
            retention_secs,
            last_scan: scanned_at,
            due: HashMap::new(),
        });
    }
    let cache = cache.as_mut().expect("receipt prune cache");
    cache.last_scan = scanned_at;
    let due = &mut cache.due;
    for entry in std::fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let ext = Path::new(&name).extension().and_then(|ext| ext.to_str());
        if ext == Some("lock") {
            let path = entry.path();
            if !path.with_extension("json").exists()
                && entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.checked_add(window))
                    .is_some_and(|at| at < scanned_at)
            {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if ext != Some("json") {
            continue;
        }
        if due
            .get(&name)
            .is_some_and(|due| due.is_none_or(|at| at >= scanned_at))
        {
            continue;
        }
        if let Ok(modified) = entry.metadata().and_then(|meta| meta.modified())
            && modified <= scanned_at
            && let Some(at) = modified.checked_add(window)
            && at >= scanned_at
        {
            due.insert(name, Some(at));
            continue;
        }
        let path = entry.path();
        let mut receipt: Receipt = serde_json::from_slice(&std::fs::read(&path)?)?;
        let Some(finished_at) = receipt.finished_at_ms else {
            continue;
        };
        let age = now.saturating_sub(finished_at);
        if !matches!(receipt.state, State::Finished) || age <= retention {
            continue;
        }
        crate::launch_attempt::validate_token(&receipt.id)?;
        anyhow::ensure!(
            path == self::path(&receipt.id)?,
            "execution receipt id mismatch"
        );
        let lock = crate::launch_attempt::lock_receipt(&path)?;
        for extension in ["output", "stderr"] {
            let retained = path.with_extension(extension);
            if retained.exists() {
                std::fs::remove_file(retained)?;
            }
        }
        let inputs = state.join("execution-inputs").join(&receipt.id);
        if inputs.exists() {
            std::fs::remove_dir_all(inputs)?;
        }
        if age > purge_after {
            drop(lock);
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(path.with_extension("lock"));
            due.remove(&name);
            continue;
        }
        if !receipt.expired || receipt.output.is_some() || receipt.errors.is_some() {
            receipt.expired = true;
            receipt.output = None;
            receipt.errors = None;
            receipt.revision += 1;
            receipt.updated_at_ms = now;
            write(&receipt)?;
        }
        let purge_at = UNIX_EPOCH + Duration::from_millis(finished_at.saturating_add(purge_after));
        due.insert(name, Some(purge_at));
    }
    Ok(())
}

pub(crate) fn accepted(token: &str) -> Result<()> {
    let now = crate::session::now_ms();
    let receipt = Receipt {
        id: token.to_string(),
        machine: crate::machine::Machine::load_or_init()?.id().to_string(),
        revision: 1,
        state: State::Accepted,
        accepted_at_ms: now,
        updated_at_ms: now,
        session_id: None,
        executor_pid: None,
        executor_started_ms: None,
        released: false,
        started_at_ms: None,
        heartbeat_at_ms: None,
        finished_at_ms: None,
        exit_code: None,
        signal: None,
        error: None,
        output: None,
        errors: None,
        output_bytes: None,
        stale: false,
        expired: false,
        requester: crate::launch_attempt::requester(token)?,
    };
    let path = path(token)?;
    let parent = path
        .parent()
        .context("execution receipt has no directory")?;
    std::fs::create_dir_all(parent)?;
    let temporary = tempfile::NamedTempFile::new_in(parent)?;
    std::fs::write(temporary.path(), serde_json::to_vec(&receipt)?)?;
    temporary.as_file().sync_all()?;
    match std::fs::hard_link(temporary.path(), &path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).context("acknowledge execution acceptance"),
    }
}

pub(crate) fn attribute(
    token: &str,
    requester: Option<crate::launch_attempt::Requester>,
) -> Result<()> {
    accepted(token)?;
    let _lock = crate::launch_attempt::lock_receipt(&path(token)?)?;
    let mut receipt = read_stored(token)?.context("missing accepted execution receipt")?;
    if receipt.requester.is_none() {
        receipt.requester = requester;
        write(&receipt)?;
    }
    Ok(())
}

pub(crate) fn refuse(token: &str, error: &str) -> Result<()> {
    let Some(mut receipt) = read(token)? else {
        return Ok(());
    };
    if !matches!(receipt.state, State::Accepted) {
        return Ok(());
    }
    receipt.revision += 1;
    receipt.state = State::Finished;
    receipt.updated_at_ms = crate::session::now_ms();
    receipt.finished_at_ms = Some(receipt.updated_at_ms);
    receipt.error = Some(error.to_string());
    receipt.released = true;
    write(&receipt)
}

pub(crate) fn print(receipt: &Receipt) -> Result<i32> {
    let progress = if matches!(receipt.state, State::Accepted) {
        crate::launch_attempt::progress(&receipt.id).ok().flatten()
    } else {
        None
    };
    print_with_progress(receipt, progress)
}

pub(crate) fn print_with_progress(
    receipt: &Receipt,
    progress: Option<serde_json::Value>,
) -> Result<i32> {
    let pending = matches!(receipt.state, State::Accepted);
    let mut view = serde_json::json!({
        "status": if receipt.expired { "expired" } else if pending { "pending" } else if receipt.session_id.is_some() { "found" } else { "absent" },
        "execution": receipt,
        "resolve": format!("tm show launch-token {}", receipt.id),
    });
    if let Some(session) = &receipt.session_id {
        view["session_id"] = session.clone().into();
    } else if matches!(receipt.state, State::Finished)
        && let Some(error) = &receipt.error
    {
        view["receipt"] = "failed".into();
        view["error"] = error.clone().into();
    }
    if pending {
        view["launch_token"] = receipt.id.clone().into();
        if let Some(progress) = progress {
            view["progress"] = progress;
        }
    }
    println!("{}", serde_json::to_string_pretty(&view)?);
    Ok(0)
}

fn retain_output(receipt: &mut Receipt) -> Result<()> {
    if let Some(output) = &receipt.output {
        let retained = path(&receipt.id)?.with_extension("output");
        match std::fs::hard_link(output, &retained) {
            Ok(()) => receipt.output = Some(retained),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                receipt.output = Some(retained)
            }
            Err(error) => {
                receipt
                    .error
                    .get_or_insert_with(|| format!("output retention failed: {error}"));
            }
        }
        match std::fs::metadata(receipt.output.as_ref().unwrap()) {
            Ok(metadata) => receipt.output_bytes = Some(metadata.len()),
            Err(error) => receipt.error = Some(format!("output metadata unavailable: {error}")),
        }
    }
    if let Some(errors) = &receipt.errors {
        let retained = path(&receipt.id)?.with_extension("stderr");
        match std::fs::hard_link(errors, &retained) {
            Ok(()) => receipt.errors = Some(retained),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                receipt.errors = Some(retained)
            }
            Err(error) => {
                receipt
                    .error
                    .get_or_insert_with(|| format!("stderr retention failed: {error}"));
            }
        }
    }
    Ok(())
}

pub(crate) struct Executor {
    stop: Sender<()>,
    heartbeat: Option<JoinHandle<Receipt>>,
}

impl Executor {
    pub(crate) fn started(token: &str, record: &crate::session::SessionRecord) -> Result<Self> {
        // the stored receipt, not `read`: repairing an accepted one scans every
        // live session record under the receipt lock, which on a loaded machine
        // outlasts the spawn parent's silence deadline and kills this wrapper
        // before its first event.
        let mut receipt = read_stored(token)?.context("execution was not accepted")?;
        anyhow::ensure!(
            !matches!(receipt.state, State::Finished),
            "execution {token} was already settled: {}",
            receipt
                .error
                .as_deref()
                .unwrap_or("finished before its executor started")
        );
        receipt.revision += 1;
        receipt.state = State::Started;
        receipt.updated_at_ms = crate::session::now_ms();
        receipt.session_id = Some(record.id.clone());
        receipt.executor_pid = Some(std::process::id());
        receipt.executor_started_ms = crate::windows::process_started_ms(std::process::id());
        receipt.started_at_ms = Some(record.started_at_ms);
        let directory = std::env::var_os("TM_EXECUTION_OUTPUT_DIRECTORY").map(PathBuf::from);
        receipt.output = Some(
            directory
                .as_ref()
                .map(|path| path.join("stdout"))
                .unwrap_or_else(|| record.pty_log_path.clone()),
        );
        receipt.errors = directory.map(|path| path.join("stderr"));
        write(&receipt)?;
        let interval = Duration::from_secs(settings()?.heartbeat_secs);
        let (stop, stopped) = mpsc::channel();
        let heartbeat = std::thread::spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(interval) {
                receipt.revision += 1;
                receipt.state = State::Running;
                receipt.updated_at_ms = crate::session::now_ms();
                receipt.heartbeat_at_ms = Some(receipt.updated_at_ms);
                if let Err(error) = write(&receipt) {
                    tracing::error!(id = %receipt.id, error = %error, "persist execution heartbeat");
                }
            }
            receipt
        });
        Ok(Self {
            stop,
            heartbeat: Some(heartbeat),
        })
    }

    pub(crate) fn finish(mut self, exit_code: i32, signal: Option<String>) -> Result<()> {
        let _ = self.stop.send(());
        let mut receipt = self
            .heartbeat
            .take()
            .unwrap()
            .join()
            .map_err(|_| anyhow::anyhow!("execution heartbeat panicked"))?;
        receipt.revision += 1;
        receipt.state = State::Finished;
        receipt.updated_at_ms = crate::session::now_ms();
        receipt.finished_at_ms = Some(receipt.updated_at_ms);
        receipt.exit_code = Some(exit_code);
        receipt.signal = signal;
        receipt.released = true;
        retain_output(&mut receipt)?;
        write(&receipt)
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_receipts_recheck_retention_and_detect_missing_wrappers() {
        {
            let _home = crate::machine::TempStateHome::new();
            let token = "lt-prune-fixture";
            accepted(token).unwrap();
            let mut receipt = read_stored(token).unwrap().unwrap();
            receipt.state = State::Finished;
            receipt.finished_at_ms = Some(crate::session::now_ms());
            let output = path(token).unwrap().with_extension("output");
            std::fs::write(&output, "retained").unwrap();
            receipt.output = Some(output.clone());
            write(&receipt).unwrap();

            let state = crate::paths::require_state_dir().unwrap();
            let base = SystemTime::now();
            prune_at(&state, 90, base).unwrap();
            prune_at(&state, 90, base + Duration::from_secs(30)).unwrap();
            assert!(output.exists());
            prune_at(&state, 10, base + Duration::from_secs(30)).unwrap();
            assert!(!output.exists());
            let expired = read_stored(token).unwrap().unwrap();
            assert!(expired.expired);
            assert!(expired.output.is_none());
            prune_at(&state, 10, base + Duration::from_secs(50)).unwrap();
            assert!(read_stored(token).unwrap().is_none());
            assert!(!path(token).unwrap().with_extension("lock").exists());
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let token = "lt-vanished";
            let attempt = crate::launch_attempt::begin(token).unwrap();
            accepted(token).unwrap();
            attempt.finish(&Ok("p-vanished".to_string()));
            let events = tempfile::NamedTempFile::new().unwrap();
            let record: crate::session::SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "p-vanished", "pid": 1, "wrapper_pid": 4_000_000, "command": ["bash"],
                "cwd": "/tmp", "scope": "_", "harness": "shell", "started_at_ms": 1,
                "socket_path": "/tmp/p-vanished.sock", "pty_log_path": "/tmp/p-vanished.pty",
                "events_path": events.path(), "summary_path": "/tmp/p-vanished.md",
                "state": "exited", "exited_at_ms": 2,
            }))
            .unwrap();
            crate::session::write_record(&record).unwrap();

            let receipt = read(token).unwrap().unwrap();
            assert!(matches!(receipt.state, State::Finished));
            assert_eq!(receipt.session_id.as_deref(), Some("p-vanished"));
            let error = receipt.error.unwrap();
            assert!(
                error.contains("vanished without recording an exit"),
                "{error}"
            );
            assert!(
                error.contains("no exit code") && error.contains("no output"),
                "{error}"
            );
        }
    }
}
