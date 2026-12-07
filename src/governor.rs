//! Process ownership, durable pause custody and status for the configured load policy.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config_engine::LoadGovernorSettings;
use crate::process_classifier::{comm_base, is_heavy_job};
use crate::session::{ScopeFilter, SessionRecord};

#[path = "placement_metrics.rs"]
mod placement_metrics;

#[path = "governor_policy.rs"]
mod policy;

#[cfg(target_os = "macos")]
#[path = "governor_quiet.rs"]
pub(crate) mod quiet_priority;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PausedProcess {
    pid: u32,
    started_at_ms: u64,
    /// retain the root identity for fork discovery without stopping its timer.
    #[serde(default)]
    supervisor: bool,
}

impl PausedProcess {
    fn signal(&self, signal: i32) -> anyhow::Result<()> {
        let start = crate::session_resources::process_start_ms(self.pid);
        // a live pid whose start time cannot be read may still be the process
        // this ledger stopped; erroring keeps its record for the next retry.
        if cfg!(target_os = "macos") && start.is_none() && crate::session::pid_is_live(self.pid) {
            anyhow::bail!("pid {} start time unreadable; pause record kept", self.pid);
        }
        // a dead or recycled pid is no longer this ledger's process.
        if start != Some(self.started_at_ms) {
            return Ok(());
        }
        // sigcont releases a process this ledger stopped, so the marker never
        // excuses it: skipping would drop the record and leave it stopped.
        if signal != libc::SIGCONT
            && crate::process_env::process_markers(self.pid).is_some_and(|m| m.user_owned)
        {
            anyhow::bail!("pid {} now carries the user-owned marker", self.pid);
        }
        let rc = unsafe { libc::kill(self.pid as libc::pid_t, signal) };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error.into());
            }
        }
        Ok(())
    }
}

pub(crate) fn paused_jobs() -> anyhow::Result<u32> {
    let mut ledger = PauseLedger::default();
    ledger.read()?;
    Ok(ledger.jobs.len().try_into().unwrap_or(u32::MAX))
}

#[derive(Debug, Default)]
struct PauseLedger {
    jobs: HashMap<u32, Vec<PausedProcess>>,
}

impl PauseLedger {
    fn path() -> anyhow::Result<std::path::PathBuf> {
        crate::home_layout::GOVERNOR_PAUSES.path()
    }

    fn persist(&self) -> anyhow::Result<()> {
        crate::paths::atomic_write_private(&Self::path()?, &serde_json::to_vec(&self.jobs)?)
    }

    fn read(&mut self) -> anyhow::Result<()> {
        match std::fs::read(Self::path()?) {
            Ok(bytes) => self.jobs = serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn recover(&mut self) -> anyhow::Result<()> {
        self.read()?;
        let roots: Vec<_> = self.jobs.keys().copied().collect();
        let mut first_error = None;
        for root in roots {
            if let Err(error) = self.resume(root) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn pause(&mut self, root: u32, members: &[&ProcessRawEntry]) -> anyhow::Result<bool> {
        let quiet_background = cfg!(target_os = "macos")
            && crate::windows::configured_local_policy()
                .is_ok_and(|policy| policy.quiet_background_jobs);
        // registration and signalling share the admission lock. a holder that
        // registered after the process snapshot must still keep its timer and
        // cleanup running. protect the exact holder, never its workload.
        // the callers waiting for a window must also report its result after
        // the holder finishes, even while the workload remains paused.
        crate::windows::with_gate(|state| {
            if quiet_background
                && state
                    .grants
                    .iter()
                    .any(|entry| entry.kind == crate::windows::WindowKind::Quiet)
            {
                return Ok(false);
            }
            let mut supervisors: HashSet<_> = state
                .pending
                .iter()
                .chain(&state.grants)
                .chain(&state.released)
                .map(|entry| (entry.holder_pid, entry.holder_started_ms))
                .collect();
            supervisors.extend(window_ancestors(state));
            // a member published after the snapshot is still never stopped.
            supervisors.extend(crate::windows::quiet_members(state));
            self.pause_under_gate(root, members, &supervisors)?;
            Ok(true)
        })?
    }

    fn pause_under_gate(
        &mut self,
        root: u32,
        members: &[&ProcessRawEntry],
        supervisors: &HashSet<(u32, u64)>,
    ) -> anyhow::Result<()> {
        let previous = self.jobs.get(&root).cloned().unwrap_or_default();
        let mut retained = previous.clone();
        for target in &mut retained {
            if !target.supervisor && supervisors.contains(&(target.pid, target.started_at_ms)) {
                // recover a holder or caller stopped by an older pause
                // while preserving custody of every stopped workload descendant.
                target.signal(libc::SIGCONT)?;
                target.supervisor = true;
            }
        }
        // a paused root that a window later registered beneath is a
        // protected ancestor, absent from the governable members; it is
        // recovered above rather than rejected.
        anyhow::ensure!(
            members.iter().any(|member| member.pid == root)
                || retained
                    .iter()
                    .any(|target| target.pid == root && target.supervisor),
            "job root is not governable"
        );
        let mut targets = Vec::new();
        for member in members {
            let pid = member.pid;
            // a member that exited between ps and its identity read has no
            // start time: nothing is left to stop, and its pid could be reused.
            // a busy build churns compilers every tick, so failing the whole
            // job here left the hottest job running under any load.
            let Some(started_at_ms) = member.started_at_ms else {
                anyhow::ensure!(pid != root, "job root {root} identity unavailable");
                continue;
            };
            if previous
                .iter()
                .any(|target| target.pid == pid && target.started_at_ms == started_at_ms)
            {
                continue;
            }
            anyhow::ensure!(!member.stopped, "pid {pid} is already stopped or exited");
            targets.push(PausedProcess {
                pid,
                started_at_ms,
                supervisor: supervisors.contains(&(pid, started_at_ms)),
            });
        }
        // persist intent first: a crash between any two signals is recoverable.
        if targets.is_empty() && retained == previous {
            return Ok(());
        }
        self.jobs.insert(
            root,
            retained
                .into_iter()
                .chain(targets.iter().cloned())
                .collect(),
        );
        if let Err(error) = self.persist() {
            if previous.is_empty() {
                self.jobs.remove(&root);
            } else {
                self.jobs.insert(root, previous);
            }
            return Err(error);
        }
        for target in targets {
            if target.supervisor {
                continue;
            }
            if let Err(error) = target.signal(libc::SIGSTOP) {
                self.resume(root)?;
                return Err(error);
            }
        }
        Ok(())
    }

    fn resume(&mut self, root: u32) -> anyhow::Result<()> {
        let Some(targets) = self.jobs.get(&root) else {
            return Ok(());
        };
        // children first, supervisor last. one failing member must not leave
        // the rest stopped, so every member is attempted; the whole record is
        // retained for retry because a repeated sigcont is harmless.
        let mut failed = 0usize;
        let mut first_error = None;
        for target in targets.iter().rev() {
            if target.supervisor {
                continue;
            }
            if let Err(error) = target.signal(libc::SIGCONT) {
                failed += 1;
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            return Err(error.context(format!("{failed} of job {root}'s members still stopped")));
        }
        self.jobs.remove(&root);
        self.persist()
    }
}

/// the live ancestors of every registered window holder. the process snapshot
/// predates a registration made while the governor prepares a stop, so the
/// chain is read from the kernel under the admission gate, with the same
/// 40-hop reach as the snapshot's timing ancestors. a holder whose pid was
/// recycled owns no chain.
fn window_ancestors(state: &crate::windows::WindowState) -> HashSet<(u32, u64)> {
    let mut ancestors = HashSet::new();
    for entry in state
        .pending
        .iter()
        .chain(&state.grants)
        .chain(&state.released)
        .filter(|entry| crate::windows::holder_alive(entry.holder_pid, entry.holder_started_ms))
    {
        let mut pid = entry.holder_pid;
        for _ in 0..40 {
            let Some(parent) = crate::session::pid_parent(pid).filter(|parent| *parent > 1) else {
                break;
            };
            let Some(started_ms) = crate::windows::process_started_ms(parent) else {
                break;
            };
            if !ancestors.insert((parent, started_ms)) {
                break;
            }
            pid = parent;
        }
    }
    ancestors
}

/// process start times from ps drift by a second or two between readers.
const LOCK_START_TOLERANCE_MS: u64 = 2_000;

#[derive(Deserialize)]
struct LockIdentity {
    pid: u32,
    start: u64,
}

/// the processes holding a shared lock under `dirs`: for each lock directory
/// its newest generation, unless released, names an owner and the compiler
/// groups it registered. an unreadable record holds nothing.
///
/// lock entries appear by link and leave by removal, so a lock directory whose
/// mtime is unchanged holds what it held last tick; a host keeps every old
/// generation, and re-listing them all held the governor tick for seconds.
fn shared_lock_holders(dirs: &[String]) -> Vec<(u32, u64)> {
    type Read = (std::time::SystemTime, Vec<(u32, u64)>);
    static READ: std::sync::LazyLock<StdMutex<HashMap<std::path::PathBuf, Read>>> =
        std::sync::LazyLock::new(Default::default);
    let home = std::env::var("HOME").unwrap_or_default();
    let mut previous = READ
        .lock()
        .map(|mut read| std::mem::take(&mut *read))
        .unwrap_or_default();
    let mut current = HashMap::new();
    let mut holders = Vec::new();
    for dir in dirs {
        let dir = dir.strip_prefix("~/").map_or_else(
            || std::path::PathBuf::from(dir),
            |rest| std::path::Path::new(&home).join(rest),
        );
        let Ok(locks) = std::fs::read_dir(dir) else {
            continue;
        };
        for lock in locks.flatten() {
            let path = lock.path();
            let Ok(modified) = lock.metadata().and_then(|meta| meta.modified()) else {
                continue;
            };
            let held = match previous.remove(&path) {
                Some((at, held)) if at == modified => held,
                _ => lock_generation_holders(&path),
            };
            holders.extend_from_slice(&held);
            current.insert(path, (modified, held));
        }
    }
    if let Ok(mut read) = READ.lock() {
        *read = current;
    }
    holders
}

fn lock_generation_holders(lock: &std::path::Path) -> Vec<(u32, u64)> {
    let Ok(entries) = std::fs::read_dir(lock) else {
        return Vec::new();
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let Some(newest) = names
        .iter()
        .filter_map(|name| name.split_once('.'))
        .filter(|(number, _)| number.len() == 12)
        .map(|(number, _)| number)
        .max()
    else {
        return Vec::new();
    };
    let released = format!("{newest}.released");
    if names.contains(&released) {
        return Vec::new();
    }
    let prefix = format!("{newest}.");
    names
        .iter()
        .filter(|name| {
            name.strip_prefix(&prefix)
                .is_some_and(|kind| kind == "owner" || kind.starts_with("child."))
        })
        .filter_map(|name| {
            let bytes = std::fs::read(lock.join(name)).ok()?;
            let identity = serde_json::from_slice::<LockIdentity>(&bytes).ok()?;
            Some((identity.pid, identity.start))
        })
        .collect()
}

/// an unknown start time matches on pid alone.
fn names_lock_holder(pid: u32, started_at_ms: Option<u64>, holders: &[(u32, u64)]) -> bool {
    holders.iter().any(|(holder, start)| {
        *holder == pid
            && started_at_ms
                .is_none_or(|started| started.abs_diff(*start) <= LOCK_START_TOLERANCE_MS)
    })
}

fn user_owned_process(proc: &ProcessRawEntry) -> bool {
    proc.user_owned || proc.independent || proc.args.contains("USER_OWNED_DO_NOT_KILL")
}

fn user_owned_session_command(session: &SessionRecord) -> bool {
    matches!(session.harness, crate::harness::Harness::Shell)
        && session
            .command
            .iter()
            .flat_map(|arg| arg.split_whitespace())
            .any(|word| {
                word.trim_matches(['\'', '"', ';'])
                    .strip_prefix("USER_OWNED_DO_NOT_KILL=")
                    .is_some_and(|value| !value.is_empty() && value != "0")
            })
}

/// the configured `load_governor` process rules, compiled once per tick.
struct ProcessMatcher {
    command: Option<regex::Regex>,
    args: Option<regex::Regex>,
    unless_command: Option<regex::Regex>,
}

impl ProcessMatcher {
    fn new(rule: &crate::config_engine::ProcessRule) -> Result<Self, String> {
        let [command, args, unless_command] = rule.compile()?;
        Ok(Self {
            command,
            args,
            unless_command,
        })
    }

    fn matches(&self, proc: &ProcessRawEntry) -> bool {
        self.command
            .as_ref()
            .is_none_or(|re| re.is_match(&proc.comm_base))
            && self.args.as_ref().is_none_or(|re| re.is_match(&proc.args))
            && !self
                .unless_command
                .as_ref()
                .is_some_and(|re| re.is_match(&proc.comm_base))
    }
}

#[derive(Default)]
struct Protection {
    protect: Vec<ProcessMatcher>,
    pass_through: Vec<ProcessMatcher>,
}

impl Protection {
    fn from_settings(settings: &LoadGovernorSettings) -> Self {
        // configuration validation rejects an invalid rule before it loads.
        let compile = |rules: &[crate::config_engine::ProcessRule]| {
            rules
                .iter()
                .filter_map(|rule| ProcessMatcher::new(rule).ok())
                .collect()
        };
        Self {
            protect: compile(&settings.protect),
            pass_through: compile(&settings.pass_through),
        }
    }

    fn protects(&self, proc: &ProcessRawEntry) -> bool {
        self.protect.iter().any(|rule| rule.matches(proc))
    }

    fn passes(&self, proc: &ProcessRawEntry) -> bool {
        self.pass_through.iter().any(|rule| rule.matches(proc))
    }
}

pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(15);

/// git network transport and its carriers must keep draining protocol pipes
/// while heavy checks pause. local git stays governable.
fn is_git_transport(proc: &ProcessRawEntry) -> bool {
    match proc.comm_base.as_str() {
        "git-receive-pack" | "git-upload-pack" | "git-upload-archive" => true,
        "ssh" => {
            let args = &proc.args;
            args.contains("git-receive-pack")
                || args.contains("git-upload-pack")
                || args.contains("git-upload-archive")
        }
        "git" => proc
            .argv
            .as_deref()
            .is_some_and(git_runs_network_subcommand_argv),
        base if base.starts_with("git-remote-") => true,
        _ => false,
    }
}

/// the first positional argv element of a git command line is its subcommand;
/// global flags and their values come first. argv carries kernel boundaries:
/// a `-C` path with spaces is one element, where flattened `ps` text would
/// split it into words and hide a push behind its own checkout path.
fn git_runs_network_subcommand_argv(argv: &[String]) -> bool {
    let mut words = argv.iter().map(String::as_str);
    if words.next().is_none() {
        return false;
    }
    while let Some(word) = words.next() {
        if word.starts_with('-') && word.len() > 1 {
            // a value-taking flag consumes the next word unless joined by `=`.
            if !word.contains('=')
                && matches!(
                    word,
                    "-C" | "-c"
                        | "--git-dir"
                        | "--work-tree"
                        | "--namespace"
                        | "--super-prefix"
                        | "--config-env"
                )
            {
                words.next();
            }
            continue;
        }
        return matches!(
            word,
            "push"
                | "fetch"
                | "pull"
                | "clone"
                | "ls-remote"
                | "send-pack"
                | "fetch-pack"
                | "receive-pack"
                | "upload-pack"
        );
    }
    false
}

/// quiet windows are isolated measurements; ordinary admission is governable.
fn is_quiet_work(proc: &ProcessRawEntry) -> bool {
    proc.comm_base == "tm" && crate::windows::argv_is_quiet_window(&proc.args)
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LoadGovernorStatus {
    pub machine_id: String,
    pub machine_label: String,
    pub load: Option<crate::machine::MachineLoad>,
    pub governor: GovernorSettingsSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct GovernorSettingsSummary {
    pub enabled: bool,
    pub floor_idle_percent: f64,
    pub ceiling_peer_idle_percent: f64,
    pub sustained_window_seconds: u64,
    pub cooldown_seconds: u64,
    pub idle_alert_threshold_percent: f64,
    pub idle_alert_window_seconds: u64,
    pub idle_alert_cooldown_seconds: u64,
    pub heavy_classes: Vec<String>,
    pub sustained_start_ms: Option<u64>,
    pub last_action_ms: Option<u64>,
    pub last_cleared_ms: Option<u64>,
    /// jobs paused by the governor, including jobs that have since resumed.
    pub jobs: Vec<GovernedJob>,
    pub recent_actions: Vec<GovernorHistoryEntry>,
    /// subscription routing capacity at the last idle-fleet check; the alert
    /// fires only while it holds.
    #[serde(default)]
    pub idle_quota_healthy: Option<bool>,
    /// per-machine idle windows the fleet alert is accumulating.
    #[serde(default)]
    pub idle_windows: Vec<IdleWindowSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct IdleWindowSummary {
    pub machine_id: String,
    pub window_start_ms: u64,
    pub mean_idle_percent: f64,
    pub last_alert_ms: Option<u64>,
}

/// one job the governor has acted on, keyed by its root: the topmost process
/// of the job below the owning session's agent.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct GovernedJob {
    pub root_pid: u32,
    pub comm: String,
    pub session_id: String,
    pub session_slug: Option<String>,
    pub heavy_kind: String,
    #[serde(default)]
    pub deadline_bound: bool,
    pub warned_at_ms: u64,
    pub paused_at_ms: Option<u64>,
    pub target_peer_id: Option<String>,
    pub target_peer_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct GovernorHistoryEntry {
    pub ts_ms: u64,
    /// "pause", "resume", "job_exited"
    pub action: String,
    pub pid: u32,
    pub comm: String,
    pub session_id: String,
    pub session_slug: Option<String>,
    pub reason: String,
    pub self_cpu_idle: f64,
    pub peer_id: Option<String>,
    pub peer_cpu_idle: Option<f64>,
}

const IDLE_SAMPLE_FRESHNESS_MS: u64 = 60_000;

#[derive(Debug, Default)]
struct FleetIdleTracker {
    machines: std::collections::BTreeMap<String, policy::IdleHistory>,
    quota_healthy: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdleAlertReceipt {
    at_ms: u64,
    alert: crate::commands::alert::AlertRequest,
    pending: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct IdleAlertLedger {
    machines: HashMap<String, IdleAlertReceipt>,
}

impl IdleAlertLedger {
    fn read(path: &std::path::Path) -> anyhow::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn persist(&self, path: &std::path::Path) -> anyhow::Result<()> {
        crate::paths::atomic_write_private(path, &serde_json::to_vec(self)?)
    }

    fn reserve(
        &mut self,
        id: &str,
        alert: crate::commands::alert::AlertRequest,
        now: u64,
        cooldown: u64,
    ) {
        if let Some(receipt) = self.machines.get(id)
            && (receipt.pending || now.saturating_sub(receipt.at_ms) < cooldown)
        {
            return;
        }
        self.machines.insert(
            id.to_string(),
            IdleAlertReceipt {
                at_ms: now,
                alert,
                pending: true,
            },
        );
    }

    async fn deliver(
        alerts: &[(String, crate::commands::alert::AlertRequest)],
        cooldown_ms: u64,
    ) -> anyhow::Result<Self> {
        let path = crate::home_layout::GOVERNOR_IDLE_ALERTS.path()?;
        let mut ledger = Self::read(&path)?;
        for (id, alert) in alerts {
            ledger.reserve(id, alert.clone(), crate::events::now_ms(), cooldown_ms);
        }
        let needs_write = !alerts.is_empty() || ledger.machines.values().any(|r| r.pending);
        if needs_write {
            // persist the intent first and keep the mailbox key stable on retry.
            ledger.persist(&path)?;
            for (id, receipt) in ledger.machines.iter_mut().filter(|(_, r)| r.pending) {
                let key = format!("fleet-idle-{id}-{}", receipt.at_ms);
                let alert = receipt.alert.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::commands::alert::mail_machine_agent_keyed(
                        &alert,
                        "load-governor",
                        Some(&key),
                    )
                })
                .await
                {
                    Ok(Ok(recipient)) => {
                        receipt.pending = false;
                        receipt.at_ms = crate::events::now_ms();
                        tracing::info!(
                            recipient,
                            "[load-governor] mailed idle fleet warning to its agent"
                        );
                    }
                    Ok(Err(error)) => {
                        tracing::warn!("[load-governor] idle fleet alert failed: {error:#}")
                    }
                    Err(error) => tracing::warn!("[load-governor] idle fleet mail join: {error}"),
                }
            }
            if let Err(error) = ledger.persist(&path) {
                tracing::warn!("[load-governor] idle alert receipt write failed: {error:#}");
            }
        }
        Ok(ledger)
    }
}

#[derive(Debug, Default)]
struct GovernorInnerState {
    clocks: policy::Clocks,
    thresholds: policy::Thresholds,
    idle_thresholds: policy::IdleThresholds,
    jobs: HashMap<u32, GovernedJob>,
    recent_actions: VecDeque<GovernorHistoryEntry>,
    fleet_idle: FleetIdleTracker,
    recovered: bool,
    pauses: PauseLedger,
    /// each paused job's cpu use (percent of one core) when it was stopped,
    /// so recovery can tell how many jobs the current idle headroom absorbs.
    paused_cpu_percent: HashMap<u32, f64>,
}

impl GovernorInnerState {
    fn resume_job(
        &mut self,
        root: u32,
        now_ms: u64,
        cpu_idle: f64,
        reason: String,
    ) -> anyhow::Result<()> {
        self.pauses.resume(root)?;
        self.paused_cpu_percent.remove(&root);
        if let Some(job) = self.jobs.get_mut(&root) {
            job.paused_at_ms = None;
            let job = job.clone();
            self.record(history(now_ms, "resume", &job, reason, cpu_idle, None));
        }
        Ok(())
    }

    fn recover_from_policy_failure(&mut self, error: &anyhow::Error) {
        tracing::error!("[load-governor] policy failed: {error:#}");
        self.recover_pauses();
    }

    fn recover_pauses(&mut self) {
        if let Err(error) = self.pauses.recover() {
            tracing::error!("[load-governor] pause recovery failed: {error:#}");
        }
        self.paused_cpu_percent
            .retain(|pid, _| self.pauses.jobs.contains_key(pid));
        for job in self.jobs.values_mut() {
            if !self.pauses.jobs.contains_key(&job.root_pid) {
                job.paused_at_ms = None;
            }
        }
        self.clocks.sustained_start_ms = None;
        self.clocks.was_under_floor = false;
        self.clocks.recovery_start_ms = None;
    }

    fn record(&mut self, entry: GovernorHistoryEntry) {
        if let Err(error) = append_action_journal(&entry) {
            tracing::warn!("[load-governor] action journal write failed: {error:#}");
        }
        if self.recent_actions.len() >= 50 {
            self.recent_actions.pop_front();
        }
        self.recent_actions.push_back(entry);
    }
}

/// every pause and resume outlives the daemon: the in-memory list holds 50
/// entries and the ledger is emptied on resume, so this daily journal is the
/// only record of why a job was stopped.
fn append_action_journal(entry: &GovernorHistoryEntry) -> anyhow::Result<()> {
    use std::io::Write;
    let directory = crate::home_layout::GOVERNOR_ACTIONS.path()?;
    std::fs::create_dir_all(&directory)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(format!("{}.jsonl", entry.ts_ms / 86_400_000)))?;
    writeln!(file, "{}", serde_json::to_string(entry)?)?;
    Ok(())
}

fn history(
    now_ms: u64,
    action: &str,
    job: &GovernedJob,
    reason: String,
    self_cpu_idle: f64,
    peer: Option<&(String, String, f64)>,
) -> GovernorHistoryEntry {
    GovernorHistoryEntry {
        ts_ms: now_ms,
        action: action.to_string(),
        pid: job.root_pid,
        comm: job.comm.clone(),
        session_id: job.session_id.clone(),
        session_slug: job.session_slug.clone(),
        reason,
        self_cpu_idle,
        peer_id: peer.map(|p| p.0.clone()),
        peer_cpu_idle: peer.map(|p| p.2),
    }
}

#[derive(Default)]
pub struct LoadGovernor {
    state: tokio::sync::Mutex<GovernorInnerState>,
    placement_journal: StdMutex<placement_metrics::Journal>,
    // Fake-load hook for isolated integration tests. The only writer is the
    // debug-only `/api/test/mock-load` endpoint, so in release builds this
    // field is never touched.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    mock_cpu_idle: StdMutex<Option<f64>>,
}

async fn observe_world(
    state: &crate::serve::AppState,
) -> (Vec<ProcessRawEntry>, Vec<SessionRecord>) {
    let (processes, mut sessions, claim_holders) = tokio::task::spawn_blocking(|| {
        let claims = crate::session_resources::read_sim_claims().unwrap_or_default();
        let processes = snapshot_system_processes(&claims);
        let sessions = crate::session::list_stored_live_records(ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|record| crate::process_env::proven_session_wrapper(record).is_some())
        .collect::<Vec<_>>();
        (
            processes,
            sessions,
            claims.into_iter().map(|claim| claim.session).collect(),
        )
    })
    .await
    .unwrap_or_default();
    sessions.extend(crate::serve::governor_remote_claim_owners(state, &claim_holders).await);
    (processes, sessions)
}

impl LoadGovernor {
    pub async fn release_pauses(&self) {
        let mut inner = self.state.lock().await;
        if let Err(error) = inner.pauses.recover() {
            tracing::error!("[load-governor] shutdown recovery failed: {error:#}");
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Set a mock CPU idle percentage for isolated integration tests.
    /// Only reachable through the debug-only `/api/test/mock-load` endpoint.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn set_mock_cpu_idle(&self, idle: Option<f64>) {
        if let Ok(mut lock) = self.mock_cpu_idle.lock() {
            *lock = idle;
        }
    }

    /// Read mock CPU idle percentage if configured.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn mock_cpu_idle(&self) -> Option<f64> {
        self.mock_cpu_idle.lock().ok().and_then(|lock| *lock)
    }

    /// Get current governor status.
    pub async fn status(&self, state: &crate::serve::AppState) -> LoadGovernorStatus {
        let settings = load_governor_settings();
        let inner = self.state.lock().await;
        let mut jobs: Vec<_> = inner.jobs.values().cloned().collect();
        jobs.sort_by_key(|j| j.warned_at_ms);
        let mut recent_actions: Vec<_> = inner.recent_actions.iter().cloned().collect();
        recent_actions.reverse();

        LoadGovernorStatus {
            machine_id: state.machine.id().to_string(),
            machine_label: state.machine.current_label(),
            load: crate::serve::current_machine_load(state).await,
            governor: GovernorSettingsSummary {
                enabled: settings.enabled,
                floor_idle_percent: inner.thresholds.idle_floor_percent,
                ceiling_peer_idle_percent: inner.thresholds.peer_idle_floor_percent,
                sustained_window_seconds: inner.thresholds.sustained_window_seconds,
                cooldown_seconds: inner.thresholds.sustained_window_seconds,
                idle_alert_threshold_percent: inner.idle_thresholds.idle_alert_threshold_percent,
                idle_alert_window_seconds: inner.idle_thresholds.idle_alert_window_seconds,
                idle_alert_cooldown_seconds: inner.idle_thresholds.idle_alert_cooldown_seconds,
                heavy_classes: settings.heavy_classes,
                sustained_start_ms: inner.clocks.sustained_start_ms,
                last_action_ms: inner.clocks.last_action_ms,
                last_cleared_ms: inner.clocks.last_cleared_ms,
                jobs,
                recent_actions,
                idle_quota_healthy: inner.fleet_idle.quota_healthy,
                idle_windows: inner
                    .fleet_idle
                    .machines
                    .iter()
                    .filter_map(|(id, entry)| {
                        Some(IdleWindowSummary {
                            machine_id: id.clone(),
                            window_start_ms: entry.samples.first()?.0,
                            mean_idle_percent: entry.mean_idle_percent,
                            last_alert_ms: entry.last_alert_ms,
                        })
                    })
                    .collect(),
            },
        }
    }

    /// Tick governor logic, called on the daemon load publish cadence.
    pub async fn tick(&self, state: &crate::serve::AppState) {
        {
            let mut inner = self.state.lock().await;
            if !inner.recovered {
                // restore local admission before waiting for fleet or load samples.
                if let Err(error) = inner.pauses.recover() {
                    tracing::error!("[load-governor] pause recovery failed: {error:#}");
                    return;
                }
                inner.recovered = true;
            }
        }
        let machine = state.machine.clone();
        match tokio::task::spawn_blocking(move || {
            #[cfg(target_os = "macos")]
            if let Err(error) = quiet_priority::recover() {
                tracing::warn!(%error, "cannot recover quiet window priorities");
            }
            crate::windows::watchdog::maintain(&machine)
        })
        .await
        {
            Ok(Ok(notices)) if !notices.is_empty() => {
                let label = state.machine.current_label();
                tokio::task::spawn_blocking(move || crate::windows::watchdog::mail(label, notices));
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "cannot maintain window grants"),
            Err(error) => tracing::warn!(%error, "window watchdog task failed"),
        }
        // retain observations independently of whether pressure control is enabled.
        // participants already publish these rows; only the coordinator journals them.
        let now_ms = crate::events::now_ms();
        let sample_due = state.coordinator
            && self
                .placement_journal
                .lock()
                .is_ok_and(|journal| journal.due(now_ms));
        let observed_machines = if sample_due {
            let machines = crate::serve::build_machines(state).await;
            let at_ms = crate::events::now_ms();
            let rows: Vec<_> = machines
                .iter()
                .map(|machine| {
                    let load = machine.load.as_ref();
                    serde_json::json!({
                        "machine_id": machine.machine_id,
                        "label": machine.label,
                        "online": machine.online,
                        "sampled_at_ms": load.and_then(|load| load.sampled_at_ms),
                        "cpu_idle_percent": load.and_then(|load| load.cpu_idle_percent),
                        "heavy_waiting": load.and_then(|load| load.windows.as_ref()).map(|windows| windows.heavy_waiting),
                    })
                })
                .collect();
            let result = (|| -> anyhow::Result<()> {
                let directory = crate::paths::state_dir()?.join("placement-load");
                let json =
                    serde_json::to_string(&serde_json::json!({"at_ms": at_ms, "machines": rows}))?;
                self.placement_journal
                    .lock()
                    .map_err(|_| anyhow::anyhow!("placement journal lock poisoned"))?
                    .append(&directory, at_ms, &json)?;
                Ok(())
            })();
            if let Err(error) = result {
                tracing::warn!("placement load journal failed: {error:#}");
            }
            Some(machines)
        } else {
            None
        };
        let engine = crate::config_engine::runtime_global_engine().ok();
        let settings = engine
            .as_ref()
            .map(|engine| engine.load_governor.clone())
            .unwrap_or_default();
        if !settings.enabled {
            let mut inner = self.state.lock().await;
            inner.recover_pauses();
            inner.thresholds = Default::default();
            inner.idle_thresholds = Default::default();
            for entry in inner.fleet_idle.machines.values_mut() {
                entry.samples.clear();
            }
            return;
        }

        let Some(load) = crate::serve::current_machine_load(state).await else {
            return;
        };
        // sampling stamps its completion time, so validate against a later clock.
        let now_ms = crate::events::now_ms();
        let Some(local_cpu_idle) = load
            .cpu_idle_percent
            .filter(|idle| idle.is_finite() && (0.0..=100.0).contains(idle))
        else {
            return;
        };
        if load
            .sampled_at_ms
            .is_none_or(|at| at > now_ms || now_ms.saturating_sub(at) > IDLE_SAMPLE_FRESHNESS_MS)
        {
            return;
        }

        let machines = match observed_machines {
            Some(machines) => machines,
            None => crate::serve::build_machines(state).await,
        };
        if state.coordinator && !state.participant {
            let quota_healthy = tokio::task::spawn_blocking(|| {
                let Ok(cfg) = crate::config_engine::runtime_global_snapshot() else {
                    return false;
                };
                crate::accounts::pools_have_routing_capacity(cfg.as_ref())
            })
            .await
            .unwrap_or(false);
            let alert_policy = crate::commands::alert::machine_alert_policy().ok();
            let observed = machines
                .iter()
                .map(|machine| {
                    let load = machine.load.as_ref();
                    let excluded = engine.as_ref().is_some_and(|engine| {
                        engine
                            .machine_policy(&machine.machine_id, &machine.label)
                            .placement
                            == crate::config_engine::MachinePlacement::Excluded
                    }) || alert_policy.as_ref().is_some_and(|policy| {
                        policy.excludes_idle(&machine.machine_id, &machine.label)
                    });
                    policy::IdleMachine {
                        machine_id: machine.machine_id.clone(),
                        label: machine.label.clone(),
                        online: machine.online,
                        last_seen_ms: machine.last_seen_ms,
                        sampled_at_ms: load.and_then(|load| load.sampled_at_ms),
                        cpu_idle_percent: load.and_then(|load| load.cpu_idle_percent),
                        live_sessions: load.and_then(|load| load.live_sessions),
                        memory_pressure_reported: load
                            .is_some_and(|load| load.memory_pressure.is_some()),
                        quiet_held: load
                            .and_then(|load| load.windows)
                            .is_some_and(|windows| windows.quiet),
                        excluded,
                    }
                })
                .collect();
            let observation = {
                let mut inner = self.state.lock().await;
                inner.fleet_idle.quota_healthy = Some(quota_healthy);
                policy::IdleObservation {
                    observed_at_ms: crate::events::now_ms(),
                    quota_healthy,
                    machines: observed,
                    history: inner.fleet_idle.machines.clone(),
                }
            };
            let (alerts, cooldown_seconds) = match policy::evaluate_idle(observation).await {
                Ok(plan) => {
                    let alerts = plan
                        .alerts
                        .into_iter()
                        .map(|alert| {
                            let machine = machines
                                .iter()
                                .find(|machine| machine.machine_id == alert.machine_id)
                                .expect("observed idle alert machine");
                            (
                                alert.machine_id,
                                crate::commands::alert::AlertRequest {
                                    require_coordinator: true,
                                    title: alert.title,
                                    message: alert.reason,
                                    tier: crate::commands::alert::AlertTier::Strong,
                                    severity: Some(crate::commands::alert::AlertSeverity::Warn),
                                    machine: Some(machine.label.clone()),
                                    session_id: None,
                                    session_label: None,
                                    project: Some("team-machine".into()),
                                    reference: None,
                                },
                            )
                        })
                        .collect::<Vec<_>>();
                    let mut inner = self.state.lock().await;
                    inner.fleet_idle.machines = plan.history;
                    inner.idle_thresholds = plan.thresholds;
                    (alerts, plan.thresholds.idle_alert_cooldown_seconds)
                }
                Err(error) => {
                    tracing::warn!("[load-governor] idle policy failed: {error:#}");
                    (Vec::new(), 0)
                }
            };
            let result =
                IdleAlertLedger::deliver(&alerts, cooldown_seconds.saturating_mul(1_000)).await;
            let mut state = self.state.lock().await;
            match result {
                Ok(ledger) => {
                    for (id, receipt) in ledger.machines {
                        if let Some(entry) = state.fleet_idle.machines.get_mut(&id) {
                            entry.last_alert_ms = Some(receipt.at_ms);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!("[load-governor] idle alert journal failed: {error:#}");
                    for (id, _) in &alerts {
                        if let Some(entry) = state.fleet_idle.machines.get_mut(id) {
                            entry.last_alert_ms = None;
                        }
                    }
                }
            }
        }
        let quiet_held = load.windows.as_ref().is_some_and(|windows| windows.quiet);
        let mut inner = self.state.lock().await;
        if cfg!(target_os = "macos")
            && quiet_held
            && engine.as_ref().is_some_and(|engine| {
                engine
                    .machine_policy(state.machine.id(), state.machine.label())
                    .quiet_background_jobs
            })
        {
            let roots: Vec<_> = inner.pauses.jobs.keys().copied().collect();
            for root in roots {
                if let Err(error) = inner.resume_job(
                    root,
                    now_ms,
                    local_cpu_idle,
                    "quiet grant uses background priority".into(),
                ) {
                    tracing::error!(%error, "cannot resume job {root} for quiet priority");
                }
            }
            inner.clocks.sustained_start_ms = None;
            return;
        }
        let builder_only = engine.is_some_and(|engine| {
            engine
                .machine_policy(state.machine.id(), state.machine.label())
                .placement
                == crate::config_engine::MachinePlacement::Excluded
        });
        let observation = policy::Observation {
            observed_at_ms: now_ms,
            machine_id: state.machine.id().into(),
            local_idle_percent: local_cpu_idle,
            cores: load.cores,
            quiet_held,
            builder_only,
            paused_count: inner.pauses.jobs.len(),
            clocks: inner.clocks,
            machines: machines
                .into_iter()
                .map(|machine| policy::Peer {
                    machine_id: machine.machine_id,
                    label: machine.label,
                    online: machine.online,
                    last_seen_ms: machine.last_seen_ms,
                    cpu_idle_percent: machine.load.and_then(|load| load.cpu_idle_percent),
                })
                .collect(),
            jobs: None,
        };
        let (mut observation, initial) = match policy::evaluate(observation).await {
            Ok(answer) => answer,
            Err(error) => {
                inner.recover_from_policy_failure(&error);
                return;
            }
        };
        inner.thresholds = initial.thresholds;
        inner.idle_thresholds = initial.idle_thresholds;
        if initial.decision == policy::Decision::Hold {
            inner.clocks = initial.clocks;
            return;
        }
        let (processes, sessions) = observe_world(state).await;
        let protection = Protection::from_settings(&settings);
        let attribution = Attribution::new(&processes, &sessions, &protection);
        // catch descendants born between observation and their parent's stop.
        // the exact root identity must still match the pause ledger.
        let held: Vec<_> = inner
            .pauses
            .jobs
            .iter()
            .filter_map(|(root, targets)| {
                let identity = targets.iter().find(|target| target.pid == *root)?;
                attribution
                    .proc_map
                    .get(root)
                    .is_some_and(|p| p.started_at_ms == Some(identity.started_at_ms))
                    .then_some(*root)
            })
            .collect();
        for root in held {
            let members: Vec<_> = attribution.members(root).collect();
            if let Err(error) = inner.pauses.pause(root, &members) {
                tracing::error!("[load-governor] pause descendants failed: {error:#}");
            }
        }
        let exited: Vec<u32> = inner
            .jobs
            .keys()
            .copied()
            .filter(|pid| !pid_alive(*pid))
            .collect();
        for root in exited {
            if let Err(error) = inner.pauses.resume(root) {
                tracing::error!("[load-governor] exited job recovery failed: {error:#}");
                continue;
            }
            inner.paused_cpu_percent.remove(&root);
            if let Some(job) = inner.jobs.remove(&root) {
                inner.record(history(
                    now_ms,
                    "job_exited",
                    &job,
                    "job exited".into(),
                    local_cpu_idle,
                    None,
                ));
            }
        }
        // a job pauses for the heavy work inside it. once none is left (its
        // compilers finished or were killed), holding the remaining dev server
        // or shell frees no cpu, so it runs again.
        let heavy_jobs = attribution.heavy_jobs(&settings.heavy_classes);
        let hollow: Vec<u32> = inner
            .jobs
            .values()
            .filter(|job| job.paused_at_ms.is_some() && !heavy_jobs.contains_key(&job.root_pid))
            .map(|job| job.root_pid)
            .collect();
        for root in hollow {
            if let Err(error) = inner.resume_job(
                root,
                now_ms,
                local_cpu_idle,
                "no heavy process left in the job".into(),
            ) {
                tracing::error!("[load-governor] hollow job resume failed: {error:#}");
                continue;
            }
            tracing::info!("[load-governor] released job {root} with no heavy process left");
        }
        // a ledger entry with no paused governed job is never resumed by the
        // recovery below, yet it still holds the machine-wide heavy admission
        // barrier. nothing tracks it, so release it now.
        let orphans: Vec<u32> = inner
            .pauses
            .jobs
            .keys()
            .copied()
            .filter(|root| {
                !inner
                    .jobs
                    .get(root)
                    .is_some_and(|job| job.paused_at_ms.is_some())
            })
            .collect();
        for root in orphans {
            match inner.pauses.resume(root) {
                Ok(()) => tracing::warn!("[load-governor] released untracked pause {root}"),
                Err(error) => {
                    tracing::error!(
                        "[load-governor] untracked pause {root} release failed: {error:#}"
                    );
                }
            }
        }
        // a quiet measurement outranks the lock: its isolation is short and explicit.
        let mut lock_holders = (!quiet_held && !inner.pauses.jobs.is_empty())
            .then(|| shared_lock_holders(&settings.shared_lock_dirs));
        // a holder stopped before its lock was visible, or one that took the
        // lock as it was stopped, runs again so its waiters can proceed.
        let holding: Vec<u32> = inner
            .pauses
            .jobs
            .iter()
            .filter(|(_, targets)| {
                lock_holders.as_ref().is_some_and(|holders| {
                    targets.iter().any(|target| {
                        names_lock_holder(target.pid, Some(target.started_at_ms), holders)
                    })
                })
            })
            .map(|(root, _)| *root)
            .collect();
        for root in holding {
            if let Err(error) = inner.resume_job(
                root,
                now_ms,
                local_cpu_idle,
                "job holds a shared lock other work waits on".into(),
            ) {
                tracing::error!("[load-governor] shared-lock holder resume failed: {error:#}");
                continue;
            }
            tracing::info!("[load-governor] released shared-lock holder {root}");
        }
        let paused = inner
            .jobs
            .values()
            .filter_map(|job| {
                Some(policy::Paused {
                    root_pid: job.root_pid,
                    paused_at_ms: job.paused_at_ms?,
                    cpu_percent: inner.paused_cpu_percent.get(&job.root_pid).copied(),
                    deadline_bound: job.deadline_bound,
                })
            })
            .collect();
        let candidates = if initial.inspect_candidates {
            let holders = lock_holders.get_or_insert_with(|| {
                if quiet_held {
                    Vec::new()
                } else {
                    shared_lock_holders(&settings.shared_lock_dirs)
                }
            });
            heavy_jobs
                .values()
                .filter(|job| !inner.pauses.jobs.contains_key(&job.job_root))
                .map(|job| policy::Candidate {
                    root_pid: job.job_root,
                    root_age_secs: job.root_age_secs,
                    cpu_percent: attribution
                        .members(job.job_root)
                        .map(|p| p.cpu_percent)
                        .sum(),
                    deadline_bound: job.deadline_bound,
                    holds_shared_lock: attribution.holds_shared_lock(job.job_root, holders),
                })
                .collect()
        } else {
            Vec::new()
        };
        observation.jobs = Some(policy::Jobs { paused, candidates });
        let (observation, plan) = match policy::evaluate(observation).await {
            Ok(answer) => answer,
            Err(error) => {
                inner.recover_from_policy_failure(&error);
                return;
            }
        };
        inner.clocks = plan.clocks;
        for action in plan.resume {
            match inner.resume_job(action.root_pid, now_ms, local_cpu_idle, action.reason) {
                Ok(()) if plan.stop_on_resume_error => {
                    inner.clocks.recovery_start_ms = Some(now_ms)
                }
                Ok(()) => {}
                Err(error) => {
                    tracing::error!("[load-governor] resume failed: {error:#}");
                    if plan.stop_on_resume_error {
                        return;
                    }
                }
            }
        }
        let Some(action) = plan.pause else { return };
        let target = &heavy_jobs[&action.root_pid];
        if !quiet_held
            && attribution.holds_shared_lock(
                target.job_root,
                &shared_lock_holders(&settings.shared_lock_dirs),
            )
        {
            return;
        }
        let target_cpu = observation
            .jobs
            .expect("observed jobs")
            .candidates
            .into_iter()
            .find(|job| job.root_pid == target.job_root)
            .expect("validated policy job")
            .cpu_percent;
        let members: Vec<_> = attribution.members(target.job_root).collect();
        match inner.pauses.pause(target.job_root, &members) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::error!(
                    "[load-governor] pause job {} failed: {error:#}",
                    target.job_root
                );
                return;
            }
        }
        let best_peer = plan
            .peer
            .and_then(|peer| Some((peer.machine_id, peer.label, peer.cpu_idle_percent?)));
        let best_peer = best_peer.as_ref();
        let existed = inner.jobs.contains_key(&target.job_root);
        let job = inner
            .jobs
            .entry(target.job_root)
            .or_insert_with(|| GovernedJob {
                root_pid: target.job_root,
                comm: target.comm.clone(),
                session_id: target.session_id.clone(),
                session_slug: target.session_slug.clone(),
                heavy_kind: target.heavy_kind.to_string(),
                deadline_bound: target.deadline_bound,
                warned_at_ms: now_ms,
                paused_at_ms: None,
                target_peer_id: best_peer.map(|peer| peer.0.clone()),
                target_peer_label: best_peer.map(|peer| peer.1.clone()),
            });
        job.paused_at_ms = Some(now_ms);
        let job = job.clone();
        inner.paused_cpu_percent.insert(job.root_pid, target_cpu);
        let reason = format!("paused {} processes {}", members.len(), action.reason);
        tracing::warn!(
            "[load-governor] paused job {} of session {}: {reason}",
            job.root_pid,
            job.session_id
        );
        inner.clocks.last_action_ms = Some(now_ms);
        inner.record(history(
            now_ms,
            "pause",
            &job,
            reason,
            local_cpu_idle,
            best_peer,
        ));
        // one informational notice per job; action never depends on an agent reply.
        if !existed {
            let cause = if quiet_held {
                "while a quiet measurement window runs on this machine; run heavy work with `tm run --window heavy` or on another host".to_string()
            } else {
                format!("on sustained pressure ({local_cpu_idle:.1}% idle)")
            };
            let mut msg = format!(
                "[load-governor] Paused your {} job {} {cause}. It resumes when CPU pressure eases.",
                job.heavy_kind, job.root_pid
            );
            drop(inner);
            let session_id = job.session_id.clone();
            if let Ok(Some(notice)) = tokio::task::spawn_blocking(move || {
                crate::execution_target::pressure_offer(&session_id)
            })
            .await
            {
                msg.push('\n');
                msg.push_str(&notice);
            }
            crate::serve::safe_send_governor_notice(state, &job.session_id, &msg).await;
        }
    }
}

/// Governor settings from the daemon-global engine config. Deliberately not
/// cwd-dependent: the daemon serves every project, so its launch directory's
/// project overlay must not change fleet-wide governor behavior.
pub fn load_governor_settings() -> LoadGovernorSettings {
    crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snap| snap.engine.as_ref().map(|e| e.value.load_governor.clone()))
        .unwrap_or_default()
}

#[derive(Debug)]
struct HeavyJobCandidate {
    pid: u32,
    job_root: u32,
    root_age_secs: u64,
    comm: String,
    session_id: String,
    session_slug: Option<String>,
    heavy_kind: &'static str,
    /// any member of the job runs against a wall-clock deadline.
    deadline_bound: bool,
}

#[derive(Debug)]
struct ProcessRawEntry {
    pid: u32,
    ppid: u32,
    uid: u32,
    etime_secs: u64,
    cpu_percent: f64,
    comm_base: String,
    args: String,
    /// kernel argv for `git` and js runtimes, one element per exec argument. flattened `ps`
    /// text merges a `-C` path with spaces into several words, so transport
    /// detection reads this instead of splitting `args`. `None` means the
    /// reader failed or never ran: never transport on its own.
    argv: Option<Vec<String>>,
    owner_session: Option<String>,
    user_owned: bool,
    independent: bool,
    /// a process a held quiet window's command forked, published by exact pid
    /// and start identity. it keeps the window's isolation after detaching.
    window_member: bool,
    sim_owner: Option<String>,
    responsible: Option<u32>,
    started_at_ms: Option<u64>,
    stopped: bool,
}

// the hygiene census has cumulative cpu and comm; admission needs ps's cpu
// percentage and command line in the same snapshot as the process tree.
fn snapshot_system_processes(
    claims: &[crate::session_resources::SimClaim],
) -> Vec<ProcessRawEntry> {
    let output = match std::process::Command::new("ps")
        .args(["-eo", "pid=,ppid=,uid=,etime=,%cpu=,args="])
        .output()
    {
        Ok(out) if out.status.success() => out.stdout,
        _ => return Vec::new(),
    };
    let mut rows = parse_ps_output(&String::from_utf8_lossy(&output));
    let machine = crate::machine::this_machine_id();
    let own_uid = unsafe { libc::getuid() };
    crate::windows::recover_quiet_pause();
    let quiet_state = crate::windows::snapshot().unwrap_or_default();
    let quiet_members = crate::windows::quiet_members(&quiet_state);
    let quiet_simulator_owners: Vec<_> = quiet_state
        .grants
        .iter()
        .filter(|entry| entry.kind == crate::windows::WindowKind::Quiet)
        .map(crate::session_resources::SimulatorOwner::for_entry)
        .collect();
    #[cfg(target_os = "macos")]
    let process_info: HashMap<_, _> = crate::session::proc_bsdinfo_census(
        rows.iter()
            .filter(|row| row.uid == own_uid)
            .map(|row| row.pid)
            .collect(),
    )
    .into_iter()
    .collect();
    for row in rows.iter_mut().filter(|row| row.uid == own_uid) {
        if let Some(exe) = crate::session_resources::process_exe_path(row.pid) {
            row.comm_base = comm_base(&exe);
        }
        if let Some(markers) = crate::process_env::process_markers(row.pid) {
            row.owner_session =
                crate::process_env::markers_owner(&markers, machine.as_deref()).map(str::to_string);
            row.user_owned = markers.user_owned;
            row.independent = markers.independent;
        }
        #[cfg(target_os = "macos")]
        if let Some(info) = process_info.get(&row.pid) {
            row.started_at_ms = Some(
                info.pbi_start_tvsec
                    .saturating_mul(1000)
                    .saturating_add(info.pbi_start_tvusec / 1000),
            );
            row.stopped = info.pbi_status == libc::SSTOP;
        }
        row.window_member = row
            .started_at_ms
            .is_some_and(|start| quiet_members.contains(&(row.pid, start)));
        row.responsible = crate::process_hygiene::responsible_pid(row.pid);
        if row.comm_base == "launchd_sim"
            && let Some(service) =
                crate::process_env::process_env_value(row.pid, b"XPC_SERVICE_NAME")
            && let Some(udid) = service.strip_prefix("com.apple.CoreSimulator.SimDevice.")
            && let Some(claim) = claims
                .iter()
                .find(|claim| claim.udid.eq_ignore_ascii_case(udid))
        {
            row.window_member |= quiet_simulator_owners.iter().any(|owner| owner.owns(claim));
            row.sim_owner = Some(claim.session.clone());
        }
    }
    // use kernel argument boundaries before exempting a server or transport.
    for row in rows.iter_mut().filter(|row| {
        row.comm_base == "git"
            || (row.uid == own_uid
                && crate::windows::is_dev_server_words(
                    &row.args.split_whitespace().collect::<Vec<_>>(),
                ))
    }) {
        if let Ok(argv) = crate::process_env::process_arguments(row.pid) {
            row.argv = Some(
                argv.iter()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect(),
            );
        }
    }
    rows
}

fn parse_ps_output(text: &str) -> Vec<ProcessRawEntry> {
    text.lines()
        .filter_map(|line| {
            let mut rest = line.trim();
            let mut field = || {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let (value, tail) = rest.split_at(end);
                rest = tail.trim_start();
                value
            };
            let pid = field().parse().ok()?;
            let ppid = field().parse().ok()?;
            let uid = field().parse().ok()?;
            let etime_secs = crate::process_hygiene::parse_cpu_time_cs(field()).unwrap_or(0) / 100;
            let cpu_percent = field().parse().ok()?;
            Some(ProcessRawEntry {
                pid,
                ppid,
                uid,
                etime_secs,
                cpu_percent,
                comm_base: comm_base(rest.split_whitespace().next().unwrap_or_default()),
                args: rest.to_string(),
                argv: None,
                owner_session: None,
                user_owned: false,
                independent: false,
                window_member: false,
                sim_owner: None,
                responsible: None,
                started_at_ms: None,
                stopped: false,
            })
        })
        .collect()
}

/// where one process sits relative to the live headless sessions.
struct Lineage<'a> {
    session: &'a SessionRecord,
    /// the topmost process of the job below the session's agent.
    job_root: u32,
    /// interactive services, quiet measurements, and lockstep captures skip pressure control.
    protected: bool,
    sim_ancestor: bool,
}

struct Attribution<'a> {
    proc_map: HashMap<u32, &'a ProcessRawEntry>,
    children: HashMap<u32, Vec<&'a ProcessRawEntry>>,
    session_by_pid: HashMap<u32, &'a SessionRecord>,
    wrapper_pids: HashSet<u32>,
    session_by_id: HashMap<&'a str, &'a SessionRecord>,
    protected_roots: HashSet<u32>,
    /// the supervisors of protected work must also stay runnable.
    protected_ancestors: HashSet<u32>,
    protection: &'a Protection,
}

impl<'a> Attribution<'a> {
    fn new(
        processes: &'a [ProcessRawEntry],
        sessions: &'a [SessionRecord],
        protection: &'a Protection,
    ) -> Self {
        // the interactive/human marker is `headless == false`; a headless
        // shell session is a detached command worker, exactly the heavy-job
        // population the governor exists for.
        let mut session_by_pid = HashMap::new();
        let mut wrapper_pids = HashSet::new();
        let local_machine = crate::machine::this_machine_id();
        for session in sessions.iter().filter(|s| s.headless) {
            if session
                .machine_id
                .as_deref()
                .is_some_and(|id| Some(id) != local_machine.as_deref())
            {
                continue;
            }
            session_by_pid.insert(session.pid, session);
            if let Some(wpid) = session.wrapper_pid {
                session_by_pid.insert(wpid, session);
                wrapper_pids.insert(wpid);
            }
        }
        let mut proc_map = HashMap::with_capacity(processes.len());
        let mut children = HashMap::<_, Vec<_>>::new();
        for proc in processes {
            proc_map.insert(proc.pid, proc);
            children.entry(proc.ppid).or_default().push(proc);
        }
        // a harness can run as several processes (codex: a node launcher, its
        // native binary, an app server); each is the agent, so a tool command
        // below them is the job, never the harness itself.
        let mut runtimes = Vec::new();
        for (proc, harness) in processes
            .iter()
            .filter_map(|proc| runtime_harness(proc).map(|harness| (proc, harness)))
        {
            let mut current = proc.ppid;
            for _ in 0..8 {
                if let Some(session) = session_by_pid.get(&current) {
                    if session.harness == harness {
                        runtimes.push((proc.pid, *session));
                    }
                    break;
                }
                match proc_map.get(&current) {
                    Some(parent) if runtime_harness(parent) == Some(harness) => {
                        current = parent.ppid
                    }
                    _ => break,
                }
            }
        }
        for (pid, session) in runtimes {
            session_by_pid.insert(pid, session);
            wrapper_pids.insert(pid);
        }
        let session_by_id: HashMap<&str, &SessionRecord> = sessions
            .iter()
            .filter(|s| s.headless)
            .flat_map(|s| {
                std::iter::once((s.id.as_str(), s)).chain(s.slug.as_deref().map(|slug| (slug, s)))
            })
            .collect();
        let mut protected_roots = HashSet::new();
        let mut protected_ancestors = HashSet::new();
        for proc in processes.iter().filter(|proc| {
            is_quiet_work(proc)
                || protection.protects(proc)
                || proc
                    .argv
                    .as_deref()
                    .is_some_and(crate::windows::is_dev_server_command)
        }) {
            protected_roots.insert(proc.pid);
            let mut current = proc.ppid;
            for _ in 0..40 {
                if current <= 1 || !protected_ancestors.insert(current) {
                    break;
                }
                match proc_map.get(&current) {
                    Some(parent) => current = parent.ppid,
                    None => break,
                }
            }
        }
        Self {
            proc_map,
            children,
            session_by_pid,
            wrapper_pids,
            session_by_id,
            protected_roots,
            protected_ancestors,
            protection,
        }
    }

    fn tree(&self, root: u32) -> impl Iterator<Item = &'a ProcessRawEntry> {
        let mut stack: Vec<_> = self.proc_map.get(&root).copied().into_iter().collect();
        std::iter::from_fn(move || {
            let proc = stack.pop()?;
            if let Some(children) = self.children.get(&proc.pid) {
                stack.extend(children);
            }
            Some(proc)
        })
    }

    fn members(&self, root: u32) -> impl Iterator<Item = &'a ProcessRawEntry> {
        self.tree(root).filter(move |proc| {
            proc.uid != 0
                && self
                    .lineage(proc, true)
                    .is_some_and(|lineage| lineage.job_root == root && !lineage.protected)
        })
    }

    fn holds_shared_lock(&self, root: u32, holders: &[(u32, u64)]) -> bool {
        !holders.is_empty()
            && self
                .tree(root)
                .any(|p| names_lock_holder(p.pid, p.started_at_ms, holders))
    }

    fn lineage(&self, proc: &ProcessRawEntry, detached: bool) -> Option<Lineage<'a>> {
        // a session wrapper is the agent's supervisor, never a job: its argv
        // carries the slug, which can name a heavy class.
        if proc.pid <= 1 || proc.pid == std::process::id() || self.wrapper_pids.contains(&proc.pid)
        {
            return None;
        }
        if user_owned_process(proc) {
            return None;
        }
        // a push transport is never a pause target; a heavy check under it
        // stays governable through the boundary recorded below.
        if is_git_transport(proc) || self.protection.passes(proc) {
            return None;
        }
        let mut protected = proc.window_member
            || self.protected_roots.contains(&proc.pid)
            || self.protected_ancestors.contains(&proc.pid);
        let mut sim_ancestor = proc.comm_base == "launchd_sim";
        let mut child = proc.pid;
        let mut transport_boundary: Option<u32> = None;
        let mut session = self.session_by_pid.get(&proc.pid).copied();
        let mut current = proc.ppid;
        let mut hops = 0;
        while session.is_none() && current > 1 && hops < 40 {
            hops += 1;
            let parent = *self.proc_map.get(&current)?;
            let pbase = parent.comm_base.as_str();
            if matches!(pbase, "launchd_sim" | "backboardd" | "springboard")
                || pbase.contains("simulator")
            {
                sim_ancestor = true;
            }
            if matches!(
                pbase,
                "terminal"
                    | "iterm2"
                    | "ghostty"
                    | "alacritty"
                    | "kitty"
                    | "wezterm"
                    | "tmux"
                    | "screen"
                    | "mosh"
                    | "login"
            ) || user_owned_process(parent)
            {
                return None;
            }
            // a heavy hook check under a push pauses as its own job below the
            // transport. the first transport met walking up is the innermost,
            // so rooting below it excludes every transport above it too.
            // a protected process's ancestors stay runnable, so a job roots below
            // the innermost one the same way.
            if transport_boundary.is_none()
                && (is_git_transport(parent)
                    || self.protection.passes(parent)
                    || self.protected_ancestors.contains(&parent.pid))
            {
                transport_boundary = Some(child);
            }
            protected |= self.protected_roots.contains(&parent.pid) || parent.window_member;
            if let Some(found) = self.session_by_pid.get(&parent.pid) {
                session = Some(found);
                break;
            }
            child = parent.pid;
            current = parent.ppid;
        }
        let session = match session {
            Some(session) => session,
            None if detached => {
                let root = *self.proc_map.get(&child)?;
                let owner = root
                    .sim_owner
                    .as_deref()
                    .or(root.owner_session.as_deref())
                    .or(proc.owner_session.as_deref());
                if let Some(session) = owner.and_then(|id| self.session_by_id.get(id)).copied() {
                    session
                } else {
                    let responsible = root.responsible.filter(|pid| *pid != root.pid)?;
                    let responsible = *self.proc_map.get(&responsible)?;
                    self.responsible_session(responsible)?
                }
            }
            None => return None,
        };
        // Apple platform executables may hide their environment from sysctl.
        // a shell worker's recorded launch still proves an explicit ownership
        // opt-out even after exec replaces that shell with a restricted binary.
        if user_owned_session_command(session) {
            return None;
        }
        Some(Lineage {
            session,
            job_root: if self.session_by_pid.contains_key(&proc.pid) {
                proc.pid
            } else {
                transport_boundary.unwrap_or(child)
            },
            protected,
            sim_ancestor,
        })
    }

    fn responsible_session(&self, proc: &ProcessRawEntry) -> Option<&'a SessionRecord> {
        // responsibility is one ownership edge, never a recursive graph walk.
        if user_owned_process(proc) {
            return None;
        }
        // the macOS responsibility anchor is often tm-agent, the session's
        // wrapper. it is an ownership anchor here, never a signal target.
        if let Some(session) = self.session_by_pid.get(&proc.pid) {
            return Some(session);
        }
        if proc.ppid <= 1 {
            return proc
                .owner_session
                .as_deref()
                .and_then(|id| self.session_by_id.get(id))
                .copied();
        }
        Some(self.lineage(proc, false)?.session)
    }

    fn heavy_jobs(&self, heavy_classes: &[String]) -> HashMap<u32, HeavyJobCandidate> {
        let mut jobs = HashMap::<_, HeavyJobCandidate>::new();
        let order = |proc: &ProcessRawEntry| (proc.etime_secs, std::cmp::Reverse(proc.pid));
        for proc in self.proc_map.values().filter(|proc| proc.uid != 0) {
            let Some(lineage) = self.lineage(proc, true).filter(|l| !l.protected) else {
                continue;
            };
            let Some(heavy_kind) = is_heavy_job(
                &proc.comm_base,
                &proc.args,
                lineage.sim_ancestor,
                heavy_classes,
            ) else {
                continue;
            };
            let mut deadline_bound =
                matches!(heavy_kind, "playwright" | "test_runner" | "simulator");
            if let Some(current) = jobs.get_mut(&lineage.job_root) {
                deadline_bound |= current.deadline_bound;
                if order(proc) >= order(self.proc_map[&current.pid]) {
                    current.deadline_bound = deadline_bound;
                    continue;
                }
            }
            jobs.insert(
                lineage.job_root,
                HeavyJobCandidate {
                    pid: proc.pid,
                    job_root: lineage.job_root,
                    root_age_secs: self.proc_map[&lineage.job_root].etime_secs,
                    comm: proc.comm_base.clone(),
                    session_id: lineage.session.id.clone(),
                    session_slug: lineage.session.slug.clone(),
                    heavy_kind,
                    deadline_bound,
                },
            );
        }
        jobs
    }
}

/// a harness process that is part of the agent: the codex launcher, its
/// native binary, or its app server.
fn runtime_harness(proc: &ProcessRawEntry) -> Option<crate::harness::Harness> {
    use crate::harness::Harness;
    proc.args
        .split_whitespace()
        .take(2)
        .map(|word| Harness::detect(&[word]))
        .find(|harness| harness.uses_separate_runtime_process())
}

/// True when a pid exists (signal 0 sends nothing). EPERM means it exists but
/// belongs to another user; only ESRCH means gone.
pub fn pid_alive(pid: u32) -> bool {
    // SAFETY: kill with signal 0 only checks existence.
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the fleet's governor rules (engine.d load_governor), so these cases keep
    /// exercising the protections the fleet runs with.
    fn fleet() -> Protection {
        let rule = |command: Option<&str>, args: Option<&str>, unless: Option<&str>| {
            ProcessMatcher::new(&crate::config_engine::ProcessRule {
                command: command.map(str::to_string),
                args: args.map(str::to_string),
                unless_command: unless.map(str::to_string),
            })
            .unwrap()
        };
        let js = Some(r"^(?:node|bun)|^deno$");
        Protection {
            protect: vec![
                rule(
                    js,
                    Some(
                        r"^\S+\s+(?:(?:-\S+|run|x)\s+)*(?:\S*/)?(?:capture-cdp|lockstep-capture|motion-pixel-diff)\.(?:mjs|js|ts)(?:\s|$)",
                    ),
                    None,
                ),
                rule(
                    None,
                    Some(r"(?:^|\s)--lockstep(?:\s|$)"),
                    Some(
                        r"^(?:sh|bash|zsh|fish|dash|ksh|tm|tm-agent|team-machine|deno|node.*|bun.*)$",
                    ),
                ),
                rule(
                    None,
                    Some(r"(?:^|\s)drive\s+_playwright-tab-host(?:\s|$)"),
                    None,
                ),
            ],
            pass_through: vec![
                rule(
                    Some(
                        r"^(?:windowserver|finder|dock|loginwindow|systemuiserver|controlcenter|notificationcenter|terminal|iterm2|ghostty|xcode|code|zed|cursor)$",
                    ),
                    None,
                    None,
                ),
                rule(Some(r"^runner\.(?:listener|worker)$"), None, None),
                rule(
                    js,
                    Some(r"^\S+\s+(?:-\S+\s+)*(?:\S*/)?git-publish-ssh\.ts(?:\s|$)"),
                    None,
                ),
            ],
        }
    }

    static FLEET: std::sync::LazyLock<Protection> = std::sync::LazyLock::new(fleet);

    #[cfg(target_os = "macos")]
    #[test]
    fn pause_ledger_restores_real_processes_after_restart_and_rejects_recycled_identity() {
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        struct OwnedChild(std::process::Child);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = OwnedChild(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id();
        let stopped =
            |pid: u32| crate::session::proc_bsdinfo(pid).unwrap().pbi_status == libc::SSTOP;
        let snapshot = |pids: &[u32]| -> Vec<ProcessRawEntry> {
            pids.iter()
                .map(|pid| {
                    let uid = unsafe { libc::getuid() };
                    let mut row =
                        parse_ps_output(&format!("{pid} 1 {uid} 00:01 0 /bin/sleep 30")).remove(0);
                    row.started_at_ms = crate::windows::process_started_ms(*pid);
                    row.stopped = stopped(*pid);
                    row
                })
                .collect()
        };
        let observe_pid = |pid: u32, expected| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while stopped(pid) != expected {
                assert!(
                    std::time::Instant::now() < deadline,
                    "stop state did not become {expected}"
                );
                std::thread::yield_now();
            }
        };
        let observe = |expected| observe_pid(pid, expected);
        let world = snapshot(&[pid]);
        let started_at_ms = world
            .iter()
            .find(|p| p.pid == pid)
            .unwrap()
            .started_at_ms
            .unwrap();
        let recycled = PausedProcess {
            pid,
            started_at_ms: started_at_ms + 1,
            supervisor: false,
        };
        recycled.signal(libc::SIGSTOP).unwrap();
        assert!(
            !stopped(pid),
            "a mismatched identity cannot stop a live process"
        );
        let mut ledger = PauseLedger::default();
        ledger.pause(pid, &[&world[0]]).unwrap();
        observe(true);
        let admission = || {
            let policy = crate::config_engine::machine_policy(
                &Default::default(),
                &Default::default(),
                "fixture",
                "fixture",
            );
            let request: crate::windows::WindowEntry = serde_json::from_value(serde_json::json!({
                "id": "new-heavy", "kind": "heavy", "cores": 15,
                "holder_pid": std::process::id(), "holder_started_ms": 0,
                "command": "fixture", "argv": [], "since_ms": 0,
            }))
            .unwrap();
            let state = crate::windows::WindowState {
                pending: vec![request.clone()],
                ..Default::default()
            };
            let measured = crate::windows::Measured {
                host: crate::windows::MeasuredHost::default(),
                cores: 16,
                governor_paused_jobs: paused_jobs().unwrap(),
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(100.0),
                gpu_busy_percent: None,
                free_disk_gib: Some(1000.0),
                home_free_disk_gib: Some(1000.0),
                memory_pressure: Some(crate::machine::MemoryPressureLevel::Normal),
                memory_available_bytes: Some(8 * 1024 * 1024 * 1024),
                load_1m: None,
                io_stalled_processes: None,
                now_ms: crate::events::now_ms(),
            };
            crate::windows::decide(&state, &request, &policy, &measured)
        };
        assert_ne!(
            admission(),
            crate::windows::Decision::Grant,
            "a request that eats the recovery margin waits for paused work to resume"
        );
        // simulate a daemon restart: only durable state survives.
        let mut restarted = PauseLedger::default();
        restarted.recover().unwrap();
        observe(false);
        assert_eq!(
            admission(),
            crate::windows::Decision::Grant,
            "resumed work must release the recovery barrier"
        );
        assert!(restarted.jobs.is_empty());
        assert_eq!(
            std::fs::read_to_string(PauseLedger::path().unwrap()).unwrap(),
            "{}"
        );
        ledger.jobs.clear();
        ledger.pause(pid, &[&world[0]]).unwrap();
        observe(true);
        ledger.resume(pid).unwrap();
        observe(false);

        let workload = OwnedChild(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        // registration happens after observation, as when a candidate starts
        // a window while the governor is preparing to stop its tree.
        let world = snapshot(&[pid, workload.0.id()]);
        let holder: crate::windows::WindowEntry = serde_json::from_value(serde_json::json!({
            "id": "deadline-supervisor", "kind": "heavy", "cores": 1,
            "holder_pid": pid, "holder_started_ms": started_at_ms,
            "command": "fixture", "argv": [], "since_ms": 0,
        }))
        .unwrap();
        for phase in 0..3 {
            crate::windows::with_gate(|state| match phase {
                0 => state.pending.push(holder.clone()),
                1 => state.grants.push(holder.clone()),
                _ => state.released.push(holder.clone()),
            })
            .unwrap();
            ledger.pause(pid, &[&world[0], &world[1]]).unwrap();
            assert!(!stopped(pid), "a registered holder must remain runnable");
            observe_pid(workload.0.id(), true);
            ledger.resume(pid).unwrap();
            crate::windows::with_gate(|state| {
                state.pending.clear();
                state.grants.clear();
                state.released.clear();
            })
            .unwrap();
        }

        // an older governor may already have stopped the holder. recognizing
        // its new custody resumes only it, leaving the workload paused.
        ledger.pause(pid, &[&world[0], &world[1]]).unwrap();
        observe(true);
        crate::windows::with_gate(|state| state.grants.push(holder.clone())).unwrap();
        ledger.pause(pid, &[&world[0], &world[1]]).unwrap();
        observe(false);
        observe_pid(workload.0.id(), true);

        // a runnable root still anchors the next tick's fork discovery.
        let late = OwnedChild(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let world = snapshot(&[pid, workload.0.id(), late.0.id()]);
        ledger
            .pause(pid, &[&world[0], &world[1], &world[2]])
            .unwrap();
        observe(false);
        observe_pid(workload.0.id(), true);
        observe_pid(late.0.id(), true);
        let mut restarted = PauseLedger::default();
        restarted.recover().unwrap();
        observe(false);
        observe_pid(workload.0.id(), false);
        observe_pid(late.0.id(), false);
        assert_eq!(paused_jobs().unwrap(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_quiet_measurement_registered_after_the_snapshot_keeps_its_ancestors_running() {
        use std::io::BufRead;
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        struct Owned(Vec<u32>);
        impl Drop for Owned {
            fn drop(&mut self) {
                for pid in &self.0 {
                    unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
                }
            }
        }
        // the owner shell launches the measurement; the workload is unrelated
        // heavy work in the same stop set.
        let mut owner = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let owner_pid = owner.id();
        let mut line = String::new();
        std::io::BufReader::new(owner.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let measurement: u32 = line.trim().parse().unwrap();
        let workload = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let workload_pid = workload.id();
        let _cleanup = Owned(vec![owner_pid, measurement, workload_pid]);
        let stopped =
            |pid: u32| crate::session::proc_bsdinfo(pid).unwrap().pbi_status == libc::SSTOP;
        let observe = |pid: u32, expected: bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while stopped(pid) != expected {
                assert!(
                    std::time::Instant::now() < deadline,
                    "stop state of {pid} did not become {expected}"
                );
                std::thread::yield_now();
            }
        };
        // the snapshot predates the measurement's registration.
        let uid = unsafe { libc::getuid() };
        let world: Vec<_> = [owner_pid, workload_pid]
            .iter()
            .map(|pid| {
                let mut row =
                    parse_ps_output(&format!("{pid} 1 {uid} 00:01 0 /bin/sleep 30")).remove(0);
                row.started_at_ms = crate::windows::process_started_ms(*pid);
                row
            })
            .collect();
        let members = [&world[0], &world[1]];
        let mut ledger = PauseLedger::default();
        ledger.pause(owner_pid, &members).unwrap();
        observe(owner_pid, true);
        observe(workload_pid, true);
        ledger.resume(owner_pid).unwrap();
        observe(owner_pid, false);
        observe(workload_pid, false);

        let registered: crate::windows::WindowEntry = serde_json::from_value(serde_json::json!({
            "id": "quiet-successor", "kind": "quiet", "cores": 1,
            "holder_pid": measurement,
            "holder_started_ms": crate::windows::process_started_ms(measurement).unwrap(),
            "command": "fixture", "argv": [], "since_ms": 0,
        }))
        .unwrap();
        crate::windows::with_gate(|state| state.grants.push(registered)).unwrap();
        ledger.pause(owner_pid, &members).unwrap();
        observe(workload_pid, true);
        assert!(
            !stopped(owner_pid),
            "the shell that owns a registered quiet measurement must stay runnable"
        );
        assert!(!stopped(measurement));
        ledger.resume(owner_pid).unwrap();
        observe(workload_pid, false);

        // the owner is already paused when the measurement registers: the
        // refreshed tree omits it as a protected ancestor, and the pause must
        // still resume it.
        crate::windows::with_gate(|state| state.grants.clear()).unwrap();
        ledger.pause(owner_pid, &members).unwrap();
        observe(owner_pid, true);
        observe(workload_pid, true);
        let registered: crate::windows::WindowEntry = serde_json::from_value(serde_json::json!({
            "id": "quiet-late", "kind": "quiet", "cores": 1,
            "holder_pid": measurement,
            "holder_started_ms": crate::windows::process_started_ms(measurement).unwrap(),
            "command": "fixture", "argv": [], "since_ms": 0,
        }))
        .unwrap();
        crate::windows::with_gate(|state| state.grants.push(registered)).unwrap();
        ledger.pause(owner_pid, &[&world[1]]).unwrap();
        observe(owner_pid, false);
        assert!(stopped(workload_pid));
        ledger.resume(owner_pid).unwrap();
        observe(workload_pid, false);
    }

    #[test]
    fn idle_alert_receipt_survives_restart_and_preserves_retry_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("idle.json");
        let alert = crate::commands::alert::AlertRequest {
            require_coordinator: true,
            title: "Idle fleet Mac".into(),
            message: "Averaged 90% CPU idle over ten minutes.".into(),
            tier: crate::commands::alert::AlertTier::Strong,
            severity: Some(crate::commands::alert::AlertSeverity::Warn),
            machine: Some("mac-1".into()),
            session_id: None,
            session_label: None,
            project: None,
            reference: None,
        };
        let mut ledger = IdleAlertLedger::default();
        ledger.reserve("mac-1", alert.clone(), 600_000, 10_800_000);
        ledger.persist(&path).unwrap();
        let mut recovered = IdleAlertLedger::read(&path).unwrap();
        assert!(recovered.machines["mac-1"].pending);
        recovered.reserve("mac-1", alert.clone(), 700_000, 10_800_000);
        assert_eq!(recovered.machines["mac-1"].at_ms, 600_000);
        recovered.machines.get_mut("mac-1").unwrap().pending = false;
        recovered.persist(&path).unwrap();
        let mut restarted = IdleAlertLedger::read(&path).unwrap();
        restarted.reserve("mac-1", alert.clone(), 700_000, 10_800_000);
        assert_eq!(restarted.machines["mac-1"].at_ms, 600_000);
        restarted.reserve("mac-1", alert, 11_400_000, 10_800_000);
        assert_eq!(restarted.machines["mac-1"].at_ms, 11_400_000);
        assert!(restarted.machines["mac-1"].pending);
    }

    fn session(id: &str, pid: u32, wrapper: u32, headless: bool) -> SessionRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "pid": pid,
            "wrapper_pid": wrapper,
            "command": ["opencode"],
            "cwd": "/tmp",
            "headless": headless,
            "started_at_ms": 1000,
        }))
        .unwrap()
    }

    fn newest(ps: &str, sessions: &[SessionRecord]) -> Option<HeavyJobCandidate> {
        Attribution::new(&parse_ps_output(ps), sessions, &FLEET)
            .heavy_jobs(&[])
            .into_values()
            .next()
    }

    #[test]
    fn governor_pauses_only_owned_eligible_jobs() {
        {
            let sessions = [session("s1", 1000, 1000, true)];
            let mut processes = parse_ps_output(
                "
 1000 1 501 10:00 0.0 tm _session
 1001 1000 501 53:00 1.0 zsh -c start_stack_and_run_build
 1002 1001 501 53:00 1.0 /path/to/bun run dev
 1003 1002 501 00:20 90.0 clang -c native.c
 1004 1002 501 52:00 1.0 node vite
 1005 1001 501 00:10 90.0 cargo build
 1006 1005 501 00:01 95.0 rustc big.rs
",
            );
            processes[2].argv = Some(["/path/to/bun", "run", "dev"].map(str::to_string).to_vec());
            let attribution = Attribution::new(&processes, &sessions, &FLEET);
            let jobs = attribution.heavy_jobs(&[]);
            assert_eq!(jobs.keys().copied().collect::<Vec<_>>(), vec![1005]);
            let members: Vec<_> = attribution.members(1005).map(|proc| proc.pid).collect();
            assert_eq!(members, vec![1005, 1006]);
        }

        {
            let sessions = [session("s1", 1000, 1000, true)];
            let mut processes = parse_ps_output(
                "
 1000 1 501 10:00 0.0 tm _session
 1001 1000 501 53:00 1.0 zsh -c start_stack
 1002 1001 501 53:00 1.0 bun src/env.ts -- bun scripts/dev/dev-supervised.ts dev:factory:inner
 1003 1002 501 52:00 1.0 bun scripts/dev/dev-inner.ts
 1004 1003 501 00:20 90.0 esbuild --watch
 1005 1003 501 00:20 80.0 tsc --watch
 1006 1001 501 00:10 90.0 cargo build
",
            );
            processes[2].argv = Some(
                [
                    "bun",
                    "src/env.ts",
                    "--",
                    "bun",
                    "scripts/dev/dev-supervised.ts",
                    "dev:factory:inner",
                ]
                .map(str::to_string)
                .to_vec(),
            );
            processes[3].argv = Some(
                ["bun", "scripts/dev/dev-inner.ts"]
                    .map(str::to_string)
                    .to_vec(),
            );
            let jobs = Attribution::new(&processes, &sessions, &FLEET).heavy_jobs(&[]);
            assert_eq!(jobs.keys().copied().collect::<Vec<_>>(), vec![1006]);
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let lock = dir.path().join("0357ab166ce39385856a8302548c998c");
            std::fs::create_dir(&lock).unwrap();
            std::fs::write(
                lock.join("000000000002.owner"),
                r#"{"pid":1003,"start":1000}"#,
            )
            .unwrap();
            std::fs::write(
                lock.join("000000000002.child.1"),
                r#"{"pid":1004,"start":1000}"#,
            )
            .unwrap();
            let released = dir.path().join("released");
            std::fs::create_dir(&released).unwrap();
            std::fs::write(
                released.join("000000000001.owner"),
                r#"{"pid":1005,"start":1000}"#,
            )
            .unwrap();
            std::fs::write(released.join("000000000001.released"), "").unwrap();
            let mut holders = shared_lock_holders(&[dir.path().to_string_lossy().into_owned()]);
            holders.sort_unstable();
            assert_eq!(holders, [(1003, 1000), (1004, 1000)]);
            // an unchanged lock answers from the last read; a release moves the
            // lock directory's mtime and is read again.
            let mut again = shared_lock_holders(&[dir.path().to_string_lossy().into_owned()]);
            again.sort_unstable();
            assert_eq!(again, holders);
            std::fs::write(lock.join("000000000002.released"), "").unwrap();
            assert!(shared_lock_holders(&[dir.path().to_string_lossy().into_owned()]).is_empty());
            let ps = "
 1000 1 501 10:00 0.0 tm _session
 1001 1000 501 09:50 0.0 bash build.sh
 1002 1001 501 09:00 90.0 xcodebuild build
 1003 1002 501 09:00 90.0 bun simdriver
 1006 1000 501 08:00 90.0 bash waiter.sh
 1007 1006 501 08:00 90.0 xcodebuild build
 1005 1000 501 07:00 90.0 bash other.sh
";
            let processes = parse_ps_output(ps);
            let attribution = Attribution::new(&processes, &[], &FLEET);
            assert!(attribution.holds_shared_lock(1001, &holders));
            assert!(!attribution.holds_shared_lock(1006, &holders));
            assert!(!attribution.holds_shared_lock(1005, &holders));
        }

        {
            let sessions = [session("ses-1", 1001, 1000, true)];
            let ps = "1000 1 501 10:00 0.0 tm _session\n1001 1000 501 09:50 0.0 claude\n2000 1 501 00:20 100.0 Electron\n";
            let mut processes = parse_ps_output(ps);
            processes[2].owner_session = Some("ses-1".into());
            let classes = vec!["browser_test".into()];
            let select = |processes: &[ProcessRawEntry]| {
                Attribution::new(processes, &sessions, &FLEET)
                    .heavy_jobs(&classes)
                    .into_values()
                    .next()
            };
            assert_eq!(
                select(&processes).expect("owned desktop host").job_root,
                2000
            );
            processes[2].user_owned = true;
            assert!(select(&processes).is_none());
        }

        {
            let mut processes = parse_ps_output(
                "1000 1 501 10:00 0.0 tm _session\n1001 1000 501 09:50 0.0 claude\n1002 1001 501 00:30 0.0 sh capture.sh\n2000 1 501 00:20 100.0 AppDesktop\n3000 1 501 00:15 1.0 launchd_sim\n3001 3000 501 00:10 95.0 SpringBoard\n4000 1 501 00:05 100.0 AppDesktop\n",
            );
            processes[3].responsible = Some(1002);
            processes[4].sim_owner = Some("ses-1".into());
            processes[6].owner_session = Some("ses-1".into());
            let sessions = [session("ses-1", 1001, 1000, true)];
            let attribution = Attribution::new(&processes, &sessions, &FLEET);
            for (pid, root, sim) in [(2000, 2000, false), (3001, 3000, true), (4000, 4000, false)] {
                let lineage = attribution
                    .lineage(attribution.proc_map[&pid], true)
                    .expect("owner");
                assert_eq!(lineage.session.id, "ses-1");
                assert_eq!(lineage.job_root, root);
                assert_eq!(lineage.sim_ancestor, sim);
            }
            processes[6].user_owned = true;
            let attribution = Attribution::new(&processes, &sessions, &FLEET);
            assert!(
                attribution
                    .lineage(attribution.proc_map[&4000], true)
                    .is_none()
            );
            processes[3].responsible = Some(1000);
            let attribution = Attribution::new(&processes, &sessions, &FLEET);
            assert_eq!(
                attribution
                    .lineage(attribution.proc_map[&2000], true)
                    .unwrap()
                    .session
                    .id,
                "ses-1",
                "a session wrapper can prove responsibility without becoming the paused job"
            );
            let interactive = [session("ses-1", 1001, 1000, false)];
            let attribution = Attribution::new(&processes, &interactive, &FLEET);
            assert!(
                attribution
                    .lineage(attribution.proc_map[&2000], true)
                    .is_none()
            );
            assert!(
                attribution
                    .lineage(attribution.proc_map[&3001], true)
                    .is_none()
            );
        }

        {
            let sessions = [session("ses-1", 1001, 1000, true)];
            let mut processes = parse_ps_output(
            "
 1000 1 501 60:00 0.0 tm _session
 1001 1000 501 59:50 0.0 claude
 2000 1 501 55:00 15.0 bun /tmp/app/dist-cli/bin.js drive _playwright-tab-host https://app.localhost:3640/open 7881 1001 identity
 2001 2000 501 54:59 50.0 chromium --headless playwright
 3000 1001 501 00:10 90.0 playwright test
",
        );
            processes[2].responsible = Some(1001);
            let attribution = Attribution::new(&processes, &sessions, &FLEET);
            let jobs = attribution.heavy_jobs(&[]);
            assert_eq!(jobs.keys().copied().collect::<Vec<_>>(), vec![3000]);
            assert!(attribution.members(2000).next().is_none());

            // standalone cli binaries using `drive _playwright-tab-host` and native
            // binaries carrying `--lockstep` are protected by the same rules.
            let mut standalone = parse_ps_output(
            "
 1000 1 501 60:00 0.0 tm _session
 1001 1000 501 59:50 0.0 claude
 2000 1 501 55:00 15.0 app-cli drive _playwright-tab-host https://app.localhost:3640/open 7881 1001 identity
 2001 2000 501 54:59 50.0 chromium --headless playwright
 2100 1001 501 40:00 20.0 capture-bin record --lockstep
 2101 2100 501 39:59 50.0 chromium --headless playwright
 3000 1001 501 00:10 90.0 playwright test
",
        );
            standalone[2].responsible = Some(1001);
            standalone[2].argv = Some(
                [
                    "app-cli",
                    "drive",
                    "_playwright-tab-host",
                    "https://app.localhost:3640/open",
                    "7881",
                    "1001",
                    "identity",
                ]
                .map(str::to_string)
                .to_vec(),
            );
            let attribution = Attribution::new(&standalone, &sessions, &FLEET);
            let jobs = attribution.heavy_jobs(&[]);
            assert_eq!(jobs.keys().copied().collect::<Vec<_>>(), vec![3000]);
            assert!(attribution.members(2000).next().is_none());
            assert!(attribution.members(2100).next().is_none());
        }

        {
            let ps = "
 1000     1   501    10:00   0.0 tm _session
 1001  1000   501    09:50   0.0 opencode
 1002  1001   501    00:30  99.0 rustc newer.rs
";
            assert!(newest(ps, &[session("ses-1", 1001, 1000, false)]).is_none());
        }

        {
            let ps = "
 1000     1   501    10:00   0.0 tm _session
 1001  1000   501    09:50   0.0 opencode
 1004  1001     0    00:10  99.0 rustc --crate-name rootbuild
";
            assert!(newest(ps, &[session("ses-1", 1001, 1000, true)]).is_none());
        }
    }

    #[test]
    fn governor_census_keeps_process_ids_and_argv_intact() {
        let args = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome  --headless";
        let rows = parse_ps_output(&format!(" 1002  1001  501  02-01:02:30.45  187.5 {args}\n"));
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].pid, rows[0].ppid, rows[0].uid), (1002, 1001, 501));
        assert_eq!(rows[0].cpu_percent, 187.5);
        assert_eq!(rows[0].etime_secs, 2 * 86400 + 3750);
        assert_eq!(rows[0].args, args);
    }

    #[test]
    fn quiet_windows_protect_nested_measurements_and_process_identity() {
        {
            // a nested quiet measurement keeps its isolation.
            let ps = "
 1000     1   501    10:00   0.0 tm _session
 1001  1000   501    09:50   0.0 claude
 1002  1001   501    05:00   1.0 sh -c ./build-and-measure.sh
 1003  1002   501    04:00  90.0 cargo build
 1004  1003   501    00:10  95.0 rustc big.rs
 1005  1002   501    00:05   0.0 tm window run quiet -- bun bench
 1006  1005   501    00:05 100.0 bun bench
";
            let processes = parse_ps_output(ps);
            let sessions = [session("ses-1", 1001, 1000, true)];
            let attribution = Attribution::new(&processes, &sessions, &FLEET);
            let root = 1003;
            let tree: Vec<_> = attribution.members(root).map(|proc| proc.pid).collect();
            // the script that owns the nested measurement stays runnable.
            assert_eq!(tree, vec![1003, 1004]);
            assert!(attribution.members(1002).next().is_none());
            assert_eq!(
                attribution
                    .members(root)
                    .map(|p| p.cpu_percent)
                    .sum::<f64>(),
                185.0
            );
            assert!(attribution.members(999).next().is_none());

            // a quiet successor under a heavy window: the window and its shell
            // stay runnable, unrelated work in the same session still pauses.
            let ps = "
 1000     1   501    10:00   0.0 tm _session
 1001  1000   501    09:50   0.0 claude
 1002  1001   501    05:00   0.0 tm window run heavy -- sh -c ./go.sh
 1003  1002   501    05:00   0.0 sh ./go.sh
 1004  1003   501    04:00  90.0 rustc big.rs
 1005  1003   501    00:05   0.0 tm window run quiet --successor -- bun bench
 1006  1005   501    00:05 100.0 bun bench
 1007  1001   501    00:20  80.0 ffmpeg -i in.mp4 out.mp4
";
            let sessions = [session("ses-1", 1001, 1000, true)];
            let processes = parse_ps_output(ps);
            let attribution = Attribution::new(&processes, &sessions, &FLEET);
            for ancestor in [1002, 1003] {
                assert!(attribution.members(ancestor).next().is_none(), "{ancestor}");
            }
            for root in [1004, 1007] {
                assert_eq!(
                    attribution.members(root).map(|p| p.pid).collect::<Vec<_>>(),
                    [root]
                );
            }
        }

        {
            // a browser the measurement launched detaches to pid 1 and keeps only
            // its session env, so ancestry no longer shows it belongs to the window.
            let sessions = [session("ses-1", 1001, 1000, true)];
            let ps = "
 1000     1   501    10:00   0.0 tm _session
 1001  1000   501    09:50   0.0 claude
 2000     1   501    00:30  90.0 rustc big.rs
 2001  2000   501    00:30  90.0 rustc helper.rs
";
            let mut processes = parse_ps_output(ps);
            for row in processes.iter_mut().filter(|row| row.pid >= 2000) {
                row.owner_session = Some("ses-1".into());
            }
            let find = |processes: &[ProcessRawEntry]| {
                Attribution::new(processes, &sessions, &FLEET)
                    .heavy_jobs(&[])
                    .into_values()
                    .next()
            };
            assert_eq!(find(&processes).unwrap().job_root, 2000);
            processes[2].window_member = true;
            assert!(
                find(&processes).is_none(),
                "a member and its children stay runnable"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quiet_window_members_survive_a_pause_by_exact_identity() {
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        struct OwnedChild(std::process::Child);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let spawn = || {
            OwnedChild(
                std::process::Command::new("/bin/sleep")
                    .arg("30")
                    .spawn()
                    .unwrap(),
            )
        };
        let (member, recycled, outside) = (spawn(), spawn(), spawn());
        let pids = [member.0.id(), recycled.0.id(), outside.0.id()];
        let stopped =
            |pid: u32| crate::session::proc_bsdinfo(pid).unwrap().pbi_status == libc::SSTOP;
        let wait_stopped = |pid: u32, expected| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while stopped(pid) != expected {
                assert!(std::time::Instant::now() < deadline, "pid {pid} stop state");
                std::thread::yield_now();
            }
        };
        let uid = unsafe { libc::getuid() };
        let world: Vec<ProcessRawEntry> = pids
            .iter()
            .map(|pid| {
                let mut row =
                    parse_ps_output(&format!("{pid} 1 {uid} 00:01 0 /bin/sleep 30")).remove(0);
                row.started_at_ms = crate::windows::process_started_ms(*pid);
                row
            })
            .collect();
        let start = |pid: u32| crate::windows::process_started_ms(pid).unwrap();
        // the window's own holder is this live process; its command's forks are
        // published members, one of them under a start identity that is not the
        // process's own, as a recycled pid would carry.
        let holder: crate::windows::WindowEntry = serde_json::from_value(serde_json::json!({
            "id": "quiet-members", "kind": "quiet",
            "holder_pid": std::process::id(),
            "holder_started_ms": start(std::process::id()),
            "command": "fixture", "argv": [], "since_ms": 0,
            "members": [[pids[0], start(pids[0])], [pids[1], start(pids[1]) + 1]],
        }))
        .unwrap();
        crate::windows::with_gate(|state| state.grants.push(holder)).unwrap();
        let mut ledger = PauseLedger::default();
        ledger
            .pause(pids[2], &[&world[0], &world[1], &world[2]])
            .unwrap();
        wait_stopped(pids[2], true);
        wait_stopped(pids[1], true);
        wait_stopped(pids[0], false);
        ledger.resume(pids[2]).unwrap();
        wait_stopped(pids[2], false);
        wait_stopped(pids[1], false);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn kernel_argv_keeps_a_spaced_git_checkout_whole() {
        let tmp = tempfile::tempdir().expect("owned tempdir");
        let checkout = tmp.path().join("repo with spaces");
        std::fs::create_dir(&checkout).expect("spaced checkout dir");
        struct OwnedChild(std::process::Child);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = OwnedChild(
            std::process::Command::new("/usr/bin/git")
                .args([
                    "-C",
                    &checkout.display().to_string(),
                    "hash-object",
                    "--stdin",
                ])
                // git traces its own start, so the argv is read after exec.
                .env("GIT_TRACE", "2")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn argv fixture"),
        );
        let mut started = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.0.stderr.as_mut().expect("trace pipe")),
            &mut started,
        )
        .expect("git trace line");
        let pid = child.0.id();
        let raw = crate::process_env::process_arguments(pid).expect("kernel argv");
        let argv: Vec<String> = raw
            .iter()
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        let flag = argv
            .iter()
            .position(|arg| arg == "-C")
            .expect("fixture carries -C");
        assert_eq!(
            argv[flag + 1],
            checkout.display().to_string(),
            "the spaced checkout is one argv element"
        );
        assert_eq!(
            argv[flag + 2..],
            ["hash-object".to_string(), "--stdin".to_string()],
            "the subcommand follows the spaced value"
        );
        let ps = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "args="])
            .output()
            .expect("ps argv fixture");
        let flattened = String::from_utf8_lossy(&ps.stdout);
        assert!(
            flattened.split_whitespace().count() > argv.len(),
            "ps flattens the spaced checkout into extra words: {flattened:?}"
        );
        // the parser reads the git vector, not the wrapper's argv[0].
        let mut git_argv = vec!["git".to_string()];
        git_argv.extend_from_slice(&argv[flag..]);
        assert!(
            !git_runs_network_subcommand_argv(&git_argv),
            "hash-object is local, never transport"
        );
        let _ = child.0.kill();
        let _ = child.0.wait();
    }
}
