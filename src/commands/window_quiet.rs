//! fresh quiet admission waits out observed outside-tree CPU activity and reports
//! the leading blocker's ownership. after command start the detector reports interference,
//! never permission to signal a foreign process. a simulator the command's own
//! session has claimed belongs to the measured workload: `simctl launch` parents
//! its apps under that device's `launchd_sim`, outside the shell's process tree.
//! another session can be actively preparing a claimed device outside a window.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::process_hygiene::{PsRow, responsible_pid, scan_ps};
use crate::session_resources::{self, SimClaim, SimulatorOwner};
use crate::windows::{WindowEntry, WindowKind, WindowState};

pub(super) fn simulator_grant<'a>(
    state: &'a WindowState,
    me: &WindowEntry,
    claims: &[SimClaim],
) -> Option<&'a WindowEntry> {
    if claims.is_empty() {
        return None;
    }
    state.grants.iter().find(|grant| {
        grant.kind == WindowKind::Heavy
            && me.successor_of.as_deref() != Some(&grant.id)
            && SimulatorOwner::for_entry(grant).has_claim(claims)
    })
}

pub(super) fn enroll(pids: &[u32]) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    let grant = crate::windows::ancestor_grant(std::process::id())?
        .filter(|grant| grant.kind == crate::windows::WindowKind::Quiet)
        .context("workload enrollment requires a live quiet ancestor grant")?;
    let rows = scan_ps()?;
    // safety: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let mut ancestors = HashSet::new();
    let mut ancestor = Some(std::process::id());
    while let Some(pid) = ancestor {
        if pid <= 1 || !ancestors.insert(pid) {
            break;
        }
        ancestor = crate::session::pid_parent(pid);
    }
    let mut owned = HashSet::new();
    let mut roots = Vec::new();
    for pid in pids {
        ensure!(
            *pid > 1 && !ancestors.contains(pid),
            "workload pid {pid} is a supervisor or caller ancestor"
        );
        let row = rows
            .iter()
            .find(|row| row.pid == *pid && row.uid == uid && !row.zombie)
            .with_context(|| {
                format!("workload pid {pid} is not a live process owned by this user")
            })?;
        let start = crate::windows::process_started_ms(row.pid)
            .filter(|start| *start > 0)
            .with_context(|| format!("workload pid {pid} has no kernel start identity"))?;
        roots.push((*pid, start));
        owned.insert(*pid);
    }
    loop {
        let count = owned.len();
        for row in &rows {
            if row.uid == uid && !row.zombie && owned.contains(&row.ppid) {
                owned.insert(row.pid);
            }
        }
        if owned.len() == count {
            break;
        }
    }
    let members: Vec<_> = rows
        .iter()
        .filter(|row| owned.contains(&row.pid))
        .filter_map(|row| crate::windows::process_started_ms(row.pid).map(|start| (row.pid, start)))
        .collect();
    crate::windows::with_gate(|state| -> anyhow::Result<()> {
        let current = state
            .grants
            .iter_mut()
            .find(|entry| entry.id == grant.id)
            .context("quiet grant ended before workload enrollment")?;
        for &(pid, start) in &roots {
            ensure!(
                crate::windows::process_started_ms(pid) == Some(start),
                "workload pid {pid} changed during enrollment"
            );
        }
        current.members.extend(
            members
                .into_iter()
                .filter(|&(pid, start)| crate::windows::process_started_ms(pid) == Some(start)),
        );
        current.members.sort_unstable();
        current.members.dedup();
        Ok(())
    })??;
    Ok(())
}

pub(super) struct Monitor {
    previous: HashMap<(u32, u64), u64>,
    sampled: Instant,
    /// cores one outside-tree process may use in a sample before it counts.
    foreign_cores: f64,
    /// cores one launchd-rooted (ppid 0 or 1) outside-tree process may use
    /// before it counts: resident-service baseline never blocks a grant.
    system_cores: f64,
    reported: HashSet<(u32, u64)>,
    owner: SimulatorOwner,
    window_id: String,
    granted: bool,
    #[cfg(target_os = "macos")]
    background_jobs: bool,
    last_blocker_report: Option<Instant>,
    prepared_members: Vec<(u32, u64)>,
}

struct OwnershipSnapshot {
    records: Vec<crate::session::SessionRecord>,
    jobs: HashMap<u32, String>,
}

fn live_records() -> Vec<crate::session::SessionRecord> {
    crate::session::list_stored_live_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .unwrap_or_default()
}

impl OwnershipSnapshot {
    fn read() -> Self {
        let records = live_records();
        let mut jobs: HashMap<u32, String> = HashMap::new();
        if cfg!(target_os = "macos") {
            let mut command = std::process::Command::new("/bin/launchctl");
            command
                .arg("list")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            if let Ok(output) =
                crate::session_resources::run_command_with_timeout(command, Duration::from_secs(1))
            {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    let fields: Vec<_> = line.split_whitespace().collect();
                    if let [pid, _, label] = fields.as_slice()
                        && let Ok(pid) = pid.parse::<u32>()
                    {
                        jobs.insert(pid, (*label).to_string());
                    }
                }
            }
        }
        Self { records, jobs }
    }
}

fn load() -> String {
    let mut loads = [0.0; 3];
    // safety: getloadavg writes at most three doubles into the array.
    if unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) } == 3 {
        format!("load {:.2}/{:.2}/{:.2}", loads[0], loads[1], loads[2])
    } else {
        "load unavailable".into()
    }
}

fn counters(rows: &[PsRow]) -> HashMap<(u32, u64), u64> {
    rows.iter()
        .filter_map(|row| row.started.map(|start| ((row.pid, start), row.cpu_cs)))
        .collect()
}

fn extend_workload(rows: &[PsRow], responsibility: &HashMap<u32, u32>, owned: &mut HashSet<u32>) {
    loop {
        let count = owned.len();
        for row in rows {
            if owned.contains(&row.ppid)
                || responsibility
                    .get(&row.pid)
                    .is_some_and(|pid| owned.contains(pid))
            {
                owned.insert(row.pid);
            }
        }
        if owned.len() == count {
            break;
        }
    }
}

fn describe(foreign: &[(u32, f64, String)]) -> String {
    foreign
        .iter()
        .take(5)
        .map(|(pid, cores, comm)| format!("pid {pid} {:.0}% {comm}", cores * 100.0))
        .collect::<Vec<_>>()
        .join("; ")
}

fn claimed_devices<'a>(
    rows: &[PsRow],
    claims: &'a [SimClaim],
    service_name: &impl Fn(u32) -> Option<String>,
) -> Vec<(u32, &'a SimClaim)> {
    if claims.is_empty() {
        return Vec::new();
    }
    let uid = unsafe { libc::getuid() };
    rows.iter()
        .filter(|row| row.uid == uid && !row.zombie && row.comm.ends_with("launchd_sim"))
        .filter_map(|row| {
            let name = service_name(row.pid)?;
            let udid = name.strip_prefix("com.apple.CoreSimulator.SimDevice.")?;
            claims
                .iter()
                .find(|claim| claim.udid.eq_ignore_ascii_case(udid))
                .map(|claim| (row.pid, claim))
        })
        .collect()
}

type CpuSample = Vec<(u32, f64, String)>;

pub(super) enum Admission {
    Sampling(String),
    Quiet,
    Noise(String),
}

#[cfg(target_os = "macos")]
impl Drop for Monitor {
    fn drop(&mut self) {
        self.set_background_jobs(false);
    }
}

#[cfg(target_os = "macos")]
impl Monitor {
    fn set_background_jobs(&mut self, enabled: bool) {
        if std::mem::replace(&mut self.background_jobs, enabled)
            && !enabled
            && let Err(error) = crate::governor::quiet_priority::release(&self.window_id)
        {
            eprintln!("[tm window] quiet background priority release failed: {error:#}");
        }
    }
}

impl Monitor {
    pub(super) fn new(foreign_cores: f64, system_cores: f64, window_id: &str) -> Self {
        Self {
            previous: HashMap::new(),
            sampled: Instant::now() - Duration::from_secs(1),
            foreign_cores,
            system_cores,
            reported: HashSet::new(),
            owner: SimulatorOwner::new(
                std::env::var("TM_SESSION").ok().as_deref(),
                std::process::id(),
            ),
            window_id: window_id.into(),
            granted: false,
            #[cfg(target_os = "macos")]
            background_jobs: false,
            last_blocker_report: None,
            prepared_members: Vec::new(),
        }
    }

    pub(super) fn start(
        foreign_cores: f64,
        system_cores: f64,
        grant: &str,
        #[cfg(target_os = "macos")] background_jobs: bool,
    ) -> Self {
        eprintln!(
            "[tm window] quiet host sample at grant: {}; observing outside-tree CPU each second",
            load()
        );
        let mut monitor = Self::new(foreign_cores, system_cores, grant);
        monitor.granted = true;
        #[cfg(target_os = "macos")]
        {
            monitor.background_jobs = background_jobs;
        }
        if let Err(error) = monitor.observe(None, &HashMap::new(), None) {
            eprintln!("[tm window] quiet intrusion observation unavailable: {error}");
        }
        monitor
    }

    /// `sampling` is false while the request cannot be admitted ahead of another
    /// quiet request, so a scan could not change its place: it spawns no `ps`
    /// (on a busy host each scan costs CPU the running quiet window would see)
    /// and drops the baseline, so the sample taken when it reaches the front
    /// covers a fresh interval instead of an average over the whole wait.
    pub(super) fn admission_wait(
        &mut self,
        sampling: bool,
        predecessor: Option<&WindowEntry>,
    ) -> Admission {
        let waiting = || Admission::Sampling("waiting for a quiet outside-tree CPU sample".into());
        #[cfg(target_os = "macos")]
        self.set_background_jobs(
            sampling && crate::governor::quiet_priority::prepare(&self.window_id),
        );
        if !sampling {
            self.previous.clear();
            return waiting();
        }
        match self.observe(None, &HashMap::new(), predecessor) {
            Ok(Some(foreign)) if foreign.is_empty() => Admission::Quiet,
            Ok(Some(foreign)) => Admission::Noise(format!(
                "waiting for quiet host; outside-tree processes using over {:.0}% of a core (system processes over {:.0}%): {}",
                self.foreign_cores * 100.0,
                self.system_cores * 100.0,
                describe(&foreign)
            )),
            Ok(None) => waiting(),
            Err(error) => Admission::Sampling(format!(
                "quiet outside-tree CPU sample unavailable: {error}"
            )),
        }
    }

    pub(super) fn take_prepared_members(&mut self) -> Vec<(u32, u64)> {
        std::mem::take(&mut self.prepared_members)
    }

    pub(super) fn tick(&mut self, pgid: u32, anchored: &Mutex<HashMap<u32, u64>>) {
        if self.sampled.elapsed() < Duration::from_secs(1) {
            return;
        }
        let anchored = anchored
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Err(error) = self.observe(Some(pgid), &anchored, None) {
            eprintln!("[tm window] quiet intrusion observation unavailable: {error}");
        }
    }

    fn observe(
        &mut self,
        pgid: Option<u32>,
        anchored: &HashMap<u32, u64>,
        predecessor: Option<&WindowEntry>,
    ) -> anyhow::Result<Option<CpuSample>> {
        if self.sampled.elapsed() < Duration::from_secs(1) {
            return Ok(None);
        }
        let rows = match scan_ps() {
            Ok(rows) => rows,
            Err(error) => {
                self.sampled = Instant::now();
                self.previous.clear();
                return Err(error);
            }
        };
        let sampled = Instant::now();
        let elapsed = sampled.duration_since(self.sampled).as_secs_f64();
        // xpc workers inherit workload responsibility instead of process ancestry.
        let uid = unsafe { libc::getuid() };
        let responsibility: HashMap<_, _> = rows
            .iter()
            .filter(|row| row.uid == uid && !row.zombie)
            .filter_map(|row| responsible_pid(row.pid).map(|pid| (row.pid, pid)))
            .collect();
        let mut owned = HashSet::from([std::process::id()]);
        if let Some(grant) = predecessor
            .filter(|grant| crate::windows::holder_alive(grant.holder_pid, grant.holder_started_ms))
        {
            owned.insert(grant.holder_pid);
            owned.extend(rows.iter().filter_map(|row| {
                (Some(row.pgid) == grant.pgid && !row.zombie).then_some(row.pid)
            }));
            owned.extend(self.prepared_members.iter().filter_map(|&(pid, start)| {
                (crate::windows::process_started_ms(pid) == Some(start)).then_some(pid)
            }));
            extend_workload(&rows, &responsibility, &mut owned);
            self.prepared_members = rows
                .iter()
                .filter(|row| owned.contains(&row.pid) && row.uid == uid && !row.zombie)
                .filter_map(|row| {
                    crate::windows::process_started_ms(row.pid).map(|start| (row.pid, start))
                })
                .collect();
        }
        if self.granted {
            let state = match crate::windows::snapshot() {
                Ok(state) => state,
                Err(error) => {
                    self.sampled = Instant::now();
                    self.previous.clear();
                    return Err(error);
                }
            };
            if let Some(grant) = state.grants.iter().find(|entry| entry.id == self.window_id) {
                owned.extend(
                    grant
                        .members
                        .iter()
                        .filter(|&&(pid, start)| {
                            crate::windows::process_started_ms(pid) == Some(start)
                        })
                        .map(|&(pid, _)| pid),
                );
            }
        }
        owned.extend(
            rows.iter()
                .filter(|row| Some(row.pgid) == pgid)
                .map(|row| row.pid),
        );
        let claims = session_resources::read_sim_claims().unwrap_or_default();
        let devices = claimed_devices(&rows, &claims, &|pid| {
            crate::process_env::process_env_value(pid, b"XPC_SERVICE_NAME")
        });
        let predecessor_owner = predecessor.map(SimulatorOwner::for_entry);
        for (pid, claim) in devices {
            if self.owner.owns(claim)
                || predecessor_owner
                    .as_ref()
                    .is_some_and(|owner| owner.owns(claim))
            {
                owned.insert(pid);
            }
        }
        extend_workload(&rows, &responsibility, &mut owned);
        #[cfg(target_os = "macos")]
        if self.background_jobs
            && let Err(error) = crate::governor::quiet_priority::apply(
                &self.window_id,
                &rows,
                &owned,
                &live_records(),
            )
        {
            eprintln!("[tm window] quiet background priority unavailable: {error:#}");
        }
        // a host that runs outside work at background priority during quiet
        // grants accepts e-core work beside them, so it is not noise.
        #[cfg(target_os = "macos")]
        if self.background_jobs {
            owned.extend(crate::governor::quiet_priority::background(&rows));
            // a short-lived child exits before its own priority can be read.
            extend_workload(&rows, &responsibility, &mut owned);
        }
        let baseline = self.previous.is_empty();
        let foreign = self.classify(
            &rows,
            &owned,
            &self.previous,
            baseline,
            anchored,
            &|pid, known| crate::windows::process_started_ms(pid) == Some(known),
            elapsed,
        );
        let blocker_report_due = self
            .last_blocker_report
            .is_none_or(|last| sampled.duration_since(last) >= Duration::from_secs(15));
        if !baseline && (self.granted || blocker_report_due) {
            let limit = if self.granted { foreign.len() } else { 1 };
            let intruders: Vec<_> = foreign
                .iter()
                .take(limit)
                .filter_map(|(pid, cores, _)| {
                    let row = rows.iter().find(|row| row.pid == *pid)?;
                    let start = row.started?;
                    self.reported.insert((*pid, start)).then_some((row, *cores))
                })
                .collect();
            if !intruders.is_empty() {
                let label = if self.granted {
                    "interferer"
                } else {
                    self.last_blocker_report = Some(sampled);
                    "admission blocker"
                };
                let ownership = OwnershipSnapshot::read();
                for (row, cores) in intruders {
                    eprintln!(
                        "[tm window] quiet {label} {}",
                        self.intruder_receipt(row, cores, &rows, &ownership)
                    );
                }
            }
        }
        self.previous = counters(&rows);
        self.sampled = sampled;
        // no baseline, including after a failed scan, is evidence of quiet.
        Ok((!baseline).then_some(foreign))
    }

    fn intruder_receipt(
        &self,
        row: &PsRow,
        cores: f64,
        rows: &[PsRow],
        ownership: &OwnershipSnapshot,
    ) -> serde_json::Value {
        let records = &ownership.records;
        let jobs = &ownership.jobs;
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut pending = vec![row.pid];
        let mut session = None;
        let mut scheduled_command = None;
        let mut launchd_job = None;
        while let Some(pid) = pending.pop() {
            if !visited.insert(pid) {
                continue;
            }
            let Some(ancestor) = rows.iter().find(|row| row.pid == pid) else {
                continue;
            };
            let responsible = responsible_pid(pid).filter(|pid| *pid > 1);
            pending.extend(responsible);
            if ancestor.ppid > 0 {
                pending.push(ancestor.ppid);
            }
            let [claimed, env_scheduled, env_launchd] = crate::process_env::process_env_values(
                pid,
                [
                    b"TM_SESSION",
                    b"TM_SCHEDULED_COMMAND_ID",
                    b"XPC_SERVICE_NAME",
                ],
            )
            .unwrap_or([None, None, None]);
            if session.is_none() {
                session = claimed.clone().or_else(|| {
                    records
                        .iter()
                        .find(|record| {
                            (record.pid == pid || record.wrapper_pid == Some(pid))
                                && crate::process_env::process_matches_session_start(
                                    pid,
                                    record.started_at_ms,
                                )
                        })
                        .map(|record| record.id.clone())
                });
            }
            if scheduled_command.is_none() {
                scheduled_command = env_scheduled;
            }
            if launchd_job.is_none() {
                launchd_job = env_launchd
                    .filter(|name| name != "0")
                    .or_else(|| jobs.get(&pid).cloned());
            }
            let arguments = self
                .granted
                .then(|| crate::process_env::process_arguments(pid))
                .transpose();
            chain.push(serde_json::json!({
                "pid": pid,
                "ppid": ancestor.ppid,
                "responsible_pid": responsible,
                "command": ancestor.comm,
                "argv": arguments.as_ref().ok().and_then(Option::as_ref).map(|args| args.iter()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned()).collect::<Vec<_>>()),
                "argv_error": arguments.err().map(|error| error.to_string()),
                "session": claimed,
            }));
        }
        serde_json::json!({
            "observed_at_ms": crate::events::now_ms(),
            "grant": self.granted.then_some(&self.window_id),
            "request": (!self.granted).then_some(&self.window_id),
            "pid": row.pid,
            "ppid": row.ppid,
            "started": row.started,
            "cpu_percent": cores * 100.0,
            "session_slug": records.iter().find(|record| Some(&record.id) == session.as_ref()).and_then(|record| record.slug.as_deref()),
            "session": session,
            "scheduled_command": scheduled_command,
            "launchd_job": launchd_job,
            "responsible_pid": responsible_pid(row.pid),
            "ancestry": chain,
        })
    }

    /// processes outside the admitted tree burning enough CPU in one sample
    /// to count as contention, heaviest first. tree-rooted workload trips
    /// the low floor; launchd-rooted system processes (ppid 0 or 1) trip
    /// the higher system floor instead. on the first sample (`baseline`)
    /// every row only seeds the counters.
    #[allow(clippy::too_many_arguments)]
    fn classify(
        &self,
        rows: &[PsRow],
        owned: &HashSet<u32>,
        previous: &HashMap<(u32, u64), u64>,
        baseline: bool,
        anchored: &HashMap<u32, u64>,
        anchored_current: &impl Fn(u32, u64) -> bool,
        elapsed_secs: f64,
    ) -> Vec<(u32, f64, String)> {
        // init-rooted processes are usually resident services (device, file,
        // sync services, the tm daemon), so their baseline CPU never blocks a
        // grant; a launchd child holding half a core is still contention. an
        // active service's working children count through their own parent at
        // the lower floor.
        let mut foreign: Vec<_> = rows
            .iter()
            .filter(|row| !row.zombie && !owned.contains(&row.pid))
            .filter_map(|row| {
                let start = row.started?;
                if baseline
                    || anchored
                        .get(&row.pid)
                        .is_some_and(|known| anchored_current(row.pid, *known))
                {
                    return None;
                }
                // after a successful snapshot, a new identity contributes its
                // whole CPU lifetime. a failed snapshot instead resets the baseline.
                let before = previous.get(&(row.pid, start)).copied().unwrap_or(0);
                let cores = row.cpu_cs.saturating_sub(before) as f64 / 100.0 / elapsed_secs;
                let floor = if row.ppid > 1 {
                    self.foreign_cores
                } else {
                    self.system_cores
                };
                (cores >= floor).then_some((row.pid, cores, row.comm.clone()))
            })
            .collect();
        foreign.sort_by(|a, b| b.1.total_cmp(&a.1));
        foreign
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_resources::SimClaim;

    fn row(pid: u32, ppid: u32, comm: &str) -> PsRow {
        PsRow {
            pid,
            ppid,
            pgid: pid,
            uid: unsafe { libc::getuid() },
            zombie: false,
            stopped: false,
            cpu_cs: 0,
            started: Some(1),
            comm: comm.into(),
        }
    }

    fn claim(udid: &str, session: &str) -> SimClaim {
        SimClaim {
            udid: udid.into(),
            name: "iPhone".into(),
            session: session.into(),
            claimed_at: 1,
        }
    }

    #[test]
    fn intruder_receipt_attributes_a_live_child_without_reading_environment_into_output() {
        if std::env::var_os("TM_QUIET_PROOF_CHILD").is_some() {
            use std::io::Read;
            let _ = std::io::stdin().read_exact(&mut [0]);
            return;
        }
        let executable = std::env::current_exe().expect("test executable");
        let mut child = std::process::Command::new(&executable)
            .args(["--exact", "commands::window::quiet::tests::intruder_receipt_attributes_a_live_child_without_reading_environment_into_output"])
            .env("TM_QUIET_PROOF_CHILD", "1")
            .env("TM_SESSION", "quiet-proof-owner")
            .env("TM_SCHEDULED_COMMAND_ID", "quiet-proof-schedule")
            .env("QUIET_PROOF_SECRET", "must-not-appear")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("start owned child");
        let rows = scan_ps().expect("process snapshot");
        let row = rows
            .iter()
            .find(|row| row.pid == child.id())
            .expect("child row");
        let ownership = OwnershipSnapshot::read();
        let mut monitor = Monitor::new(0.05, 0.5, "quiet-proof-window");
        let blocker = monitor.intruder_receipt(row, 0.25, &rows, &ownership);
        monitor.granted = true;
        let receipt = monitor.intruder_receipt(row, 0.25, &rows, &ownership);
        child.kill().expect("end owned child");
        child.wait().expect("reap owned child");
        assert_eq!(blocker["request"], "quiet-proof-window");
        assert_eq!(blocker["session"], "quiet-proof-owner");
        assert!(blocker["ancestry"][0]["argv"].is_null());
        assert_eq!(receipt["grant"], "quiet-proof-window");
        assert_eq!(receipt["session"], "quiet-proof-owner");
        assert_eq!(receipt["scheduled_command"], "quiet-proof-schedule");
        assert_eq!(receipt["ppid"], std::process::id());
        assert_eq!(receipt["cpu_percent"], 25.0);
        assert_eq!(
            receipt["ancestry"][0]["argv"][0],
            executable.to_string_lossy().as_ref()
        );
        assert_eq!(receipt["ancestry"][1]["pid"], std::process::id());
        assert!(!receipt.to_string().contains("must-not-appear"));
    }

    #[test]
    fn only_simulators_the_command_session_claimed_are_its_own_load() {
        let rows = [
            row(10, 1, "/x/launchd_sim"),
            row(11, 1, "/x/launchd_sim"),
            row(12, 1, "/usr/bin/git"),
        ];
        let service = |pid: u32| {
            Some(match pid {
                10 => "com.apple.CoreSimulator.SimDevice.AAAA".to_string(),
                _ => "com.apple.CoreSimulator.SimDevice.BBBB".to_string(),
            })
        };
        let claims = [claim("AAAA", "m1"), claim("BBBB", "m2")];
        let owner = SimulatorOwner::new(Some("m1"), 0);
        assert_eq!(
            claimed_devices(&rows, &claims, &service)
                .into_iter()
                .filter(|(_, claim)| owner.owns(claim))
                .map(|(pid, _)| pid)
                .collect::<Vec<_>>(),
            vec![10]
        );
    }
}
