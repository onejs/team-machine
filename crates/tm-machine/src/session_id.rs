use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::paths;

const MIN_SERIAL_DIGITS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactSessionId<'a> {
    pub machine_prefix: &'a str,
    pub serial: u64,
}

/// compact ids have one unambiguous grammar: lowercase ASCII letters through
/// the first digit are the machine prefix, and every remaining character is a
/// decimal serial. Neither side may borrow characters from the other.
pub fn parse(value: &str) -> Option<CompactSessionId<'_>> {
    let digit_at = value.find(|ch: char| ch.is_ascii_digit())?;
    let (machine_prefix, serial) = value.split_at(digit_at);
    if !valid_machine_prefix(machine_prefix)
        || serial.len() < MIN_SERIAL_DIGITS
        || !serial.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let serial = serial.parse().ok()?;
    Some(CompactSessionId {
        machine_prefix,
        serial,
    })
}

/// true for either generation of canonical Team Machine session id. Legacy ids
/// stay canonical forever; compact ids use [`parse`] so every caller enforces
/// the same letters-then-digits boundary.
pub fn is_canonical(value: &str) -> bool {
    if parse(value).is_some() {
        return true;
    }
    let mut parts = value.split('-');
    matches!(parts.next(), Some("ab"))
        && parts.next().is_some_and(|time| {
            !time.is_empty() && time.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        && parts
            .next()
            .is_some_and(|pid| !pid.is_empty() && pid.chars().all(|ch| ch.is_ascii_digit()))
        && parts.next().is_none()
}

pub fn base36(mut number: u64) -> String {
    if number == 0 {
        return "0".to_string();
    }
    let mut chars = Vec::new();
    while number > 0 {
        let digit = (number % 36) as u8;
        chars.push(match digit {
            0..=9 => (b'0' + digit) as char,
            _ => (b'a' + digit - 10) as char,
        });
        number /= 36;
    }
    chars.iter().rev().collect()
}

pub fn valid_machine_prefix(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_lowercase())
}

pub fn mnemonic_prefix(label: &str) -> String {
    label
        .bytes()
        .find(|byte| byte.is_ascii_alphabetic())
        .map(|byte| (byte as char).to_ascii_lowercase().to_string())
        .unwrap_or_else(|| "a".to_string())
}

/// excel-style lowercase codes: a..z, aa..zz, aaa... The sequence has no
/// fixed width, so the 703rd machine naturally receives `aaa`.
fn prefix_at(mut index: u64) -> String {
    index += 1;
    let mut bytes = Vec::new();
    while index > 0 {
        index -= 1;
        bytes.push(b'a' + (index % 26) as u8);
        index /= 26;
    }
    bytes.reverse();
    String::from_utf8(bytes).expect("lowercase ASCII")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SequenceState {
    machine_prefix: String,
    next_serial: u64,
}

pub fn sequence_started(machine_prefix: &str) -> Result<bool> {
    let path = paths::session_sequence_path()?;
    match fs::read(&path) {
        Ok(bytes) => {
            let state: SequenceState = serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display()))?;
            if state.machine_prefix != machine_prefix {
                bail!(
                    "session sequence belongs to machine prefix `{}`, not `{machine_prefix}`",
                    state.machine_prefix
                );
            }
            Ok(state.next_serial > 0)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            local_sequence_started_scan(machine_prefix)
        }
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn local_sequence_started_scan(machine_prefix: &str) -> Result<bool> {
    let local_machine_id = crate::machine::Machine::load_existing().ok().map(|m| m.id);
    let live = paths::sessions_dir()?;
    if has_local_records_in_dir(&live, machine_prefix, local_machine_id.as_deref())? {
        return Ok(true);
    }
    let scopes = paths::scopes_dir()?;
    if scopes.exists() {
        for scope in fs::read_dir(&scopes)? {
            if has_local_records_in_dir(
                &scope?.path().join("sessions"),
                machine_prefix,
                local_machine_id.as_deref(),
            )? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn has_local_records_in_dir(
    dir: &Path,
    machine_prefix: &str,
    local_machine_id: Option<&str>,
) -> Result<bool> {
    if !dir.exists() {
        return Ok(false);
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Some(parsed) = parse(stem) else {
            continue;
        };
        if parsed.machine_prefix == machine_prefix {
            if let Some(local_id) = local_machine_id
                && let Ok(bytes) = fs::read(&path)
                && let Ok(record) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(record_machine_id) = record.get("machine_id").and_then(|v| v.as_str())
                && record_machine_id != local_id
            {
                continue;
            }
            return Ok(true);
        }
    }
    Ok(false)
}

/// serials covered by one durable counter advance. Spawns that start together
/// share one pair of fsyncs instead of each paying its own.
const LEASE_SIZE: u64 = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LeaseState {
    boot_id: String,
    machine_prefix: String,
    next: u64,
    end: u64,
    check: u64,
}

impl LeaseState {
    fn sealed(boot_id: String, machine_prefix: String, next: u64, end: u64) -> Self {
        let check = Self::tag(&boot_id, &machine_prefix, next, end);
        Self {
            boot_id,
            machine_prefix,
            next,
            end,
            check,
        }
    }

    /// fnv-1a over the fields. A cursor torn by a dying writer fails the tag
    /// and is discarded, which only skips ids.
    fn tag(boot_id: &str, machine_prefix: &str, next: u64, end: u64) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        let text = format!("{boot_id}|{machine_prefix}|{next}|{end}");
        for byte in text.bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        hash
    }
}

/// Identity of the current OS boot, `None` where the platform offers none.
fn boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(id.trim().to_string()).filter(|id| !id.is_empty())
    }
    #[cfg(target_os = "macos")]
    {
        let mut buffer = [0u8; 64];
        let mut size = buffer.len();
        let status = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if status != 0 {
            return None;
        }
        let id = String::from_utf8_lossy(&buffer[..size.min(buffer.len())])
            .trim_end_matches('\0')
            .trim()
            .to_string();
        Some(id).filter(|id| !id.is_empty())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Shared hand-out of ids from a range the durable sequence already covers.
///
/// A refill advances `session-sequence.json` by [`LEASE_SIZE`] with the full
/// temp+fsync+rename+dir-fsync protocol and only then records the unissued
/// range in `session-lease.json` with a plain write. Every id handed out is
/// below the durable counter, so a lost or stale cursor can only skip ids:
///   - process death: the cursor lives in the page cache and survives it; ids
///     whose cursor update did not complete were never returned;
///   - OS crash or power loss: the cursor carries the boot id of the boot that
///     wrote it, so a later boot discards it and refills past the counter;
///   - older binaries: they ignore this file and advance the counter itself, so
///     the cursor is trusted only while its end is exactly the current counter;
///     any other writer's advance discards the leftover range, which keeps ids
///     increasing over time.
///
/// The lease lock is taken before the machine and sequence locks, never after,
/// so waiters queue here and share the refill's fsyncs.
pub struct Lease {
    _lock: FileLock,
    boot_id: Option<String>,
}

impl Lease {
    pub fn acquire() -> Result<Self> {
        Self::acquire_for_boot(boot_id())
    }

    fn acquire_for_boot(boot_id: Option<String>) -> Result<Self> {
        Ok(Self {
            _lock: FileLock::acquire(&paths::session_lease_lock_path()?)?,
            boot_id,
        })
    }

    /// next id from a valid cursor, or `None` when a refill is needed.
    pub fn issue(&self, machine_prefix: &str) -> Result<Option<String>> {
        self.issue_with(machine_prefix, &|| {})
    }

    /// `between` runs after the counter check and before the cursor write,
    /// the window the sequence lock must cover.
    fn issue_with(&self, machine_prefix: &str, between: &dyn Fn()) -> Result<Option<String>> {
        let Some(boot_id) = self.boot_id.as_deref() else {
            return Ok(None);
        };
        let path = paths::session_lease_path()?;
        let Ok(bytes) = fs::read(&path) else {
            return Ok(None);
        };
        let Ok(lease) = serde_json::from_slice::<LeaseState>(&bytes) else {
            return Ok(None);
        };
        if lease.check
            != LeaseState::tag(&lease.boot_id, &lease.machine_prefix, lease.next, lease.end)
            || lease.boot_id != boot_id
            || lease.machine_prefix != machine_prefix
            || lease.next >= lease.end
        {
            return Ok(None);
        }
        // the sequence lock is the one every legacy allocator takes around its
        // read-advance-return, so holding it from this check through the
        // cursor write orders the ids: a legacy allocation either committed
        // first (the counter then differs from the cursor's end and the cursor
        // is discarded) or comes after this id and is numerically greater.
        let _sequence = FileLock::acquire(&paths::session_sequence_lock_path()?)?;
        let counter_path = paths::session_sequence_path()?;
        let Ok(counter) = fs::read(&counter_path) else {
            return Ok(None);
        };
        let Ok(counter) = serde_json::from_slice::<SequenceState>(&counter) else {
            return Ok(None);
        };
        if counter.machine_prefix != machine_prefix || lease.end != counter.next_serial {
            return Ok(None);
        }
        let serial = lease.next;
        between();
        write_lease(
            &path,
            &LeaseState::sealed(lease.boot_id, lease.machine_prefix, serial + 1, lease.end),
        )?;
        Ok(Some(format_id(machine_prefix, serial)))
    }

    /// advance the durable counter past a fresh range and issue its first id.
    /// The caller holds the machine update lock and passes the prefix it
    /// reloaded under it, so pairing and minting keep their one order.
    pub fn reserve(&self, machine_prefix: &str, progress: &dyn Fn(&str)) -> Result<String> {
        if !valid_machine_prefix(machine_prefix) {
            bail!("session machine prefix must contain only lowercase ASCII letters");
        }
        let _lock = FileLock::acquire(&paths::session_sequence_lock_path()?)?;
        progress("sequence_lock_held");
        let path = paths::session_sequence_path()?;
        let mut state = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<SequenceState>(&bytes)
                .with_context(|| format!("parsing {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => SequenceState {
                machine_prefix: machine_prefix.to_string(),
                next_serial: discover_next_serial(machine_prefix)?,
            },
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        if state.machine_prefix != machine_prefix {
            bail!(
                "session machine prefix changed from `{}` to `{machine_prefix}` after allocation began",
                state.machine_prefix
            );
        }
        let serial = state.next_serial;
        let count = if self.boot_id.is_some() {
            LEASE_SIZE
        } else {
            1
        };
        state.next_serial = serial
            .checked_add(count)
            .ok_or_else(|| anyhow!("session serial exhausted u64"))?;
        progress("sequence_read");
        write_json_atomic(&path, &state)?;
        progress("sequence_written");
        if let Some(boot_id) = self.boot_id.as_deref() {
            write_lease(
                &paths::session_lease_path()?,
                &LeaseState::sealed(
                    boot_id.to_string(),
                    machine_prefix.to_string(),
                    serial + 1,
                    state.next_serial,
                ),
            )?;
        }
        Ok(format_id(machine_prefix, serial))
    }
}

fn format_id(machine_prefix: &str, serial: u64) -> String {
    format!(
        "{machine_prefix}{serial:0width$}",
        width = MIN_SERIAL_DIGITS
    )
}

/// plain overwrite with no sync: the cursor needs no durability, and an
/// unreadable one is discarded.
fn write_lease(path: &Path, lease: &LeaseState) -> Result<()> {
    let bytes = serde_json::to_vec(lease).context("serializing session id lease")?;
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.write_all(&bytes)
        .with_context(|| format!("writing {}", path.display()))?;
    file.set_len(bytes.len() as u64)
        .with_context(|| format!("truncating {}", path.display()))?;
    Ok(())
}

/// one id without a machine lock, for callers that hold no machine identity.
pub fn allocate(machine_prefix: &str) -> Result<String> {
    allocate_for_boot(boot_id(), machine_prefix)
}

fn allocate_for_boot(boot_id: Option<String>, machine_prefix: &str) -> Result<String> {
    let lease = Lease::acquire_for_boot(boot_id)?;
    match lease.issue(machine_prefix)? {
        Some(id) => Ok(id),
        None => lease.reserve(machine_prefix, &|_| {}),
    }
}

/// recover only when the sequence file has never existed. This one-time scan
/// prevents a missing counter from reusing compact ids already present in live
/// records or archives; a malformed existing counter fails instead of reset.
fn discover_next_serial(machine_prefix: &str) -> Result<u64> {
    let mut max_serial = None;
    let live = paths::sessions_dir()?;
    scan_record_names(&live, machine_prefix, &mut max_serial)?;
    let scopes = paths::scopes_dir()?;
    if scopes.exists() {
        for scope in fs::read_dir(&scopes)? {
            scan_record_names(
                &scope?.path().join("sessions"),
                machine_prefix,
                &mut max_serial,
            )?;
        }
    }
    max_serial
        .map(|serial| {
            serial
                .checked_add(1)
                .ok_or_else(|| anyhow!("session serial exhausted u64"))
        })
        .transpose()
        .map(|serial| serial.unwrap_or(0))
}

fn scan_record_names(dir: &Path, machine_prefix: &str, max_serial: &mut Option<u64>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Some(parsed) = parse(stem) else {
            continue;
        };
        if parsed.machine_prefix == machine_prefix {
            *max_serial = Some(max_serial.unwrap_or(0).max(parsed.serial));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PrefixRegistry {
    /// stable machine id -> prefix. Entries are permanent tombstones: revoking
    /// a peer never removes the assignment.
    assignments: BTreeMap<String, String>,
}

/// claim a fleet-unique prefix once. `locked` means this machine has already
/// minted compact ids, so choosing a different prefix would invalidate its
/// history and must fail. An unlocked joining machine may accept the next free
/// code when its mnemonic choice is occupied.
pub fn claim_machine_prefix(machine_id: &str, requested: &str, locked: bool) -> Result<String> {
    paths::validate_machine_id(machine_id)?;
    if !valid_machine_prefix(requested) {
        bail!("requested session machine prefix must contain only lowercase ASCII letters");
    }
    let _lock = FileLock::acquire(&paths::session_prefixes_lock_path()?)?;
    let path = paths::session_prefixes_path()?;
    let mut registry = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<PrefixRegistry>(&bytes)
            .with_context(|| format!("parsing {}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PrefixRegistry::default(),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", path.display()));
        }
    };
    if let Some(assigned) = registry.assignments.get(machine_id) {
        if locked && assigned != requested {
            bail!(
                "machine `{machine_id}` already owns session prefix `{assigned}`, not `{requested}`"
            );
        }
        return Ok(assigned.clone());
    }

    let used: HashSet<&str> = registry.assignments.values().map(String::as_str).collect();
    let assigned = if !used.contains(requested) {
        requested.to_string()
    } else if locked {
        bail!(
            "session prefix `{requested}` is permanently owned by another machine; this machine already minted ids and cannot be reassigned without making history ambiguous. Pair a fresh machine before its first session, or choose a unique prefix first with `tm machine set --session-prefix <letters>`"
        );
    } else {
        (0..)
            .map(prefix_at)
            .find(|candidate| !used.contains(candidate.as_str()))
            .expect("the variable-width prefix space is unbounded")
    };
    registry
        .assignments
        .insert(machine_id.to_string(), assigned.clone());
    write_json_atomic(&path, &registry)?;
    Ok(assigned)
}

/// An exclusive advisory lock on a path, released on drop. Shared so a
/// read-modify-write of a small state file has one implementation rather than
/// one per module.
///
/// NOT reentrant: `flock` is per descriptor, so a second `acquire` of the same
/// path inside the same thread deadlocks. Acquire at the public entry point and
/// pass unlocked inner helpers down.
pub struct FileLock {
    file: File,
}

impl FileLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        Self::lock(path, true, false)?.context("blocking lock returned without the lock")
    }

    /// `None` when another holder has the lock, so a caller that must not queue
    /// behind a long-running holder can report it instead of hanging.
    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        Self::lock(path, false, false)
    }

    pub fn acquire_shared(path: &Path) -> Result<Self> {
        Self::lock(path, true, true)?.context("blocking lock returned without the lock")
    }

    fn lock(path: &Path, wait: bool, shared: bool) -> Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        // a chmod is an fsevent even when the mode is unchanged, and locks are
        // taken on every poll; only a file without owner-only mode needs one.
        if !owner_only(&file)? {
            set_owner_only(path)?;
        }
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mode = if shared { libc::LOCK_SH } else { libc::LOCK_EX };
            let operation = mode | if wait { 0 } else { libc::LOCK_NB };
            if unsafe { libc::flock(file.as_raw_fd(), operation) } != 0 {
                let error = std::io::Error::last_os_error();
                if !wait && error.kind() == std::io::ErrorKind::WouldBlock {
                    return Ok(None);
                }
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
        Ok(Some(Self { file }))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    paths::atomic_write_json_private(path, value)
}

#[cfg(unix)]
fn set_owner_only(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod 0600 {}", path.display()))
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn owner_only(file: &fs::File) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    Ok(file.metadata()?.permissions().mode() & 0o777 == 0o600)
}

#[cfg(not(unix))]
fn owner_only(_file: &fs::File) -> Result<bool> {
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_temp_home<T>(body: impl FnOnce() -> T) -> T {
        let _guard = crate::machine::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::tempdir().expect("tempdir");
        let previous = std::env::var_os("TM_HOME");
        // safety: ENV_LOCK serializes process-wide environment mutation.
        unsafe { std::env::set_var("TM_HOME", dir.path()) };
        let result = body();
        match previous {
            Some(value) => unsafe { std::env::set_var("TM_HOME", value) },
            None => unsafe { std::env::remove_var("TM_HOME") },
        }
        result
    }

    #[cfg(unix)]
    #[test]
    fn file_lock_fixes_mode_once_and_leaves_an_owner_only_file_untouched() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("job.lock");
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        drop(FileLock::acquire(&path).unwrap());
        let fixed = fs::metadata(&path).unwrap();
        assert_eq!(fixed.permissions().mode() & 0o777, 0o600);
        std::thread::sleep(std::time::Duration::from_millis(20));
        drop(FileLock::acquire(&path).unwrap());
        let again = fs::metadata(&path).unwrap();
        // no chmod: the inode change time is exactly as the first acquire left it.
        assert_eq!(
            (again.ctime(), again.ctime_nsec()),
            (fixed.ctime(), fixed.ctime_nsec())
        );
    }

    #[test]
    fn session_id_storage_preserves_legacy_values_and_owner_permissions() {
        {
            assert!(is_canonical("p000"));
            assert!(is_canonical("pa1000"));
            assert!(is_canonical("ab-mruwv6sh-46290"));
            assert!(!is_canonical("p00"));
            assert!(!is_canonical("p0a0"));
            assert!(!is_canonical("ab-short"));
        }

        {
            with_temp_home(|| {
                assert_eq!(leased("p"), "p000");
                assert_eq!(leased("p"), "p001");
                write_json_atomic(
                    &paths::session_sequence_path().unwrap(),
                    &SequenceState {
                        machine_prefix: "p".into(),
                        next_serial: 999,
                    },
                )
                .unwrap();
                assert_eq!(leased("p"), "p999");
                assert_eq!(leased("p"), "p1000");
            });
        }

        {
            with_temp_home(|| {
                assert_eq!(leased("p"), "p000");
                let lease = Lease::acquire_for_boot(Some("test-boot".into())).unwrap();
                let id = lease
                    .issue_with("p", &|| {
                        // a legacy allocator needs this lock to read and advance
                        // the counter, so it cannot interleave in this window.
                        let legacy =
                            FileLock::try_acquire(&paths::session_sequence_lock_path().unwrap())
                                .unwrap();
                        assert!(legacy.is_none(), "sequence lock was free mid-issue");
                    })
                    .unwrap();
                assert_eq!(id.as_deref(), Some("p001"));
            });
        }

        {
            with_temp_home(|| {
                assert_eq!(leased("p"), "p000");
                // an older binary committed serial LEASE_SIZE first
                write_json_atomic(
                    &paths::session_sequence_path().unwrap(),
                    &SequenceState {
                        machine_prefix: "p".into(),
                        next_serial: LEASE_SIZE + 1,
                    },
                )
                .unwrap();
                assert_eq!(leased("p"), format!("p{:03}", LEASE_SIZE + 1));
            });
        }

        {
            with_temp_home(|| {
                let counter = || {
                    serde_json::from_slice::<SequenceState>(
                        &fs::read(paths::session_sequence_path().unwrap()).unwrap(),
                    )
                    .unwrap()
                    .next_serial
                };
                let mut issued = Vec::new();
                for _ in 0..3 {
                    issued.push(parse(&leased("p")).unwrap().serial);
                }
                assert_eq!(issued, [0, 1, 2]);
                assert_eq!(counter(), LEASE_SIZE);

                // a cursor written by another boot is discarded, so the unissued
                // ids of the old range are skipped rather than trusted.
                let lease_path = paths::session_lease_path().unwrap();
                let mut lease: LeaseState =
                    serde_json::from_slice(&fs::read(&lease_path).unwrap()).unwrap();
                lease.boot_id = "another-boot".into();
                lease =
                    LeaseState::sealed(lease.boot_id, lease.machine_prefix, lease.next, lease.end);
                write_lease(&lease_path, &lease).unwrap();
                assert_eq!(parse(&leased("p")).unwrap().serial, LEASE_SIZE);

                // a torn or tampered cursor fails its tag and is discarded.
                let mut lease: LeaseState =
                    serde_json::from_slice(&fs::read(&lease_path).unwrap()).unwrap();
                lease.next -= 1;
                write_lease(&lease_path, &lease).unwrap();
                assert_eq!(parse(&leased("p")).unwrap().serial, 2 * LEASE_SIZE);
                assert_eq!(counter(), 3 * LEASE_SIZE);
            });
        }

        {
            with_temp_home(|| {
                let mut ids = std::thread::scope(|scope| {
                    let handles = (0..16)
                        .map(|_| scope.spawn(|| leased("p")))
                        .collect::<Vec<_>>();
                    handles
                        .into_iter()
                        .map(|handle| handle.join().expect("thread"))
                        .collect::<Vec<_>>()
                });
                ids.sort_by_key(|id| parse(id).expect("compact id").serial);
                assert_eq!(ids.first().map(String::as_str), Some("p000"));
                assert_eq!(ids.last().map(String::as_str), Some("p015"));
                ids.dedup();
                assert_eq!(ids.len(), 16);
            });
        }

        {
            with_temp_home(|| {
                assert_eq!(claim_machine_prefix("mc-pro", "p", false).unwrap(), "p");
                assert_eq!(claim_machine_prefix("mc-air", "p", false).unwrap(), "a");
                assert_eq!(claim_machine_prefix("mc-air", "x", false).unwrap(), "a");
                assert!(claim_machine_prefix("mc-mini", "p", true).is_err());
            });
        }
    }

    fn leased(prefix: &str) -> String {
        allocate_for_boot(Some("test-boot".into()), prefix).unwrap()
    }
}
