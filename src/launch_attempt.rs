//! Durable receipt for one local `/api/spawn` attempt, keyed by the launch
//! token the caller minted before sending the request.
//!
//! A local spawn can outlive its HTTP reply: managed-worktree preparation and
//! harness startup run on the daemon's launch thread after the caller gave up.
//! Before a session record exists, nothing else names that attempt, so a caller
//! that saw a timeout could not tell "still preparing" from "never arrived".
//! The daemon writes `pending` here before any preparation, then transfers
//! ownership to an independent executor before releasing its request. That
//! process records the terminal outcome even across a daemon restart.
//! A caller that finds no receipt writes
//! `abandoned` in the same create-if-absent step, so a request that reaches the
//! daemon afterwards refuses to begin: absence becomes a settled answer instead
//! of a guess.
//!
//! New remote logical requests reserve target custody before dispatch. The
//! target consumes the reservation once and retains its outcome independently
//! of ordinary receipt pruning. Legacy missing outcomes remain unknown.
//!
//! Receipts only cover attempts that carry a caller-minted launch token.
//! Accepted operations without one are visible while they run through the
//! in-memory `crate::spawn_inventory` instead (`GET /api/spawn/inventory`).
//!
//! A pending orphaned by a daemon restart (no handle left to finish or drop
//! it) is aged to its canonical outcome on the next settle, begin conflict,
//! or explicit repair: a token with a session record becomes `started`, a
//! token proven absent with its launch owner gone becomes `failed`. Anything
//! that may still be running stays pending: elapsed time plus an absent
//! record never proves failure, since worktree prep and harness startup are
//! unbounded (the configured worktree fetch timeout can be long and `begin` runs
//! before resolution).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::paths;

/// ordinary receipts are pruned when an attempt begins, at most once per
/// [`PRUNE_INTERVAL`]. durable logical request bindings can outlive this window.
pub(crate) const RECEIPT_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// a prune stats every receipt in the directory, about 11k files on one machine, so
/// it cost a launch roughly a quarter second of cpu. receipts expire after a
/// day, which makes a few minutes of extra life immaterial.
const PRUNE_INTERVAL: Duration = Duration::from_secs(5 * 60);

fn prune_due(dir: &Path) -> bool {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, Instant>>> =
        std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let last = last.get_or_insert_with(Default::default);
    let now = Instant::now();
    if last
        .get(dir)
        .is_some_and(|at| now.duration_since(*at) < PRUNE_INTERVAL)
    {
        return false;
    }
    last.insert(dir.to_path_buf(), now);
    true
}

const REQUEST_TOKEN_PREFIX: &str = "lt-request-";
const RESERVED_REQUEST_PREFIX: &str = "lt-request-v2-";

pub(crate) fn requires_reservation(token: &str) -> bool {
    token.starts_with(RESERVED_REQUEST_PREFIX)
}

pub(crate) fn is_request_token(token: &str) -> bool {
    token.starts_with(REQUEST_TOKEN_PREFIX)
}

/// the process that owns a pending receipt, initially the daemon and then its
/// independent executor. pid plus the kernel's start identity, so a recycled pid reads
/// as a different owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LaunchOwner {
    pub pid: u32,
    /// equality only: ms since epoch on macos, ticks since boot on linux.
    pub started: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Attempt {
    /// the daemon accepted the attempt and has not resolved it yet. receipts
    /// written before ownership carry no owner and age only when they predate
    /// the current daemon bind.
    Pending {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<LaunchOwner>,
        /// the detached `_session` wrapper, registered before it starts the
        /// agent. it outlives the daemon, so the daemon's exit alone never
        /// proves the launch cannot still publish a session record.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wrapper: Option<LaunchOwner>,
    },
    Started {
        session_id: String,
    },
    Failed {
        error: String,
        /// a refusal before wrapper registration, or a completed absence
        /// scan after the launch ended. failures without this proof may
        /// still name a session in history.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        session_absent: bool,
    },
    /// the caller settled the attempt before the daemon recorded it; the
    /// daemon refuses to begin it.
    Abandoned,
}

impl Attempt {
    pub(crate) fn is_pending(&self) -> bool {
        matches!(self, Attempt::Pending { .. })
    }

    pub(crate) fn may_still_start(&self, token: &str) -> Result<bool> {
        Ok(self.is_pending() && !launch_proven_gone(self, &receipt_path(token)?))
    }

    fn pending() -> Self {
        Attempt::Pending {
            owner: current_owner(),
            wrapper: None,
        }
    }
}

/// serializes every read-modify-write that decides a receipt's fate, so a
/// wrapper registering and a repair deciding `failed` cannot interleave: one
/// of them sees the other's result. dropped (descriptor closed) to release.
pub(crate) struct ReceiptLock {
    // fields drop in order: release the token before the pruning guard.
    _file: fs::File,
    _prune_guard: fs::File,
}

pub(crate) fn flock(file: &fs::File, operation: libc::c_int) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    // safety: the file owns the descriptor throughout the call.
    if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if operation & libc::LOCK_NB != 0 && error.kind() == std::io::ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(error)
    }
}

fn prune_guard(dir: &Path, operation: libc::c_int) -> Result<Option<fs::File>> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    // this one guard has a permanent inode; deleting it would recreate the
    // same split-lock race it prevents for the per-token files.
    let path = dir.join(".receipt-prune-guard");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    if !flock(&file, operation).with_context(|| format!("lock {}", path.display()))? {
        return Ok(None);
    }
    Ok(Some(file))
}

pub(crate) fn lock_receipt(path: &Path) -> Result<ReceiptLock> {
    let lock_path = path.with_extension("lock");
    let dir = lock_path
        .parent()
        .context("receipt lock has no directory")?;
    // hold this before opening the token lock, including while waiting for it.
    // pruning can unlink token locks only when no holder or waiter exists.
    let guard = prune_guard(dir, libc::LOCK_SH)?.context("shared receipt guard unavailable")?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    flock(&file, libc::LOCK_EX).with_context(|| format!("lock {}", lock_path.display()))?;
    Ok(ReceiptLock {
        _file: file,
        _prune_guard: guard,
    })
}

pub(crate) fn lock_pruning(dir: &Path) -> Result<Option<fs::File>> {
    prune_guard(dir, libc::LOCK_EX | libc::LOCK_NB)
}

/// Registers the wrapper for a run request's optional launch token; shared by
/// the PTY and embedded wrappers so both account for the receipt.
pub(crate) fn register_request_wrapper(token: Option<&str>) -> Result<()> {
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return Ok(());
    };
    // the receipt lock can wait behind another reader; name the wait.
    crate::note!("phase launch_receipt");
    register_wrapper(token)
}

/// Called by the detached `_session` wrapper before it starts the agent.
/// Registers the wrapper on a pending receipt so repair cannot call the
/// launch failed while the wrapper lives, and refuses to start once the
/// receipt is already settled (`failed`, `abandoned`): the caller was told a
/// retry is safe, so this wrapper must never publish a session record. A
/// token with no receipt is an untracked launch and starts normally.
pub(crate) fn register_wrapper(token: &str) -> Result<()> {
    let path = receipt_path(token)?;
    let _lock = lock_receipt(&path)?;
    if !path.exists() {
        anyhow::ensure!(
            !requires_reservation(token),
            "reserved launch receipt is missing"
        );
        return Ok(());
    }
    if requires_reservation(token) {
        check_reservation(token, &path)?;
    }
    anyhow::ensure!(!is_reserved(token)?, "launch reservation was not consumed");
    match read_path(&path)? {
        Attempt::Pending { owner, .. } => {
            let pid = std::process::id();
            let started = crate::windows::process_started_ms(pid)
                .context("read this wrapper's start identity")?;
            let pending = Attempt::Pending {
                owner,
                wrapper: Some(LaunchOwner { pid, started }),
            };
            write_attempt(&path, &pending)
        }
        Attempt::Started { .. } => Ok(()),
        settled => {
            bail!("launch token `{token}` was already settled ({settled:?}); refusing to start")
        }
    }
}

/// the calling process as a launch owner. `None` when the kernel withholds
/// our own start time: the receipt then ages as a legacy one.
fn current_owner() -> Option<LaunchOwner> {
    let pid = std::process::id();
    crate::windows::process_started_ms(pid).map(|started| LaunchOwner { pid, started })
}

fn dir() -> Result<PathBuf> {
    Ok(paths::state_dir()?.join("launch-attempts"))
}

pub(crate) fn validate_token(token: &str) -> Result<()> {
    if token.is_empty()
        || token.len() > 128
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        bail!("invalid launch token `{token}`");
    }
    Ok(())
}

fn receipt_path(token: &str) -> Result<PathBuf> {
    validate_token(token)?;
    Ok(dir()?.join(format!("{token}.json")))
}

/// write `attempt` only when no receipt exists yet. the bytes land in a temp
/// file first and are hard-linked into place, so a reader never sees a
/// partial receipt and exactly one of two racing writers wins.
fn create_new(path: &Path, attempt: &impl Serialize) -> Result<bool> {
    let parent = path.parent().context("launch receipt has no directory")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    fs::write(temp.path(), serde_json::to_vec(attempt)?)?;
    match fs::hard_link(temp.path(), path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error).with_context(|| format!("create {}", path.display())),
    }
}

/// reservation metadata is written only by an authorized settling lookup.
/// ordinary begin receipts never acquire it from token spelling.
#[derive(Serialize, Deserialize)]
struct StoredAttempt {
    #[serde(flatten)]
    attempt: Attempt,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reserved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requester: Option<Requester>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Requester {
    pub actor: crate::events::ActionActor,
    pub origin: String,
    pub adopt_session_id: Option<String>,
    pub received_at_ms: u64,
}

pub(crate) fn requester(token: &str) -> Result<Option<Requester>> {
    let path = receipt_path(token)?;
    if !path.exists() {
        return Ok(None);
    }
    Ok(read_stored(&path)?.requester)
}

fn write_attempt(path: &Path, attempt: &Attempt) -> Result<()> {
    let mut stored = read_stored(path)?;
    stored.attempt = attempt.clone();
    stored.reserved = false;
    paths::atomic_write_private(path, &serde_json::to_vec(&stored)?)
}

fn read_stored(path: &Path) -> Result<StoredAttempt> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

fn read_path(path: &Path) -> Result<Attempt> {
    Ok(read_stored(path)?.attempt)
}

/// a separate immutable marker keeps missing/corrupt receipt evidence unknown.
/// it also pins the consumed receipt and lock through every ordinary prune.
fn check_reservation(token: &str, path: &Path) -> Result<()> {
    let reserved: String = serde_json::from_slice(&fs::read(path.with_extension("request"))?)?;
    anyhow::ensure!(
        reserved == token,
        "launch reservation has a different token"
    );
    Ok(())
}

pub(crate) fn is_reserved(token: &str) -> Result<bool> {
    let path = receipt_path(token)?;
    if !requires_reservation(token) || !path.with_extension("request").exists() {
        return Ok(false);
    }
    check_reservation(token, &path)?;
    let stored = read_stored(&path)?;
    anyhow::ensure!(
        !stored.reserved
            || matches!(
                stored.attempt,
                Attempt::Pending {
                    owner: None,
                    wrapper: None
                }
            ),
        "invalid launch reservation state"
    );
    Ok(stored.reserved)
}

/// reserve before dispatch. a marker without its receipt is never reissued:
/// the missing receipt may already have consumed this reservation and started.
fn reserve(token: &str, path: &Path) -> Result<Attempt> {
    let _lock = lock_receipt(path)?;
    let marker = path.with_extension("request");
    if marker.exists() {
        check_reservation(token, path)?;
    } else {
        anyhow::ensure!(!path.exists(), "launch request has no reservation evidence");
        create_new(&marker, &token)?;
        anyhow::ensure!(
            create_new(
                path,
                &StoredAttempt {
                    attempt: Attempt::Pending {
                        owner: None,
                        wrapper: None
                    },
                    reserved: true,
                    requester: None,
                }
            )?,
            "launch receipt appeared while reserving"
        );
    }
    read_path(path)
}

fn prune_expired(dir: &Path) {
    let Ok(Some(_guard)) = lock_pruning(dir) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now() - RECEIPT_RETENTION;
    for entry in entries.flatten() {
        // a logical request must never become launchable again when its
        // attempt ages out. its immutable binding pins the canonical receipt
        // and its lock; pending attempts also stay until they settle.
        let path = entry.path();
        // the immutable `.request` binding stays: it pins its receipt below.
        // a `.payload` digest only fences reuse of its token while the
        // attempt itself is retained, so it expires with the receipt; left
        // out of pruning it accumulated one file per launch forever.
        if path
            .file_name()
            .is_some_and(|name| name == ".receipt-prune-guard")
            || path.extension().is_some_and(|ext| ext == "request")
        {
            continue;
        }
        // fresh receipts cannot be removed, so only probe their binding once
        // they expire. large stores otherwise add a stat per file per launch.
        if entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified < cutoff)
            && !path.with_extension("request").exists()
        {
            // a pending launch can still publish after any amount of time.
            // its receipt and lock must survive until it settles.
            let receipt = path.with_extension("json");
            if read_path(&receipt).is_ok_and(|attempt| attempt.is_pending()) {
                continue;
            }
            let _ = fs::remove_file(path);
        }
    }
}

/// immutable custody for a logical request, separate from the executor's
/// changing attempt. only digests and the owning machine are retained.
#[derive(Serialize, Deserialize)]
pub(crate) struct BoundRequest {
    fingerprint: String,
    pub token: String,
    pub machine_id: String,
    #[serde(default)]
    pub remote_reserved: bool,
}

#[derive(Debug)]
pub(crate) struct RequestPayloadConflict;

impl std::fmt::Display for RequestPayloadConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("spawn request id was already used with a different payload")
    }
}

impl std::error::Error for RequestPayloadConflict {}

/// bind before dispatch, and begin a local attempt under the same lock. a
/// concurrent reader cannot settle absence between binding and begin. remote
/// new remote bindings reserve durable custody on the target before any frame.
/// legacy bindings keep reconciling; they never acquire a new token or resend.
pub(crate) fn bind_request(
    key: &str,
    fingerprint: &str,
    machine_id: &str,
    local_machine_id: &str,
) -> Result<(BoundRequest, Option<PendingAttempt>, bool)> {
    let digest = crate::federation::sha256_hex(key.as_bytes());
    let token = format!("{REQUEST_TOKEN_PREFIX}{digest}");
    // keep the identity key stable across protocol versions. a legacy
    // binding must never be replaced by a fresh reserved launch.
    let path = receipt_path(&token)?;
    let _lock = lock_receipt(&path)?;
    let binding_path = path.with_extension("request");
    let binding = BoundRequest {
        fingerprint: fingerprint.to_string(),
        token: if machine_id == local_machine_id {
            token
        } else {
            format!("{RESERVED_REQUEST_PREFIX}{digest}")
        },
        machine_id: machine_id.to_string(),
        remote_reserved: machine_id != local_machine_id,
    };
    if !create_new(&binding_path, &binding)? {
        let bound: BoundRequest = serde_json::from_slice(&fs::read(&binding_path)?)
            .context("read launch request binding")?;
        if bound.fingerprint != fingerprint {
            return Err(RequestPayloadConflict.into());
        }
        let expected = if bound.remote_reserved {
            format!("{RESERVED_REQUEST_PREFIX}{digest}")
        } else {
            format!("{REQUEST_TOKEN_PREFIX}{digest}")
        };
        if bound.token != expected {
            bail!("launch request binding has a different token");
        }
        return Ok((bound, None, false));
    }
    let attempt = if machine_id == local_machine_id {
        // the binding lock is also the attempt lock. do not call begin here:
        // reconciling a preexisting attempt would acquire that lock again.
        if !create_new(&path, &Attempt::pending())? {
            bail!("launch request already has an attempt; reconcile its receipt");
        }
        Some(PendingAttempt {
            path,
            finished: false,
        })
    } else {
        None
    };
    Ok((binding, attempt, true))
}

pub(crate) fn bind_payload(
    token: &str,
    payload: &impl Serialize,
    stdin: Option<&str>,
) -> Result<()> {
    let path = receipt_path(token)?;
    let _lock = lock_receipt(&path)?;
    let path = path.with_extension("payload");
    let mut bytes = serde_json::to_vec(payload)?;
    if let Some(stdin) = stdin {
        bytes.extend_from_slice(b"\0stdin\0");
        bytes.extend_from_slice(stdin.as_bytes());
    }
    let digest = crate::federation::sha256_hex(&bytes);
    if !create_new(&path, &digest)? {
        let stored: String = serde_json::from_slice(&fs::read(&path)?)?;
        anyhow::ensure!(
            stored == digest,
            "execution id `{token}` was already used with a different request"
        );
    }
    Ok(())
}

/// The owning process's hold on one attempt. Dropping it without [`Self::finish`]
/// (a panic or an early return) records a failure, so a receipt never stays
/// `pending` after its executor is gone. A successful transfer disarms the
/// daemon's hold before the child adopts it.
pub(crate) struct PendingAttempt {
    path: PathBuf,
    finished: bool,
}

pub(crate) fn lock_session_custody(id: &str) -> Result<fs::File> {
    use std::os::fd::AsRawFd;
    paths::validate_session_id(id)?;
    let dir = paths::state_dir()?.join("resume-custody");
    fs::create_dir_all(&dir)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!("{id}.lock")))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(file)
}

pub(crate) fn begin_for_session(token: &str, id: Option<&str>) -> Result<PendingAttempt> {
    let Some(id) = id else { return begin(token) };
    validate_token(token)?;
    let _lock = lock_session_custody(id)?;
    let directory = paths::state_dir()?.join("resume-custody").join(id);
    fs::create_dir_all(&directory)?;
    let marker = directory.join(token);
    let created = create_new(&marker, &token)?;
    let result = begin(token);
    if result.is_err() && created {
        let _ = fs::remove_file(marker);
    }
    result
}

// caller holds the session custody lock across the decision it protects.
pub(crate) fn session_resume_pending(id: &str) -> Result<bool> {
    let directory = paths::state_dir()?.join("resume-custody").join(id);
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let token = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid resume token"))?;
        match peek(&token)? {
            Some(attempt) if attempt.may_still_start(&token)? => return Ok(true),
            _ => {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(false)
}

/// Record that the daemon is starting the attempt `token` names. Refuses a
/// token that already has a receipt: a resent request must reconcile the
/// first attempt, never launch a second one. An orphaned pending is aged to
/// its canonical outcome before refusing, so the error names the real result
/// instead of "still starting".
pub(crate) fn begin(token: &str) -> Result<PendingAttempt> {
    let path = receipt_path(token)?;
    if let Some(dir) = path.parent()
        && prune_due(dir)
    {
        prune_expired(dir);
    }
    let created = {
        let _lock = lock_receipt(&path)?;
        if !path.exists() && crate::execution_receipt::read(token)?.is_some() {
            bail!("execution `{token}` already has a retained outcome; refusing another launch");
        }
        if requires_reservation(token) {
            check_reservation(token, &path)?;
            if is_reserved(token)? {
                write_attempt(&path, &Attempt::pending())?;
                true
            } else {
                false
            }
        } else {
            create_new(&path, &Attempt::pending())?
        }
    };
    if !created {
        let existing = match read_path(&path)? {
            Attempt::Pending { .. } => age_orphaned_pending(token, &path)?,
            other => other,
        };
        bail!("launch token `{token}` was already used ({existing:?}); refusing a second launch");
    }
    let attempt = PendingAttempt {
        path,
        finished: false,
    };
    crate::execution_receipt::accepted(token)?;
    Ok(attempt)
}

/// Age one orphaned pending receipt to its canonical outcome. A token with a
/// session record becomes `started` (the launch proved itself; no retry claim
/// is made). A token proven absent becomes `failed` only when its launch
/// owner is proven gone: elapsed time never suffices, since a live launch can
/// still be preparing with no record. Anything unprovable (live owner,
/// unreadable records, storage errors) stays pending rather than risk a
/// duplicate.
fn age_orphaned_pending(token: &str, path: &Path) -> Result<Attempt> {
    let _lock = lock_receipt(path)?;
    let current = read_path(path)?;
    if is_reserved(token)? || !current.is_pending() {
        return Ok(current);
    }
    // a launch that can still start is resolved by its live record alone. the
    // archive-wide absence proof is only needed once nothing can publish, and
    // it takes tens of seconds on a long-lived machine: held under this lock it
    // stalls the wrapper's `register_wrapper` before any phase line, so the
    // launch misses its announcement deadline (t-mvgkuzkn-1nmh0).
    let may_still_start = !launch_proven_gone(&current, path);
    let record = if may_still_start {
        crate::session::find_live_by_launch_token(token)
    } else {
        crate::session::find_by_launch_token(token)
    };
    let aged = match record {
        Ok(Some(record)) => Attempt::Started {
            session_id: record.id,
        },
        Ok(None) => {
            if may_still_start {
                return Ok(current);
            }
            Attempt::Failed {
                session_absent: true,
                error: format!(
                    "launch {token} never started a session: no session record carries this token, so a fresh retry is safe"
                ),
            }
        }
        Err(_) => return Ok(current),
    };
    // a launch thread finishing concurrently wins: only overwrite a receipt
    // that is still pending, otherwise return what it became.
    if !read_path(path)?.is_pending() {
        return read_path(path);
    }
    write_attempt(path, &aged)?;
    Ok(aged)
}

/// nothing that could still publish a session record remains: the daemon
/// owner is gone and so is any registered wrapper. an unregistered wrapper
/// needs no wait, since `register_wrapper` refuses once the receipt settles
/// and both run under the receipt lock.
fn launch_proven_gone(attempt: &Attempt, receipt_path: &Path) -> bool {
    let Attempt::Pending { owner, wrapper } = attempt else {
        return false;
    };
    let owner_gone = match owner {
        Some(owner) => identity_gone(owner),
        None => legacy_owner_proven_gone(receipt_path),
    };
    owner_gone && wrapper.as_ref().is_none_or(identity_gone)
}

/// a process is gone when it is dead or recycled. a live pid whose start
/// identity reads back different is a recycled pid, not the original. an
/// unreadable start identity proves nothing and reads live.
fn identity_gone(owner: &LaunchOwner) -> bool {
    if !crate::session::pid_is_live(owner.pid) {
        return true;
    }
    match crate::windows::process_started_ms(owner.pid) {
        Some(actual) => actual != owner.started,
        None => false,
    }
}

/// receipts written before ownership carry no owner. the only proof available
/// is ordering: a receipt older than the running daemon's bind predates this
/// incarnation, so whatever wrote it is gone. anything else (no daemon, a
/// stopped daemon, a receipt this daemon could have written) is unprovable.
fn legacy_owner_proven_gone(receipt_path: &Path) -> bool {
    let Ok(info) = crate::serve::ServeInfo::load() else {
        return false;
    };
    if !crate::session::pid_is_live(info.pid) {
        return false;
    }
    let receipt_mtime = fs::metadata(receipt_path)
        .and_then(|meta| meta.modified())
        .ok();
    let serve_mtime = crate::paths::serve_info_path()
        .ok()
        .and_then(|path| fs::metadata(path).and_then(|meta| meta.modified()).ok());
    matches!((receipt_mtime, serve_mtime), (Some(receipt), Some(serve)) if receipt < serve)
}

/// where a pending launch stands on its target, for `tm show <token>`.
pub(crate) fn set_progress(token: &str, detail: Option<&str>) -> Result<()> {
    let path = receipt_path(token)?.with_extension("progress");
    if let Some(detail) = detail {
        paths::atomic_write_private(&path, detail.as_bytes())?;
    } else if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// a caller following the token read its failure, so that caller reports it
/// (or places the launch elsewhere) and the parent needs no failure mail.
pub(crate) fn mark_failure_read(token: &str) -> Result<()> {
    paths::atomic_write_private(&receipt_path(token)?.with_extension("read"), b"")
}

pub(crate) fn failure_read(token: &str) -> bool {
    receipt_path(token).is_ok_and(|path| path.with_extension("read").exists())
}

/// `idle_secs` counts from the receipt's last write (accepted, executor
/// transfer, wrapper registration), so a launch that stopped advancing reads
/// as idle rather than merely pending.
pub(crate) fn progress(token: &str) -> Result<Option<serde_json::Value>> {
    let path = receipt_path(token)?;
    let Some(Attempt::Pending { owner, wrapper }) = peek(token)? else {
        return Ok(None);
    };
    let idle_secs = fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .map(|elapsed| elapsed.as_secs());
    // "safe to relaunch" is only true once the receipt is settled: until then a
    // detached wrapper that outlived the executor can still register and start.
    // settling takes the receipt lock register_wrapper takes, so the verdict
    // fences it.
    if launch_proven_gone(
        &Attempt::Pending {
            owner: owner.clone(),
            wrapper: wrapper.clone(),
        },
        &path,
    ) {
        match repair(token)? {
            Some(Attempt::Failed { .. } | Attempt::Abandoned) => {
                return Ok(Some(serde_json::json!({
                    "stage": "worker_gone",
                    "summary": "no launch worker process exists on the target and the launch is now fenced, so it can never start; it is safe to relaunch",
                    "idle_secs": idle_secs,
                    "executor_alive": false,
                    "wrapper_alive": false,
                })));
            }
            Some(Attempt::Started { session_id }) => {
                return Ok(Some(serde_json::json!({
                    "stage": "started",
                    "summary": format!("the launch started session {session_id}; do not relaunch"),
                    "idle_secs": idle_secs,
                })));
            }
            _ => {}
        }
    }
    // the wrapper publishes its record before the executor settles the receipt.
    if let Ok(Some(record)) = crate::session::find_live_by_launch_token(token) {
        return Ok(Some(serde_json::json!({
            "stage": "started",
            "summary": format!("the launch started session {}; do not relaunch", record.id),
            "idle_secs": idle_secs,
        })));
    }
    let owner_alive = owner.as_ref().map(|owner| !identity_gone(owner));
    let wrapper_alive = wrapper.as_ref().map(|wrapper| !identity_gone(wrapper));
    // a live executor can start another wrapper on this token (a configuration
    // revision relaunch does), so an exited wrapper is not a gone launch.
    let (stage, summary) = match (owner_alive, wrapper_alive) {
        (_, Some(true)) => (
            "agent_starting",
            "the session wrapper is running and has not published its session record yet; do not relaunch",
        ),
        (Some(true), _) => (
            "executor_running",
            "the launch executor is alive and has not started the session yet; do not relaunch",
        ),
        (Some(false), _) => (
            "worker_gone_unsettled",
            "no launch worker process is alive but the receipt could not be settled; do not relaunch until `tm show <token> --repair` reports failed",
        ),
        (None, None) => (
            "accepted",
            "the target accepted the launch; no executor or wrapper is registered",
        ),
        (None, Some(false)) => (
            "wrapper_exited_unsettled",
            "the session wrapper exited and the launch owner cannot be identified, so the receipt is not settled; do not relaunch until `tm show <token> --repair` reports failed",
        ),
    };
    let detail = fs::read_to_string(path.with_extension("progress")).ok();
    Ok(Some(serde_json::json!({
        "stage": stage,
        "summary": summary,
        "detail": detail,
        "idle_secs": idle_secs,
        "executor_alive": owner_alive,
        "wrapper_alive": wrapper_alive,
    })))
}

/// Read one receipt without creating, settling, or aging it. Inspecting a
/// token must not mint an abandoned attempt.
pub(crate) fn peek(token: &str) -> Result<Option<Attempt>> {
    let path = receipt_path(token)?;
    if !path.exists() {
        return Ok(None);
    }
    read_path(&path).map(Some)
}

/// Repair one receipt without creating one. Returns `None` when no receipt
/// exists. Age orphaned pending attempts and retain a terminal failure's
/// session lookup, so subsequent reads need no archive-wide absence scan.
pub(crate) fn repair(token: &str) -> Result<Option<Attempt>> {
    let path = receipt_path(token)?;
    if !path.exists() {
        return Ok(None);
    }
    match read_path(&path)? {
        Attempt::Pending { .. } => age_orphaned_pending(token, &path).map(Some),
        Attempt::Failed {
            session_absent: false,
            ..
        } => {
            let _lock = lock_receipt(&path)?;
            let Attempt::Failed {
                error,
                session_absent: false,
            } = read_path(&path)?
            else {
                return read_path(&path).map(Some);
            };
            // a failure already fences late wrappers. retain the expensive
            // scan's proof so the next peer query need not repeat it after
            // this request's network budget expires.
            let repaired = match crate::session::find_by_launch_token(token)? {
                Some(record) => Attempt::Started {
                    session_id: record.id,
                },
                None => Attempt::Failed {
                    error,
                    session_absent: true,
                },
            };
            write_attempt(&path, &repaired)?;
            Ok(Some(repaired))
        }
        attempt => Ok(Some(attempt)),
    }
}

impl PendingAttempt {
    pub(crate) fn attribute(
        &self,
        actor: &crate::authorization::Actor,
        origin: &str,
        adopt_session_id: Option<&str>,
    ) -> Result<()> {
        let _lock = lock_receipt(&self.path)?;
        let mut stored = read_stored(&self.path)?;
        anyhow::ensure!(
            stored.attempt.is_pending(),
            "launch attempt already settled"
        );
        if stored.requester.is_none() {
            stored.requester = Some(Requester {
                actor: actor.into(),
                origin: origin.to_string(),
                adopt_session_id: adopt_session_id.map(str::to_string),
                received_at_ms: crate::session::now_ms(),
            });
            paths::atomic_write_private(&self.path, &serde_json::to_vec(&stored)?)?;
        }
        drop(_lock);
        let token = self
            .path
            .file_stem()
            .and_then(|token| token.to_str())
            .context("launch token")?;
        crate::execution_receipt::attribute(token, stored.requester)
    }

    /// move the receipt before releasing the executor's stdin. until then it
    /// cannot launch; after this write a daemon exit cannot age it to failed.
    pub(crate) fn transfer(mut self, pid: u32) -> Result<()> {
        let owner = LaunchOwner {
            pid,
            started: crate::windows::process_started_ms(pid)
                .context("read launch executor process identity")?,
        };
        let _lock = lock_receipt(&self.path)?;
        let Attempt::Pending { wrapper, .. } = read_path(&self.path)? else {
            bail!("launch attempt settled before executor handoff");
        };
        write_attempt(
            &self.path,
            &Attempt::Pending {
                owner: Some(owner),
                wrapper,
            },
        )?;
        self.finished = true;
        Ok(())
    }

    pub(crate) fn adopt(token: &str) -> Result<Self> {
        let path = receipt_path(token)?;
        let _lock = lock_receipt(&path)?;
        match read_path(&path)? {
            Attempt::Pending {
                owner: Some(owner), ..
            } if Some(&owner) == current_owner().as_ref() => Ok(Self {
                path,
                finished: false,
            }),
            _ => bail!("launch executor does not own its attempt"),
        }
    }

    pub(crate) fn finish(mut self, outcome: &Result<String>) {
        let attempt = match outcome {
            Ok(session_id) => Attempt::Started {
                session_id: session_id.clone(),
            },
            Err(error) => Attempt::Failed {
                error: format!("{error:#}"),
                session_absent: false,
            },
        };
        self.write(&attempt);
        self.finished = true;
    }

    /// the receipt lock is held across the read, the decision and the
    /// replacement, so a wrapper registering or repair settling cannot land
    /// between them. only a pending receipt is replaced, and a failure never
    /// replaces a pending whose registered wrapper is still alive: that wrapper
    /// can yet publish the session, so the receipt stays pending until repair
    /// proves it gone.
    fn write(&self, attempt: &Attempt) {
        let mut attempt = attempt.clone();
        let _lock = match lock_receipt(&self.path) {
            Ok(lock) => lock,
            Err(error) => {
                tracing::warn!(path = %self.path.display(), error = %format!("{error:#}"), "lock launch attempt receipt");
                return;
            }
        };
        // a settled receipt is canonical: a wrapper that published its session
        // and was aged to `started` must not be overwritten by a late failure.
        match read_path(&self.path) {
            Ok(Attempt::Pending { wrapper, .. }) => {
                if let Attempt::Failed { session_absent, .. } = &mut attempt {
                    if wrapper
                        .as_ref()
                        .is_some_and(|wrapper| !identity_gone(wrapper))
                    {
                        return;
                    }
                    // registration and this decision share the lock. without
                    // a registered wrapper, no record can exist or arrive later.
                    *session_absent = wrapper.is_none();
                }
            }
            Ok(_) => return,
            Err(_) => {}
        }
        let written = write_attempt(&self.path, &attempt);
        if let Err(error) = written {
            tracing::warn!(path = %self.path.display(), error = %format!("{error:#}"), "record launch attempt outcome");
            return;
        }
        // refusal reads and repairs the attempt under the same lock.
        drop(_lock);
        if let Attempt::Failed {
            error,
            session_absent: true,
        } = &attempt
            && let Some(token) = self.path.file_stem().and_then(|token| token.to_str())
            && let Err(error) = crate::execution_receipt::refuse(token, error)
        {
            tracing::error!(error = %error, "record refused execution");
        }
    }
}

impl Drop for PendingAttempt {
    fn drop(&mut self) {
        if !self.finished {
            self.write(&Attempt::Failed {
                error: "launch ended without an outcome".to_string(),
                session_absent: false,
            });
        }
    }
}

/// The caller's answer for an attempt whose reply never arrived. An attempt
/// the daemon never recorded is settled as `abandoned` and can no longer
/// begin; a `pending` one is awaited until it resolves or `timeout` passes.
/// A pending that is provably orphaned (record present, or record absent with
/// its owner gone) is aged to its canonical outcome instead of being returned
/// still pending; one that may still be running is returned pending rather
/// than read as absent. legacy missing logical receipts stay unknown. new
/// remote logical requests reserve durable target custody before dispatch.
pub(crate) fn settle(token: &str, timeout: Duration) -> Result<Attempt> {
    let path = receipt_path(token)?;
    if requires_reservation(token) {
        reserve(token, &path)?;
        if is_reserved(token)? {
            return read_path(&path);
        }
    } else if is_request_token(token) {
        if matches!(peek(token)?, None | Some(Attempt::Abandoned)) {
            bail!(
                "launch request `{token}` outcome is unknown: its target receipt may have expired"
            );
        }
    } else if create_new(&path, &Attempt::Abandoned)? {
        return Ok(Attempt::Abandoned);
    }
    // a proven orphan ages immediately instead of waiting out the timeout for
    // a launch thread that is gone.
    if read_path(&path)?.is_pending() {
        let aged = age_orphaned_pending(token, &path)?;
        if !aged.is_pending() {
            return Ok(aged);
        }
    }
    let started = Instant::now();
    loop {
        let attempt = read_path(&path)?;
        if !attempt.is_pending() {
            return Ok(attempt);
        }
        if started.elapsed() > timeout {
            return age_orphaned_pending(token, &path);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_recovery_fences_late_failure_and_keeps_current_attempts() {
        {
            let dir = tempfile::tempdir().unwrap();
            let pending = dir.path().join("lt-live.json");
            let lock = pending.with_extension("lock");
            let expired = dir.path().join("lt-expired.json");
            let expired_payload = expired.with_extension("payload");
            let live_payload = pending.with_extension("payload");
            fs::write(&pending, serde_json::to_vec(&Attempt::pending()).unwrap()).unwrap();
            fs::write(&lock, b"").unwrap();
            fs::write(&expired, b"{}").unwrap();
            fs::write(&expired_payload, b"\"digest\"").unwrap();
            fs::write(&live_payload, b"\"digest\"").unwrap();
            for path in [&pending, &lock, &expired, &expired_payload, &live_payload] {
                fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(SystemTime::now() - RECEIPT_RETENTION - Duration::from_secs(1))
                    .unwrap();
            }
            prune_expired(dir.path());
            assert!(pending.exists());
            assert!(lock.exists());
            assert!(live_payload.exists());
            assert!(!expired.exists());
            assert!(!expired_payload.exists());
        }

        {
            let _home = crate::machine::TempStateHome::new();
            write_pending_with_owner("lt-started-race", Some(dead_owner()));
            register_wrapper("lt-started-race").unwrap();
            let path = receipt_path("lt-started-race").unwrap();
            // the wrapper published its session and repair aged the receipt to started.
            let started = Attempt::Started {
                session_id: "real-started".to_string(),
            };
            std::fs::write(&path, serde_json::to_vec(&started).unwrap()).unwrap();
            PendingAttempt {
                path: path.clone(),
                finished: false,
            }
            .finish(&Err(anyhow::anyhow!("announcement timed out")));
            assert_eq!(read_path(&path).unwrap(), started);
        }

        {
            let _home = crate::machine::TempStateHome::new();
            assert!(peek("lt-preparing").unwrap().is_none());
            let pending = begin("lt-preparing").unwrap();
            assert!(peek("lt-preparing").unwrap().unwrap().is_pending());
            age_receipt("lt-preparing");
            assert!(settle("lt-preparing", Duration::ZERO).unwrap().is_pending());
            assert!(begin("lt-preparing").is_err(), "a resend never relaunches");
            pending.finish(&Ok("p-started1".to_string()));
            assert_eq!(
                settle("lt-preparing", Duration::ZERO).unwrap(),
                Attempt::Started {
                    session_id: "p-started1".to_string()
                }
            );
        }

        {
            let _home = crate::machine::TempStateHome::new();
            for (token, reconcile_on_begin) in [("lt-orphaned", false), ("lt-orphaned-begin", true)]
            {
                write_pending_with_owner(token, Some(dead_owner()));
                if reconcile_on_begin {
                    age_receipt(token);
                    assert!(begin(token).is_err());
                    assert!(matches!(
                        read_path(&receipt_path(token).unwrap()).unwrap(),
                        Attempt::Failed {
                            session_absent: true,
                            ..
                        }
                    ));
                }
                assert!(matches!(
                    settle(token, Duration::ZERO).unwrap(),
                    Attempt::Failed {
                        session_absent: true,
                        ..
                    }
                ));
                assert!(matches!(
                    read_path(&receipt_path(token).unwrap()).unwrap(),
                    Attempt::Failed {
                        session_absent: true,
                        ..
                    }
                ));
                assert!(begin(token).is_err());
                assert!(register_wrapper(token).is_err());
            }
        }

        {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::OpenOptionsExt;

            let _home = crate::machine::TempStateHome::new();
            let _pending = begin("lt-history-scan").unwrap();
            // a fifo stands in for archive history that is slow to read: opening
            // it for reading blocks until a writer arrives.
            let archive = crate::paths::scopes_dir()
                .unwrap()
                .join("scope")
                .join("sessions");
            std::fs::create_dir_all(&archive).unwrap();
            let slow = archive.join("ab-slow.json");
            let name = std::ffi::CString::new(slow.as_os_str().as_bytes()).unwrap();
            // safety: `name` is a valid nul-terminated path.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            let (scan_done, scan_result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = scan_done.send(settle("lt-history-scan", Duration::ZERO));
            });
            // hold the fifo's write end open once the history read has opened it:
            // the read then blocks until the writer closes. a scan that never
            // reads history finishes without a reader ever arriving.
            let mut writer = None;
            let mut scan = None;
            loop {
                if let Ok(result) = scan_result.try_recv() {
                    scan = Some(result);
                    break;
                }
                writer = std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&slow)
                    .ok();
                if writer.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let (registered, registration) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = registered.send(register_wrapper("lt-history-scan"));
            });
            let outcome = registration.recv_timeout(Duration::from_secs(5));
            // let every history read still blocked on the fifo finish before
            // judging: each reader that arrives gets an empty file.
            drop(writer);
            let scan = loop {
                if let Some(scan) = scan {
                    break scan;
                }
                if let Ok(scan) = scan_result.try_recv() {
                    break scan;
                }
                drop(
                    std::fs::OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(&slow),
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            outcome
                .expect("wrapper registration waited on a history read under the receipt lock")
                .unwrap();
            assert!(scan.unwrap().is_pending());
        }

        {
            let _home = crate::machine::TempStateHome::new();
            // the daemon died after spawning its detached wrapper: the wrapper
            // (this process) is registered and can still publish a session.
            write_pending_with_owner("lt-live-wrapper", Some(dead_owner()));
            register_wrapper("lt-live-wrapper").unwrap();
            assert!(
                settle("lt-live-wrapper", Duration::ZERO)
                    .unwrap()
                    .is_pending(),
                "a live wrapper must never age to a retry-safe failure"
            );
            assert!(repair("lt-live-wrapper").unwrap().unwrap().is_pending());
            // the launch thread giving up cannot overwrite it either.
            let path = receipt_path("lt-live-wrapper").unwrap();
            PendingAttempt {
                path: path.clone(),
                finished: false,
            }
            .finish(&Err(anyhow::anyhow!("announcement timed out")));
            assert!(read_path(&path).unwrap().is_pending());
            // once the wrapper is gone the same receipt ages to failed.
            let Attempt::Pending { owner, .. } = read_path(&path).unwrap() else {
                unreachable!()
            };
            let gone = Attempt::Pending {
                owner,
                wrapper: Some(dead_owner()),
            };
            std::fs::write(&path, serde_json::to_vec(&gone).unwrap()).unwrap();
            assert!(matches!(
                settle("lt-live-wrapper", Duration::ZERO).unwrap(),
                Attempt::Failed { .. }
            ));
        }
    }

    #[test]
    fn a_registered_wrapper_is_never_overwritten_by_a_racing_failure() {
        let _home = crate::machine::TempStateHome::new();
        for i in 0..400 {
            let token = format!("lt-race-{i}");
            write_pending_with_owner(&token, Some(dead_owner()));
            let path = receipt_path(&token).unwrap();
            let failing = {
                let path = path.clone();
                std::thread::spawn(move || {
                    PendingAttempt {
                        path,
                        finished: false,
                    }
                    .finish(&Err(anyhow::anyhow!("announcement timed out")));
                })
            };
            let registered = register_wrapper(&token).is_ok();
            failing.join().unwrap();
            // a wrapper that registered (this process, alive) must still
            // hold the receipt pending; one that lost refused to start.
            assert_eq!(
                read_path(&path).unwrap().is_pending(),
                registered,
                "iteration {i}"
            );
        }
    }

    fn dead_owner() -> LaunchOwner {
        LaunchOwner {
            pid: i32::MAX as u32,
            started: 1,
        }
    }

    fn write_pending_with_owner(token: &str, owner: Option<LaunchOwner>) {
        let path = receipt_path(token).unwrap();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        let attempt = Attempt::Pending {
            owner,
            wrapper: None,
        };
        std::fs::write(&path, serde_json::to_vec(&attempt).unwrap()).unwrap();
    }

    fn backdate_receipt(token: &str, ago: Duration) {
        let path = receipt_path(token).unwrap();
        let old = SystemTime::now() - ago;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    fn age_receipt(token: &str) {
        backdate_receipt(token, Duration::from_secs(360));
    }
}
