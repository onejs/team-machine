//! identity of a launch whose outcome is not yet confirmed: the caller's copy of the target's attempt receipt.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths;

/// how long after saving a pending receipt a spawn may still begin on the target:
/// daemon worst-case spawn answer plus one cloud Spawn expiry plus clock-skew slack.
/// past this, a target that reads absent proves the launch never arrived.
pub const DELIVERY_WINDOW: Duration = Duration::from_secs(300);

pub const SLOT_LAUNCH_DEADLINE: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingLaunchReceipt {
    pub status: String,
    pub pending: bool,
    pub launch_token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    pub resolve: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preparing: bool,
    /// unix ms when the caller saved this receipt; absent on older receipts, where [`recall`] uses the file mtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// exit status the waiting caller returned; answers `tm show <token>` once the owner dropped the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<Box<crate::execution_receipt::Receipt>>,
}

const RESOLVED_RETENTION: Duration = Duration::from_secs(14 * 24 * 3600);

pub fn delivery_window_closed(receipt: &PendingLaunchReceipt) -> bool {
    let Some(written) = receipt.written_at_ms else {
        return false;
    };
    crate::session::now_ms().saturating_sub(written) >= DELIVERY_WINDOW.as_millis() as u64
}

fn slot_launch_expired(receipt: &PendingLaunchReceipt) -> bool {
    receipt.written_at_ms.is_some_and(|written| {
        crate::session::now_ms().saturating_sub(written) >= SLOT_LAUNCH_DEADLINE.as_millis() as u64
    })
}

impl PendingLaunchReceipt {
    pub fn new(
        launch_token: impl Into<String>,
        machine: impl Into<String>,
        worktree: Option<String>,
    ) -> Self {
        let launch_token = launch_token.into();
        let resolve = format!("tm show {launch_token}");
        Self {
            status: "pending".to_string(),
            pending: true,
            launch_token,
            machine: machine.into(),
            worktree,
            resolve,
            preparing: false,
            written_at_ms: None,
            error: None,
            session_id: None,
            exit_code: None,
            finished_at_ms: None,
            execution: None,
        }
    }

    pub fn preparing(
        launch_token: impl Into<String>,
        machine: impl Into<String>,
        worktree: Option<String>,
    ) -> Self {
        Self {
            preparing: true,
            ..Self::new(launch_token, machine, worktree)
        }
    }
}

impl std::fmt::Display for PendingLaunchReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let machine = if self.machine.is_empty() {
            "this machine".to_string()
        } else {
            format!("`{}`", self.machine)
        };
        let state = if self.preparing {
            "is still starting"
        } else {
            "has an unconfirmed outcome"
        };
        write!(
            formatter,
            "spawn on {machine} {state} (launch token `{}`)",
            self.launch_token
        )?;
        if let Some(worktree) = &self.worktree {
            write!(formatter, " worktree `{worktree}`")?;
        }
        write!(
            formatter,
            "; do not relaunch. resolve with: {}",
            self.resolve
        )
    }
}

impl std::error::Error for PendingLaunchReceipt {}

pub fn pending_receipt_from_spawn_body(
    body: &Value,
    fallback_token: &str,
    fallback_machine: &str,
    fallback_worktree: Option<String>,
) -> Option<PendingLaunchReceipt> {
    if body.get("pending").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let launch_token = body
        .get("launch_token")
        .and_then(Value::as_str)
        .filter(|token| is_launch_token(token))
        .unwrap_or(fallback_token);
    if !is_launch_token(launch_token) {
        return None;
    }
    let machine = body
        .get("machine")
        .and_then(Value::as_str)
        .filter(|machine| !machine.is_empty())
        .unwrap_or(fallback_machine)
        .to_string();
    let worktree = body
        .get("worktree")
        .and_then(Value::as_str)
        .filter(|worktree| !worktree.is_empty())
        .map(str::to_string)
        .or(fallback_worktree);
    let mut receipt = PendingLaunchReceipt::new(launch_token, machine, worktree);
    receipt.preparing = body.get("preparing").and_then(Value::as_bool) == Some(true);
    if let Some(resolve) = body
        .get("resolve")
        .and_then(Value::as_str)
        .filter(|resolve| !resolve.is_empty())
    {
        receipt.resolve = resolve.to_string();
    }
    Some(receipt)
}

pub fn session_id_from_lookup(value: &Value) -> Option<String> {
    let session_id = value
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|session_id| !session_id.is_empty())?;
    Some(session_id.to_string())
}

/// callers branch on this, never on error wording: only `SettledAbsent` proves nothing ran and the token is fenced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchVerdict {
    Session(String),
    Pending,
    Failed(String),
    SettledAbsent,
    Unknown,
}

impl LaunchVerdict {
    pub fn from_lookup(value: &Value) -> Self {
        if let Some(session_id) = session_id_from_lookup(value) {
            return Self::Session(session_id);
        }
        if value.get("pending").and_then(Value::as_bool) == Some(true) {
            return Self::Pending;
        }
        if let Some(error) = value.get("failed").and_then(Value::as_str) {
            return Self::Failed(error.to_string());
        }
        if value.get("settled_absent").and_then(Value::as_bool) == Some(true) {
            return Self::SettledAbsent;
        }
        Self::Unknown
    }
}

pub fn is_launch_token(token: &str) -> bool {
    let Some(rest) = token.strip_prefix("lt-") else {
        return false;
    };
    (1..=125).contains(&rest.len())
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn receipt_path(token: &str) -> Result<PathBuf> {
    if !is_launch_token(token) {
        bail!("invalid launch token `{token}`");
    }
    Ok(paths::require_state_dir()?
        .join("launch-receipts")
        .join(format!("{token}.json")))
}

/// stamps the save time unless the receipt already has one, so a terminal rewrite keeps the original delivery bound.
pub fn remember(receipt: &PendingLaunchReceipt) -> Result<()> {
    let path = receipt_path(&receipt.launch_token)?;
    let _lock = crate::launch_attempt::lock_receipt(&path)?;
    let mut receipt = receipt.clone();
    if let Some(saved) = read_receipt(&receipt.launch_token, false)? {
        if saved.session_id.is_some() || (!saved.pending && receipt.pending) {
            return Ok(());
        }
        receipt.written_at_ms = saved.written_at_ms;
    }
    write_receipt(&path, &receipt)
}

fn slot_launch_dir(parent: &str, key: &str, value: &str) -> Result<PathBuf> {
    let identity = crate::federation::sha256_hex(format!("{parent}\0{key}\0{value}").as_bytes());
    Ok(paths::require_state_dir()?
        .join("launch-receipts/slots")
        .join(identity))
}

pub(crate) fn index_for_slot(
    token: &str,
    parent: &str,
    slug: Option<&str>,
    task: Option<&str>,
) -> Result<()> {
    anyhow::ensure!(is_launch_token(token), "invalid launch token");
    for (kind, value) in [("slug", slug), ("task", task)] {
        if let Some(value) = value {
            let dir = slot_launch_dir(parent, kind, value)?;
            paths::atomic_write_private(&dir.join(token), b"")?;
        }
    }
    Ok(())
}

pub(crate) fn slot_has_remote_worker(
    parent: &str,
    slug: &str,
    task: &str,
    is_active: impl Fn(&str, &str) -> bool,
) -> Result<bool> {
    let mut checked = std::collections::HashSet::new();
    for (kind, value) in [("slug", slug), ("task", task)] {
        let dir = slot_launch_dir(parent, kind, value)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let token = entry.file_name().to_string_lossy().into_owned();
            if !is_launch_token(&token) {
                continue;
            }
            if checked.insert(token.clone())
                && let Some(receipt) = read_receipt(&token, false)?
                && receipt.error.is_none()
                && receipt.finished_at_ms.is_none()
                && ((receipt.pending && !delivery_window_closed(&receipt))
                    || ((receipt.session_id.is_some() || !slot_launch_expired(&receipt))
                        && is_active(&receipt.machine, &token)))
            {
                return Ok(true);
            }
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(false)
}

fn write_receipt(path: &std::path::Path, receipt: &PendingLaunchReceipt) -> Result<()> {
    let mut stamped = receipt.clone();
    if stamped.written_at_ms.is_none() {
        stamped.written_at_ms = Some(crate::session::now_ms());
    }
    let bytes = serde_json::to_vec(&stamped).context("encode pending launch receipt")?;
    paths::atomic_write_private(path, &bytes)
}

/// the first resolution wins: a lookup that captured the receipt while pending must not turn a finished launch back into started.
/// `resolve` and [`finish`] hold one lock while replacing the receipt.
pub fn resolve(token: &str, machine: &str, session_id: &str) -> Result<()> {
    let path = receipt_path(token)?;
    let _lock = crate::launch_attempt::lock_receipt(&path)?;
    let mut receipt = match read_receipt(token, false)? {
        Some(receipt) if receipt.session_id.is_some() => return Ok(()),
        Some(receipt) => receipt,
        None => PendingLaunchReceipt::new(token, machine, None),
    };
    receipt.status = "started".to_string();
    receipt.pending = false;
    receipt.preparing = false;
    receipt.error = None;
    receipt.session_id = Some(session_id.to_string());
    write_receipt(&path, &receipt)
}

pub(crate) fn record_startup_failure(
    token: &str,
    session_id: &str,
    error: &str,
    exit_code: Option<i32>,
) -> Result<()> {
    let path = receipt_path(token)?;
    let _lock = crate::launch_attempt::lock_receipt(&path)?;
    let Some(mut receipt) = read_receipt(token, false)? else {
        return Ok(());
    };
    if receipt.session_id.as_deref() != Some(session_id) {
        bail!("startup failure does not match the resolved session");
    }
    receipt.status = "startup_failed".to_string();
    receipt.error = Some(error.to_string());
    receipt.exit_code = exit_code;
    write_receipt(&path, &receipt)
}

pub fn finish(token: &str, exit_code: i32) -> Result<()> {
    let path = receipt_path(token)?;
    if !path.exists() {
        return Ok(());
    }
    let _lock = crate::launch_attempt::lock_receipt(&path)?;
    let Some(mut receipt) = read_receipt(token, false)? else {
        return Ok(());
    };
    if receipt.session_id.is_none() {
        return Ok(());
    }
    if receipt.status != "startup_failed" {
        receipt.status = "finished".to_string();
    }
    receipt.exit_code = Some(exit_code);
    receipt.finished_at_ms = Some(crate::session::now_ms());
    write_receipt(&path, &receipt)
}

fn retention_ms() -> u64 {
    crate::execution_receipt::settings()
        .map(|settings| settings.retention_secs.saturating_mul(1000))
        .unwrap_or(RESOLVED_RETENTION.as_millis() as u64)
}

pub(crate) fn prune_orphan_locks(scan: &mut Option<fs::ReadDir>) {
    const ENTRIES_PER_SWEEP: usize = 1024;
    let Ok(dir) = paths::require_state_dir().map(|dir| dir.join("launch-receipts")) else {
        return;
    };
    if scan.is_none() {
        *scan = fs::read_dir(&dir).ok();
    }
    let Some(entries) = scan.as_mut() else {
        return;
    };
    let now = crate::session::now_ms();
    let retention_ms = retention_ms();
    let stale = |path: &std::path::Path| {
        fs::metadata(path)
            .ok()
            .and_then(|metadata| modified_ms(&metadata))
            .is_some_and(|written| now.saturating_sub(written) >= retention_ms)
    };
    for _ in 0..ENTRIES_PER_SWEEP {
        let Some(entry) = entries.next() else {
            *scan = None;
            return;
        };
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "lock") {
            continue;
        }
        let receipt = path.with_extension("json");
        if receipt.exists() || !stale(&path) {
            continue;
        }
        let Ok(Some(_guard)) = crate::launch_attempt::lock_pruning(&dir) else {
            continue;
        };
        if !receipt.exists() && stale(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn forget(token: &str) {
    if let Ok(path) = receipt_path(token)
        && let Ok(_lock) = crate::launch_attempt::lock_receipt(&path)
    {
        let _ = fs::remove_file(path);
    }
}

pub fn recall(token: &str) -> Result<Option<PendingLaunchReceipt>> {
    read_receipt(token, true)
}

fn read_receipt(token: &str, apply_expiry: bool) -> Result<Option<PendingLaunchReceipt>> {
    if !is_launch_token(token) {
        return Ok(None);
    }
    let path = receipt_path(token)?;
    let mut file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
    let mut receipt: PendingLaunchReceipt =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    let check_expiry = apply_expiry && receipt.session_id.is_some() && receipt.status != "expired";
    if check_expiry || receipt.written_at_ms.is_none() {
        let modified = file.metadata().ok().as_ref().and_then(modified_ms);
        receipt.written_at_ms = receipt.written_at_ms.or(modified);
        if check_expiry
            && modified
                .is_some_and(|at| crate::session::now_ms().saturating_sub(at) >= retention_ms())
        {
            receipt.status = "expired".to_string();
            if let Some(execution) = &mut receipt.execution {
                execution.expired = true;
            }
        }
    }
    Ok(Some(receipt))
}

fn modified_ms(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pruning_waits_for_other_processes_using_a_receipt_lock() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        use std::process::{Command, Stdio};

        if let Some(path) = std::env::var_os("TM_RECEIPT_LOCK_PROBE") {
            let path = std::path::Path::new(&path);
            let guard =
                fs::File::open(path.parent().unwrap().join(".receipt-prune-guard")).unwrap();
            // safety: both descriptors stay open through the lock and probe.
            assert_eq!(unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_SH) }, 0);
            let file = fs::File::options()
                .read(true)
                .write(true)
                .open(path.with_extension("lock"))
                .unwrap();
            println!("receipt-probe-ready");
            std::io::stdout().flush().unwrap();
            assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
            println!("receipt-probe-acquired");
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
            return;
        }

        let _home = crate::machine::TempStateHome::new();
        remember(&PendingLaunchReceipt::new("lt-prune-race", "local", None)).unwrap();
        resolve("lt-prune-race", "local", "s1").unwrap();
        finish("lt-prune-race", 7).unwrap();
        let path = receipt_path("lt-prune-race").unwrap();
        let orphan_path = receipt_path("lt-orphan").unwrap();
        let lock = crate::launch_attempt::lock_receipt(&orphan_path).unwrap();
        let lock_path = orphan_path.with_extension("lock");
        let stored = fs::read(&path).unwrap();
        let mut scan = None;
        for file in [&path, &lock_path] {
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(
                    std::time::SystemTime::now() - RESOLVED_RETENTION - Duration::from_secs(1),
                )
                .unwrap();
        }
        let resolved = recall("lt-prune-race").unwrap().unwrap();
        assert_eq!(resolved.status, "expired");
        assert_eq!(resolved.session_id.as_deref(), Some("s1"));
        let inode = fs::metadata(&lock_path).unwrap().ino();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launch_receipt::tests::pruning_waits_for_other_processes_using_a_receipt_lock",
                "--nocapture",
            ])
            .env("TM_RECEIPT_LOCK_PROBE", &orphan_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("receipt-probe-ready") {
            line.clear();
            assert_ne!(output.read_line(&mut line).unwrap(), 0);
        }
        prune_orphan_locks(&mut scan);
        assert_eq!(fs::metadata(&lock_path).unwrap().ino(), inode);
        assert_eq!(recall("lt-prune-race").unwrap().unwrap().exit_code, Some(7));
        drop(lock);
        while !line.contains("receipt-probe-acquired") {
            line.clear();
            assert_ne!(output.read_line(&mut line).unwrap(), 0);
        }
        prune_orphan_locks(&mut scan);
        assert_eq!(fs::metadata(&lock_path).unwrap().ino(), inode);
        let contender = fs::File::options()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        // safety: contender owns a valid descriptor for this nonblocking attempt.
        assert_ne!(
            unsafe { libc::flock(contender.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert_eq!(recall("lt-prune-race").unwrap().unwrap().exit_code, Some(7));
        child.stdin.take().unwrap().write_all(b"x").unwrap();
        assert!(child.wait().unwrap().success());
        prune_orphan_locks(&mut scan);
        assert!(!lock_path.exists());
        assert_eq!(fs::read(&path).unwrap(), stored);
        let expired = recall("lt-prune-race").unwrap().unwrap();
        assert_eq!(expired.status, "expired");
        assert_eq!(expired.exit_code, Some(7));
    }

    #[test]
    fn launch_receipt_remembers_only_the_current_owned_attempt() {
        {
            let receipt = pending_receipt_from_spawn_body(
                &json!({
                    "pending": true,
                    "launch_token": "lt-ad358b5dcfaaf123daabb64af5664ada",
                    "machine": "stowe-64",
                    "worktree": "demo-app-qa-scan-reanchor",
                    "resolve": "tm show lt-ad358b5dcfaaf123daabb64af5664ada"
                }),
                "lt-fallback",
                "fallback",
                None,
            )
            .expect("pending body");
            assert_eq!(receipt.status, "pending");
            assert!(receipt.pending);
            assert_eq!(receipt.launch_token, "lt-ad358b5dcfaaf123daabb64af5664ada");
            assert_eq!(receipt.machine, "stowe-64");
            assert_eq!(
                receipt.worktree.as_deref(),
                Some("demo-app-qa-scan-reanchor")
            );
            assert_eq!(
                receipt.resolve,
                "tm show lt-ad358b5dcfaaf123daabb64af5664ada"
            );
            let text = receipt.to_string();
            for expected in [
                "stowe-64",
                "lt-ad358b5dcfaaf123daabb64af5664ada",
                "demo-app-qa-scan-reanchor",
                "unconfirmed outcome",
                "do not relaunch",
                "tm show lt-ad358b5dcfaaf123daabb64af5664ada",
            ] {
                assert!(text.contains(expected), "{expected} missing: {text}");
            }
            assert!(!text.contains("target is still preparing"));
            assert!(!text.contains("past the reconcile window"));
            assert!(
                pending_receipt_from_spawn_body(
                    &json!({"session_id": "s1"}),
                    "lt-fallback",
                    "stowe-64",
                    None
                )
                .is_none()
            );
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let receipt = PendingLaunchReceipt::new(
                "lt-caller",
                "stowe-64",
                Some("demo-app-qa-scan-reanchor".to_string()),
            );
            let before = crate::session::now_ms();
            remember(&receipt).expect("remember");
            let recalled = recall("lt-caller").unwrap().expect("recalled");
            assert_eq!(recalled.launch_token, receipt.launch_token);
            assert_eq!(recalled.machine, receipt.machine);
            assert_eq!(recalled.worktree, receipt.worktree);
            assert_eq!(recalled.resolve, receipt.resolve);
            let written = recalled
                .written_at_ms
                .expect("remember stamps the save time");
            assert!(written >= before);
            assert!(written <= crate::session::now_ms());
            let mut terminal = recalled.clone();
            terminal.pending = false;
            terminal.status = "abandoned".to_string();
            remember(&terminal).expect("rewrite terminal");
            remember(&PendingLaunchReceipt::new("lt-caller", "builder-64", None))
                .expect("late pending acknowledgement");
            assert_eq!(recall("lt-caller").unwrap().unwrap().status, "abandoned");
            assert_eq!(
                recall("lt-caller")
                    .unwrap()
                    .expect("terminal")
                    .written_at_ms,
                Some(written)
            );
            assert!(recall("lt-other").unwrap().is_none());
            assert!(
                !paths::state_dir()
                    .unwrap()
                    .join("launch-attempts/lt-caller.json")
                    .exists(),
                "the caller receipt is not a target attempt"
            );
            assert!(crate::launch_attempt::begin("lt-caller").is_ok());
        }

        {
            let _home = crate::machine::TempStateHome::new();
            remember(&PendingLaunchReceipt::new("lt-late", "builder-64", None)).unwrap();
            resolve("lt-late", "builder-64", "s1").unwrap();
            finish("lt-late", 7).unwrap();
            resolve("lt-late", "builder-64", "s1").unwrap();
            remember(&PendingLaunchReceipt::new("lt-late", "builder-64", None)).unwrap();
            let kept = recall("lt-late").unwrap().expect("kept");
            assert_eq!(kept.status, "finished");
            assert_eq!(kept.exit_code, Some(7));
            assert!(kept.finished_at_ms.is_some());
            finish("lt-never", 0).unwrap();
            assert!(recall("lt-never").unwrap().is_none());
            assert!(
                !paths::state_dir()
                    .unwrap()
                    .join("launch-receipts/lt-never.lock")
                    .exists()
            );
        }
    }
}
