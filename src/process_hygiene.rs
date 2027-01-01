//! Process census, CPU samples and checked cleanup for script decisions. Ownership
//! comes from a local session marker or a recorded wrapper ancestor and process
//! start time. Recheck that proof before signalling a process.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::process_env::ProcessMarkers;
use crate::session::SessionRecord;

pub const TICK_DEFAULT_MS: u64 = 60_000;
/// after a session exits, how long its wrapper's own exit cleanup gets before
/// the daemon takes over.
pub const ENDED_GRACE_DEFAULT_MS: u64 = 60_000;

fn env_ms(key: &str, fallback: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(fallback)
}

#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub tick_ms: u64,
    pub ended_grace_ms: u64,
}

impl Settings {
    /// `TM_PROCESS_HYGIENE=0` turns the tick off. The timing overrides here
    /// let the integration tests run without waiting for the ordinary tick and exit grace.
    pub fn from_env() -> Option<Self> {
        if std::env::var("TM_PROCESS_HYGIENE").is_ok_and(|value| value.trim() == "0") {
            return None;
        }
        Some(Self {
            tick_ms: env_ms("TM_PROCESS_HYGIENE_TICK_MS", TICK_DEFAULT_MS).max(1_000),
            ended_grace_ms: env_ms("TM_PROCESS_HYGIENE_ENDED_GRACE_MS", ENDED_GRACE_DEFAULT_MS),
        })
    }
}

/// one process from one scan.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcRow {
    pub pid: u32,
    pub ppid: u32,
    /// process group: a shell or harness starts each job in its own group,
    /// while a harness's helpers stay in the harness's.
    pub pgid: u32,
    pub uid: u32,
    /// exited but unreaped: holds a pid and nothing else.
    pub zombie: bool,
    /// cumulative CPU time in centiseconds (`ps time`, readable for every uid
    /// because `ps` is setuid; `proc_pidinfo` refuses other users' processes).
    pub cpu_cs: u64,
    /// kernel executable path for our own processes, `ps comm` otherwise.
    pub exe: String,
    /// kernel start time, read for our own uid only: the identity every
    /// signal revalidates.
    pub start_ms: Option<u64>,
    /// UTC `ps lstart` in epoch milliseconds for CPU sampling only, never for signals.
    pub started: Option<u64>,
    /// the process macOS holds responsible (an XPC service's host app).
    pub responsible: Option<u32>,
    /// read for our own uid only.
    pub markers: Option<ProcessMarkers>,
}

impl ProcRow {
    fn key(&self) -> Option<(u32, u64)> {
        self.start_ms
            .or(self.started)
            .map(|start| (self.pid, start))
    }
}

/// `[dd-][hh:]mm:ss[.cc]` as printed by BSD and procps `ps time`.
pub fn parse_cpu_time_cs(text: &str) -> Option<u64> {
    let text = text.trim();
    let (days, rest) = match text.split_once('-') {
        Some((days, rest)) => (days.parse::<u64>().ok()?, rest),
        None => (0, text),
    };
    let (clock, centis) = match rest.split_once('.') {
        Some((clock, fraction)) => {
            let digits: String = fraction.chars().take(2).collect();
            let value = digits.parse::<u64>().ok()?;
            (clock, if digits.len() == 1 { value * 10 } else { value })
        }
        None => (rest, 0),
    };
    let mut seconds = 0u64;
    for part in clock.split(':') {
        seconds = seconds
            .checked_mul(60)?
            .checked_add(part.parse::<u64>().ok()?)?;
    }
    Some((days * 86_400 + seconds) * 100 + centis)
}

/// one `ps` row: pid, ppid, uid, cumulative CPU, `lstart`, comm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsRow {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub uid: u32,
    /// `ps stat` starts with `Z` for an exited child its parent never reaped.
    pub zombie: bool,
    pub stopped: bool,
    pub cpu_cs: u64,
    pub started: Option<u64>,
    pub comm: String,
}

/// use the same clock as CPU interval boundaries when kernel start times are unavailable.
pub fn parse_lstart(fields: &[&str]) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let [_, month, day, clock, year] = fields else {
        return None;
    };
    let month = MONTHS.iter().position(|name| name == month)? as u32 + 1;
    let date = chrono::NaiveDate::from_ymd_opt(year.parse().ok()?, month, day.parse().ok()?)?;
    let (hour, rest) = clock.split_once(':')?;
    let (minute, second) = rest.split_once(':')?;
    let start = date.and_hms_opt(
        hour.parse().ok()?,
        minute.parse().ok()?,
        second.parse().ok()?,
    )?;
    start.and_utc().timestamp_millis().try_into().ok()
}

/// `pid ppid uid time lstart comm` rows; lstart is five words, comm may
/// contain spaces.
pub fn parse_ps(output: &str) -> Vec<PsRow> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 12 {
                return None;
            }
            Some(PsRow {
                pid: fields[0].parse().ok()?,
                ppid: fields[1].parse().ok()?,
                pgid: fields[2].parse().ok()?,
                uid: fields[3].parse().ok()?,
                zombie: fields[4].starts_with('Z'),
                stopped: fields[4].starts_with('T') || fields[4].starts_with('t'),
                cpu_cs: parse_cpu_time_cs(fields[5])?,
                started: parse_lstart(&fields[6..11]),
                comm: fields[11..].join(" "),
            })
        })
        .collect()
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

#[cfg(target_os = "macos")]
pub(crate) fn responsible_pid(pid: u32) -> Option<u32> {
    let responsible = unsafe { responsibility_get_pid_responsible_for_pid(pid as libc::pid_t) };
    u32::try_from(responsible).ok().filter(|value| *value > 1)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn responsible_pid(_pid: u32) -> Option<u32> {
    None
}

pub(crate) fn scan_ps() -> anyhow::Result<Vec<PsRow>> {
    use std::io::{Read, Seek};
    use std::process::{Command, Stdio};

    // quiet admission holds the gate here. a concurrent spawn can inherit a pipe writer
    // on macOS and keep output() waiting for EOF long after ps exits.
    let mut capture = tempfile::tempfile()?;
    let status = Command::new("/bin/ps")
        .env("LC_ALL", "C")
        .env("TZ", "UTC0")
        .args(["-Ao", "pid=,ppid=,pgid=,uid=,stat=,time=,lstart=,comm="])
        .stdin(Stdio::null())
        .stdout(capture.try_clone()?)
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        anyhow::bail!("ps exited {status}");
    }
    capture.rewind()?;
    let mut bytes = Vec::new();
    capture.read_to_end(&mut bytes)?;
    Ok(parse_ps(&String::from_utf8_lossy(&bytes)))
}

pub fn scan() -> anyhow::Result<Vec<ProcRow>> {
    let own_uid = unsafe { libc::getuid() };
    Ok(scan_ps()?
        .into_iter()
        .filter(|row| row.pid > 1)
        .map(|row| inspect_process(row, own_uid))
        .collect())
}

fn inspect_process(row: PsRow, own_uid: u32) -> ProcRow {
    let pid = row.pid;
    // other users' kernel info is refused, and the refusal is retried
    // with sleeps: asking for it cost seconds per tick.
    let own = row.uid == own_uid;
    ProcRow {
        pid,
        ppid: row.ppid,
        pgid: row.pgid,
        uid: row.uid,
        zombie: row.zombie,
        cpu_cs: row.cpu_cs,
        exe: own
            .then(|| crate::session_resources::process_exe_path(pid))
            .flatten()
            .unwrap_or(row.comm),
        start_ms: own
            .then(|| crate::session_resources::process_start_ms(pid))
            .flatten(),
        started: row.started,
        responsible: responsible_pid(pid),
        markers: own
            .then(|| crate::process_env::process_markers(pid))
            .flatten(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    /// the environment carries the session's marker for this machine.
    Env,
    /// a disposable macOS app carries the session's marker in its launch arguments.
    TestApp,
    /// seen descending from the session's proven wrapper.
    Lineage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    Session {
        id: String,
        proof: Proof,
    },
    /// launched by a session but marked `TM_PROCESS_LIFETIME=independent`.
    Independent {
        id: Option<String>,
    },
    /// another machine's (or another state home's) session marker.
    Foreign {
        id: String,
        machine: Option<String>,
    },
    None,
}

/// the nearest proven session wrapper above each of our processes, found by walking the parent chain; wrappers are not their own descendants. the walk gives up at an ancestor that shows the process is not simply the session's: a `tm` binary (it launches detached waits and sidecars on purpose) or an independent lifetime. an ancestor carrying a session marker ends the walk at that marker's owner, since launchers such as Playwright clear the browser's environment and the marked parent is the only proof. an Apple binary's hidden environment cannot say it opted out, so its ancestors must.
pub fn lineage_sessions(
    rows: &[ProcRow],
    wrappers: &HashMap<u32, String>,
    own_uid: u32,
    this_machine: Option<&str>,
) -> HashMap<u32, Owner> {
    let by_pid: HashMap<u32, &ProcRow> = rows.iter().map(|row| (row.pid, row)).collect();
    let breaks_lineage = |row: &ProcRow| {
        is_tm_binary(&row.exe)
            || row
                .markers
                .as_ref()
                .is_some_and(|markers| markers.independent || markers.session.is_some())
    };
    let mut out = HashMap::new();
    for row in rows.iter().filter(|row| row.uid == own_uid) {
        if wrappers.contains_key(&row.pid) || breaks_lineage(row) {
            continue;
        }
        let mut current = row.ppid;
        for _ in 0..64 {
            if current <= 1 {
                break;
            }
            if let Some(session) = wrappers.get(&current) {
                out.insert(
                    row.pid,
                    Owner::Session {
                        id: session.clone(),
                        proof: Proof::Lineage,
                    },
                );
                break;
            }
            let Some(ancestor) = by_pid.get(&current) else {
                break;
            };
            if breaks_lineage(ancestor) {
                if !is_tm_binary(&ancestor.exe) {
                    match resolve_owner(ancestor, this_machine, None) {
                        Owner::Session { id, proof } if proof != Proof::TestApp => {
                            out.insert(
                                row.pid,
                                Owner::Session {
                                    id,
                                    proof: Proof::Lineage,
                                },
                            );
                        }
                        foreign @ Owner::Foreign { .. } => {
                            out.insert(row.pid, foreign);
                        }
                        Owner::Session { .. } | Owner::Independent { .. } | Owner::None => {}
                    }
                }
                break;
            }
            current = ancestor.ppid;
        }
    }
    out
}

/// the environment decides when it names anyone; lineage only fills in for a process whose environment is unreadable or unmarked, so a child session's processes stay the child's under a parent's tree.
pub fn resolve_owner(row: &ProcRow, this_machine: Option<&str>, lineage: Option<&Owner>) -> Owner {
    if let Some(markers) = &row.markers {
        if markers.independent {
            return Owner::Independent {
                id: markers.session.clone(),
            };
        }
        if let Some(session) = &markers.session {
            return match crate::process_env::markers_owner(markers, this_machine) {
                Some(id) => Owner::Session {
                    id: id.to_string(),
                    proof: if markers.test_app {
                        Proof::TestApp
                    } else {
                        Proof::Env
                    },
                },
                None => Owner::Foreign {
                    id: session.clone(),
                    machine: markers.machine.clone(),
                },
            };
        }
    }
    lineage.cloned().unwrap_or(Owner::None)
}

#[derive(Clone, Copy)]
struct SessionTree {
    wrapper: Option<u32>,
    leader: u32,
}

impl SessionTree {
    fn for_record(record: &SessionRecord) -> Self {
        Self {
            wrapper: crate::process_env::proven_session_wrapper(record),
            leader: record.pid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReapReason {
    OwnerEnded,
    OwnerIdle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReapTarget {
    pub pid: u32,
    pub start_ms: u64,
    pub exe: String,
    pub session: String,
    pub proof: Proof,
    pub reason: ReapReason,
}

const TREE_DEPTH: usize = 64;

fn in_session_tree(pid: u32, parents: &HashMap<u32, u32>, tree: &SessionTree) -> bool {
    let mut current = pid;
    for _ in 0..TREE_DEPTH {
        if current <= 1 {
            return false;
        }
        if Some(current) == tree.wrapper || current == tree.leader {
            return true;
        }
        let Some(parent) = parents.get(&current) else {
            return false;
        };
        current = *parent;
    }
    false
}

pub fn is_tm_binary(exe: &str) -> bool {
    exe.rsplit('/').next() == Some(crate::paths::BINARY_NAME)
}

fn cleanup_targets(
    rows: &[ProcRow],
    owners: &HashMap<u32, Owner>,
    trees: &HashMap<&str, SessionTree>,
    protected: &HashSet<u32>,
    ended: &HashSet<String>,
    idle: &HashMap<&str, u64>,
) -> Vec<ReapTarget> {
    let parents: HashMap<u32, u32> = rows.iter().map(|row| (row.pid, row.ppid)).collect();
    rows.iter()
        .filter_map(|row| {
            let Some(Owner::Session { id, proof }) = owners.get(&row.pid) else {
                return None;
            };
            let start_ms = row.start_ms?;
            if protected.contains(&row.pid) || is_tm_binary(&row.exe) {
                return None;
            }
            let reason = if ended.contains(id) {
                ReapReason::OwnerEnded
            } else if idle.contains_key(id.as_str())
                && *proof != Proof::TestApp
                && !in_session_tree(row.pid, &parents, trees.get(id.as_str())?)
            {
                ReapReason::OwnerIdle
            } else {
                return None;
            };
            Some(ReapTarget {
                pid: row.pid,
                start_ms,
                exe: row.exe.clone(),
                session: id.clone(),
                proof: *proof,
                reason,
            })
        })
        .collect()
}

/// signal each target only while it is still the same process (exact kernel start time), still provably its session's (marker proof re-read; lineage proof rests on the start time) and `still_eligible`, checked immediately before every signal. TERM everything first, then KILL what is left. the check and `kill(2)` are two calls, so a pid recycled between them is the one hazard left; macOS has no pidfd to close it.
pub fn terminate(
    targets: &[ReapTarget],
    still_eligible: impl Fn(&ReapTarget) -> bool,
) -> Vec<(ReapTarget, bool)> {
    let chain = crate::session_resources::self_chain_set();
    let this_machine = crate::machine::this_machine_id();
    let still_owned = |target: &ReapTarget| {
        !chain.contains(&target.pid)
            && still_eligible(target)
            && match target.proof {
                Proof::Env | Proof::TestApp => crate::process_env::process_markers(target.pid)
                    .is_some_and(|markers| {
                        markers.test_app == (target.proof == Proof::TestApp)
                            && crate::process_env::markers_owner(&markers, this_machine.as_deref())
                                .is_some_and(|named| {
                                    crate::succession::process_heir(named) == target.session
                                })
                    }),
                Proof::Lineage => true,
            }
            && crate::session_resources::same_process(target.pid, target.start_ms)
    };
    let signal = |target: &ReapTarget, signal: i32| {
        if still_owned(target) {
            unsafe {
                libc::kill(target.pid as i32, signal);
            }
        }
    };
    for target in targets {
        signal(target, libc::SIGTERM);
    }
    // gone means the pid no longer runs this process; an unreadable start
    // time on a live pid is not proof of that, only of ineligibility above.
    let gone = |target: &ReapTarget| {
        !crate::session::pid_is_live(target.pid)
            || crate::session_resources::process_start_ms(target.pid)
                .is_some_and(|start| start != target.start_ms)
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !targets.iter().all(gone) {
        std::thread::sleep(Duration::from_millis(100));
    }
    for target in targets.iter().filter(|target| !gone(target)) {
        signal(target, libc::SIGKILL);
    }
    std::thread::sleep(Duration::from_millis(300));
    targets
        .iter()
        .map(|target| (target.clone(), gone(target)))
        .collect()
}

/// helper to identify if a process belongs to a simulator runtime rooted at a `launchd_sim`
pub fn simulator_runtime_head(row: &ProcRow, by_pid: &HashMap<u32, &ProcRow>) -> Option<u32> {
    if row.exe.rsplit('/').next() == Some("launchd_sim") {
        return Some(row.pid);
    }
    if let Some(resp) = row.responsible.filter(|pid| *pid != row.pid)
        && let Some(head) = by_pid.get(&resp)
        && head.exe.rsplit('/').next() == Some("launchd_sim")
    {
        return Some(resp);
    }
    let mut current = row.ppid;
    for _ in 0..8 {
        if current <= 1 {
            break;
        }
        let Some(parent) = by_pid.get(&current) else {
            break;
        };
        if parent.exe.rsplit('/').next() == Some("launchd_sim") {
            return Some(parent.pid);
        }
        current = parent.ppid;
    }
    None
}

/// the process a helper's CPU counts toward: the app macOS holds responsible,
/// when the helper is one of its XPC services or lives inside its bundle.
pub fn unit_head(row: &ProcRow, by_pid: &HashMap<u32, &ProcRow>) -> u32 {
    if let Some(sim_head) = simulator_runtime_head(row, by_pid) {
        return sim_head;
    }
    let Some(responsible) = row.responsible.filter(|pid| *pid != row.pid) else {
        return row.pid;
    };
    let Some(head) = by_pid.get(&responsible) else {
        return row.pid;
    };
    let same_bundle =
        bundle_root(&row.exe).is_some_and(|root| Some(root) == bundle_root(&head.exe));
    if row.exe.contains(".xpc/") || same_bundle {
        responsible
    } else {
        row.pid
    }
}

/// `/Applications/Google Chrome.app/` from any path inside that bundle.
fn bundle_root(exe: &str) -> Option<&str> {
    exe.find(".app/").map(|index| &exe[..index + 5])
}

/// cumulative CPU deltas between process samples, grouped by unit head.
#[derive(Debug, Default)]
pub struct CpuTracker {
    /// (pid, start) → cumulative CPU at the last tick.
    samples: HashMap<(u32, u64), u64>,
    last_tick_ms: Option<u64>,
    /// pid → CPU it used over the last tick, and that tick's length, both in
    /// centiseconds.
    last_deltas: HashMap<u32, u64>,
    last_interval_cs: u64,
}

/// one unit's CPU over one tick.
#[derive(Debug, Default)]
struct UnitSum {
    cs: u64,
    members: usize,
    heaviest_pid: u32,
    heaviest_cs: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct CpuUnit {
    head: (u32, u64),
    cores: f64,
    pub members: usize,
    /// the busiest member this tick, when it is not the head itself.
    pub heaviest: Option<(u32, f64)>,
}

impl CpuTracker {
    fn observe(&mut self, rows: &[ProcRow], now_ms: u64) -> Option<(u64, Vec<CpuUnit>)> {
        let by_pid: HashMap<u32, &ProcRow> = rows.iter().map(|row| (row.pid, row)).collect();
        let previous_tick = self.last_tick_ms;
        let mut samples = HashMap::new();
        let mut deltas = HashMap::new();
        let mut units: HashMap<(u32, u64), UnitSum> = HashMap::new();
        for row in rows {
            let Some(key) = row.key() else {
                continue;
            };
            let delta = match self.samples.get(&key) {
                Some(previous) => row.cpu_cs.saturating_sub(*previous),
                // born since the last tick: everything it used is new.
                None if previous_tick.is_some_and(|tick| key.1 >= tick) => row.cpu_cs,
                None => 0,
            };
            samples.insert(key, row.cpu_cs);
            deltas.insert(row.pid, delta);
            let head_pid = unit_head(row, &by_pid);
            let Some(head_key) = by_pid.get(&head_pid).and_then(|head| head.key()) else {
                continue;
            };
            let unit = units.entry(head_key).or_default();
            unit.cs += delta;
            unit.members += 1;
            if delta > unit.heaviest_cs || unit.members == 1 {
                unit.heaviest_pid = row.pid;
                unit.heaviest_cs = delta;
            }
        }
        self.samples = samples;
        self.last_deltas = deltas;
        self.last_tick_ms = Some(now_ms);
        let Some(previous_tick) = previous_tick else {
            self.last_interval_cs = 0;
            return None;
        };
        let interval_cs = now_ms.saturating_sub(previous_tick) / 10;
        self.last_interval_cs = interval_cs;
        if interval_cs == 0 {
            return None;
        }
        let units = units
            .into_iter()
            .map(|(head, unit)| CpuUnit {
                head,
                cores: unit.cs as f64 / interval_cs as f64,
                members: unit.members,
                heaviest: (unit.heaviest_pid != head.0 && unit.members > 1).then_some((
                    unit.heaviest_pid,
                    unit.heaviest_cs as f64 / interval_cs as f64,
                )),
            })
            .collect();
        Some((previous_tick, units))
    }

    /// cores `pid` used over the last tick.
    pub fn pid_cores(&self, pid: u32) -> f64 {
        if self.last_interval_cs == 0 {
            return 0.0;
        }
        self.last_deltas.get(&pid).copied().unwrap_or(0) as f64 / self.last_interval_cs as f64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IdleReaping {
    #[serde(default)]
    idle_ms: Option<u64>,
    child_idle_ms: u64,
    burn_cores: f64,
    burn_ms: u64,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReapPlan {
    ended: HashSet<String>,
    idle: HashMap<String, u64>,
    burn_since: HashMap<String, u64>,
    burners: HashSet<String>,
}

fn idle_reaping_policy() -> anyhow::Result<Option<IdleReaping>> {
    #[derive(Deserialize)]
    struct Plan {
        idle_reaping: Option<IdleReaping>,
    }

    let plan: Plan = crate::policy_command::decide(
        "process-hygiene",
        &serde_json::json!({ "units": [] }),
        &serde_json::json!({
            "operation": "process_hygiene",
            "subject": "cpu_alerts",
            "include_idle_reaping": true
        }),
    )?;
    anyhow::ensure!(
        plan.idle_reaping.is_none_or(|idle| {
            idle.burn_cores.is_finite() && idle.burn_cores > 0.0 && idle.burn_ms > 0
        }),
        "invalid idle reaping policy",
    );
    Ok(plan.idle_reaping)
}

/// what the last tick saw of idle sessions, for the finish backstop's early
/// takes.
struct IdleSnapshot {
    at_ms: u64,
    /// child sessions that sat idle while burning CPU for the whole window.
    burners: HashSet<String>,
    burn_ms: Option<u64>,
    /// sessions with a job of their own still running.
    with_jobs: HashSet<String>,
    /// Most recent tick on which an in-tree descendant did meaningful work.
    descendant_work_at: HashMap<String, u64>,
    /// First scan in the current uninterrupted stretch of low descendant CPU.
    descendant_quiet_since: HashMap<String, u64>,
    /// Per-process CPU at this tick, for an on-demand finish probe to compare.
    descendant_cpu: HashMap<String, HashMap<(u32, u64), u64>>,
}

static IDLE_SNAPSHOT: std::sync::Mutex<Option<IdleSnapshot>> = std::sync::Mutex::new(None);

/// the last tick's snapshot, when it is at most three ticks old.
fn fresh_idle_snapshot<T>(now_ms: u64, read: impl FnOnce(&IdleSnapshot) -> T) -> Option<T> {
    let guard = IDLE_SNAPSHOT.lock().ok()?;
    guard
        .as_ref()
        .filter(|snapshot| now_ms.saturating_sub(snapshot.at_ms) <= 3 * TICK_DEFAULT_MS)
        .map(read)
}

/// whether the last tick saw `session_id` idle and burning CPU for the whole
/// idle-burn window. no fresh tick answers no.
pub fn burned_while_idle(session_id: &str, now_ms: u64) -> Option<u64> {
    fresh_idle_snapshot(now_ms, |snapshot| {
        snapshot
            .burn_ms
            .filter(|_| snapshot.burners.contains(session_id))
    })
    .flatten()
}

/// whether `session_id` still runs a job it started: an agent that went idle
/// waiting on its own background script, or a tool call silent long enough
/// to read idle, is not done. no fresh tick answers yes.
pub fn runs_own_job(session_id: &str, now_ms: u64) -> bool {
    fresh_idle_snapshot(now_ms, |snapshot| snapshot.with_jobs.contains(session_id)).unwrap_or(true)
}

/// a candidate-only boundary scan. missing identity or a failed scan never
/// grants permission to reap, even when the sampler is absent.
pub(crate) fn runs_own_job_now(record: &SessionRecord) -> Option<bool> {
    let mut cmd = std::process::Command::new(std::env::current_exe().ok()?);
    cmd.args(["_session-job-probe", &record.id])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output =
        crate::session_resources::run_command_with_timeout(cmd, Duration::from_secs(2)).ok()?;
    output
        .status
        .success()
        .then(|| serde_json::from_slice::<bool>(&output.stdout).ok())
        .flatten()
}

pub(crate) fn run_session_job_probe(id: &str) -> anyhow::Result<i32> {
    let record: SessionRecord =
        serde_json::from_slice(&std::fs::read(crate::paths::record_path(id)?)?)?;
    let wrapper = crate::process_env::proven_session_wrapper(&record)
        .ok_or_else(|| anyhow::anyhow!("session wrapper identity unknown"))?;
    let rows = scan()?;
    let harness = rows
        .iter()
        .find(|row| row.pid == record.pid && !row.zombie)
        .filter(|row| {
            row.ppid == wrapper
                && row.start_ms.is_some()
                && crate::process_env::process_matches_session_start(row.pid, record.started_at_ms)
        })
        .ok_or_else(|| anyhow::anyhow!("session harness identity unknown"))?;
    let own_uid = unsafe { libc::getuid() };
    let wrappers = HashMap::from([(wrapper, id.to_string())]);
    let machine = crate::machine::this_machine_id();
    let lineage = lineage_sessions(&rows, &wrappers, own_uid, machine.as_deref());
    let busy = rows.iter().any(|row| {
        row.uid == own_uid
            && is_session_job(row, harness)
            && matches!(resolve_owner(row, machine.as_deref(), lineage.get(&row.pid)),
                Owner::Session { id: owner, .. } if owner == id)
    });
    println!("{busy}");
    Ok(0)
}

/// [`runs_own_job`] for a caller that must not assume: only a fresh tick that
/// saw the job answers yes.
pub fn proves_own_job(session_id: &str, now_ms: u64) -> bool {
    fresh_idle_snapshot(now_ms, |snapshot| snapshot.with_jobs.contains(session_id)).unwrap_or(false)
}

/// a quiet prompt is only quiet when its process tree used under five percent of a core throughout the window; a missing or stale scan cannot prove quiet. five percent clears language servers and MCP helpers at rest while detecting builds and tests.
pub fn descendants_quiet(session_id: &str, now_ms: u64, window_ms: u64) -> bool {
    fresh_idle_snapshot(now_ms, |snapshot| {
        snapshot
            .descendant_quiet_since
            .get(session_id)
            .is_some_and(|since| now_ms.saturating_sub(*since) >= window_ms)
    })
    .unwrap_or(false)
}

/// longest window the backstop measures on demand: tick history cannot resolve a window below its sampling period, so the sweep measures those directly. the sleep runs inside the sweep's blocking probe, so the cap also bounds the stall per unobserved candidate; longer windows resolve via tick history within about two ticks.
const ON_DEMAND_QUIET_MAX_MS: u64 = 10_000;

/// the backstop also checks CPU accumulated since the latest hygiene tick, because its sweep can fall between ticks. one boundary scan at a candidate decision, using the existing tick as baseline. a session the ticks never observed has no baseline: short windows are measured on demand, longer ones wait for tick history.
pub fn descendants_quiet_now(record: &SessionRecord, now_ms: u64, window_ms: u64) -> bool {
    let Some((worked_recently, covered, observed, sampled_at, baseline)) =
        fresh_idle_snapshot(now_ms, |snapshot| {
            (
                snapshot
                    .descendant_work_at
                    .get(&record.id)
                    .is_some_and(|at| now_ms.saturating_sub(*at) < window_ms),
                snapshot
                    .descendant_quiet_since
                    .get(&record.id)
                    .is_some_and(|since| now_ms.saturating_sub(*since) >= window_ms),
                snapshot.descendant_quiet_since.contains_key(&record.id)
                    || snapshot.descendant_work_at.contains_key(&record.id),
                snapshot.at_ms,
                snapshot.descendant_cpu.get(&record.id).cloned(),
            )
        })
    else {
        return descendants_quiet_on_demand(record, window_ms);
    };
    if worked_recently {
        return false;
    }
    if !covered {
        // the ticks saw this session but its quiet stretch does not cover
        // the window yet. an unobserved session has no stretch to wait on.
        if observed {
            return false;
        }
        return descendants_quiet_on_demand(record, window_ms);
    }
    let Some(before) = baseline else {
        return false;
    };
    let wrapper = crate::process_env::proven_session_wrapper(record).unwrap_or(0);
    let Ok(after) = sample_descendant_cpu(&record.id, record.pid, wrapper) else {
        return false;
    };
    !descendants_worked_between(&before, &after, sampled_at, crate::session::now_ms())
}

/// prove a short window with two boundary scans when the ticks have never
/// observed the session. a missing or failed scan never grants permission.
fn descendants_quiet_on_demand(record: &SessionRecord, window_ms: u64) -> bool {
    if window_ms == 0 || window_ms > ON_DEMAND_QUIET_MAX_MS {
        return false;
    }
    let wrapper = crate::process_env::proven_session_wrapper(record).unwrap_or(0);
    let Ok(before) = sample_descendant_cpu(&record.id, record.pid, wrapper) else {
        return false;
    };
    let start_ms = crate::session::now_ms();
    std::thread::sleep(Duration::from_millis(window_ms));
    let end_ms = crate::session::now_ms();
    let Ok(after) = sample_descendant_cpu(&record.id, record.pid, wrapper) else {
        return false;
    };
    !descendants_worked_between(&before, &after, start_ms, end_ms)
}

/// Whether a backstop-marked session resumed work after its provisional mark.
/// `None` means the process scan is too old to decide whether to close it.
pub fn descendants_worked_since(session_id: &str, since_ms: u64, now_ms: u64) -> Option<bool> {
    fresh_idle_snapshot(now_ms, |snapshot| {
        snapshot
            .descendant_work_at
            .get(session_id)
            .is_some_and(|at| *at >= since_ms)
    })
}

/// A boundary sample for the wrapper's idle reaper. It scans only when a
/// prompt first goes idle and when its reap is due, using the same process
/// table and CPU clock as the daemon tick. The wrapper is a separate process
/// and cannot read the daemon's in-memory idle snapshot.
pub(crate) fn sample_descendant_cpu(
    session_id: &str,
    harness_pid: u32,
    wrapper_pid: u32,
) -> anyhow::Result<HashMap<(u32, u64), u64>> {
    let own_uid = unsafe { libc::getuid() };
    let rows = scan_ps()?;
    let parents: HashMap<u32, u32> = rows.iter().map(|row| (row.pid, row.ppid)).collect();
    let harness_tree = SessionTree {
        wrapper: None,
        leader: harness_pid,
    };
    let wrapper_tree = SessionTree {
        wrapper: Some(wrapper_pid),
        ..harness_tree
    };
    // In a real `_session` wrapper, every direct descendant belongs to this
    // session even when its environment is unreadable. Unit tests call this
    // from the shared test process, where sibling fixtures must stay out.
    let dedicated_wrapper = rows
        .iter()
        .find(|row| row.pid > 1 && row.pid == wrapper_pid)
        .is_some_and(|row| is_tm_binary(&inspect_process(row.clone(), own_uid).exe));
    Ok(rows
        .into_iter()
        .filter(|row| row.pid > 1 && row.pid != harness_pid && row.pid != wrapper_pid)
        .filter_map(|row| {
            let under_harness = in_session_tree(row.pid, &parents, &harness_tree);
            if !under_harness && !in_session_tree(row.pid, &parents, &wrapper_tree) {
                return None;
            }
            let row = inspect_process(row, own_uid);
            let marked_session = row
                .markers
                .as_ref()
                .and_then(|markers| markers.session.as_deref());
            if marked_session.is_some_and(|marked| marked != session_id)
                || !(under_harness || dedicated_wrapper || marked_session == Some(session_id))
            {
                return None;
            }
            row.key().map(|key| (key, row.cpu_cs))
        })
        .collect())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowCpuSample {
    pub live: HashMap<(u32, u64), u64>,
    /// cumulative own and reaped children's CPU across the grant's live members, so
    /// short-lived children reaped between samples (such as clang or swift-frontend
    /// under swift-build) are still counted in window CPU.
    pub tree_cpu_cs: Option<u64>,
}

/// parse Linux `/proc/<pid>/stat` into `utime + stime + cutime + cstime` in centiseconds.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_linux_proc_stat_tree_cpu_cs(stat: &str, clk_tck: u64) -> Option<u64> {
    if clk_tck == 0 {
        return None;
    }
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let cutime: u64 = fields.next()?.parse::<i64>().ok()?.max(0) as u64;
    let cstime: u64 = fields.next()?.parse::<i64>().ok()?.max(0) as u64;
    let ticks = utime
        .saturating_add(stime)
        .saturating_add(cutime)
        .saturating_add(cstime);
    Some(ticks.saturating_mul(100) / clk_tck)
}

#[cfg(target_os = "linux")]
fn linux_proc_tree_cpu_cs(pid: u32, clk_tck: u64) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_linux_proc_stat_tree_cpu_cs(&stat, clk_tck)
}

/// containerd starts a container's processes, so none descend from the grant that ran `docker run`. the client's `--cidfile` names the container, whose cgroup holds its CPU.
#[cfg(any(target_os = "linux", test))]
fn docker_run_cpu_cs(cmdline: &[u8], cgroups: &std::path::Path) -> Option<u64> {
    let mut args = cmdline.split(|&byte| byte == 0);
    args.find(|arg| *arg == b"--cidfile")?;
    let id = std::fs::read_to_string(std::str::from_utf8(args.next()?).ok()?).ok()?;
    if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let stat =
        std::fs::read_to_string(cgroups.join(format!("system.slice/docker-{id}.scope/cpu.stat")))
            .ok()?;
    let usec = stat
        .lines()
        .find_map(|line| line.strip_prefix("usage_usec "))?;
    Some(usec.parse::<u64>().ok()? / 10_000)
}

/// index the census once. a reparented job still counts through its process group, and one that left the group too through the grant's members. launchd starts a Mac job's XPC helpers, such as WebKit's page processes, so those count through the window macOS holds responsible.
pub(crate) fn window_cpu_sampler(
    rows: &[PsRow],
) -> impl Fn(u32, Option<u32>, &[(u32, u64)]) -> WindowCpuSample + '_ {
    let mut children = HashMap::<u32, Vec<u32>>::new();
    for row in rows {
        children.entry(row.ppid).or_default().push(row.pid);
    }
    let own_uid = unsafe { libc::getuid() };
    #[cfg(target_os = "linux")]
    let clk_tck = {
        let raw = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        u64::try_from(raw).ok().filter(|&v| v > 0).unwrap_or(100)
    };
    move |holder_pid, pgid, detached| {
        let mut members = HashSet::new();
        let mut ordered = Vec::new();
        let mut queue: std::collections::VecDeque<_> = detached
            .iter()
            .filter(|&&(pid, start)| crate::windows::holder_alive(pid, start))
            .map(|&(pid, _)| (pid, 1usize))
            .chain([(holder_pid, 1)])
            .collect();
        while let Some((pid, depth)) = queue.pop_front() {
            if pid > 1 && members.insert(pid) {
                ordered.push(pid);
                if depth < TREE_DEPTH
                    && let Some(next) = children.get(&pid)
                {
                    queue.extend(next.iter().map(|&child| (child, depth + 1)));
                }
            }
        }
        let mut live = HashMap::new();
        for row in rows {
            // a grant without a command belongs to the daemon, which is responsible for every session it starts.
            let helper = || {
                pgid.is_some() && row.uid == own_uid && responsible_pid(row.pid) == Some(holder_pid)
            };
            if Some(row.pgid) != pgid && !members.contains(&row.pid) && !helper() {
                continue;
            }
            if members.insert(row.pid) {
                ordered.push(row.pid);
            }
            let Some(start) = (row.uid == own_uid)
                .then(|| crate::session_resources::process_start_ms(row.pid))
                .flatten()
                .or(row.started)
            else {
                continue;
            };
            live.insert((row.pid, start), row.cpu_cs);
        }
        let tree_cpu_cs = {
            let mut total = 0u64;
            let mut read_any = false;
            // read children before parents so a child exiting mid-scan lands in its parent's cutime/cstime.
            for &pid in ordered.iter().rev() {
                #[cfg(target_os = "linux")]
                let cs = linux_proc_tree_cpu_cs(pid, clk_tck);
                #[cfg(target_os = "macos")]
                let cs = crate::process_env::tree_cpu_cs(pid);
                if let Some(cs) = cs {
                    total = total.saturating_add(cs);
                    read_any = true;
                }
            }
            #[cfg(target_os = "linux")]
            for row in rows {
                if row.comm == "docker"
                    && members.contains(&row.pid)
                    && let Ok(cmdline) = std::fs::read(format!("/proc/{}/cmdline", row.pid))
                    && let Some(cs) =
                        docker_run_cpu_cs(&cmdline, std::path::Path::new("/sys/fs/cgroup"))
                {
                    total = total.saturating_add(cs);
                }
            }
            read_any.then_some(total)
        };
        WindowCpuSample { live, tree_cpu_cs }
    }
}

/// CPU used by descendants across the wrapper's idle window. A process born
/// after the first sample contributes all its CPU; one already present only
/// contributes the delta. This is a boundary check, not a polling loop.
pub(crate) fn descendants_worked_between(
    before: &HashMap<(u32, u64), u64>,
    after: &HashMap<(u32, u64), u64>,
    since_ms: u64,
    now_ms: u64,
) -> bool {
    descendant_cores_between(before, after, since_ms, now_ms) >= IDLE_BURN_WORK_CORES
}

/// average cores the descendants used across the same window.
pub(crate) fn descendant_cores_between(
    before: &HashMap<(u32, u64), u64>,
    after: &HashMap<(u32, u64), u64>,
    since_ms: u64,
    now_ms: u64,
) -> f64 {
    let elapsed_cs = now_ms.saturating_sub(since_ms) / 10;
    if elapsed_cs == 0 {
        return 0.0;
    }
    let work_cs: u64 = after
        .iter()
        .map(|((pid, start), cpu)| match before.get(&(*pid, *start)) {
            Some(previous) => cpu.saturating_sub(*previous),
            None if *start >= since_ms => *cpu,
            None => 0,
        })
        .sum();
    (work_cs as f64) / (elapsed_cs as f64)
}

/// a session's process that is one of its jobs: in a process group apart from the harness's and the wrapper's, and not a `tm` process or known harness helper. codex runs its app-server in the wrapper's group and `codex-code-mode-host` in its own; both live as long as the session, so counting them made every codex session read as running a job forever. a zombie in its own group is done and must not pin the session as busy.
pub fn is_session_job(row: &ProcRow, harness: &ProcRow) -> bool {
    row.pid != harness.pid
        && row.pgid != harness.pgid
        && row.pgid != harness.ppid
        && !row.zombie
        && !is_tm_binary(&row.exe)
        && row.exe.rsplit('/').next() != Some("codex-code-mode-host")
}

/// the rest of an idle session's processes may use this much before the
/// session counts as working: a build, test or tool it started in the
/// background shows up there, never in the harness itself.
pub const IDLE_BURN_WORK_CORES: f64 = 0.05;

/// cores of CPU one launchd-rooted (ppid 0 or 1) outside-tree process may average in a one second sample before a quiet window treats it as contention. resident services idle far below half a core, while an indexing, syncing or wedged daemon holds one or more.
pub const QUIET_SYSTEM_CORES: f64 = 0.5;

/// a claim may come this long before the boot it owns (claim, then boot)...
pub const SIM_CLAIM_BEFORE_BOOT_MS: u64 = 10 * 60_000;
/// ...or this long after it (boot, then claim to suppress mediaanalysisd). a
/// session that claims a sim someone else booted earlier only borrowed it.
pub const SIM_CLAIM_AFTER_BOOT_MS: u64 = 2 * 60_000;

/// the session that booted this sim: the latest session claim in the
/// history around the boot. `pid:` claims are people and tools, never a
/// session, so they own nothing here.
pub fn boot_owner(
    udid: &str,
    boot_ms: u64,
    history: &[crate::session_resources::ClaimEvent],
) -> Option<String> {
    let earliest = boot_ms.saturating_sub(SIM_CLAIM_BEFORE_BOOT_MS);
    let latest = boot_ms.saturating_add(SIM_CLAIM_AFTER_BOOT_MS);
    history
        .iter()
        .filter(|event| {
            event.udid == udid
                && !event.session.starts_with("pid:")
                && (earliest..=latest).contains(&event.at_ms)
        })
        .max_by_key(|event| event.at_ms)
        .map(|event| event.session.clone())
}

/// Extract simulator UDID from a process row (from environment or arguments).
pub fn sim_udid_from_proc(head: &ProcRow) -> Option<String> {
    if let Some(marker) = crate::process_env::process_env_value(head.pid, b"XPC_SERVICE_NAME")
        && let Some(udid) = marker.rsplit('.').next().filter(|id| !id.is_empty())
    {
        return Some(udid.to_ascii_uppercase());
    }
    if let Ok(args) = crate::process_env::process_arguments(head.pid) {
        for arg in args {
            let s = String::from_utf8_lossy(&arg);
            if let Some(idx) = s.find("Devices/") {
                let rest = &s[idx + 8..];
                let udid = rest.split('/').next().unwrap_or("");
                if udid.len() == 36 && udid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                    return Some(udid.to_ascii_uppercase());
                }
            }
        }
    }
    None
}

/// vnode identity for directory comparison: spelling-independent (`/var` vs
/// `/private/var` name the same vnode), the same identity `lsof` matches on.
/// an unstatable directory matches nothing.
#[cfg(unix)]
fn directory_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn directory_identity(_path: &std::path::Path) -> Option<(u64, u64)> {
    None
}

// a virtual machine's XPC service is reparented to launchd; its open disk identifies the VM directory, and a process using that directory as cwd gives job context. reporting evidence only, never ownership proof or a reason to signal or exempt a process.
fn virtual_machine_context(
    row: &ProcRow,
    rows: &HashMap<u32, &ProcRow>,
    own_uid: u32,
) -> Option<VmContext> {
    if row.uid != own_uid
        || !row
            .exe
            .ends_with("/com.apple.Virtualization.VirtualMachine")
    {
        return None;
    }
    let start = row.start_ms?;
    if !crate::session_resources::same_process(row.pid, start) {
        return None;
    }
    // open files from the kernel, not a bounded `lsof -p` child: a child that misses its deadline silently drops the VM directory.
    let files = crate::session_resources::process_open_files(row.pid)?;
    let directories: HashSet<_> = files
        .iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "img"))
        .filter_map(|path| path.parent())
        .collect();
    if directories.len() != 1 || !crate::session_resources::same_process(row.pid, start) {
        return None;
    }
    let directory = *directories.iter().next()?;
    let name = directory.file_name()?.to_str()?;
    if name.chars().any(char::is_control) {
        return None;
    }
    let mut evidence = format!("VM directory {name}");
    let mut ci_live = false;
    // cwd holders from the kernel, one lookup per census row: a full-system `lsof -d cwd` scan slows with machine load and its timeout silently drops the controller. an unreadable cwd reads as "not a holder", never an error.
    let identity = directory_identity(directory);
    let candidates: HashSet<u32> = rows
        .values()
        .filter(|holder| holder.uid == own_uid && !holder.zombie)
        .map(|holder| holder.pid)
        .filter(|pid| {
            identity.is_some_and(|identity| {
                crate::session_resources::process_cwd(*pid).and_then(|cwd| directory_identity(&cwd))
                    == Some(identity)
            })
        })
        .collect();
    if candidates.len() == 1 {
        let controller = *candidates.iter().next()?;
        if let Some(ci) = ci_run(controller, rows) {
            ci_live = ci.live;
            evidence.push_str(&format!(", controller pid {controller}, {}", ci.describe()));
        }
    }
    crate::session_resources::same_process(row.pid, start)
        .then_some(VmContext { evidence, ci_live })
}

struct VmContext {
    evidence: String,
    ci_live: bool,
}

/// a process inside a GitHub Actions job. `live` means a `Runner.Worker` still
/// sits above it, so the run is in progress; a run id with no worker above is a
/// leftover of a finished or killed job.
struct CiRun {
    run: Option<String>,
    job: Option<String>,
    live: bool,
}

impl CiRun {
    fn describe(&self) -> String {
        let mut text = match (&self.run, self.live) {
            (Some(run), true) => format!("CI run {run}"),
            (Some(run), false) => format!("orphaned from CI run {run} (no Runner.Worker above it)"),
            (None, _) => "CI job".to_string(),
        };
        if let Some(job) = &self.job {
            text.push_str(&format!(", job {job}"));
        }
        text
    }
}

fn ci_run(pid: u32, rows: &HashMap<u32, &ProcRow>) -> Option<CiRun> {
    let mut ci = CiRun {
        run: None,
        job: None,
        live: false,
    };
    let mut current = pid;
    for _ in 0..64 {
        let ancestor = rows.get(&current)?;
        if ancestor.exe.rsplit('/').next() == Some("Runner.Worker") {
            ci.live = true;
            break;
        }
        if ci.run.is_none()
            && let Some(start) = ancestor.start_ms
            && crate::session_resources::same_process(current, start)
            && let Some([actions, run, job]) = crate::process_env::process_env_values(
                current,
                [b"GITHUB_ACTIONS", b"GITHUB_RUN_ID", b"GITHUB_JOB"],
            )
            && actions.as_deref() == Some("true")
            && let Some(run) = run
            && !run.is_empty()
            && run.bytes().all(|b| b.is_ascii_digit())
        {
            ci.run = Some(run);
            ci.job = job.filter(|job| {
                !job.is_empty()
                    && job.len() <= 128
                    && job
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            });
        }
        if ancestor.ppid <= 1 {
            break;
        }
        current = ancestor.ppid;
    }
    (ci.live || ci.run.is_some()).then_some(ci)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Attribution {
    Session {
        id: String,
        live: bool,
    },
    Foreign {
        id: String,
        machine: Option<String>,
    },
    Browser {
        app: String,
    },
    Ssh {
        from: String,
    },
    System,
    /// our uid, but the kernel withholds the environment (an Apple platform
    /// binary such as `sh`, `sleep` or `log`), so no owner can be proven.
    Unprovable,
    /// started outside Team Machine: no session marker.
    Unmanaged,
}

const BROWSERS: &[&str] = &[
    "Safari",
    "Google Chrome",
    "Google Chrome for Testing",
    "Chromium",
    "Arc",
    "Firefox",
    "Brave Browser",
    "Microsoft Edge",
];

fn browser_app(exe: &str) -> Option<String> {
    let root = bundle_root(exe)?;
    let name = root.trim_end_matches(".app/").rsplit('/').next()?;
    BROWSERS.contains(&name).then(|| name.to_string())
}

fn system_path(exe: &str) -> bool {
    [
        "/System/",
        "/usr/libexec/",
        "/usr/sbin/",
        "/sbin/",
        "/Library/Apple/",
    ]
    .iter()
    .any(|prefix| exe.starts_with(prefix))
}

pub fn attribute(
    head: &ProcRow,
    owner: &Owner,
    live: &HashSet<String>,
    own_uid: u32,
) -> Attribution {
    match owner {
        Owner::Session { id, .. } => {
            return Attribution::Session {
                id: id.clone(),
                live: live.contains(id),
            };
        }
        Owner::Independent { id: Some(id) } => {
            return Attribution::Session {
                id: id.clone(),
                live: live.contains(id),
            };
        }
        Owner::Foreign { id, machine } => {
            return Attribution::Foreign {
                id: id.clone(),
                machine: machine.clone(),
            };
        }
        Owner::Independent { id: None } | Owner::None => {}
    }
    if head.exe.rsplit('/').next() == Some("launchd_sim")
        && let Some(udid) = sim_udid_from_proc(head)
    {
        let claims = crate::session_resources::read_sim_claims().unwrap_or_default();
        if let Some(claim) = claims.iter().find(|c| c.udid == udid) {
            return Attribution::Session {
                id: claim.session.clone(),
                live: live.contains(&claim.session),
            };
        }
        let history = crate::session_resources::read_claim_history();
        if let Some(session) = boot_owner(&udid, head.start_ms.unwrap_or(0), &history) {
            return Attribution::Session {
                id: session.clone(),
                live: live.contains(&session),
            };
        }
    }
    if let Some(app) = browser_app(&head.exe) {
        return Attribution::Browser { app };
    }
    if head.uid != own_uid || system_path(&head.exe) {
        return Attribution::System;
    }
    let Some(markers) = &head.markers else {
        return Attribution::Unprovable;
    };
    if let Some(from) = markers.ssh_client.clone() {
        return Attribution::Ssh { from };
    }
    Attribution::Unmanaged
}

#[derive(Default, Serialize, utoipa::ToSchema)]
pub(crate) struct ProcessSample {
    pub machine: String,
    pub machine_label: String,
    pub interval_start_ms: Option<u64>,
    pub ended_grace_ms: u64,
    pub idle_sessions: Option<HashSet<String>>,
    pub cpu: Vec<CpuObservation>,
    pub suspended: Vec<SuspendedProcess>,
    pub simulator_boots: Vec<SimulatorBoot>,
    pub emulators: Vec<crate::emulators::EmulatorObservation>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct CpuObservation {
    pid: u32,
    start: u64,
    started_ms: Option<u64>,
    exe: String,
    cores: f64,
    members: usize,
    busiest: Option<BusiestProcess>,
    owner: Attribution,
    daemon_descendant: bool,
    ci: Option<String>,
    ci_live: bool,
    vm: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct BusiestProcess {
    pid: u32,
    exe: String,
    cores: f64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct SimulatorBoot {
    udid: String,
    boot_ms: u64,
    owner: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct SuspendedProcess {
    pid: u32,
    started_ms: u64,
    exe: String,
    owner: Attribution,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Persisted {
    /// (pid, start_ms) → session, from lineage.
    #[serde(default)]
    lineage: Vec<(u32, u64, String)>,
}

fn state_path() -> anyhow::Result<PathBuf> {
    crate::home_layout::PROCESS_HYGIENE.path()
}

fn log_path() -> anyhow::Result<PathBuf> {
    Ok(crate::paths::state_dir()?
        .join("logs")
        .join("process-hygiene.jsonl"))
}

pub(crate) fn append_log(entry: serde_json::Value) {
    let Ok(path) = log_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = writeln!(file, "{entry}");
    }
}

/// daemon-lifetime state; lineage also survives restarts.
pub struct Hygiene {
    settings: Settings,
    lineage: HashMap<(u32, u64), String>,
    cpu: CpuTracker,
    emulators: crate::emulators::IdleTracker,
    /// idle child session → when its current CPU burn began.
    burn_since: HashMap<String, u64>,
    idle_reaping: Option<IdleReaping>,
    descendant_work_at: HashMap<String, u64>,
    descendant_quiet_since: HashMap<String, u64>,
    sim_slim: crate::sim_slim::SimSlim,
}

impl Hygiene {
    pub fn new(settings: Settings) -> Self {
        let persisted: Persisted = state_path()
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            settings,
            lineage: persisted
                .lineage
                .into_iter()
                .map(|(pid, start, session)| ((pid, start), session))
                .collect(),
            cpu: CpuTracker::default(),
            emulators: Default::default(),
            burn_since: HashMap::new(),
            idle_reaping: None,
            descendant_work_at: HashMap::new(),
            descendant_quiet_since: HashMap::new(),
            sim_slim: crate::sim_slim::SimSlim::default(),
        }
    }

    fn persist(&self) {
        let persisted = Persisted {
            lineage: self
                .lineage
                .iter()
                .map(|((pid, start), session)| (*pid, *start, session.clone()))
                .collect(),
        };
        let Ok(path) = crate::home_layout::PROCESS_HYGIENE.prepare() else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(&persisted) else {
            return;
        };
        let staged = path.with_extension("json.tmp");
        if std::fs::write(&staged, bytes).is_ok() {
            let _ = std::fs::rename(&staged, &path);
        }
    }

    /// one blocking tick: scan, attribute, measure and reap.
    pub fn tick(
        &mut self,
        transitions: &crate::scripts::standing::Transitions,
        machine_label: &str,
    ) {
        let Ok(Some(_window)) = crate::windows::BackgroundWindow::try_acquire("process hygiene")
        else {
            return;
        };
        let now = crate::session::now_ms();
        let rows = match scan() {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "process hygiene scan failed");
                return;
            }
        };
        let own_uid = unsafe { libc::getuid() };
        self.sim_slim.tick(&rows, now);
        let this_machine = crate::machine::this_machine_id();

        // the live set must be a real answer: an unreadable one skips every
        // decision that depends on it this tick.
        let live_records = crate::session::list_records(crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        });
        let live_records = match live_records {
            Ok(records) => Some(records),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "process hygiene: live sessions unreadable");
                None
            }
        };
        let live_ids: HashSet<String> = live_records
            .iter()
            .flatten()
            .map(|record| record.id.clone())
            .collect();

        if live_records.is_some() {
            crate::session_resources::retry_deferred_cleanup(&live_ids);
        }
        let mut wrappers = HashMap::new();
        let mut protected = crate::session_resources::self_chain_set();
        // an admitted independent window owns its own cleanup, so its session
        // ending is not a reason to reap it.
        protected
            .extend(crate::pty::transferred_window_pids(std::process::id()).unwrap_or_default());
        for record in live_records.iter().flatten() {
            protected.insert(record.pid);
            if let Some(wrapper) = crate::process_env::proven_session_wrapper(record) {
                protected.insert(wrapper);
                wrappers.insert(wrapper, record.id.clone());
            }
        }
        let fresh_lineage = lineage_sessions(&rows, &wrappers, own_uid, this_machine.as_deref());
        let present: HashSet<(u32, u64)> = rows.iter().filter_map(ProcRow::key).collect();
        self.lineage.retain(|key, _| present.contains(key));
        for row in &rows {
            if let (Some(key), Some(Owner::Session { id, .. })) =
                (row.key(), fresh_lineage.get(&row.pid))
            {
                self.lineage.insert(key, id.clone());
            }
        }
        let mut heirs: HashMap<String, String> = HashMap::new();
        let owners: HashMap<u32, Owner> = rows
            .iter()
            .filter(|row| row.uid == own_uid)
            .map(|row| {
                // a remote exec's owner is not persisted: it is named while its marked parent lives.
                let lineage = row
                    .key()
                    .and_then(|key| self.lineage.get(&key))
                    .map(|id| Owner::Session {
                        id: id.clone(),
                        proof: Proof::Lineage,
                    })
                    .or_else(|| fresh_lineage.get(&row.pid).cloned());
                let mut owner = resolve_owner(row, this_machine.as_deref(), lineage.as_ref());
                if let Owner::Session { id, .. } = &mut owner
                    && !live_ids.contains(id)
                {
                    let heir = heirs
                        .entry(id.clone())
                        .or_insert_with(|| crate::succession::process_heir(id));
                    id.clone_from(heir);
                }
                (row.pid, owner)
            })
            .collect();

        let measured = self.cpu.observe(&rows, now);
        if measured.is_some() {
            match idle_reaping_policy() {
                Ok(policy) if self.idle_reaping != policy => {
                    self.burn_since.clear();
                    self.idle_reaping = policy;
                }
                Ok(_) => {}
                Err(error) => tracing::warn!("idle reaping policy failed: {error:#}"),
            }
        }
        let idle_sessions = live_records
            .as_ref()
            .map(|records| self.reap(&rows, &owners, records, &live_ids, &protected, now));
        self.persist();
        if transitions.receiver_count() > 0
            && let Some(machine) = this_machine
        {
            let by_pid = rows.iter().map(|row| (row.pid, row)).collect();
            let attribution = |row: &ProcRow| {
                attribute(
                    row,
                    owners.get(&row.pid).unwrap_or(&Owner::None),
                    &live_ids,
                    own_uid,
                )
            };
            let cpu = measured
                .as_ref()
                .into_iter()
                .flat_map(|(_, units)| units)
                .filter(|unit| unit.cores > 0.0)
                .filter_map(|unit| cpu_observation(unit, &by_pid, attribution, own_uid))
                .collect();
            let sample = ProcessSample {
                machine,
                machine_label: machine_label.to_string(),
                interval_start_ms: measured.map(|(start, _)| start),
                ended_grace_ms: self.settings.ended_grace_ms,
                idle_sessions,
                cpu,
                suspended: suspended_processes(&rows, attribution),
                simulator_boots: simulator_boots(&rows),
                emulators: self.emulators.observe(&rows, own_uid, now),
            };
            match crate::hooks::HookEnvelope::new(
                tm_policy::hooks::HookEvent::ProcessSampled,
                now,
                None,
                sample,
            ) {
                Ok(event) => {
                    let _ = transitions.send(std::sync::Arc::new(event));
                }
                Err(error) => tracing::warn!("serialize process observation: {error:#}"),
            }
        }
    }

    fn reap(
        &mut self,
        rows: &[ProcRow],
        owners: &HashMap<u32, Owner>,
        live: &[SessionRecord],
        live_ids: &HashSet<String>,
        protected: &HashSet<u32>,
        now: u64,
    ) -> HashSet<String> {
        let trees: HashMap<_, _> = live
            .iter()
            .map(|record| (record.id.as_str(), SessionTree::for_record(record)))
            .collect();
        let (samples, snapshot) = self.sample_idle_sessions(rows, live, owners, &trees, now);
        let exited_at: HashMap<_, _> = owners
            .values()
            .filter_map(|owner| match owner {
                Owner::Session { id, .. } if !live_ids.contains(id) => Some(id.as_str()),
                _ => None,
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .filter_map(|id| {
                let record = crate::session::load_record(id).ok()?;
                (record.state == crate::state::State::Exited).then_some((
                    id,
                    record.exited_at_ms.unwrap_or(record.last_state_change_ms),
                ))
            })
            .collect();

        let burn_ms = self
            .idle_reaping
            .map(|policy| env_ms("TM_PROCESS_HYGIENE_IDLE_BURN_MS", policy.burn_ms));
        let plan = if exited_at.is_empty() && (live.is_empty() || self.idle_reaping.is_none()) {
            ReapPlan::default()
        } else {
            match crate::policy_command::decide(
                "process-hygiene",
                &serde_json::json!({
                    "sessions": samples, "exited_at": exited_at, "burn_since": self.burn_since,
                }),
                &serde_json::json!({
                    "now_ms": now, "tick_ms": self.settings.tick_ms,
                    "ended_grace_ms": self.settings.ended_grace_ms,
                    "work_cores": IDLE_BURN_WORK_CORES, "burn_ms": burn_ms,
                    "idle_reaping": self.idle_reaping,
                }),
            ) {
                Ok(plan) => plan,
                Err(error) => {
                    tracing::warn!("process cleanup plan failed: {error:#}");
                    ReapPlan::default()
                }
            }
        };
        self.burn_since = plan.burn_since;
        if let Some(snapshot) = snapshot
            && let Ok(mut guard) = IDLE_SNAPSHOT.lock()
        {
            *guard = Some(IdleSnapshot {
                burners: plan.burners,
                burn_ms,
                ..snapshot
            });
        }

        let by_id: HashMap<_, _> = live
            .iter()
            .map(|record| (record.id.as_str(), record))
            .collect();
        let idle: HashMap<_, _> = plan
            .idle
            .iter()
            .filter_map(|(id, &window)| {
                let record = by_id.get(id.as_str())?;
                (window > 0 && session_idle_cleanup_quiet(record, now, window))
                    .then_some((record.id.as_str(), window))
            })
            .collect();
        let targets = cleanup_targets(rows, owners, &trees, protected, &plan.ended, &idle);
        if !targets.is_empty() {
            let still_eligible = |target: &ReapTarget| {
                let Ok(record) = crate::session::load_record(&target.session) else {
                    return false;
                };
                let id = target.session.as_str();
                match target.reason {
                    ReapReason::OwnerEnded => {
                        record.state == crate::state::State::Exited
                            && exited_at.get(id).is_some_and(|at| {
                                record.exited_at_ms.unwrap_or(record.last_state_change_ms) == *at
                            })
                    }
                    ReapReason::OwnerIdle => {
                        by_id
                            .get(id)
                            .zip(idle.get(id))
                            .is_some_and(|(prior, &window)| {
                                record.pid == prior.pid
                                    && record.started_at_ms == prior.started_at_ms
                                    && record.kind == prior.kind
                                    && record.state == prior.state
                                    && record.parent_id == prior.parent_id
                                    && record.last_state_change_ms == prior.last_state_change_ms
                                    && session_idle_cleanup_quiet(
                                        &record,
                                        crate::session::now_ms(),
                                        window,
                                    )
                            })
                    }
                }
            };
            for (target, ended) in terminate(&targets, still_eligible) {
                tracing::info!(
                    pid = target.pid,
                    exe = target.exe,
                    session = target.session,
                    reason = ?target.reason,
                    proof = ?target.proof,
                    ended,
                    "process hygiene reaped a session's leftover process"
                );
                append_log(serde_json::json!({
                    "at_ms": now,
                    "event": "reap",
                    "pid": target.pid,
                    "exe": target.exe,
                    "session": target.session,
                    "reason": target.reason,
                    "proof": target.proof,
                    "ended": ended,
                }));
            }
        }
        idle.into_keys().map(str::to_owned).collect()
    }

    fn sample_idle_sessions(
        &mut self,
        rows: &[ProcRow],
        live: &[SessionRecord],
        owners: &HashMap<u32, Owner>,
        session_tree: &HashMap<&str, SessionTree>,
        now: u64,
    ) -> (Vec<serde_json::Value>, Option<IdleSnapshot>) {
        let by_pid: HashMap<u32, &ProcRow> = rows.iter().map(|row| (row.pid, row)).collect();
        let parents: HashMap<u32, u32> = rows.iter().map(|row| (row.pid, row.ppid)).collect();
        let mut other_cores: HashMap<&str, f64> = HashMap::new();
        let mut descendant_cores: HashMap<&str, f64> = HashMap::new();
        let mut descendant_cpu: HashMap<String, HashMap<(u32, u64), u64>> = live
            .iter()
            .map(|record| (record.id.clone(), HashMap::new()))
            .collect();
        let mut with_jobs: HashSet<String> = HashSet::new();
        // Parentage itself proves this work belongs to the session. A tool
        // whose environment cannot be read still counts; the owner map is
        // intentionally stricter because it can lead to a signal.
        let mut anchors: HashMap<u32, &str> = HashMap::new();
        for record in live {
            if record.pid > 1 {
                anchors.insert(record.pid, &record.id);
            }
            if let Some(wrapper) = session_tree[record.id.as_str()].wrapper {
                anchors.insert(wrapper, &record.id);
            }
        }
        for row in rows {
            if anchors.contains_key(&row.pid) {
                continue;
            }
            let mut current = row.ppid;
            for _ in 0..64 {
                if current <= 1 {
                    break;
                }
                if let Some(id) = anchors.get(&current) {
                    if row
                        .markers
                        .as_ref()
                        .and_then(|markers| markers.session.as_deref())
                        .is_none_or(|marked| marked == *id)
                    {
                        *descendant_cores.entry(*id).or_default() += self.cpu.pid_cores(row.pid);
                        if let Some(key) = row.key() {
                            descendant_cpu
                                .entry((*id).to_string())
                                .or_default()
                                .insert(key, row.cpu_cs);
                        }
                    }
                    break;
                }
                let Some(parent) = parents.get(&current) else {
                    break;
                };
                current = *parent;
            }
        }
        for (pid, owner) in owners {
            if let Owner::Session { id, .. } = owner
                && let Some(tree) = session_tree.get(id.as_str())
                && tree.leader != *pid
            {
                *other_cores.entry(id.as_str()).or_default() += self.cpu.pid_cores(*pid);
                if let (Some(row), Some(harness_row)) = (by_pid.get(pid), by_pid.get(&tree.leader))
                    && is_session_job(row, harness_row)
                {
                    with_jobs.insert(id.clone());
                }
            }
        }
        self.descendant_work_at
            .retain(|id, _| session_tree.contains_key(id.as_str()));
        self.descendant_quiet_since
            .retain(|id, _| session_tree.contains_key(id.as_str()));
        for record in live {
            let id = record.id.as_str();
            let cores = descendant_cores.get(id).copied().unwrap_or(0.0);
            if cores >= IDLE_BURN_WORK_CORES {
                self.descendant_work_at.insert(record.id.clone(), now);
                self.descendant_quiet_since.remove(id);
            } else if self.cpu.last_interval_cs > 0 {
                self.descendant_quiet_since
                    .entry(record.id.clone())
                    .or_insert(now);
            }
        }
        let samples = live
            .iter()
            .map(|record| {
                serde_json::json!({
                    "id": record.id, "kind": record.kind, "state": record.state,
                    "parent_id": record.parent_id, "last_state_change_ms": record.last_state_change_ms,
                    "harness_cores": self.cpu.pid_cores(record.pid),
                    "other_cores": other_cores.get(record.id.as_str()).copied().unwrap_or(0.0),
                })
            })
            .collect();
        let snapshot = (self.cpu.last_interval_cs > 0).then(|| IdleSnapshot {
            at_ms: now,
            burners: HashSet::new(),
            burn_ms: None,
            with_jobs,
            descendant_work_at: self.descendant_work_at.clone(),
            descendant_quiet_since: self.descendant_quiet_since.clone(),
            descendant_cpu,
        });
        (samples, snapshot)
    }
}

fn cpu_observation(
    unit: &CpuUnit,
    by_pid: &HashMap<u32, &ProcRow>,
    attribution: impl Fn(&ProcRow) -> Attribution,
    own_uid: u32,
) -> Option<CpuObservation> {
    let head = by_pid.get(&unit.head.0)?;
    let busiest = unit
        .heaviest
        .and_then(|(pid, cores)| Some((by_pid.get(&pid)?, cores)));
    let busiest_row = busiest.map_or(head, |(row, _)| row);
    let vm = virtual_machine_context(busiest_row, by_pid, own_uid);
    let ci = ci_run(head.pid, by_pid).or_else(|| {
        (busiest_row.pid != head.pid)
            .then(|| ci_run(busiest_row.pid, by_pid))
            .flatten()
    });
    let daemon = std::process::id();
    let daemon_descendant =
        std::iter::successors(Some(head.ppid), |pid| by_pid.get(pid).map(|row| row.ppid))
            .take(64)
            .any(|pid| pid == daemon);
    Some(CpuObservation {
        pid: head.pid,
        start: unit.head.1,
        started_ms: head.start_ms,
        exe: head.exe.clone(),
        cores: unit.cores,
        members: unit.members,
        busiest: busiest.map(|(row, cores)| BusiestProcess {
            pid: row.pid,
            exe: row.exe.clone(),
            cores,
        }),
        owner: attribution(head),
        daemon_descendant,
        ci_live: ci.as_ref().is_some_and(|ci| ci.live) || vm.as_ref().is_some_and(|vm| vm.ci_live),
        ci: ci.as_ref().map(CiRun::describe),
        vm: vm.map(|vm| vm.evidence),
    })
}

fn simulator_boots(rows: &[ProcRow]) -> Vec<SimulatorBoot> {
    let roots: Vec<_> = rows
        .iter()
        .filter(|row| row.exe.rsplit('/').next() == Some("launchd_sim"))
        .filter_map(|row| Some((sim_udid_from_proc(row)?, row.start_ms?)))
        .collect();
    if roots.is_empty() {
        return Vec::new();
    }
    let history = crate::session_resources::read_claim_history();
    roots
        .into_iter()
        .map(|(udid, boot_ms)| SimulatorBoot {
            owner: boot_owner(&udid, boot_ms, &history),
            udid,
            boot_ms,
        })
        .collect()
}

fn suspended_processes(
    rows: &[ProcRow],
    attribution: impl Fn(&ProcRow) -> Attribution,
) -> Vec<SuspendedProcess> {
    #[cfg(target_os = "macos")]
    {
        const PROC_FLAG_PA_SUSP: u32 = 0x1000;
        rows.iter()
            .filter(|row| browser_app(&row.exe).is_some())
            .filter_map(|row| {
                let started_ms = row.start_ms?;
                let info = crate::session::read_proc_bsdinfo_once(row.pid).ok()??;
                (crate::windows::bsdinfo_started_ms(&info) == started_ms
                    && info.pbi_flags & PROC_FLAG_PA_SUSP != 0)
                    .then(|| SuspendedProcess {
                        pid: row.pid,
                        started_ms,
                        exe: row.exe.clone(),
                        owner: attribution(row),
                    })
            })
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (rows, attribution);
        Vec::new()
    }
}

fn session_idle_cleanup_quiet(record: &SessionRecord, now_ms: u64, window_ms: u64) -> bool {
    !crate::idle_sessions::eligible(record)
        && !record.awaiting_answer
        && record.pending_question.is_none()
        && crate::session::agent_auto_reap_optin(record) != Some(false)
        && descendants_quiet(&record.id, now_ms, window_ms)
        && session_activity_quiet(record, now_ms, window_ms)
}

/// a quiet prompt can still supervise a server whose environment was scrubbed.
/// inspect the whole tree in one lsof call, excluding the harness and wrapper.
fn session_services_quiet(record: &SessionRecord) -> anyhow::Result<bool> {
    let rows = scan_ps()?;
    let parents: HashMap<u32, u32> = rows.iter().map(|row| (row.pid, row.ppid)).collect();
    anyhow::ensure!(parents.contains_key(&record.pid), "session leader missing");
    let tree = SessionTree::for_record(record);
    let pids = rows
        .iter()
        .filter(|row| !row.zombie && row.pid != tree.leader && Some(row.pid) != tree.wrapper)
        .filter(|row| in_session_tree(row.pid, &parents, &tree))
        .map(|row| row.pid.to_string())
        .collect::<Vec<_>>();
    if pids.is_empty() {
        return Ok(true);
    }
    let mut command = tm_machine::program::command("lsof");
    // -a intersects the pid and socket selections; otherwise unrelated servers count.
    command
        .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-t", "-p"])
        .arg(pids.join(","))
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output =
        crate::session_resources::run_command_with_timeout(command, Duration::from_secs(2))?;
    // lsof exits 1 with empty output when the selected tree holds no listener.
    anyhow::ensure!(
        (output.status.success() || output.status.code() == Some(1)) && output.stderr.is_empty(),
        "listener probe failed: {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout.is_empty())
}

pub(crate) fn session_activity_quiet(record: &SessionRecord, now_ms: u64, window_ms: u64) -> bool {
    if crate::session::idle_cleanup_held(record)
        || crate::commands::wait::has_open_wait(&record.id, now_ms)
    {
        return false;
    }
    if record.socket_path.exists() {
        match crate::control::probe_presence(&record.socket_path) {
            Ok(presence) if presence.attached_clients > 0 || presence.unsubmitted_input => {
                return false;
            }
            Err(_) => return false,
            _ => {}
        }
    }
    crate::mailbox::unread_empty_or_stale(&record.scope, &record.id, now_ms, window_ms)
        .unwrap_or(false)
        && session_services_quiet(record).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, ppid: u32, exe: &str) -> ProcRow {
        ProcRow {
            pid,
            ppid,
            pgid: pid,
            uid: 501,
            zombie: false,
            cpu_cs: 0,
            exe: exe.to_string(),
            start_ms: Some(1_000 + pid as u64),
            started: None,
            responsible: None,
            markers: None,
        }
    }

    fn marked(mut row: ProcRow, session: &str, machine: &str) -> ProcRow {
        row.markers = Some(ProcessMarkers {
            session: Some(session.to_string()),
            machine: Some(machine.to_string()),
            same_state_dir: true,
            ..ProcessMarkers::default()
        });
        row
    }

    #[test]
    fn process_census_preserves_ps_parser_and_live_process_state() {
        {
            assert_eq!(parse_cpu_time_cs("0:01.41"), Some(141));
            assert_eq!(
                parse_cpu_time_cs("70:47.03"),
                Some((70 * 60 + 47) * 100 + 3)
            );
            assert_eq!(parse_cpu_time_cs("1:02:03"), Some(3723 * 100));
            assert_eq!(
                parse_cpu_time_cs("2-00:00:01"),
                Some((2 * 86_400 + 1) * 100)
            );
            assert_eq!(parse_cpu_time_cs("junk"), None);
        }

        // a background command that exited but was never reaped must not keep `tm wait --open` answering open.
        {
            let mut harness = row(10, 1, "/bin/node");
            harness.pgid = 10;
            let mut job = row(11, 10, "/bin/sleep");
            job.pgid = 11;
            let mut helper = row(12, 10, "/usr/bin/caffeinate");
            helper.pgid = 10;
            let mut app_server = row(13, 5, "/bin/codex");
            app_server.pgid = 5;
            let mut code_mode_host = row(14, 13, "/vendor/bin/codex-code-mode-host");
            code_mode_host.pgid = 14;
            harness.ppid = 5;
            assert!(is_session_job(&job, &harness));
            assert!(
                !is_session_job(&helper, &harness),
                "the harness's own group is not a job"
            );
            assert!(
                !is_session_job(&app_server, &harness),
                "the wrapper's group holds the harness runtime, not a job"
            );
            assert!(
                !is_session_job(&code_mode_host, &harness),
                "a harness helper that outlives every command is not a job"
            );
            job.zombie = true;
            assert!(
                !is_session_job(&job, &harness),
                "an exited, unreaped job is done"
            );
        }

        {
            let rows = parse_ps(
                " 12  1 12 501 Ss 0:00.10 Sat Sep 26 12:37:20 2026     /Applications/Google Chrome.app/Contents/MacOS/Google Chrome\n 13  12 13 501 Z 0:00.00 Sat Sep 26 12:37:21 2026     (true)\n",
            );
            assert_eq!(rows.len(), 2);
            assert!(
                !rows[0].zombie && rows[1].zombie,
                "stat Z marks an unreaped child"
            );
            assert_eq!(
                rows[0].comm,
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
            );
            assert_eq!(rows[0].cpu_cs, 10);
            assert_eq!(parse_lstart(&["Sat", "Sep", "26", "12", "x"]), None);
            assert_eq!(rows[0].started, Some(1_790_426_240_000));
        }
    }

    #[test]
    fn process_attribution_requires_verified_owner_evidence() {
        {
            let here = "mc-here";
            // a child session's process under a parent's tree stays the child's.
            let child = marked(row(10, 9, "/bin/node"), "s202", here);
            assert_eq!(
                resolve_owner(&child, Some(here), Some(&lineage_owner("s101"))),
                Owner::Session {
                    id: "s202".into(),
                    proof: Proof::Env
                }
            );
            // another state home's marker is foreign, even with lineage.
            let foreign = marked(row(11, 9, "/bin/node"), "s303", "mc-elsewhere");
            assert!(matches!(
                resolve_owner(&foreign, Some(here), Some(&lineage_owner("s101"))),
                Owner::Foreign { .. }
            ));
            // a fixed id carries no machine marker: another state home's
            // `coordinator` is still never ours.
            let mut isolated = marked(row(15, 1, "/bin/node"), "coordinator", here);
            isolated.markers.as_mut().unwrap().same_state_dir = false;
            assert!(matches!(
                resolve_owner(&isolated, Some(here), None),
                Owner::Foreign { .. }
            ));
            // env unreadable: lineage decides.
            assert_eq!(
                resolve_owner(
                    &row(12, 9, "/bin/sleep"),
                    Some(here),
                    Some(&lineage_owner("s101"))
                ),
                Owner::Session {
                    id: "s101".into(),
                    proof: Proof::Lineage
                }
            );
            // independent never owns.
            let mut independent = marked(row(13, 1, "/bin/node"), "s101", here);
            independent.markers.as_mut().unwrap().independent = true;
            assert!(matches!(
                resolve_owner(&independent, Some(here), Some(&lineage_owner("s101"))),
                Owner::Independent { .. }
            ));
            assert_eq!(
                resolve_owner(&row(14, 1, "/bin/zsh"), Some(here), None),
                Owner::None
            );
        }

        {
            let boot = 3 * 24 * 60 * 60_000;
            let history = vec![
                // claimed, then booted.
                event("AAA", "s101", boot - 60_000),
                // borrowed long after someone else booted it: not the owner.
                event("BBB", "s202", boot + 30 * 60_000),
                // a person or tool claim owns nothing here.
                event("CCC", "pid:4242", boot),
                // a claim from an earlier day says nothing about this boot.
                event("DDD", "s303", boot - 24 * 60 * 60_000),
                // boot, then claim to suppress mediaanalysisd.
                event("EEE", "s404", boot + 60_000),
            ];
            let owner = |udid| boot_owner(udid, boot, &history);
            assert_eq!(owner("AAA").as_deref(), Some("s101"));
            assert_eq!(owner("BBB"), None);
            assert_eq!(owner("CCC"), None);
            assert_eq!(owner("DDD"), None);
            assert_eq!(owner("EEE").as_deref(), Some("s404"));
        }

        {
            let live = HashSet::from(["s1".to_string()]);
            let safari = row(
                1,
                1,
                "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app/Contents/MacOS/Safari",
            );
            assert_eq!(
                attribute(&safari, &Owner::None, &live, 501),
                Attribution::Browser {
                    app: "Safari".into()
                }
            );
            let mds = ProcRow {
                uid: 0,
                zombie: false,
                ..row(2, 1, "/System/Library/mds")
            };
            assert_eq!(
                attribute(&mds, &Owner::None, &live, 501),
                Attribution::System
            );
            let mut ssh = row(3, 1, "/opt/homebrew/bin/node");
            ssh.markers = Some(ProcessMarkers {
                ssh_client: Some("100.1.2.3".into()),
                ..ProcessMarkers::default()
            });
            assert_eq!(
                attribute(&ssh, &Owner::None, &live, 501),
                Attribution::Ssh {
                    from: "100.1.2.3".into()
                }
            );
            let mut nates = row(4, 1, "/opt/homebrew/bin/node");
            nates.markers = Some(ProcessMarkers::default());
            assert_eq!(
                attribute(&nates, &Owner::None, &live, 501),
                Attribution::Unmanaged
            );
            // an unreadable environment proves nothing either way.
            assert_eq!(
                attribute(&row(5, 1, "/bin/sh"), &Owner::None, &live, 501),
                Attribution::Unprovable
            );
        }

        {
            let mut independent = row(104, 101, "/bin/node");
            independent.markers = Some(ProcessMarkers {
                independent: true,
                ..ProcessMarkers::default()
            });
            let rows = vec![
                row(100, 1, "/x/tm"),
                row(101, 100, "/bin/claude"),
                // a detached `tm wait` and what it runs are not the session's leak.
                row(102, 101, "/Users/alex/team-machine/.deploy/tm"),
                row(103, 102, "/bin/sleep"),
                independent,
                row(105, 104, "/bin/sleep"),
                marked(row(106, 101, "/bin/bun"), "s202", "m1"),
                row(107, 106, "/bin/sleep"),
            ];
            let wrappers = HashMap::from([(100, "s101".to_string())]);
            let lineage = lineage_sessions(&rows, &wrappers, 501, Some("m1"));
            assert_eq!(lineage.get(&101), Some(&lineage_owner("s101")));
            for pid in [102, 103, 104, 105, 106] {
                assert!(
                    !lineage.contains_key(&pid),
                    "pid {pid} must not inherit s101"
                );
            }
            // a child launched with a cleared environment belongs to its marked parent.
            assert_eq!(lineage.get(&107), Some(&lineage_owner("s202")));
        }

        {
            let rows = vec![
                marked(row(300, 1, "/bin/bash"), "s404", "mc-elsewhere"),
                row(301, 300, "/bin/bun"),
                row(302, 301, "/x/chrome-headless-shell"),
            ];
            let lineage = lineage_sessions(&rows, &HashMap::new(), 501, Some("m1"));
            assert_eq!(
                lineage.get(&302),
                Some(&Owner::Foreign {
                    id: "s404".into(),
                    machine: Some("mc-elsewhere".into())
                })
            );
        }
    }

    fn lineage_owner(id: &str) -> Owner {
        Owner::Session {
            id: id.into(),
            proof: Proof::Lineage,
        }
    }

    fn event(udid: &str, session: &str, at_ms: u64) -> crate::session_resources::ClaimEvent {
        crate::session_resources::ClaimEvent {
            udid: udid.to_string(),
            session: session.to_string(),
            at_ms,
        }
    }

    fn owned(rows: &[ProcRow], session: &str) -> HashMap<u32, Owner> {
        rows.iter()
            .map(|row| {
                (
                    row.pid,
                    Owner::Session {
                        id: session.to_string(),
                        proof: Proof::Env,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn cleanup_excludes_unowned_protected_and_in_tree_processes() {
        let mut app = marked(row(302, 1, "/tmp/Test.app/Contents/MacOS/Test"), "s9", "m1");
        app.markers.as_mut().unwrap().test_app = true;
        let rows = [
            row(300, 1, "/x/.deploy/tm"),
            row(301, 300, "/bin/claude"),
            app,
            row(303, 301, "/bin/node"),
            row(304, 1, "/bin/bun"),
            row(305, 1, "/bin/esbuild"),
        ];
        let mut owners = owned(&rows[..5], "s9");
        owners.insert(302, resolve_owner(&rows[2], Some("m1"), None));
        let trees = HashMap::from([(
            "s9",
            SessionTree {
                wrapper: Some(300),
                leader: 301,
            },
        )]);
        let protected = HashSet::from([301]);
        let pids = |ended: &HashSet<String>, idle: &HashMap<&str, u64>| {
            cleanup_targets(&rows, &owners, &trees, &protected, ended, idle)
                .iter()
                .map(|target| target.pid)
                .collect::<Vec<_>>()
        };
        assert!(pids(&HashSet::new(), &HashMap::new()).is_empty());
        assert_eq!(
            pids(&HashSet::new(), &HashMap::from([("s9", 1_000)])),
            vec![304]
        );
        assert_eq!(
            pids(&HashSet::from(["s9".into()]), &HashMap::new()),
            vec![302, 303, 304]
        );
    }

    #[test]
    fn window_cpu_counts_children_that_end_between_samples() {
        use std::os::unix::process::CommandExt;
        let mut job = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "while :; do /bin/sh -c 'i=0; while [ $i -lt 20000 ]; do i=$((i+1)); done'; done",
            ])
            .process_group(0)
            .spawn()
            .unwrap();
        let sample = || {
            let rows = scan_ps().unwrap();
            window_cpu_sampler(&rows)(job.id(), Some(job.id()), &[]).tree_cpu_cs
        };
        let first = sample();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let second = sample();
        unsafe { libc::killpg(job.id() as i32, libc::SIGKILL) };
        job.wait().unwrap();
        // a fifth of one core over the two seconds.
        assert!(
            second.unwrap() >= first.unwrap() + 40,
            "{first:?} {second:?}"
        );
    }

    #[test]
    fn docker_run_counts_the_container_its_cidfile_names() {
        let dir = tempfile::tempdir().unwrap();
        let id = "0991a747acf21029bec943a21d7cbdb41bfcc9d9801b18c6acdeaebfc4f29e1a";
        let cidfile = dir.path().join("trial.cid");
        let scope = dir.path().join(format!("system.slice/docker-{id}.scope"));
        std::fs::create_dir_all(&scope).unwrap();
        std::fs::write(
            scope.join("cpu.stat"),
            "usage_usec 274060451\nuser_usec 1\n",
        )
        .unwrap();
        let cmdline = format!("docker\0run\0--cidfile\0{}\0image\0", cidfile.display());
        let cpu = || docker_run_cpu_cs(cmdline.as_bytes(), dir.path());
        assert_eq!(cpu(), None);
        std::fs::write(&cidfile, id).unwrap();
        assert_eq!(cpu(), Some(27_406));
    }

    #[test]
    fn parses_linux_proc_stat_including_reaped_children_and_parenthesized_comm() {
        let stat = "12345 (swift (build)) S 100 12345 100 0 -1 4194304 10 20 0 0 150 50 12000 3000 20 0 8 0 999";
        assert_eq!(parse_linux_proc_stat_tree_cpu_cs(stat, 100), Some(15200));
        assert_eq!(parse_linux_proc_stat_tree_cpu_cs(stat, 200), Some(7600));
        let neg_children = "12 (clang) R 1 12 1 0 -1 0 0 0 0 0 40 10 -5 -2 20 0 1 0 1";
        assert_eq!(
            parse_linux_proc_stat_tree_cpu_cs(neg_children, 100),
            Some(50)
        );
        assert_eq!(parse_linux_proc_stat_tree_cpu_cs(stat, 0), None);
    }
}
