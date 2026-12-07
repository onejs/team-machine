//! Session-owned heavy resources: iOS simulators and automation browsers.
//!
//! Agents leak two things that outlive their sessions: booted simulators
//! (~5 GiB each, plus host CPU) and headless Playwright Chromium processes.
//! Neither dies with the session's process tree — a sim
//! is a system service, and a double-forked browser loses its ancestry — so
//! ending a session must shut them down explicitly.
//!
//! Finish, stop and exit release resources owned by the ending session.
//! Sim claims and names prove device ownership, and environment and wrapper
//! ancestry prove browser ownership.
//!
//! Kills are never matched on argv. Browsers are identified by executable path
//! (the `ms-playwright` marker) or executable basename (driver binaries), and
//! sims by UDID. Reading argv to find kill targets is how a sweeper SIGTERMs
//! its own grep.

use anyhow::Context;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// one row of the sim-claims file every repo's agents claim through
/// (`scripts/sim-claim.sh`: `udid<TAB>name<TAB>session<TAB>metro<TAB>epoch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimClaim {
    pub udid: String,
    pub name: String,
    pub session: String,
    pub claimed_at: u64,
}

fn claims_path() -> std::path::PathBuf {
    std::env::var("SIM_CLAIM_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("/tmp/team-machine-sim-claims.tsv"))
}

pub(crate) fn sim_claim_owner(session: &str) -> Option<String> {
    let record = crate::session::load_record_readonly(session).ok()?;
    if record.headless && record.harness == crate::harness::Harness::Shell {
        return record.parent_id;
    }
    None
}

pub(crate) struct SimulatorOwner {
    session: Option<String>,
    parent: Option<String>,
    pid: u32,
}

impl SimulatorOwner {
    pub(crate) fn new(session: Option<&str>, pid: u32) -> Self {
        Self {
            session: session.map(str::to_owned),
            parent: session.and_then(sim_claim_owner),
            pid,
        }
    }

    pub(crate) fn for_entry(entry: &crate::windows::WindowEntry) -> Self {
        Self::new(entry.session.as_deref(), entry.holder_pid)
    }

    pub(crate) fn owns(&self, claim: &SimClaim) -> bool {
        if let Some(pid) = claim
            .session
            .strip_prefix("pid:")
            .and_then(|pid| pid.parse::<u32>().ok())
        {
            let mut current = self.pid;
            while current > 1 {
                if current == pid {
                    return true;
                }
                let Some(parent) = crate::session::pid_parent(current) else {
                    break;
                };
                current = parent;
            }
            return false;
        }
        [self.session.as_deref(), self.parent.as_deref()].contains(&Some(claim.session.as_str()))
    }

    pub(crate) fn has_claim(&self, claims: &[SimClaim]) -> bool {
        claims
            .iter()
            .any(|claim| is_sim_udid(claim.udid.as_bytes()) && self.owns(claim))
    }

    /// a quiet request that inherited this host's live claim goes before an
    /// earlier quiet request that did not, so prepare-then-measure keeps the
    /// device instead of being drained by the waiter in front.
    pub(crate) fn outranks(&self, earlier: &Self, claims: &[SimClaim]) -> bool {
        self.has_claim(claims) && !earlier.has_claim(claims)
    }
}

/// one successful claim, from the append-only history `scripts/sim-claim.sh`
/// keeps beside the claims file (`udid<TAB>session<TAB>epoch`). the claims
/// file forgets a holder the moment it releases or ends; the history is how
/// the daemon still knows who booted a sim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimEvent {
    pub udid: String,
    pub session: String,
    pub at_ms: u64,
}

pub fn read_claim_history() -> Vec<ClaimEvent> {
    let path = std::env::var("SIM_CLAIM_HISTORY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| claims_path().with_extension("history.tsv"));
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let udid = parts.next()?.trim();
            let session = parts.next()?.trim();
            let at_s: u64 = parts.next()?.trim().parse().ok()?;
            (!udid.is_empty() && !session.is_empty()).then(|| ClaimEvent {
                udid: udid.to_ascii_uppercase(),
                session: session.to_string(),
                at_ms: at_s * 1000,
            })
        })
        .collect()
}

/// run `f` holding the lock `scripts/sim-claim.sh` takes around every claims
/// write (a lock dir whose `pid` file names the holder and its start time).
/// `None` when someone else holds it: the caller tries again next tick.
pub fn with_sim_claims_lock<T>(f: impl FnOnce() -> T) -> Option<T> {
    let dir = std::env::var("SIM_CLAIM_LOCKDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/team-machine-sim-claims.lock"));
    std::fs::create_dir(&dir).ok()?;
    let pid = std::process::id();
    // the script's own proof of a live holder: `ps -o lstart=` of the pid.
    let start = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let stamp = format!("{pid} {start}\n");
    if std::fs::write(dir.join("pid"), &stamp).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let result = f();
    // only remove the lock while it is still ours: a stealer's must survive.
    if std::fs::read_to_string(dir.join("pid")).is_ok_and(|held| held == stamp) {
        let _ = std::fs::remove_dir_all(&dir);
    }
    Some(result)
}

/// unreadable or malformed claims cannot establish that a simulator is free.
pub fn read_sim_claims() -> anyhow::Result<Vec<SimClaim>> {
    let path = claims_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            let parts: Vec<_> = line.split('\t').collect();
            anyhow::ensure!(
                parts.len() == 5,
                "malformed simulator claim row {}",
                index + 1
            );
            let udid = parts[0].trim();
            let session = parts[2].trim();
            anyhow::ensure!(
                !udid.is_empty() && !session.is_empty(),
                "empty simulator claim owner at row {}",
                index + 1
            );
            let claimed_at = parts[4].trim().parse().with_context(|| {
                format!("invalid simulator claim timestamp at row {}", index + 1)
            })?;
            Ok(SimClaim {
                udid: udid.to_ascii_uppercase(),
                name: parts[1].trim().to_string(),
                session: session.to_string(),
                claimed_at,
            })
        })
        .collect()
}

/// sim-claim's `SIM_CLAIM_INVENTORY_SECONDS` default for the same read.
pub const SIM_INVENTORY_TIMEOUT: Duration = Duration::from_secs(60);

/// a currently booted simulator plus its proven boot time, when known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimView {
    pub udid: String,
    pub name: String,
    /// start of the sim's `launchd_sim`, the true boot time. `None` when the
    /// sim is mid-boot/shutdown and no `launchd_sim` maps to it.
    pub boot_ms: Option<u64>,
}

/// `simctl list` records carry `lastUsedAt`, but any `simctl` invocation —
/// including a bare `list` — bumps it, so it is useless as a boot time. the
/// sim's `launchd_sim` start is the ground truth instead.
///
/// CoreSimulator answers a list in 20-25s on a loaded mac while using almost
/// no cpu (compute-64, 2026-10-31), so a sweep or stop cleanup that has no other
/// source waits as long as sim-claim's inventory read does.
pub fn list_booted_sims(timeout: Duration) -> anyhow::Result<Vec<SimView>> {
    if !cfg!(target_os = "macos") {
        return Ok(Vec::new());
    }
    let mut command = Command::new("xcrun");
    command
        .args(["simctl", "list", "devices", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = run_command_with_timeout(command, timeout).context("read simulator inventory")?;
    anyhow::ensure!(
        output.status.success(),
        "simulator inventory failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let booted = parse_booted_sims(&output.stdout)?;
    if booted.is_empty() {
        return Ok(Vec::new());
    }
    let boots = sim_boot_times();
    Ok(booted
        .into_iter()
        .map(|(udid, name)| {
            let boot_ms = boots.get(&udid.to_ascii_uppercase()).copied();
            SimView {
                udid,
                name,
                boot_ms,
            }
        })
        .collect())
}

fn parse_booted_sims(json_bytes: &[u8]) -> anyhow::Result<Vec<(String, String)>> {
    let parsed = serde_json::from_slice::<serde_json::Value>(json_bytes)
        .context("parse simulator inventory")?;
    let mut booted = Vec::new();
    let runtimes = parsed
        .get("devices")
        .and_then(|devices| devices.as_object())
        .context("simulator inventory has no devices object")?;
    for devices in runtimes.values() {
        for device in devices
            .as_array()
            .context("simulator inventory runtime has no devices array")?
        {
            let state = device
                .get("state")
                .and_then(|state| state.as_str())
                .context("simulator inventory device has no state")?;
            if state != "Booted" {
                continue;
            }
            let (Some(udid), Some(name)) = (
                device.get("udid").and_then(|u| u.as_str()),
                device.get("name").and_then(|n| n.as_str()),
            ) else {
                anyhow::bail!("booted simulator inventory device has no udid or name");
            };
            booted.push((udid.to_string(), name.to_string()));
        }
    }
    Ok(booted)
}

/// map every booted sim UDID to its boot time via `launchd_sim`: each booted
/// sim runs one, its kernel start is the boot, and its environment names the
/// sim (`XPC_SERVICE_NAME=com.apple.CoreSimulator.SimDevice.<UDID>`).
#[cfg(target_os = "macos")]
fn sim_boot_times() -> HashMap<String, u64> {
    let mut boots = HashMap::new();
    let Ok(pids) = crate::process_env::all_pids() else {
        return boots;
    };
    for (pid, info) in crate::session::proc_bsdinfo_census(pids) {
        if bsd_comm_name(&info) != "launchd_sim" {
            continue;
        }
        let Some(marker) = crate::process_env::process_env_value(pid, b"XPC_SERVICE_NAME") else {
            continue;
        };
        let Some(udid) = marker.rsplit('.').next().filter(|id| !id.is_empty()) else {
            continue;
        };
        boots.insert(udid.to_ascii_uppercase(), bsd_start_ms(&info));
    }
    boots
}

#[cfg(not(target_os = "macos"))]
fn sim_boot_times() -> HashMap<String, u64> {
    HashMap::new()
}

#[cfg(target_os = "macos")]
fn bsd_comm_name(info: &libc::proc_bsdinfo) -> String {
    info.pbi_name
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| *byte as u8 as char)
        .collect()
}

#[cfg(target_os = "macos")]
fn bsd_start_ms(info: &libc::proc_bsdinfo) -> u64 {
    info.pbi_start_tvsec
        .saturating_mul(1_000)
        .saturating_add(info.pbi_start_tvusec / 1_000)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_start_ms(pid: u32) -> Option<u64> {
    crate::session::proc_bsdinfo(pid).map(|info| bsd_start_ms(&info))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn process_start_ms(_pid: u32) -> Option<u64> {
    None
}

/// the same process only when its kernel start time reads back and matches:
/// an unreadable start time is not a match.
pub(crate) fn same_process(pid: u32, start_ms: u64) -> bool {
    crate::session::pid_is_live(pid) && process_start_ms(pid) == Some(start_ms)
}

/// a session id must occupy a whole field in the simulator name.
pub fn sim_name_has_token(sim_name: &str, session_id: &str) -> bool {
    !session_id.is_empty()
        && sim_name
            .split(|character: char| character == '-' || character.is_whitespace())
            .any(|field| field == session_id)
}

/// booted sims the ending session owns: claimed by it, or named for it, and in
/// both cases claimed by no other live session. shared sims another live
/// session holds stay booted.
pub fn finish_sim_targets(
    sims: &[SimView],
    claims: &[SimClaim],
    live_ids: &HashSet<String>,
    session_id: &str,
) -> Vec<String> {
    sims.iter()
        .filter(|sim| {
            let upper = sim.udid.to_ascii_uppercase();
            let mine = claims
                .iter()
                .any(|claim| claim.udid == upper && claim.session == session_id)
                || sim_name_has_token(&sim.name, session_id);
            if !mine {
                return false;
            }
            !claims.iter().any(|claim| {
                claim.udid == upper
                    && claim.session != session_id
                    && live_ids.contains(&claim.session)
            })
        })
        .map(|sim| sim.udid.clone())
        .collect()
}

/// the UDID whose app container `exe_path` runs from, when the executable
/// lives under `CoreSimulator/Devices/<UDID>/data/Containers/Bundle/` — the
/// same app-bearing marker `scripts/sim-claim.sh` sweep and load-hawk use. a
/// released or missing claim does not mean the previous run's app has exited,
/// so an app-bearing sim is never idle. matched on the executable path, never
/// on argv. `launchd_sim` also names the device directory but never a bundle
/// path, so it never matches.
pub fn sim_app_udid_from_exe(exe_path: &str) -> Option<String> {
    let rest = exe_path
        .find("CoreSimulator/Devices/")
        .and_then(|at| exe_path.get(at + "CoreSimulator/Devices/".len()..))?;
    let udid = rest.get(..36)?;
    let tail = rest.get(36..)?;
    if !tail.starts_with("/data/Containers/Bundle/") || !crate::session::is_uuid(udid) {
        return None;
    }
    Some(udid.to_ascii_uppercase())
}

/// every booted sim UDID (uppercased) with at least one live process whose
/// executable sits in the device's app bundle container. errors when the
/// process list cannot be read; on macOS an unreadable live executable
/// needs proven ancestry. callers retain sims when the inventory is unavailable.
pub fn sims_with_app_processes() -> anyhow::Result<HashSet<String>> {
    sims_with_app_processes_for(crate::process_env::all_pids().context("read process inventory")?)
}

fn sims_with_app_processes_for(
    pids: impl IntoIterator<Item = u32>,
) -> anyhow::Result<HashSet<String>> {
    let mut busy = HashSet::new();
    for pid in pids {
        #[cfg(target_os = "macos")]
        let udid = match process_exe_path_result(pid) {
            Ok(exe) => sim_app_udid_from_exe(&exe),
            Err(error) => match sim_app_udid_without_exe(pid) {
                Ok(udid) => udid,
                Err(_) if pid_gone(pid) => continue,
                Err(ancestry) => {
                    return Err(ancestry)
                        .with_context(|| format!("read process {pid} executable: {error}"));
                }
            },
        };
        // CoreSimulator runs on macOS. Linux often hides other users' exe
        // links, so keep its existing best-effort fixture inventory.
        #[cfg(not(target_os = "macos"))]
        let udid = process_exe_path(pid).and_then(|exe| sim_app_udid_from_exe(&exe));
        if let Some(udid) = udid {
            busy.insert(udid);
        }
    }
    Ok(busy)
}

#[cfg(target_os = "macos")]
fn sim_app_udid_without_exe(pid: u32) -> anyhow::Result<Option<String>> {
    let mut current = pid;
    let mut identity = process_identity(pid).context("unreadable process identity")?;

    // bracket the second path read so an exit and PID reuse cannot mix two
    // processes' executable and ancestry.
    if let Ok(exe) = process_exe_path_result(pid) {
        anyhow::ensure!(process_identity(pid) == Some(identity), "process changed");
        return Ok(sim_app_udid_from_exe(&exe));
    }
    loop {
        let info = short_bsdinfo(current)
            .filter(|info| info.status != libc::SZOMB && info.comm[0] != 0)
            .with_context(|| format!("unreadable ancestry at process {current}"))?;
        anyhow::ensure!(
            process_identity(current) == Some(identity),
            "process {current} changed"
        );
        if current != pid
            && info
                .comm
                .iter()
                .map(|byte| *byte as u8)
                .take_while(|byte| *byte != 0)
                .eq(b"launchd_sim".iter().copied())
        {
            let exe = process_exe_path_result(current)?;
            let args = crate::process_env::process_arguments(current)?;
            anyhow::ensure!(
                exe.rsplit('/').next() == Some("launchd_sim")
                    && process_identity(current) == Some(identity),
                "unverified launchd_sim identity at process {current}"
            );
            let [name, path] = args.as_slice() else {
                anyhow::bail!("unexpected launchd_sim arguments at process {current}");
            };
            anyhow::ensure!(name == b"launchd_sim", "unverified launchd_sim argv[0]");
            return sim_launchd_udid(path)
                .map(Some)
                .with_context(|| format!("unverified launchd_sim device at process {current}"));
        }
        // pid 1 is the fixed host root, including for reparented host jobs.
        if info.ppid == 1 {
            return Ok(None);
        }
        let parent = process_identity(info.ppid)
            .filter(|parent| parent.id == identity.parent_id && parent.id < identity.id)
            .with_context(|| format!("unverified parent of process {current}"))?;
        current = info.ppid;
        identity = parent;
    }
}

fn is_sim_udid(bytes: &[u8]) -> bool {
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// every 36-char UUID-shaped substring in one argv element, uppercased.
/// matched on raw bytes so non-utf8 neighbors cannot shift the window.
fn sim_udids_in_arg(arg: &[u8]) -> Vec<String> {
    if arg.len() < 36 {
        return Vec::new();
    }
    (0..=(arg.len() - 36))
        .filter_map(|at| {
            let window = arg.get(at..at + 36)?;
            if !is_sim_udid(window) {
                return None;
            }
            // ascii hex and dashes are always valid utf8.
            Some(String::from_utf8_lossy(window).to_ascii_uppercase())
        })
        .collect()
}

/// every booted sim UDID (uppercased) named by at least one live process's
/// command line: `simctl spawn <UDID> log stream`, `xcodebuild -destination
/// ...id=<UDID>`, Xcode DeviceHub `-CurrentDeviceUDID <UDID>`. a released or
/// missing claim does not mean the previous run's stream has exited, so a
/// referenced sim is never idle. errors when the process list cannot be read;
/// macOS uses one setuid `/bin/ps` snapshot instead of retrying denied kernel
/// reads per process; a live command line unreadable there fails the inventory.
/// callers retain sims when the inventory is unavailable.
pub fn sims_with_device_attachments() -> anyhow::Result<HashSet<String>> {
    sims_with_device_attachments_for(
        crate::process_env::all_pids().context("read process inventory")?,
    )
}

/// a pid that cannot hold a simulator stream: exited, or a zombie that still
/// answers `kill(pid, 0)` but has no command line.
#[cfg(target_os = "macos")]
fn pid_gone(pid: u32) -> bool {
    !crate::session::pid_is_live(pid)
        || short_bsdinfo(pid).is_some_and(|info| info.status == libc::SZOMB)
}

/// the rendered command lines of live `pids` as the setuid `/bin/ps` reads
/// them. `KERN_PROCARGS2` denies a non-root caller every other user's
/// processes, which on any macOS host is hundreds of root daemons, so without
/// a privileged reader every non-root scan fails and retains all idle sims.
/// ps reads the same kernel memory root would; its rendering joins arguments
/// with spaces and escapes control bytes, which never splits a printable
/// UUID, so the UUID scan matches what root sees. a live pid missing from the
/// table, or one ps itself could not read (rendered `(name)`), fails the
/// inventory; an exited pid cannot hold a stream and is skipped.
#[cfg(target_os = "macos")]
fn privileged_ps_args(pids: &[u32]) -> anyhow::Result<Vec<(u32, Vec<u8>)>> {
    if pids.is_empty() {
        return Ok(Vec::new());
    }
    let output = Command::new("/bin/ps")
        .args(["-axww", "-o"])
        .arg("pid=,args=")
        .output()
        .context("run ps")?;
    anyhow::ensure!(output.status.success(), "ps exited {}", output.status);
    let table = parse_ps_table(&output.stdout)?;
    let mut found = Vec::new();
    for &pid in pids {
        if pid_gone(pid) {
            continue;
        }
        match table.get(&pid) {
            Some(rendered) if !ps_value_is_unreadable(rendered) => {
                found.push((pid, rendered.clone()));
            }
            _ => anyhow::bail!("read process {pid} command line: unreadable even through ps"),
        }
    }
    Ok(found)
}

/// split one bulk `ps -o pid=,args=` snapshot into pid to rendered command
/// line. strict: a repeated pid or any non-empty row that does not start with
/// a pid fails the inventory, so parser ambiguity retains simulators instead
/// of clearing them. ps escapes newlines in arguments, so one row is one
/// process.
#[cfg(target_os = "macos")]
fn parse_ps_table(output: &[u8]) -> anyhow::Result<HashMap<u32, Vec<u8>>> {
    let mut table = HashMap::new();
    for line in output.split(|byte| *byte == b'\n') {
        if line.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        let trimmed = line.trim_ascii_start();
        let (head, rest) = match trimmed.iter().position(|byte| *byte == b' ') {
            Some(at) => (&trimmed[..at], trimmed[at + 1..].to_vec()),
            None => (trimmed, Vec::new()),
        };
        let Some(pid) = std::str::from_utf8(head)
            .ok()
            .and_then(|head| head.parse::<u32>().ok())
        else {
            anyhow::bail!("parse ps process table");
        };
        if table.insert(pid, rest).is_some() {
            anyhow::bail!("duplicate pid in ps process table");
        }
    }
    Ok(table)
}

/// ps renders a live process whose arguments it could not read as `(name)`:
/// a fully parenthesized rendering is unreadable and fails closed. a genuine
/// command line merely containing parens still scans.
#[cfg(target_os = "macos")]
fn ps_value_is_unreadable(rendered: &[u8]) -> bool {
    let trimmed = rendered.trim_ascii();
    trimmed.len() >= 2 && trimmed.starts_with(b"(") && trimmed.ends_with(b")")
}

/// a booted sim's own `launchd_sim`, whose whole command line is
/// `launchd_sim <root>/Devices/<UDID>/data/var/run/launchd_bootstrap.plist`.
/// it names the sim it runs, but it is the runtime itself, not a stream
/// holding the device; counting it vetoed every booted sim forever. the exact
/// shape with that single UUID is required, so any other argument that names
/// a device still attaches.
fn is_sim_launchd_command(command: &[u8]) -> bool {
    command
        .strip_prefix(b"launchd_sim ")
        .and_then(sim_launchd_udid)
        .is_some()
}

fn sim_launchd_udid(path: &[u8]) -> Option<String> {
    const SUFFIX: &[u8] = b"/data/var/run/launchd_bootstrap.plist";
    let head = path.strip_prefix(b"/")?.strip_suffix(SUFFIX)?;
    let (root, udid) = head.split_at(head.len().checked_sub(36)?);
    if root.ends_with(b"/Devices/") && is_sim_udid(udid) && sim_udids_in_arg(root).is_empty() {
        return Some(String::from_utf8_lossy(udid).to_ascii_uppercase());
    }
    None
}

#[cfg(target_os = "macos")]
fn sim_attachment_args<'a>(command: &'a [u8], executable: Option<&str>) -> &'a [u8] {
    if let Some(path) = executable.filter(|path| sim_app_udid_from_exe(path).is_some())
        && let Some(args) = command.strip_prefix(path.as_bytes())
        && args.first().is_none_or(u8::is_ascii_whitespace)
    {
        return args;
    }
    command
}

fn sims_with_device_attachments_for(
    pids: impl IntoIterator<Item = u32>,
) -> anyhow::Result<HashSet<String>> {
    let mut attached = HashSet::new();
    #[cfg(target_os = "macos")]
    for (pid, rendered) in privileged_ps_args(&pids.into_iter().collect::<Vec<_>>())? {
        if !is_sim_launchd_command(&rendered) {
            // the kernel path identifies an app inside the guest. scan its
            // arguments for attachments without counting its own bundle path.
            let executable = std::str::from_utf8(&rendered)
                .ok()
                .filter(|command| sim_app_udid_from_exe(command).is_some())
                .and_then(|_| process_exe_path(pid));
            attached.extend(sim_udids_in_arg(sim_attachment_args(
                &rendered,
                executable.as_deref(),
            )));
        }
    }
    #[cfg(not(target_os = "macos"))]
    for pid in pids {
        let args = match crate::process_env::process_arguments(pid) {
            Ok(args) => args,
            Err(_) => continue,
        };
        if is_sim_launchd_command(&args.join(&b' ')) {
            continue;
        }
        for arg in &args {
            attached.extend(sim_udids_in_arg(arg));
        }
    }
    Ok(attached)
}

/// webdriver servers. never a human's interactive browser, so the basename
/// alone identifies them. Match the executable path to avoid treating a
/// command line that mentions a driver as a running driver.
const DRIVER_BASENAMES: &[&str] = &[
    "chromedriver",
    "safaridriver",
    "geckodriver",
    "msedgedriver",
    "cua-driver",
    "headless_shell",
];

/// an automation browser executable: Playwright Chromium (its path
/// carries the `ms-playwright` cache marker) as opposed to a human's
/// `/Applications` browser, which no cleanup path may touch.
pub fn is_playwright_browser(exe_path: &str) -> bool {
    exe_path.contains("ms-playwright")
}

pub fn is_driver_binary(exe_path: &str) -> bool {
    let basename = exe_path.rsplit('/').next().unwrap_or(exe_path);
    DRIVER_BASENAMES.contains(&basename)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserView {
    pub pid: u32,
    pub exe: String,
    pub start_ms: Option<u64>,
    /// strict session ownership or wrapper-descendant attribution, resolved by
    /// the caller — the pure selectors below never touch the process table.
    pub attributed: bool,
    pub driver: bool,
    /// whether this browser belongs to an active CI job/runner.
    pub active_ci: bool,
}

fn is_ci_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("actions-runner") || lower.contains("/_work/")
}

fn is_ci_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.contains("runner.worker")
        || lower.contains("runner.listener")
        || lower.contains("runnerservice")
        || lower.contains("actions-runner")
}

fn has_ci_environment(pid: u32) -> bool {
    [b"GITHUB_ACTIONS".as_slice(), b"CI".as_slice()]
        .into_iter()
        .any(|key| {
            crate::process_env::process_env_value(pid, key).is_some_and(|value| value == "true")
        })
        || [
            b"RUNNER_TRACKING_ID".as_slice(),
            b"GITHUB_RUN_ID".as_slice(),
        ]
        .into_iter()
        .any(|key| {
            crate::process_env::process_env_value(pid, key).is_some_and(|value| !value.is_empty())
        })
}

fn protect_ci_browsers(browsers: &mut [BrowserView]) {
    let pids: Vec<u32> = browsers
        .iter()
        .filter(|browser| browser.attributed)
        .map(|browser| browser.pid)
        .collect();
    if pids.is_empty() {
        return;
    }
    let cwds = crate::local_servers::cwd_for_pids(&pids);
    for browser in browsers.iter_mut().filter(|browser| browser.attributed) {
        browser.active_ci = cwds.get(&browser.pid).is_some_and(|cwd| is_ci_path(cwd))
            || has_ci_environment(browser.pid);
        let mut current = browser.pid;
        while !browser.active_ci {
            let Some(parent) = crate::session::pid_parent(current).filter(|pid| *pid > 1) else {
                break;
            };
            if parent == current || !crate::session::pid_is_live(parent) {
                break;
            }
            browser.active_ci = process_exe_path(parent).is_some_and(|exe| is_ci_token(&exe))
                || has_ci_environment(parent)
                || crate::process_env::process_arguments(parent).is_ok_and(|args| {
                    args.iter()
                        .any(|arg| is_ci_token(&String::from_utf8_lossy(arg)))
                });
            current = parent;
        }
    }
}

/// every live automation browser and driver on this machine: ms-playwright
/// chromiums plus webdriver-server basenames. headed user browsers
/// (`/Applications/...`) are never listed.
pub fn list_automation_browsers() -> Vec<BrowserView> {
    let Ok(pids) = crate::process_env::all_pids() else {
        return Vec::new();
    };
    let views: Vec<BrowserView> = pids
        .into_iter()
        .filter_map(|pid| {
            let exe = process_exe_path(pid)?;
            let playwright = is_playwright_browser(&exe);
            let driver = is_driver_binary(&exe);
            if !playwright && !driver {
                return None;
            }
            if !crate::session::pid_is_live(pid) {
                return None;
            }
            Some(BrowserView {
                pid,
                exe,
                start_ms: process_start_ms(pid),
                attributed: false,
                driver,
                active_ci: false,
            })
        })
        .collect();

    views
}

/// browsers the ending session owns: attributed to it (environment proof or
/// wrapper descendant) and outside the caller's own process chain, so cleanup
/// can never signal itself or the session that invoked it.
pub fn finish_browser_targets(browsers: &[BrowserView], self_chain: &HashSet<u32>) -> Vec<u32> {
    browsers
        .iter()
        .filter(|view| {
            view.attributed && !view.active_ci && !self_chain.contains(&view.pid) && {
                is_playwright_browser(&view.exe) || view.driver
            }
        })
        .map(|view| view.pid)
        .collect()
}

/// this process plus every ancestor: the set no cleanup kill may intersect.
pub fn self_chain_set() -> HashSet<u32> {
    let mut chain = HashSet::new();
    let mut pid = std::process::id();
    chain.insert(pid);
    for _ in 0..64 {
        let Some(parent) = crate::session::pid_parent(pid) else {
            break;
        };
        if parent == 0 || parent == 1 || !chain.insert(parent) {
            break;
        }
        pid = parent;
    }
    chain
}

/// executable path without reading argv: the kernel's vnode path, not the
/// process's own `argv[0]`, so a hostile or odd command line cannot spoof it.
#[cfg(target_os = "macos")]
pub(crate) fn process_exe_path(pid: u32) -> Option<String> {
    process_exe_path_result(pid).ok()
}

#[cfg(target_os = "macos")]
fn process_exe_path_result(pid: u32) -> std::io::Result<String> {
    let mut buffer = vec![0u8; 4096];
    let rc = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
        )
    };
    if rc <= 0 {
        return Err(std::io::Error::last_os_error());
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8(buffer[..end].to_vec())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// `proc_bsdshortinfo`, absent from the locked libc. unlike the full BSD
/// record, which denies a non-root caller every root daemon, the short record
/// reads any process.
#[cfg(target_os = "macos")]
#[repr(C)]
struct ShortBsdInfo {
    _pid: u32,
    ppid: u32,
    _pgid: u32,
    status: u32,
    comm: [libc::c_char; 16],
    _flags: u32,
    _ids: [u32; 6],
    _reserved: u32,
}

/// `proc_uniqidentifierinfo` from xnu's `sys/proc_info_private.h`. the id
/// survives exec and is unique across PID reuse. the parent id is from fork.
#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProcessIdentity {
    _uuid: [u8; 16],
    id: u64,
    parent_id: u64,
    _version: i32,
    _original_parent_version: i32,
    _reserved: [u64; 2],
}

#[cfg(target_os = "macos")]
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    const PROC_PIDUNIQIDENTIFIERINFO: libc::c_int = 17;
    let size = std::mem::size_of::<ProcessIdentity>() as libc::c_int;
    let mut identity = std::mem::MaybeUninit::<ProcessIdentity>::zeroed();
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            PROC_PIDUNIQIDENTIFIERINFO,
            0,
            identity.as_mut_ptr().cast(),
            size,
        )
    };
    (n == size).then(|| unsafe { identity.assume_init() })
}

#[cfg(target_os = "macos")]
fn short_bsdinfo(pid: u32) -> Option<ShortBsdInfo> {
    const PROC_PIDT_SHORTBSDINFO: libc::c_int = 13;
    let size = std::mem::size_of::<ShortBsdInfo>() as libc::c_int;
    let mut info = std::mem::MaybeUninit::<ShortBsdInfo>::zeroed();
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            PROC_PIDT_SHORTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    (n == size).then(|| unsafe { info.assume_init() })
}

#[cfg(target_os = "linux")]
pub(crate) fn process_exe_path(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|path| path.to_str().map(str::to_string))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_exe_path(_pid: u32) -> Option<String> {
    None
}

/// cwd without scanning the system: the kernel's vnode path for our own
/// processes. `None` covers dead pids, other users' processes, and unreadable
/// cwd alike — all three mean "not this directory", never an error, so callers
/// can test a whole census row by row.
#[cfg(target_os = "macos")]
pub(crate) fn process_cwd(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr() as *mut libc::c_void,
            size,
        )
    };
    if read != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let bytes: Vec<u8> = info
        .pvi_cdir
        .vip_path
        .iter()
        .flatten()
        .map(|byte| *byte as u8)
        .take_while(|byte| *byte != 0)
        .collect();
    if bytes.is_empty() {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

/// paths of the regular-file descriptors a process holds open, read from the
/// kernel (libproc) with no child process, so load cannot time it out. `None`
/// means the process is gone or the descriptor inventory is incomplete.
#[cfg(target_os = "macos")]
pub(crate) fn process_open_files(pid: u32) -> Option<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    // sys/proc_info.h: proc_fileinfo followed by vnode_info_path; libc lacks the pair.
    #[repr(C)]
    struct FdVnodePathInfo {
        _fileinfo: [u8; 24],
        info: libc::vnode_info_path,
    }
    const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;
    let pid = pid as libc::c_int;
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    // room for descriptors opened between the size query and the read.
    let capacity = needed as usize / std::mem::size_of::<libc::proc_fdinfo>() + 16;
    let mut descriptors = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        capacity
    ];
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            descriptors.as_mut_ptr() as *mut libc::c_void,
            (capacity * std::mem::size_of::<libc::proc_fdinfo>()) as libc::c_int,
        )
    };
    if read <= 0 || read as usize >= capacity * std::mem::size_of::<libc::proc_fdinfo>() {
        return None;
    }
    descriptors.truncate(read as usize / std::mem::size_of::<libc::proc_fdinfo>());
    let size = std::mem::size_of::<FdVnodePathInfo>() as libc::c_int;
    let mut paths = Vec::new();
    for descriptor in descriptors
        .iter()
        .filter(|descriptor| descriptor.proc_fdtype as libc::c_int == libc::PROX_FDTYPE_VNODE)
    {
        let mut info = std::mem::MaybeUninit::<FdVnodePathInfo>::zeroed();
        let read = unsafe {
            libc::proc_pidfdinfo(
                pid,
                descriptor.proc_fd,
                PROC_PIDFDVNODEPATHINFO,
                info.as_mut_ptr() as *mut libc::c_void,
                size,
            )
        };
        if read != size {
            return None;
        }
        let info = unsafe { info.assume_init() };
        let bytes: Vec<u8> = info
            .info
            .vip_path
            .iter()
            .flatten()
            .map(|byte| *byte as u8)
            .take_while(|byte| *byte != 0)
            .collect();
        if bytes.is_empty() {
            return None;
        }
        paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)));
    }
    Some(paths)
}

#[cfg(target_os = "linux")]
pub(crate) fn process_open_files(pid: u32) -> Option<Vec<PathBuf>> {
    let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = std::fs::read_link(entry.ok()?.path()).ok()?;
        if path.is_absolute() {
            paths.push(path);
        }
    }
    Some(paths)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_open_files(_pid: u32) -> Option<Vec<PathBuf>> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_cwd(_pid: u32) -> Option<PathBuf> {
    None
}

/// live session ids (records, not archived): the ownership oracle for claims.
pub fn live_session_ids() -> HashSet<String> {
    crate::session::list_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .map(|records| records.into_iter().map(|record| record.id).collect())
    .unwrap_or_default()
}

/// whether `pid` descends from `ancestor`, for browsers that scrubbed their
/// environment but kept their ancestry. capped so a corrupt table cannot spin.
fn is_descendant_of(pid: u32, ancestor: u32) -> bool {
    let mut current = pid;
    for _ in 0..64 {
        let Some(parent) = crate::session::pid_parent(current) else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        if parent == 0 || parent == 1 {
            return false;
        }
        current = parent;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminateOutcome {
    Killed,
    AlreadyGone,
    /// refused: own chain, or the start time no longer matches (recycled pid).
    Refused,
    Survived,
}

/// SIGTERM then SIGKILL one pid, revalidating liveness and (when known) kernel
/// start time before every signal so a recycled pid number is never signalled.
pub fn terminate_validated(pid: u32, start_ms: Option<u64>) -> TerminateOutcome {
    terminate_checked(pid, || still_same_process(pid, start_ms))
}

pub(crate) fn terminate_checked(pid: u32, same_process: impl Fn() -> bool) -> TerminateOutcome {
    if self_chain_set().contains(&pid) {
        return TerminateOutcome::Refused;
    }
    if !same_process() {
        return TerminateOutcome::AlreadyGone;
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if !same_process() {
                return TerminateOutcome::Killed;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if same_process() {
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        if same_process() {
            return TerminateOutcome::Survived;
        }
        TerminateOutcome::Killed
    }
    #[cfg(not(unix))]
    {
        TerminateOutcome::Refused
    }
}

fn still_same_process(pid: u32, start_ms: Option<u64>) -> bool {
    if !crate::session::pid_is_live(pid) {
        return false;
    }
    match (start_ms, process_start_ms(pid)) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => true,
    }
}

/// current holders veto shutdown unless they are positively proven ended.
/// read under the claims lock; an earlier session census cannot clear a claim.
pub fn sim_claim_veto(
    udid: &str,
    claims: &[crate::session_resources::SimClaim],
    session_ended: impl Fn(&str) -> bool,
    pid_live: impl Fn(u32) -> bool,
) -> Option<String> {
    claims
        .iter()
        .filter(|claim| claim.udid == udid)
        .find(|claim| match claim.session.strip_prefix("pid:") {
            Some(pid) => pid
                .parse()
                .ok()
                .filter(|pid| *pid > 1)
                .is_none_or(&pid_live),
            None => !session_ended(&claim.session),
        })
        .map(|claim| claim.session.clone())
}

/// a claim's session is ended only when its record on this machine exited at
/// least `ended_grace_ms` ago and its control socket is gone. a missing or
/// foreign record is unknown ownership, which keeps the claim.
pub fn claim_session_ended(id: &str, ended_grace_ms: u64) -> bool {
    let now = crate::events::now_ms();
    crate::machine::this_machine_id().is_some_and(|machine| {
        crate::session::load_record(id).is_ok_and(|record| {
            record.machine_id.as_ref() == Some(&machine)
                && matches!(record.state, crate::state::State::Exited)
                && now.saturating_sub(record.exited_at_ms.unwrap_or(record.last_state_change_ms))
                    >= ended_grace_ms
                && !crate::session::is_record_live_fresh(&record)
        })
    })
}

/// recheck current claims while holding the same lock every claim writer uses.
/// an explicit session stop may release its own claim; hygiene/sweep may only
/// release a claim whose local holder is freshly proven ended. hygiene/sweep
/// (`terminating_session` none) also refuse a sim with app processes attached,
/// a sim named by a live command line, or an unreadable inventory, rechecked
/// under the same lock so an app or stream started after the dry-run listing
/// still vetoes. an explicit session stop keeps its semantics: the ending
/// session owns its sims' apps and streams, so its own shutdown is not vetoed
/// by them. hygiene may release the app on a dedicated boot with a proven
/// ended owner. device attachments still veto that release.
pub fn shutdown_sim(
    udid: &str,
    terminating_session: Option<&str>,
    ended_grace_ms: u64,
) -> anyhow::Result<()> {
    shutdown_sim_with_inventory(
        udid,
        terminating_session.map_or(SimShutdown::Sweep, SimShutdown::EndingSession),
        ended_grace_ms,
        sims_with_app_processes,
        sims_with_device_attachments,
    )
}

enum SimShutdown<'a> {
    Sweep,
    EndingSession(&'a str),
    ObservedBoot {
        owner: Option<&'a str>,
        boot_ms: u64,
    },
}

fn shutdown_observed_sim_boot(
    udid: &str,
    owner: Option<&str>,
    boot_ms: u64,
    ended_grace_ms: u64,
) -> anyhow::Result<()> {
    shutdown_sim_with_inventory(
        udid,
        SimShutdown::ObservedBoot { owner, boot_ms },
        ended_grace_ms,
        sims_with_app_processes,
        sims_with_device_attachments,
    )
}

fn ended_sim_ownership(sim: &SimView, boot_ms: u64, owner: &str, history: &[ClaimEvent]) -> bool {
    let udid = sim.udid.to_ascii_uppercase();
    sim.boot_ms == Some(boot_ms)
        && sim_name_has_token(&sim.name, owner)
        && crate::process_hygiene::boot_owner(&udid, boot_ms, history).as_deref() == Some(owner)
        && history
            .iter()
            .rfind(|event| event.udid == udid)
            .is_some_and(|event| event.session == owner)
}

fn shutdown_sim_with_inventory(
    udid: &str,
    shutdown: SimShutdown<'_>,
    ended_grace_ms: u64,
    inventory: impl FnOnce() -> anyhow::Result<HashSet<String>>,
    attachment_inventory: impl FnOnce() -> anyhow::Result<HashSet<String>>,
) -> anyhow::Result<()> {
    with_sim_claims_lock(|| {
        let claims = read_sim_claims()?;
        let terminating_session = match shutdown {
            SimShutdown::Sweep => None,
            SimShutdown::EndingSession(owner) => Some(owner),
            SimShutdown::ObservedBoot { owner, boot_ms } => {
                if let Some(owner) = owner {
                    let record = crate::commands::federated::resolve_session_record(owner)?;
                    anyhow::ensure!(
                        record.state == crate::state::State::Exited
                            && !crate::session::is_record_live_fresh(&record)
                            && crate::events::now_ms().saturating_sub(
                                record.exited_at_ms.unwrap_or(record.last_state_change_ms)
                            ) >= ended_grace_ms,
                        "simulator boot owner is not proven exited"
                    );
                }
                anyhow::ensure!(
                    list_booted_sims(Duration::from_secs(10))?
                        .iter()
                        .any(|sim| {
                            sim.udid.eq_ignore_ascii_case(udid)
                                && sim.boot_ms == Some(boot_ms)
                                && owner.is_none_or(|owner| {
                                    ended_sim_ownership(sim, boot_ms, owner, &read_claim_history())
                                })
                        }),
                    "cannot verify the observed simulator boot"
                );
                owner
            }
        };
        let ended =
            |id: &str| terminating_session == Some(id) || claim_session_ended(id, ended_grace_ms);
        if let Some(holder) = sim_claim_veto(
            &udid.to_ascii_uppercase(),
            &claims,
            ended,
            crate::session::pid_is_live,
        ) {
            anyhow::bail!("claimed by {holder}");
        }
        if terminating_session.is_none() {
            match inventory() {
                Ok(busy) if busy.contains(&udid.to_ascii_uppercase()) => {
                    anyhow::bail!("has app processes attached; left running");
                }
                Ok(_) => {}
                Err(error) => {
                    anyhow::bail!("app-process inventory unavailable ({error:#}); left running");
                }
            }
        }
        if !matches!(shutdown, SimShutdown::EndingSession(_)) {
            match attachment_inventory() {
                Ok(attached) if attached.contains(&udid.to_ascii_uppercase()) => {
                    anyhow::bail!("has device attachments; left running");
                }
                Ok(_) => {}
                Err(error) => {
                    anyhow::bail!(
                        "device-attachment inventory unavailable ({error:#}); left running"
                    );
                }
            }
        }
        shutdown_sim_device(udid, SIM_INVENTORY_TIMEOUT)
    })
    .unwrap_or_else(|| Err(anyhow::anyhow!("simulator claims lock busy")))
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum ResourceStop {
    Simulator {
        udid: String,
        boot_ms: u64,
        ended_grace_ms: u64,
        #[arg(long)]
        dedicated_owner: Option<String>,
    },
    Emulator {
        serial: String,
        pid: u32,
        started_ms: u64,
        owner: String,
        claimed_at: u64,
        ended_grace_ms: u64,
    },
}

pub(crate) fn stop_observed_resource(resource: ResourceStop) -> anyhow::Result<i32> {
    let Some(_window) = crate::windows::BackgroundWindow::try_acquire("resource stop")? else {
        return Ok(75);
    };
    match resource {
        ResourceStop::Simulator {
            udid,
            boot_ms,
            ended_grace_ms,
            dedicated_owner,
        } => {
            anyhow::ensure!(crate::session::is_uuid(&udid), "invalid simulator UDID");
            shutdown_observed_sim_boot(&udid, dedicated_owner.as_deref(), boot_ms, ended_grace_ms)?;
        }
        ResourceStop::Emulator {
            serial,
            pid,
            started_ms,
            owner,
            claimed_at,
            ended_grace_ms,
        } => {
            with_sim_claims_lock(|| {
                let current = read_sim_claims()?;
                anyhow::ensure!(
                    crate::emulators::claim_owner(&serial, &current).as_ref()
                        == Some(&(owner.clone(), claimed_at)),
                    "emulator claim changed"
                );
                anyhow::ensure!(
                    crate::session::load_record(&owner)
                        .is_ok_and(|record| crate::session::is_record_live_fresh(&record))
                        || claim_session_ended(&owner, ended_grace_ms),
                    "emulator owner cannot be verified"
                );
                anyhow::ensure!(
                    process_exe_path(pid)
                        .is_some_and(|exe| crate::emulators::is_emulator_process(&exe))
                        && crate::emulators::sample_sockets(pid)
                            .and_then(|sockets| { crate::emulators::serial_of(&sockets) })
                            .as_deref()
                            == Some(serial.as_str()),
                    "emulator process changed"
                );
                match terminate_validated(pid, Some(started_ms)) {
                    TerminateOutcome::Killed | TerminateOutcome::AlreadyGone => Ok(()),
                    outcome => anyhow::bail!("emulator stop: {outcome:?}"),
                }
            })
            .unwrap_or_else(|| Err(anyhow::anyhow!("simulator claims lock busy")))?;
        }
    }
    Ok(0)
}

fn shutdown_sim_device(udid: &str, timeout: Duration) -> anyhow::Result<()> {
    let mut command = Command::new("xcrun");
    command
        .args(["simctl", "shutdown", udid])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = run_command_with_timeout(command, timeout)
        .map_err(|error| anyhow::anyhow!("simctl shutdown {udid}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // already-shut-down between listing and acting is the expected race, not a
    // failure: the end state (not booted) is what the caller wanted.
    if stderr.contains("Invalid device state") || stderr.contains("not booted") {
        return Ok(());
    }
    anyhow::bail!("simctl shutdown {udid}: {stderr}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeScratchRemoval {
    pub path: PathBuf,
    pub session_id: String,
    pub size_bytes: u64,
}

#[derive(Debug, Default)]
pub struct SessionCleanup {
    pub sims_shutdown: Vec<String>,
    pub sim_errors: Vec<String>,
    pub browsers_killed: Vec<u32>,
    pub browsers_survived: Vec<u32>,
    pub tmp_removed: Vec<String>,
    pub tmp_errors: Vec<String>,
    pub claude_scratch_removed: Vec<ClaudeScratchRemoval>,
    pub claude_scratch_errors: Vec<String>,
}

impl SessionCleanup {
    pub fn did_anything(&self) -> bool {
        !self.sims_shutdown.is_empty()
            || !self.browsers_killed.is_empty()
            || !self.tmp_removed.is_empty()
            || !self.claude_scratch_removed.is_empty()
    }
}

pub fn cleanup_log_path(record: &crate::session::SessionRecord) -> std::path::PathBuf {
    record.events_path.with_extension("cleanup.log")
}

/// keep the result of exit cleanup visible after `tm stop` has returned.
pub fn log_cleanup(record: &crate::session::SessionRecord, outcome: &SessionCleanup) {
    let path = cleanup_log_path(record);
    let result = (|| -> std::io::Result<()> {
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        for udid in &outcome.sims_shutdown {
            writeln!(log, "shut down simulator {udid}")?;
        }
        for pid in &outcome.browsers_killed {
            writeln!(log, "terminated automation browser pid={pid}")?;
        }
        for name in &outcome.tmp_removed {
            writeln!(log, "removed temp build dir /tmp/{name}")?;
        }
        for removal in &outcome.claude_scratch_removed {
            writeln!(
                log,
                "removed claude scratch dir {} for session {} ({})",
                removal.path.display(),
                removal.session_id,
                format_size_bytes(removal.size_bytes),
            )?;
        }
        for error in &outcome.sim_errors {
            writeln!(log, "warning: {error}")?;
        }
        for pid in &outcome.browsers_survived {
            writeln!(
                log,
                "warning: automation browser pid={pid} survived termination"
            )?;
        }
        for error in &outcome.tmp_errors {
            writeln!(log, "warning: {error}")?;
        }
        for error in &outcome.claude_scratch_errors {
            writeln!(log, "warning: {error}")?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!(
            "warning: could not write cleanup log {}: {error}",
            path.display()
        );
    }
}

/// one scan of every cleanable resource, shared across a multi-target stop so
/// each `simctl` listing and process-table walk happens once, not once per
/// session.
pub struct ResourceSnapshot {
    pub sims: Result<Vec<SimView>, String>,
    pub claims: Result<Vec<SimClaim>, String>,
    pub browsers: Vec<BrowserView>,
}

pub fn snapshot_resources() -> ResourceSnapshot {
    ResourceSnapshot {
        sims: list_booted_sims(SIM_INVENTORY_TIMEOUT).map_err(|error| format!("{error:#}")),
        claims: read_sim_claims().map_err(|error| format!("{error:#}")),
        browsers: list_automation_browsers(),
    }
}

/// shut down everything `record` owned: its sims (claims + name tokens, never
/// another live session's) and its automation browsers (environment proof or
/// wrapper descent, never the caller's own chain). idempotent: a second call
/// finds nothing. best-effort per resource — one failure never blocks the
/// rest, and every failure is reported in the returned struct, never raised.
pub fn cleanup_session_resources(
    record: &crate::session::SessionRecord,
    live_ids: &HashSet<String>,
) -> SessionCleanup {
    let pending = crate::paths::state_dir().map(|dir| {
        dir.join("resource-cleanup")
            .join(format!("{}.json", record.id))
    });
    let window = crate::windows::BackgroundWindow::try_acquire("session resource cleanup");
    let _window = match window {
        Ok(Some(window)) => window,
        deferred => {
            let stored = pending.and_then(|path| {
                crate::paths::atomic_write_private(&path, &serde_json::to_vec(record)?)
            });
            let reason = match deferred {
                Err(error) => format!("resource cleanup admission failed: {error:#}"),
                _ => "resource cleanup deferred for quiet window".into(),
            };
            return SessionCleanup {
                sim_errors: vec![match stored {
                    Ok(()) => reason,
                    Err(error) => format!("{reason}; cannot retain deferred cleanup: {error:#}"),
                }],
                ..SessionCleanup::default()
            };
        }
    };
    let outcome = cleanup_with_snapshot(record, live_ids, &snapshot_resources());
    if let Ok(path) = pending {
        let _ = std::fs::remove_file(path);
    }
    outcome
}

pub(crate) fn retry_deferred_cleanup(live_ids: &HashSet<String>) {
    let Ok(dir) = crate::paths::state_dir().map(|dir| dir.join("resource-cleanup")) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let record = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<crate::session::SessionRecord>(&bytes).ok());
        if let Some(record) = record
            && !live_ids.contains(&record.id)
        {
            let outcome = cleanup_session_resources(&record, live_ids);
            log_cleanup(&record, &outcome);
        }
    }
}

pub fn cleanup_with_snapshot(
    record: &crate::session::SessionRecord,
    live_ids: &HashSet<String>,
    snapshot: &ResourceSnapshot,
) -> SessionCleanup {
    let mut outcome = SessionCleanup::default();
    if let Err(error) = &snapshot.sims {
        outcome
            .sim_errors
            .push(format!("cannot verify simulator inventory: {error}"));
    }
    if let Err(error) = &snapshot.claims {
        outcome
            .sim_errors
            .push(format!("cannot verify simulator claims: {error}"));
    }
    let sim_targets = match (&snapshot.sims, &snapshot.claims) {
        (Ok(sims), Ok(claims)) => finish_sim_targets(sims, claims, live_ids, &record.id),
        _ => Vec::new(),
    };
    for udid in sim_targets {
        match shutdown_sim(&udid, Some(&record.id), 0) {
            Ok(()) => outcome.sims_shutdown.push(udid),
            Err(error) => outcome.sim_errors.push(format!("{udid}: {error:#}")),
        }
    }
    let chain = self_chain_set();
    let wrapper = crate::process_env::proven_session_wrapper(record);
    let mut browsers = snapshot.browsers.clone();
    for view in &mut browsers {
        if view.pid == record.pid || Some(view.pid) == wrapper {
            continue;
        }
        view.attributed = crate::process_env::process_is_owned_by_session(view.pid, &record.id)
            || wrapper.is_some_and(|wrapper| is_descendant_of(view.pid, wrapper));
    }
    protect_ci_browsers(&mut browsers);
    for pid in finish_browser_targets(&browsers, &chain) {
        let start_ms = browsers
            .iter()
            .find(|view| view.pid == pid)
            .and_then(|view| view.start_ms);
        match terminate_validated(pid, start_ms) {
            TerminateOutcome::Killed | TerminateOutcome::AlreadyGone => {
                outcome.browsers_killed.push(pid);
            }
            TerminateOutcome::Refused | TerminateOutcome::Survived => {
                outcome.browsers_survived.push(pid);
            }
        }
    }
    let tmp_targets = finish_tmp_targets(&list_tmp_build_candidates(), &record.id);
    let claude_scratch_targets = if record.harness == crate::harness::Harness::Claude {
        finish_claude_scratch_targets(record, live_ids)
    } else {
        Vec::new()
    };
    if !tmp_targets.is_empty() || !claude_scratch_targets.is_empty() {
        match OpenFilesSnapshot::capture() {
            Ok(snapshot) => {
                for name in tmp_targets {
                    if tmp_dir_has_open_files_with_snapshot(&name, &snapshot) {
                        outcome
                            .tmp_errors
                            .push(format!("{name}: still has open files, left in place"));
                        continue;
                    }
                    match remove_tmp_dir(&name) {
                        Ok(()) => outcome.tmp_removed.push(name),
                        Err(error) => outcome.tmp_errors.push(format!("{error:#}")),
                    }
                }
                for path in claude_scratch_targets {
                    if snapshot.has_open_files_under(&path) {
                        outcome.claude_scratch_errors.push(format!(
                            "{}: still has open files, left in place",
                            path.display()
                        ));
                        continue;
                    }
                    let size_bytes = dir_size_bytes(&path);
                    match remove_claude_scratch_dir_with_snapshot(&path, &snapshot) {
                        Ok(()) => {
                            crate::note!(
                                "removed claude scratch dir {} for session {} ({})",
                                path.display(),
                                record.id,
                                format_size_bytes(size_bytes)
                            );
                            outcome.claude_scratch_removed.push(ClaudeScratchRemoval {
                                path,
                                session_id: record.id.clone(),
                                size_bytes,
                            });
                        }
                        Err(error) => {
                            outcome.claude_scratch_errors.push(format!("{error:#}"));
                        }
                    }
                }
            }
            Err(error) => {
                if !tmp_targets.is_empty() {
                    outcome.tmp_errors.push(format!(
                        "could not verify open files for tmp dirs: {error:#}, left in place"
                    ));
                }
                if !claude_scratch_targets.is_empty() {
                    outcome.claude_scratch_errors.push(format!(
                        "could not verify open files for scratch dirs: {error:#}, left in place"
                    ));
                }
            }
        }
    }
    outcome
}

/// temp build dirs: xcode derived data, generated apps, and pods caches agents
/// leave in `/private/tmp` (127G seen on one machine). a dir is attributable
/// to a session only when its name carries the session id as a whole
/// `-`-separated field (`perf-bundle-independent-p47861`) — descriptive names
/// (`demo-app-uniswap-profile`) identify a task, never an owner, so the sweep
/// reports those and only ever removes token-attributed ones.
pub const TMP_SCAN_DIR: &str = "/private/tmp";

pub fn tmp_scan_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("TM_TMP_DIR") {
        PathBuf::from(override_dir)
    } else {
        PathBuf::from(TMP_SCAN_DIR)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmpDirView {
    pub name: String,
    pub token_owner: Option<String>,
}

/// build-dir shapes: derived data, generated trees and apps, pods caches.
/// anything else (`claude-501`, `cc-socks`, screenshots, temporary homes) is never a removal
/// candidate no matter who owns it.
pub fn tmp_shape_match(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("derived")
        || lower.contains("generated")
        || lower.contains("pods")
        || lower.ends_with(".app")
}

/// classify only bounded trees containing compiled binary artifacts. names
/// narrow the scan; unreadable, linked, mixed or unknown content stays put.
pub fn is_disposable_tmp_candidate(path: &Path, name: &str) -> bool {
    if !tmp_shape_match(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("claude-")
        || lower.contains("home")
        || lower.contains("user")
        || lower.contains("profile")
    {
        return false;
    }

    let mut pending = vec![path.to_path_buf()];
    let mut visited = 0;
    let mut artifacts = 0;
    while let Some(candidate) = pending.pop() {
        visited += 1;
        if visited > 256 {
            return false;
        }
        let Ok(metadata) = fs::symlink_metadata(&candidate) else {
            return false;
        };
        if metadata.is_dir() {
            let Ok(entries) = fs::read_dir(&candidate) else {
                return false;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    return false;
                };
                if visited + pending.len() >= 256 {
                    return false;
                }
                pending.push(entry.path());
            }
        } else if metadata.is_file() {
            let mut header = [0; 8];
            let Ok(mut file) = fs::File::open(&candidate) else {
                return false;
            };
            if file.read_exact(&mut header).is_err() {
                return false;
            }
            let magic = u32::from_be_bytes(header[..4].try_into().unwrap());
            if header != *b"!<arch>\n"
                && !matches!(
                    magic,
                    0x7f454c46
                        | 0xfeedface
                        | 0xfeedfacf
                        | 0xcefaedfe
                        | 0xcffaedfe
                        | 0xcafebabe
                        | 0xbebafeca
                )
            {
                return false;
            }
            artifacts += 1;
        } else {
            return false;
        }
    }
    artifacts > 0
}

/// the session id carried as a whole `-`-separated name field, if exactly one
/// field parses as a compact session id. dates (`0922`), hashes, and bare
/// numbers never match; two different id-like fields mean ambiguous (none).
pub fn tmp_token_owner(name: &str) -> Option<String> {
    let mut found: Option<&str> = None;
    for field in name.split('-') {
        if !is_compact_session_token(field) {
            continue;
        }
        match found {
            None => found = Some(field),
            Some(prior) if prior == field => {}
            Some(_) => return None,
        }
    }
    found.map(str::to_string)
}

fn is_compact_session_token(field: &str) -> bool {
    let letters = field.bytes().take_while(u8::is_ascii_lowercase).count();
    let digits = &field[letters.min(field.len())..];
    (1..=3).contains(&letters)
        && (3..=6).contains(&digits.len())
        && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// temp build dirs the ending session created: its token, a build shape. the
/// caller re-checks open files at removal time — a build mid-flight keeps its
/// dir even when the session ends first.
pub fn finish_tmp_targets(dirs: &[TmpDirView], session_id: &str) -> Vec<String> {
    finish_tmp_targets_with_root(dirs, session_id, &tmp_scan_dir())
}

fn finish_tmp_targets_with_root(
    dirs: &[TmpDirView],
    session_id: &str,
    tmp_root: &Path,
) -> Vec<String> {
    dirs.iter()
        .filter(|dir| {
            dir.token_owner.as_deref() == Some(session_id)
                && is_disposable_tmp_candidate(&tmp_root.join(&dir.name), &dir.name)
        })
        .map(|dir| dir.name.clone())
        .collect()
}

/// sweep removals: shaped, token-attributed, owner dead, untouched past the
/// window. live owners and unattributed dirs are report-only — a between-steps
/// build has no open files but is still somebody's.
/// every immediate child dir of `/private/tmp` with its mtime and token, but
/// no sizes — the cheap scan for finish/stop/exit, which never needs a size.
/// symlinks are skipped, never followed.
pub fn list_tmp_build_candidates() -> Vec<TmpDirView> {
    let Ok(entries) = std::fs::read_dir(tmp_scan_dir()) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            if !file_type.is_dir() || file_type.is_symlink() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let token_owner = tmp_token_owner(&name);
            Some(TmpDirView { name, token_owner })
        })
        .collect()
}

/// end a timed-out child that leads its own process group: TERM first so git
/// removes the `index.lock` or ref lock it holds (it cleans up only from its
/// signal handler, which SIGKILL never runs), reap the leader within a short
/// grace, then KILL whatever the group still holds (an ssh transport, a filter).
/// the leader is reaped through its handle: a group whose only member is an
/// unreaped zombie still answers a liveness probe on macOS.
pub(crate) fn end_owned_group(child: &mut std::process::Child) {
    end_owned_group_within(child, Duration::from_secs(2));
}

/// [`end_owned_group`] with the TERM grace chosen by a caller that has its own
/// deadline to keep: a zero grace sends TERM and KILL back to back.
pub(crate) fn end_owned_group_within(child: &mut std::process::Child, grace: Duration) {
    let pgid = -(child.id() as i32);
    // safety: signalling the group this process created for the child.
    unsafe {
        libc::kill(pgid, libc::SIGTERM);
    }
    let start = std::time::Instant::now();
    while matches!(child.try_wait(), Ok(None)) && start.elapsed() < grace {
        std::thread::sleep(Duration::from_millis(20));
    }
    unsafe {
        libc::kill(pgid, libc::SIGKILL);
    }
    let _ = child.kill();
    // a process stuck in uninterruptible io on a stalled volume ignores KILL
    // until the io returns; an unbounded wait would hold the caller past its
    // own deadline, so give up on reaping after a few seconds.
    let reap = std::time::Instant::now();
    while matches!(child.try_wait(), Ok(None)) && reap.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Kill-deadline watchdog for leaf subprocesses (local git).
///
/// A wedged disk stalls even local git forever (stowe-64, 2026-10-14: a lane
/// `git` on a stalled /Volumes/Studio-Ext never returned), and polling
/// `try_wait` adds ~20ms per call to hot paths that spawn thousands of gits.
/// Instead each spawn arms a deadline here and then blocks in `wait` /
/// `wait_with_output` (no overhead on the fast path); one shared watchdog
/// thread terms armed groups past their deadline, then kills what still holds
/// on after the grace below. TERM first so git removes the ref locks and tmp
/// objects SIGKILL would strand; the kill still lands on a wedged child that
/// never runs a handler.
///
/// the child leads its own process group (see [`spawn_with_kill_deadline`]) and
/// the watchdog kills the whole group: a hook or helper that outlives git and
/// keeps its captured pipes open would otherwise hold the waiter past the
/// deadline, and only descendants of this child share its group.
///
/// Entries disarm on drop; a child that exits and releases its pipes is removed
/// before the watchdog can observe it, so kills only land on groups somebody
/// still waits on.
pub(crate) struct KillDeadline {
    pid: u32,
    fired: Arc<AtomicBool>,
}

/// Armed kill deadlines by pid: the instant the watchdog terminates the
/// group, the flag the waiter reads to tell its own kill from a natural exit,
/// and the instant SIGKILL follows once SIGTERM was delivered.
type KillDeadlines = HashMap<u32, (Instant, Arc<AtomicBool>, Option<Instant>)>;

/// how long a terminated group may clean up before SIGKILL. git removes its
/// ref locks and tmp objects on SIGTERM; SIGKILL strands them.
const TERM_GRACE: Duration = Duration::from_secs(2);

static KILL_DEADLINES: OnceLock<Mutex<KillDeadlines>> = OnceLock::new();
static KILL_WATCHDOG: OnceLock<()> = OnceLock::new();

pub(crate) struct CapturedCommandOutput {
    pub(crate) output: std::process::Output,
    pub(crate) timed_out: bool,
}

/// run `cmd` (inheriting the process environment plus any overrides on `cmd`)
/// as the leader of its own process group, writing `stdin_bytes` and capturing
/// stdout/stderr under a kill deadline. on macOS this uses `posix_spawn` with
/// `POSIX_SPAWN_SETPGROUP` and `addchdir_np` so the daemon never calls `fork()`
/// and triggers `_xzm_foreach_lock` across every malloc zone.
pub(crate) fn run_captured_with_kill_deadline(
    cmd: &mut Command,
    stdin_bytes: &[u8],
    timeout: Duration,
) -> std::io::Result<CapturedCommandOutput> {
    #[cfg(target_os = "macos")]
    {
        if let Some(result) = try_run_captured_posix_spawn(cmd, stdin_bytes, timeout) {
            return result;
        }
    }
    run_captured_fallback(cmd, stdin_bytes, timeout)
}

fn run_captured_fallback(
    cmd: &mut Command,
    stdin_bytes: &[u8],
    timeout: Duration,
) -> std::io::Result<CapturedCommandOutput> {
    use std::process::Stdio;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, deadline) = spawn_with_kill_deadline(cmd, timeout)?;
    let mut stdin = child
        .stdin
        .take()
        .expect("captured command stdin was piped");
    let payload = stdin_bytes.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&payload));
    let output = child.wait_with_output();
    let _ = writer.join();
    let timed_out = deadline.disarm();
    Ok(CapturedCommandOutput {
        output: output?,
        timed_out,
    })
}

#[cfg(target_os = "macos")]
fn try_run_captured_posix_spawn(
    cmd: &Command,
    stdin_bytes: &[u8],
    timeout: Duration,
) -> Option<std::io::Result<CapturedCommandOutput>> {
    use std::collections::BTreeMap;
    use std::ffi::{CString, OsStr, OsString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;

    unsafe extern "C" {
        fn posix_spawn_file_actions_addchdir_np(
            file_actions: *mut libc::posix_spawn_file_actions_t,
            path: *const libc::c_char,
        ) -> libc::c_int;
    }

    struct AttrGuard(libc::posix_spawnattr_t);
    impl Drop for AttrGuard {
        fn drop(&mut self) {
            unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        }
    }

    struct ActionsGuard(libc::posix_spawn_file_actions_t);
    impl Drop for ActionsGuard {
        fn drop(&mut self) {
            unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        }
    }

    fn pipe_cloexec() -> std::io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // safety: pipe returned two fresh owned descriptors.
        let read_end = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_end = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [read_end.as_raw_fd(), write_end.as_raw_fd()] {
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok((read_end, write_end))
    }

    fn set_nonblocking(fd: libc::c_int) -> std::io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn resolve_in_path(program: &OsStr, path_env: Option<&OsStr>) -> Option<PathBuf> {
        if program.as_bytes().contains(&b'/') {
            return None;
        }
        let path_env = path_env?;
        for dir in std::env::split_paths(path_env) {
            let candidate = if dir.as_os_str().is_empty() {
                PathBuf::from(program)
            } else {
                dir.join(program)
            };
            if let Ok(meta) = fs::metadata(&candidate)
                && meta.is_file()
                && (meta.permissions().mode() & 0o111) != 0
            {
                return Some(candidate);
            }
        }
        None
    }

    let (stdin_read, stdin_write) = match pipe_cloexec() {
        Ok(pair) => pair,
        Err(err) => return Some(Err(err)),
    };
    let (stdout_read, stdout_write) = match pipe_cloexec() {
        Ok(pair) => pair,
        Err(err) => return Some(Err(err)),
    };
    let (stderr_read, stderr_write) = match pipe_cloexec() {
        Ok(pair) => pair,
        Err(err) => return Some(Err(err)),
    };
    // dup2 targets 0/1/2 directly; if stdio was closed before spawn, let Command handle it.
    if [
        stdin_read.as_raw_fd(),
        stdout_write.as_raw_fd(),
        stderr_write.as_raw_fd(),
    ]
    .into_iter()
    .any(|fd| fd < 3)
    {
        return None;
    }

    let mut env_map: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (key, value) in cmd.get_envs() {
        match value {
            Some(val) => {
                env_map.insert(key.to_os_string(), val.to_os_string());
            }
            None => {
                env_map.remove(key);
            }
        }
    }

    let resolved = resolve_in_path(
        cmd.get_program(),
        env_map.get(OsStr::new("PATH")).map(OsString::as_os_str),
    );
    let exec_program = resolved
        .as_deref()
        .map(Path::as_os_str)
        .unwrap_or_else(|| cmd.get_program());
    let exec_cstr = match CString::new(exec_program.as_bytes()) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let mut arg_cstrs = Vec::with_capacity(cmd.get_args().len() + 1);
    arg_cstrs.push(match CString::new(cmd.get_program().as_bytes()) {
        Ok(s) => s,
        Err(_) => return None,
    });
    for arg in cmd.get_args() {
        arg_cstrs.push(match CString::new(arg.as_bytes()) {
            Ok(s) => s,
            Err(_) => return None,
        });
    }
    let mut argv: Vec<*mut libc::c_char> = arg_cstrs
        .iter()
        .map(|s| s.as_ptr() as *mut libc::c_char)
        .collect();
    argv.push(std::ptr::null_mut());

    let mut env_cstrs = Vec::with_capacity(env_map.len());
    for (key, value) in &env_map {
        let mut entry = Vec::with_capacity(key.len() + 1 + value.len());
        entry.extend_from_slice(key.as_bytes());
        entry.push(b'=');
        entry.extend_from_slice(value.as_bytes());
        env_cstrs.push(match CString::new(entry) {
            Ok(s) => s,
            Err(_) => return None,
        });
    }
    let mut envp: Vec<*mut libc::c_char> = env_cstrs
        .iter()
        .map(|s| s.as_ptr() as *mut libc::c_char)
        .collect();
    envp.push(std::ptr::null_mut());

    let cwd_cstr = match cmd.get_current_dir() {
        Some(dir) => match CString::new(dir.as_os_str().as_bytes()) {
            Ok(s) => Some(s),
            Err(_) => return None,
        },
        None => None,
    };

    let mut attr_raw: libc::posix_spawnattr_t = std::ptr::null_mut();
    let rc = unsafe { libc::posix_spawnattr_init(&mut attr_raw) };
    if rc != 0 {
        return Some(Err(std::io::Error::from_raw_os_error(rc)));
    }
    let mut attr = AttrGuard(attr_raw);

    let flags = (libc::POSIX_SPAWN_SETPGROUP
        | libc::POSIX_SPAWN_CLOEXEC_DEFAULT
        | libc::POSIX_SPAWN_SETSIGDEF) as libc::c_short;
    let rc = unsafe { libc::posix_spawnattr_setflags(&mut attr.0, flags) };
    if rc != 0 {
        return Some(Err(std::io::Error::from_raw_os_error(rc)));
    }
    let rc = unsafe { libc::posix_spawnattr_setpgroup(&mut attr.0, 0) };
    if rc != 0 {
        return Some(Err(std::io::Error::from_raw_os_error(rc)));
    }
    let mut sigdef = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    unsafe {
        libc::sigemptyset(sigdef.as_mut_ptr());
        libc::sigaddset(sigdef.as_mut_ptr(), libc::SIGPIPE);
    }
    let sigdef = unsafe { sigdef.assume_init() };
    let rc = unsafe { libc::posix_spawnattr_setsigdefault(&mut attr.0, &sigdef) };
    if rc != 0 {
        return Some(Err(std::io::Error::from_raw_os_error(rc)));
    }

    let mut actions_raw: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
    let rc = unsafe { libc::posix_spawn_file_actions_init(&mut actions_raw) };
    if rc != 0 {
        return Some(Err(std::io::Error::from_raw_os_error(rc)));
    }
    let mut actions = ActionsGuard(actions_raw);

    for (src, dst) in [
        (stdin_read.as_raw_fd(), libc::STDIN_FILENO),
        (stdout_write.as_raw_fd(), libc::STDOUT_FILENO),
        (stderr_write.as_raw_fd(), libc::STDERR_FILENO),
    ] {
        let rc = unsafe { libc::posix_spawn_file_actions_adddup2(&mut actions.0, src, dst) };
        if rc != 0 {
            return Some(Err(std::io::Error::from_raw_os_error(rc)));
        }
    }
    if let Some(dir) = &cwd_cstr {
        let rc = unsafe { posix_spawn_file_actions_addchdir_np(&mut actions.0, dir.as_ptr()) };
        if rc != 0 {
            return Some(Err(std::io::Error::from_raw_os_error(rc)));
        }
    }

    let mut pid: libc::pid_t = 0;
    let spawn_rc = unsafe {
        if exec_program.as_bytes().contains(&b'/') {
            libc::posix_spawn(
                &mut pid,
                exec_cstr.as_ptr(),
                &actions.0,
                &attr.0,
                argv.as_ptr(),
                envp.as_ptr(),
            )
        } else {
            libc::posix_spawnp(
                &mut pid,
                exec_cstr.as_ptr(),
                &actions.0,
                &attr.0,
                argv.as_ptr(),
                envp.as_ptr(),
            )
        }
    };
    drop(actions);
    drop(attr);
    if spawn_rc != 0 {
        return Some(Err(std::io::Error::from_raw_os_error(spawn_rc)));
    }

    // close child pipe ends in the parent before polling so EOF arrives on exit.
    drop(stdin_read);
    drop(stdout_write);
    drop(stderr_write);

    let deadline = arm_kill_deadline(pid as u32, timeout);

    let mut stdin_fd = if stdin_bytes.is_empty() {
        drop(stdin_write);
        None
    } else {
        if let Err(err) = set_nonblocking(stdin_write.as_raw_fd()) {
            let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
            let mut status = 0;
            while unsafe { libc::waitpid(pid, &mut status, 0) } < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
            let _ = deadline.disarm();
            return Some(Err(err));
        }
        Some(stdin_write)
    };
    let mut stdout_fd = Some(stdout_read);
    let mut stderr_fd = Some(stderr_read);
    let nonblock_result = set_nonblocking(stdout_fd.as_ref().unwrap().as_raw_fd())
        .and_then(|()| set_nonblocking(stderr_fd.as_ref().unwrap().as_raw_fd()));
    if let Err(err) = nonblock_result {
        drop(stdin_fd);
        drop(stdout_fd);
        drop(stderr_fd);
        let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
        let mut status = 0;
        while unsafe { libc::waitpid(pid, &mut status, 0) } < 0
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {}
        let _ = deadline.disarm();
        return Some(Err(err));
    }

    let mut stdin_written = 0usize;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut buf = [0u8; 8192];

    while stdin_fd.is_some() || stdout_fd.is_some() || stderr_fd.is_some() {
        let mut fds = [libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        }; 3];
        let mut count = 0usize;
        let stdin_slot = stdin_fd.as_ref().map(|fd| {
            let idx = count;
            fds[idx] = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            count += 1;
            idx
        });
        let stdout_slot = stdout_fd.as_ref().map(|fd| {
            let idx = count;
            fds[idx] = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            count += 1;
            idx
        });
        let stderr_slot = stderr_fd.as_ref().map(|fd| {
            let idx = count;
            fds[idx] = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            count += 1;
            idx
        });

        let ready = unsafe { libc::poll(fds.as_mut_ptr(), count as libc::nfds_t, -1) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            drop(stdin_fd);
            drop(stdout_fd);
            drop(stderr_fd);
            let mut status = 0;
            while unsafe { libc::waitpid(pid, &mut status, 0) } < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
            let _ = deadline.disarm();
            return Some(Err(err));
        }

        if let Some(idx) = stdin_slot
            && fds[idx].revents != 0
        {
            if (fds[idx].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                stdin_fd = None;
            } else if let Some(fd) = stdin_fd.as_ref() {
                let remaining = &stdin_bytes[stdin_written..];
                let n = unsafe {
                    libc::write(
                        fd.as_raw_fd(),
                        remaining.as_ptr() as *const libc::c_void,
                        remaining.len(),
                    )
                };
                if n > 0 {
                    stdin_written += n as usize;
                    if stdin_written >= stdin_bytes.len() {
                        stdin_fd = None;
                    }
                } else if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() != std::io::ErrorKind::WouldBlock
                        && err.kind() != std::io::ErrorKind::Interrupted
                    {
                        stdin_fd = None;
                    }
                }
            }
        }

        for (slot, holder, out) in [
            (stdout_slot, &mut stdout_fd, &mut stdout),
            (stderr_slot, &mut stderr_fd, &mut stderr),
        ] {
            let Some(idx) = slot else { continue };
            if fds[idx].revents == 0 {
                continue;
            }
            while let Some(raw_fd) = holder.as_ref().map(AsRawFd::as_raw_fd) {
                let n =
                    unsafe { libc::read(raw_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n > 0 {
                    out.extend_from_slice(&buf[..n as usize]);
                } else if n == 0 {
                    *holder = None;
                    break;
                } else {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::WouldBlock {
                        break;
                    }
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    *holder = None;
                    break;
                }
            }
        }
    }

    let mut status: libc::c_int = 0;
    loop {
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc >= 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            let _ = deadline.disarm();
            return Some(Err(err));
        }
    }
    let timed_out = deadline.disarm();
    Some(Ok(CapturedCommandOutput {
        output: std::process::Output {
            status: std::process::ExitStatus::from_raw(status),
            stdout,
            stderr,
        },
        timed_out,
    }))
}

/// spawn `cmd` as the leader of its own process group with a kill deadline
/// armed on that group.
pub(crate) fn spawn_with_kill_deadline(
    cmd: &mut Command,
    timeout: Duration,
) -> std::io::Result<(std::process::Child, KillDeadline)> {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
    let child = cmd.spawn()?;
    let deadline = arm_kill_deadline(child.id(), timeout);
    Ok((child, deadline))
}

fn arm_kill_deadline(pid: u32, timeout: Duration) -> KillDeadline {
    KILL_WATCHDOG.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("tm-kill-watchdog".to_string())
            .spawn(watch_kill_deadlines);
    });
    let fired = Arc::new(AtomicBool::new(false));
    KILL_DEADLINES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(pid, (Instant::now() + timeout, Arc::clone(&fired), None));
    KillDeadline { pid, fired }
}

impl KillDeadline {
    /// disarm; true when the deadline expired while somebody still waited on
    /// the group, whatever the leader's own exit status: a leader that exited
    /// cleanly but left a descendant holding the pipes still overran.
    pub(crate) fn disarm(&self) -> bool {
        if let Some(deadlines) = KILL_DEADLINES.get() {
            deadlines
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&self.pid);
        }
        self.fired.load(Ordering::SeqCst)
    }
}

impl Drop for KillDeadline {
    fn drop(&mut self) {
        if let Some(deadlines) = KILL_DEADLINES.get()
            && let Ok(mut deadlines) = deadlines.lock()
        {
            deadlines.remove(&self.pid);
        }
    }
}

fn watch_kill_deadlines() {
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let mut deadlines = KILL_DEADLINES
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        deadlines.retain(|pid, (deadline, fired, kill_at)| {
            if now < *deadline {
                return true;
            }
            // safety: signalling the group of a pid somebody armed and still
            // waits on; a reaped leader is disarmed before reuse, and ESRCH
            // (empty group) self-cleans.
            let signal = if kill_at.is_some_and(|at| now >= at) {
                libc::SIGKILL
            } else {
                libc::SIGTERM
            };
            let delivered = unsafe { libc::kill(-(*pid as i32), signal) } == 0;
            fired.store(true, Ordering::SeqCst);
            if signal == libc::SIGTERM && kill_at.is_none() {
                *kill_at = Some(now + TERM_GRACE);
            }
            // a delivered signal stays armed until its waiter disarms: the
            // waiter wakes on the death and reports the timeout itself, and
            // a group ignoring SIGTERM gets SIGKILL after the grace.
            delivered
        });
    }
}

pub(crate) fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> anyhow::Result<std::process::Output> {
    use std::os::unix::process::CommandExt;
    // each bounded command owns its group so a timeout also closes inherited pipes.
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let start = std::time::Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) if stdout_handle.is_finished() && stderr_handle.is_finished() => {
                break Ok(status);
            }
            Err(error) => break Err(anyhow::Error::from(error)),
            _ if start.elapsed() >= timeout => {
                break Err(anyhow::anyhow!("command timed out after {:?}", timeout));
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    if result.is_err() {
        // the group also owns any child still holding a captured pipe.
        end_owned_group(&mut child);
    }
    if matches!(child.try_wait(), Ok(None)) {
        // the child outlived KILL, so its pipes may stay open; leave the reader threads detached.
        return Err(anyhow::anyhow!(
            "command timed out after {:?} and could not be stopped",
            timeout
        ));
    }
    let status = result?;
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// A snapshot of open file paths on the system, obtained from a single `lsof` invocation.
#[derive(Debug, Clone)]
pub struct OpenFilesSnapshot {
    paths: Vec<PathBuf>,
}

impl OpenFilesSnapshot {
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

    pub fn capture() -> anyhow::Result<Self> {
        let uid = unsafe { libc::getuid() };
        Self::capture_for_uid_with_timeout(uid, Self::DEFAULT_TIMEOUT)
    }

    pub fn capture_for_uid_with_timeout(uid: u32, timeout: Duration) -> anyhow::Result<Self> {
        let mut cmd = Command::new("lsof");
        cmd.args(["-nP", "-w", "-u", &uid.to_string(), "+c0", "-F", "n"]);
        cmd.current_dir("/");
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let output = run_command_with_timeout(cmd, timeout)?;
        // lsof exits 0 when matches found, 1 when no matching processes/files found.
        if !matches!(output.status.code(), Some(0 | 1)) || !output.stderr.is_empty() {
            anyhow::bail!(
                "lsof failed with status {:?}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        Ok(Self::from_output(&output.stdout))
    }

    pub fn from_output(stdout: &[u8]) -> Self {
        use std::os::unix::ffi::OsStrExt;

        let mut paths = Vec::new();
        for line in stdout.split(|&b| b == b'\n') {
            let line = if line.ends_with(b"\r") {
                &line[..line.len() - 1]
            } else {
                line
            };
            if line.len() < 2 || line[0] != b'n' {
                continue;
            }
            let raw_path = &line[1..];
            // Only consider absolute filesystem paths
            if !raw_path.starts_with(b"/") {
                continue;
            }

            let os_str = std::ffi::OsStr::from_bytes(raw_path);
            let path = PathBuf::from(os_str);

            if let Ok(rel) = path.strip_prefix("/private/tmp") {
                paths.push(Path::new("/tmp").join(rel));
            } else if let Ok(rel) = path.strip_prefix("/tmp") {
                paths.push(Path::new("/private/tmp").join(rel));
            }
            if let Ok(rel) = path.strip_prefix("/private/var") {
                paths.push(Path::new("/var").join(rel));
            } else if let Ok(rel) = path.strip_prefix("/var") {
                paths.push(Path::new("/private/var").join(rel));
            }

            paths.push(path);
        }

        paths.sort();
        paths.dedup();

        Self { paths }
    }

    pub fn has_open_files_under(&self, dir: &Path) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if self.has_prefix(&canonical) {
            return true;
        }
        if dir != canonical && self.has_prefix(dir) {
            return true;
        }
        false
    }

    fn has_prefix(&self, target: &Path) -> bool {
        match self.paths.binary_search_by(|p| p.as_path().cmp(target)) {
            Ok(_) => true,
            Err(idx) => {
                if idx < self.paths.len() {
                    self.paths[idx].starts_with(target)
                } else {
                    false
                }
            }
        }
    }
}

/// whether any process holds a file open under `name`, checked against a snapshot.
pub fn tmp_dir_has_open_files_with_snapshot(name: &str, snapshot: &OpenFilesSnapshot) -> bool {
    if name.contains('/') || name.contains('\0') {
        return true;
    }
    snapshot.has_open_files_under(&tmp_scan_dir().join(name))
}

/// remove one attributed temp build dir. refuses anything but a real dir
/// still under `/private/tmp` after canonicalization.
pub fn remove_tmp_dir(name: &str) -> anyhow::Result<()> {
    if name.contains('/') || name.contains('\0') {
        anyhow::bail!("refusing to remove non-bare tmp name");
    }
    let root = std::fs::canonicalize(tmp_scan_dir())?;
    let target = std::fs::canonicalize(tmp_scan_dir().join(name))
        .map_err(|error| anyhow::anyhow!("cannot remove /tmp/{name}: {error}"))?;
    if !target.starts_with(&root) || !target.is_dir() {
        anyhow::bail!("refusing to remove /tmp/{name}: not a dir under /private/tmp");
    }
    if std::fs::symlink_metadata(tmp_scan_dir().join(name))
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(true)
    {
        anyhow::bail!("refusing to remove /tmp/{name}: symlink or unreadable");
    }
    if !is_disposable_tmp_candidate(&target, name) {
        anyhow::bail!("refusing to remove /tmp/{name}: content is not classified build output");
    }
    std::fs::remove_dir_all(&target)
        .map_err(|error| anyhow::anyhow!("cannot remove /tmp/{name}: {error}"))?;
    Ok(())
}

pub fn format_size_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn dir_size_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    total += dir_size_bytes(&path);
                } else if meta.is_file() {
                    total += meta.len();
                }
            }
        }
    }
    total
}

pub fn find_claude_scratch_dirs_for_uuid(tmp_root: &Path, uuid: &str) -> Vec<PathBuf> {
    if !crate::session::is_uuid(uuid)
        || std::fs::symlink_metadata(tmp_root).is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return Vec::new();
    }
    let claude_root = tmp_root.join(format!("claude-{}", unsafe { libc::getuid() }));
    find_claude_scratch_dirs_in_root(&claude_root, uuid)
}

pub fn find_claude_scratch_dirs_in_root(claude_root: &Path, uuid: &str) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    if !claude_root.is_dir()
        || std::fs::symlink_metadata(claude_root).is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return matches;
    }
    let Ok(canonical_root) = std::fs::canonicalize(claude_root) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(claude_root) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        // never follow symlinks
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let project_dir = entry.path();
        let target = project_dir.join(uuid);
        let Ok(target_meta) = std::fs::symlink_metadata(&target) else {
            continue;
        };
        if target_meta.file_type().is_symlink() || !target_meta.is_dir() {
            continue;
        }
        let Ok(canonical_target) = std::fs::canonicalize(&target) else {
            continue;
        };
        if !canonical_target.starts_with(&canonical_root) {
            continue;
        }
        matches.push(target);
    }
    matches
}

pub fn finish_claude_scratch_targets(
    record: &crate::session::SessionRecord,
    live_ids: &HashSet<String>,
) -> Vec<PathBuf> {
    finish_claude_scratch_targets_with_root(record, live_ids, &tmp_scan_dir())
}

pub fn finish_claude_scratch_targets_with_root(
    record: &crate::session::SessionRecord,
    live_ids: &HashSet<String>,
    tmp_root: &Path,
) -> Vec<PathBuf> {
    if record.harness != crate::harness::Harness::Claude {
        return Vec::new();
    }
    let mut uuids = crate::session::session_claude_uuids(record);
    if uuids.is_empty() {
        return Vec::new();
    }
    // A resumed conversation can be shared with a second live wrapper. Read
    // each live record once rather than once per UUID or scratch directory.
    for live_id in live_ids {
        if live_id != &record.id
            && let Ok(other) = crate::session::load_record(live_id)
            && other.harness == crate::harness::Harness::Claude
        {
            for uuid in crate::session::session_claude_uuids(&other) {
                uuids.remove(&uuid);
            }
        }
    }
    uuids
        .iter()
        .flat_map(|uuid| find_claude_scratch_dirs_for_uuid(tmp_root, uuid))
        .collect()
}

pub fn remove_claude_scratch_dir_with_snapshot(
    path: &Path,
    snapshot: &OpenFilesSnapshot,
) -> anyhow::Result<()> {
    remove_claude_scratch_dir_with_snapshot_and_root(path, &tmp_scan_dir(), snapshot)
}

pub fn remove_claude_scratch_dir_with_snapshot_and_root(
    path: &Path,
    tmp_root: &Path,
    snapshot: &OpenFilesSnapshot,
) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(tmp_root)?
        .file_type()
        .is_symlink()
    {
        anyhow::bail!("refusing symlink tmp root {}", tmp_root.display());
    }
    let claude_root = tmp_root.join(format!("claude-{}", unsafe { libc::getuid() }));
    if std::fs::symlink_metadata(&claude_root)?
        .file_type()
        .is_symlink()
    {
        anyhow::bail!("refusing symlink claude root {}", claude_root.display());
    }
    let relative = path
        .strip_prefix(&claude_root)
        .map_err(|_| anyhow::anyhow!("refusing path outside claude root {}", path.display()))?;
    // Validate the lexical path before canonicalization: `project/../uuid`
    // and a symlinked project can otherwise resolve to a safe-looking target.
    let components: Vec<_> = relative.components().collect();
    if components.len() != 2
        || !components
            .iter()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
        || !crate::session::is_uuid(&components[1].as_os_str().to_string_lossy())
    {
        anyhow::bail!("refusing non-project/uuid path {}", path.display());
    }
    let project = &claude_root.join(components[0].as_os_str());
    if std::fs::symlink_metadata(project)?.file_type().is_symlink() {
        anyhow::bail!("refusing symlink project {}", project.display());
    }
    let canonical_root = std::fs::canonicalize(&claude_root).map_err(|e| {
        anyhow::anyhow!(
            "cannot canonicalize claude root {}: {e}",
            claude_root.display()
        )
    })?;

    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| anyhow::anyhow!("cannot read metadata for {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        anyhow::bail!("refusing to remove symlink {}", path.display());
    }
    if !meta.is_dir() {
        anyhow::bail!("refusing to remove non-directory {}", path.display());
    }

    let canonical_target = std::fs::canonicalize(path)
        .map_err(|e| anyhow::anyhow!("cannot canonicalize {}: {e}", path.display()))?;
    if !canonical_target.starts_with(&canonical_root) {
        anyhow::bail!(
            "refusing to remove {}: outside claude root {}",
            canonical_target.display(),
            canonical_root.display()
        );
    }

    // target must be exactly claude_root/<project-slug>/<uuid>
    let relative = canonical_target
        .strip_prefix(&canonical_root)
        .map_err(|e| anyhow::anyhow!("strip prefix error: {e}"))?;
    let canonical_components: Vec<_> = relative.components().collect();
    if canonical_components.len() != 2 {
        anyhow::bail!(
            "refusing to remove {}: path must be exactly <project>/<uuid> under claude root",
            path.display()
        );
    }
    let uuid_str = canonical_components[1].as_os_str().to_string_lossy();
    if !crate::session::is_uuid(&uuid_str) {
        anyhow::bail!(
            "refusing to remove {}: leaf name is not a uuid",
            path.display()
        );
    }

    // Recheck at the deletion boundary using the snapshot.
    if snapshot.has_open_files_under(path) {
        anyhow::bail!("refusing to remove {}: open files", path.display());
    }

    // a scratch dir that holds a linked git worktree is a work tree a
    // successor can adopt after the owning session ends. an open-file
    // snapshot cannot see a git command that starts after it, so the
    // removal would delete tracked files out from under that command.
    if let Some(worktree) = linked_worktree_under(&canonical_target) {
        record_claude_scratch_event("claude_scratch_kept", path, Some(&worktree), None);
        anyhow::bail!(
            "refusing to remove {}: holds linked git worktree {}",
            path.display(),
            worktree.display()
        );
    }

    // the removal is recorded before it starts: a partial delete leaves no
    // other trace of who emptied the tree.
    record_claude_scratch_event("claude_scratch_removing", path, None, None);
    let removed = std::fs::remove_dir_all(&canonical_target);
    if let Err(error) = &removed {
        record_claude_scratch_event(
            "claude_scratch_remove_failed",
            path,
            None,
            Some(&error.to_string()),
        );
    }
    removed.map_err(|e| anyhow::anyhow!("failed to remove {}: {e}", path.display()))?;

    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent);
    }

    Ok(())
}

fn record_claude_scratch_event(
    event: &str,
    path: &Path,
    worktree: Option<&Path>,
    error: Option<&str>,
) {
    crate::process_hygiene::append_log(serde_json::json!({
        "ts_ms": crate::events::now_ms(),
        "event": event,
        "path": path,
        "worktree": worktree,
        "pid": std::process::id(),
        "error": error,
    }));
}

/// how deep under a scratch dir a worktree checkout is looked for:
/// `<uuid>/scratchpad/wt/<name>/.git` is four levels, with one to spare.
const SCRATCH_WORKTREE_SCAN_DEPTH: usize = 5;

/// the first linked git worktree checkout under `dir`: a `.git` file whose
/// `gitdir:` pointer names an existing `worktrees/<name>` admin directory.
/// dependency and git directories are skipped, they never hold a checkout
/// root a session made.
fn linked_worktree_under(dir: &Path) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: usize) -> Option<PathBuf> {
        let mut subdirs = Vec::new();
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if name == ".git" && kind.is_file() {
                if let Ok(pointer) = std::fs::read_to_string(entry.path())
                    && let Some(admin) = pointer.strip_prefix("gitdir:").map(str::trim)
                    && admin.contains("/worktrees/")
                    // git resolves a relative pointer against the checkout, not the cwd.
                    && dir.join(admin).is_dir()
                {
                    return Some(dir.to_path_buf());
                }
            } else if kind.is_dir() && name != "node_modules" && name != ".git" {
                subdirs.push(entry.path());
            }
        }
        if depth == 0 {
            return None;
        }
        subdirs.iter().find_map(|subdir| walk(subdir, depth - 1))
    }
    walk(dir, SCRATCH_WORKTREE_SCAN_DEPTH)
}

/// whether the session owns a process holding a listening TCP socket — a dev
/// server, tunnel, or hosted preview that must keep its session alive. pids in
/// `exclude` (the agent leader, the wrapper) never count. unreadable answers
/// count as yes: the backstop may only fire on proven-idle.
pub fn session_owns_listening_service(session_id: &str, exclude: &[u32]) -> bool {
    let mut cmd = Command::new("lsof");
    cmd.args(["-nP", "-iTCP", "-sTCP:LISTEN", "-t"]);
    cmd.current_dir("/");
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    let Ok(output) = run_command_with_timeout(cmd, Duration::from_secs(4)) else {
        return true;
    };
    if !output.status.success() {
        return true;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .any(|pid| {
            !exclude.contains(&pid)
                && crate::process_env::process_is_owned_by_session(pid, session_id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(udid: &str, session: &str) -> SimClaim {
        SimClaim {
            udid: udid.to_ascii_uppercase(),
            name: "iPhone".to_string(),
            session: session.to_string(),
            claimed_at: 0,
        }
    }

    fn sim(udid: &str, name: &str, boot_ms: Option<u64>) -> SimView {
        SimView {
            udid: udid.to_string(),
            name: name.to_string(),
            boot_ms,
        }
    }

    fn live(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_rechecks_claims_and_socket_before_running_simctl() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        let (mut env, home) = crate::test_env::EnvGuard::temp_state_home();
        let claims_path = home.path().join("claims.tsv");
        let marker = home.path().join("shutdown-marker");
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let xcrun = bin.join("xcrun");
        fs::write(
            &xcrun,
            "#!/bin/sh\nprintf shutdown > \"$TM_SIM_TEST_MARKER\"\n",
        )
        .unwrap();
        fs::set_permissions(&xcrun, fs::Permissions::from_mode(0o700)).unwrap();
        env.set_var("PATH", format!("{}:/usr/bin:/bin", bin.display()));
        env.set_var("SIM_CLAIM_FILE", &claims_path);
        env.set_var("SIM_CLAIM_LOCKDIR", home.path().join("claim-lock"));
        env.set_var("TM_SIM_TEST_MARKER", &marker);
        fs::write(&claims_path, "AAA\tdevice\tnew-holder\t4280\t123\n").unwrap();
        assert!(
            shutdown_sim("AAA", None, 0)
                .unwrap_err()
                .to_string()
                .contains("new-holder")
        );
        assert!(!marker.exists());
        let machine = crate::machine::Machine::load_or_init().unwrap();
        let socket = crate::paths::socket_path("new-holder").unwrap();
        let record: crate::session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id":"new-holder", "scope":"test", "pid":0, "harness":"shell", "state":"exited",
            "command":["sh"], "cwd":home.path(), "started_at_ms":1, "exited_at_ms":2,
            "machine_id":machine.id, "socket_path":socket,
        }))
        .unwrap();
        crate::session::write_record(&record).unwrap();
        assert_eq!(
            crate::session::load_record("new-holder")
                .unwrap()
                .socket_path,
            socket
        );
        let listener = UnixListener::bind(&socket).unwrap();
        let responder = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufRead::read_line(
                &mut std::io::BufReader::new(stream.try_clone().unwrap()),
                &mut line,
            )
            .unwrap();
            stream.write_all(b"ok\n").unwrap();
        });
        assert!(
            shutdown_sim("AAA", None, 0).is_err(),
            "a reachable holder stays protected even with a stale exited record"
        );
        responder.join().unwrap();
        assert!(!marker.exists());
        shutdown_sim_with_inventory(
            "AAA",
            SimShutdown::Sweep,
            0,
            || Ok(HashSet::new()),
            || Ok(HashSet::new()),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&marker).unwrap(), "shutdown");
        fs::remove_file(&marker).unwrap();
        fs::write(&claims_path, "AAA\tdevice\tunknown-peer\t4280\t123\n").unwrap();
        assert!(shutdown_sim("AAA", Some("stopped-owner"), 0).is_err());
        assert!(!marker.exists());
        shutdown_sim("AAA", Some("unknown-peer"), 0).unwrap();
        fs::remove_file(&marker).unwrap();
        fs::write(&claims_path, "").unwrap();
        let error = shutdown_sim_with_inventory(
            "AAA",
            SimShutdown::Sweep,
            0,
            || Err(anyhow::anyhow!("fixture process inventory unavailable")),
            || Ok(HashSet::new()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("inventory unavailable"));
        assert!(!marker.exists());
        let error = shutdown_sim_with_inventory(
            "AAA",
            SimShutdown::Sweep,
            0,
            || Ok(HashSet::new()),
            || Err(anyhow::anyhow!("fixture attachment inventory unavailable")),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("attachment inventory unavailable")
        );
        assert!(!marker.exists());
        shutdown_sim_with_inventory(
            "AAA",
            SimShutdown::Sweep,
            0,
            || Ok(HashSet::new()),
            || Ok(HashSet::new()),
        )
        .unwrap();
        assert!(marker.exists());
    }

    #[test]
    fn session_cleanup_releases_only_owned_resources() {
        {
            let (mut env, home) = crate::test_env::EnvGuard::temp_state_home();
            let path = home.path().join("claims.tsv");
            env.set_var("SIM_CLAIM_FILE", &path);
            assert!(read_sim_claims().unwrap().is_empty());
            fs::write(&path, "AAA\tdevice\tnew-holder\t4280\t123\n").unwrap();
            let claims = read_sim_claims().unwrap();
            assert_eq!(claims[0].session, "new-holder");
            assert_eq!(claims[0].claimed_at, 123);
            for bytes in [
                b"AAA\tdevice\tnew-holder\n".as_slice(),
                b"AAA\tdevice\tnew-holder\t4280\tbad\n",
                &[0xff],
            ] {
                fs::write(&path, bytes).unwrap();
                assert!(read_sim_claims().is_err());
            }
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(read_sim_claims().is_err());
        }

        {
            let sims = vec![
                sim("AAA", "iPhone 17 Pro", Some(1)),
                sim("BBB", "iPhone 16", Some(1)),
                sim("CCC", "TM-Dark-r551-clone", Some(1)),
            ];
            let claims = vec![claim("AAA", "r551"), claim("BBB", "r552")];
            let targets = finish_sim_targets(&sims, &claims, &live(&["r551", "r552"]), "r551");
            assert_eq!(targets, vec!["AAA".to_string(), "CCC".to_string()]);
        }

        {
            assert!(is_playwright_browser(PLAYWRIGHT));
            assert!(!is_playwright_browser(USER_CHROME));
            assert!(is_driver_binary("/usr/bin/chromedriver"));
            assert!(!is_driver_binary(USER_CHROME));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ps_table_parsing_maps_pids_and_fails_closed_on_garbage() {
        let table =
            parse_ps_table(b"    1 /sbin/launchd\n20859 sshd-session: n8 [priv]\n").unwrap();
        assert_eq!(table.get(&1).unwrap(), b"/sbin/launchd");
        assert_eq!(table.get(&20859).unwrap(), b"sshd-session: n8 [priv]");
        assert!(parse_ps_table(b"").unwrap().is_empty());
        assert!(parse_ps_table(b"    1 /sbin/launchd\nnot a pid row\n").is_err());
        assert!(parse_ps_table(b"    1 /sbin/launchd\n    1 /sbin/launchd\n").is_err());
    }

    const PLAYWRIGHT: &str = "/Users/alex/Library/Caches/ms-playwright/chromium-1228/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";
    const USER_CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
}

#[cfg(test)]
mod tmp_tests {
    use super::*;

    #[test]
    fn session_cleanup_releases_only_owned_resources() {
        {
            let temp = tempfile::tempdir().expect("temp dir");
            let temp_root = temp.path();

            // 1. Build directory without source custody -> disposable
            let clean_build = temp_root.join("build-derived-clean");
            std::fs::create_dir_all(&clean_build).expect("create clean build dir");
            std::fs::write(clean_build.join("output.o"), b"!<arch>\n").expect("write file");
            assert!(is_disposable_tmp_candidate(
                &clean_build,
                "build-derived-clean"
            ));

            // 2. Build directory containing .git -> preserved!
            let git_build = temp_root.join("build-derived-repo");
            std::fs::create_dir_all(git_build.join(".git")).expect("create .git");
            assert!(!is_disposable_tmp_candidate(
                &git_build,
                "build-derived-repo"
            ));

            // 3. Build directory containing Cargo.toml -> preserved!
            let cargo_build = temp_root.join("build-derived-manifest");
            std::fs::create_dir_all(&cargo_build).expect("create dir");
            std::fs::write(cargo_build.join("Cargo.toml"), b"[package]\nname=\"foo\"")
                .expect("write manifest");
            assert!(!is_disposable_tmp_candidate(
                &cargo_build,
                "build-derived-manifest"
            ));

            // 4. Temporary home / claude harness -> preserved!
            let claude_home = temp_root.join("claude-501");
            std::fs::create_dir_all(&claude_home).expect("create dir");
            assert!(!is_disposable_tmp_candidate(&claude_home, "claude-501"));

            // 5. User home directory marker -> preserved!
            let home_dir = temp_root.join("s945-ce-home");
            std::fs::create_dir_all(&home_dir).expect("create dir");
            assert!(!is_disposable_tmp_candidate(&home_dir, "s945-ce-home"));

            let source = temp_root.join("build-derived-plain-source");
            fs::create_dir_all(source.join("src")).unwrap();
            fs::write(source.join("src/main.rs"), b"fn main() {}\n").unwrap();
            assert!(!is_disposable_tmp_candidate(
                &source,
                "build-derived-plain-source"
            ));
            assert!(!is_disposable_tmp_candidate(
                &temp_root.join("missing"),
                "build-derived-missing"
            ));
            let linked = temp_root.join("build-derived-linked");
            std::os::unix::fs::symlink(&clean_build, &linked).unwrap();
            assert!(!is_disposable_tmp_candidate(
                &linked,
                "build-derived-linked"
            ));
            fs::write(clean_build.join("work.txt"), b"unclassified work\n").unwrap();
            assert!(!is_disposable_tmp_candidate(
                &clean_build,
                "build-derived-clean"
            ));
        }

        {
            let _env = crate::test_env::EnvGuard::new();
            use std::os::unix::fs::symlink;

            let tmp = tempfile::tempdir().expect("tmp root");
            let snapshot = OpenFilesSnapshot::from_output(b"");
            let remove = |path: &Path, root: &Path| {
                remove_claude_scratch_dir_with_snapshot_and_root(path, root, &snapshot)
            };
            let uid = unsafe { libc::getuid() };
            let root = tmp.path().join(format!("claude-{uid}"));
            let project = root.join("project");
            let uuid = "12345678-1234-1234-1234-123456789abc";
            let target = project.join(uuid);
            std::fs::create_dir_all(&target).expect("target");

            let other_uid = tmp.path().join(format!("claude-{}", uid + 1));
            let foreign = other_uid.join("project").join(uuid);
            std::fs::create_dir_all(&foreign).expect("foreign");
            assert!(remove(&foreign, tmp.path()).is_err());

            let traversal = project.join("..").join("project").join(uuid);
            assert!(remove(&traversal, tmp.path()).is_err());

            let file = project.join("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa");
            std::fs::write(&file, "keep").expect("file");
            assert!(remove(&file, tmp.path()).is_err());

            let leaf_link = project.join("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb");
            symlink(&target, &leaf_link).expect("leaf link");
            assert!(remove(&leaf_link, tmp.path()).is_err());

            let project_link = root.join("linked-project");
            symlink(&project, &project_link).expect("project link");
            assert!(remove(&project_link.join(uuid), tmp.path()).is_err());

            let alias = tempfile::tempdir().expect("alias parent");
            let alias_root = alias.path().join(format!("claude-{uid}"));
            symlink(&root, &alias_root).expect("root link");
            assert!(remove(&alias_root.join("project").join(uuid), alias.path()).is_err());
            assert!(find_claude_scratch_dirs_for_uuid(alias.path(), uuid).is_empty());

            let tmp_link = alias.path().join("tmp-link");
            symlink(tmp.path(), &tmp_link).expect("tmp root link");
            assert!(
                remove(
                    &tmp_link
                        .join(format!("claude-{uid}"))
                        .join("project")
                        .join(uuid),
                    &tmp_link
                )
                .is_err()
            );
            assert!(find_claude_scratch_dirs_for_uuid(&tmp_link, uuid).is_empty());

            assert!(target.is_dir());
            assert!(foreign.is_dir());
            assert!(file.is_file());
        }
    }

    #[test]
    fn run_captured_with_kill_deadline_handles_cwd_env_stdin_and_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let expected_cwd = fs::canonicalize(dir.path()).expect("canonicalize tempdir");
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "printf '%s|%s|%s' \"$(pwd -P)\" \"$TM_CAPTURED_ENV\" \"$(cat)\"; printf 'err' >&2",
        ])
        .current_dir(dir.path())
        .env("TM_CAPTURED_ENV", "ok-42");

        let captured =
            run_captured_with_kill_deadline(&mut cmd, b"payload-in", Duration::from_secs(5))
                .expect("run captured");
        assert!(!captured.timed_out);
        assert!(captured.output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&captured.output.stdout),
            format!("{}|ok-42|payload-in", expected_cwd.display())
        );
        assert_eq!(String::from_utf8_lossy(&captured.output.stderr), "err");

        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 30"]).current_dir(dir.path());
        let timed = run_captured_with_kill_deadline(&mut slow, b"", Duration::from_millis(120))
            .expect("run timed out");
        assert!(timed.timed_out, "expected kill deadline to fire");
    }
}
