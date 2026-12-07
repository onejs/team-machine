//! Resource windows (plans/fleet-policy.md §3): per-machine leases tm grants
//! from policy, so no agent asks a person for a build slot or a quiet
//! measurement.
//!
//! `heavy` admits by requested cores (`heavy_windows = 0` disables it) and refuses while
//! the machine is under its configured CPU floor or cannot
//! fit the requested cores beside all consumers and reservations. A held heavy
//! job idle for [`IDLE_HEAVY_LEND_MS`] lends its slot: heavy and quiet waiters
//! are admitted beside it, still subject to the CPU, disk and memory floors.
//! Idle streaks live in the gate state itself, sampled by every admission
//! check, so a heavy attempt that refuses still seeds the history the next
//! attempt or a polling quiet request lends on. `quiet` is exclusive once
//! granted, and a waiting quiet request drains later heavy work.
//! Narrow requests share slots in occupancy reporting; every heavy request
//! admits on core capacity.
//! Later quiet requests wait behind queued heavy work. One bounded quiet run
//! can pass a queue whose earlier heavy requests lack available memory.
//! Quiet holds end when the command exits or its max duration passes.
//! On Macs with quiet simulator isolation, quiet also drains windows with
//! simulator claims and shuts down idle foreign claimed devices unless a
//! pending or granted window on this host owns that claim. two prepared
//! simulators keep FIFO order instead of waiting on each other's drain.
//!
//! One admission gate, not bare flock: every grant and pending request lives
//! in `windows/state.json`, and every check-and-grant, release and cleanup
//! runs under one short exclusive flock on `windows/admission.lock`. flock
//! alone has no writer priority (a queued exclusive lock lets new shared
//! locks through on macOS), so the pending quiet request is explicit state.
//!
//! A grant is live while its holder (the `tm window` process, identified by
//! pid and kernel start time) lives or while any process remains in the
//! command's process group: a holder killed outright leaves its command
//! running, and that command still holds the slot. an authenticated phase
//! release returns capacity early while the wrapper keeps supervising cleanup.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config_engine::MachinePolicy;
use crate::machine::{MemoryPressureLevel, WindowSummary};

#[path = "windows_watchdog.rs"]
pub(crate) mod watchdog;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Heavy,
    Quiet,
}

impl WindowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heavy => "heavy",
            Self::Quiet => "quiet",
        }
    }
}

/// `ps` text of a `tm window run quiet` or `tm run --window quiet` holder.
pub fn argv_is_quiet_window(args: &str) -> bool {
    argv_window_kind(args) == Some("quiet")
}

/// the window kind a `tm window run <kind>` or `tm run --window <kind>` command
/// takes. the kind may follow flags; a flag `tm window run` grows has to be
/// listed here: a holder the governor cannot recognize loses its isolation,
/// and the measurement's descendants are stopped.
pub fn argv_window_kind(args: &str) -> Option<&str> {
    let mut argv = args.split_whitespace().skip(1);
    match argv.next() {
        Some("window") if argv.next() == Some("run") => {}
        Some("run" | "r") => {
            let mut head = argv.take_while(|word| *word != "--");
            while let Some(word) = head.next() {
                if word == "--window" {
                    return head.next();
                }
                if let Some(kind) = word.strip_prefix("--window=") {
                    return Some(kind);
                }
            }
            return None;
        }
        _ => return None,
    }
    while let Some(word) = argv.next() {
        if matches!(
            word,
            "--local"
                | "--narrow"
                | "--service"
                | "--wait"
                | "--no-cpu-pause"
                | "--independent"
                | "--successor"
        ) || (word.starts_with("--") && word.contains('='))
        {
            continue;
        }
        if matches!(
            word,
            "--cores"
                | "--timeout"
                | "--max"
                | "--min-idle"
                | "--max-gpu-busy"
                | "--max-load-1m"
                | "--profile"
                | "--priority"
                | "--memory-mib"
                | "--scope"
                | "--boost-file"
        ) {
            argv.next();
            continue;
        }
        return Some(word);
    }
    None
}

/// a window that explicitly takes ownership from its launching observer.
/// the command start is a kernel identity, not the wall-clock run timestamp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndependentWindow {
    pub max_ms: u64,
    pub command_started_ms: u64,
}

/// one holder of a grant or a pending request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowEntry {
    pub id: String,
    pub kind: WindowKind,
    #[serde(default)]
    pub cores: u32,
    /// policy-classified narrow probe; like a caller-declared `narrow` grant it
    /// skips the governor-pause barrier (and the heavy queue while it holds), and
    /// still obeys active quiet windows, queue order and resource fit.
    #[serde(default)]
    pub resource_sized: bool,
    /// policy-classified movable heavy work (`remote` or `portable`): must not
    /// consume a queued quiet request's local noise-yield turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub movable: bool,
    /// caller-declared service provisioning (a recorder or runtime setup):
    /// even without --wait it holds a queue place, so under a held quiet window it
    /// waits in line instead of refusing at once. held services reserve
    /// cores and drain for quiet work, but consume no build slots.
    #[serde(default)]
    pub service: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub independent: Option<IndependentWindow>,
    pub holder_pid: u32,
    /// kernel start time of the holder, so a recycled pid is not the holder.
    pub holder_started_ms: u64,
    /// the command's process group, once it is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) maintenance_reserves_core: bool,
    /// a quiet window's workload, including prepared predecessor processes,
    /// by pid and kernel start identity. a process that detaches to pid 1
    /// stays a member and is never governed as outside work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<(u32, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub command: String,
    /// the command's argument vector, the only input to dev-server
    /// classification: `command` is its space-joined display form, which
    /// cannot tell `--cwd '/tmp/a b'` from two words. `Some(empty)` for a
    /// label that is not a launched command (maintenance windows). `None` only
    /// in an entry persisted before this field existed: [`read_state`] gives it
    /// the words it was admitted under (a whitespace split of `command`), once,
    /// so no consumer sees `None` and a live dev-server grant stays outside the
    /// window accounting across the upgrade.
    #[serde(default)]
    pub argv: Option<Vec<String>>,
    /// when the request arrived, for queue age. a grant's held age reads
    /// [`WindowEntry::granted_ms`] instead, so queued time never counts as
    /// held time.
    pub since_ms: u64,
    /// when the grant was admitted, stamped at grant time. `None` for pending
    /// requests and for grants written before grant timestamps existed
    /// (legacy: age unknown, never invented).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub borrowed_quiet: bool,
    /// when the granted command's child started, stamped right after spawn.
    /// `None` while the grant waits to spawn and for grants written before
    /// command-start timestamps existed (legacy: run age unknown, never
    /// invented from the grant time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_started_ms: Option<u64>,
    /// why a pending request is waiting, from its latest admission check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_wait: Option<QuietWait>,
    /// a pending quiet request whose latest check waits only on observed
    /// outside CPU activity or a caller's CPU or GPU threshold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub noise_wait: bool,
    /// a pending request outside a host eligibility floor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
    /// later heavy requests admitted ahead of this quiet request through its
    /// noise yield. status reports it so a long quiet wait names its cause.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub yielded: u32,
    /// caller timing thresholds for a quiet request: the grant waits for at
    /// least this much CPU idle and at most this much GPU busy. `None` means
    /// the caller named no threshold and the sample never gates the grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cpu_idle_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_gpu_busy_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_load_1m: Option<f64>,
    /// a heavy grant its caller declared narrow (a bounded probe, not a
    /// suite): narrow grants share reported slots. cores still reserve.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub narrow: bool,
    /// retain reserved cores when work runs outside the sampled process tree.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_cores: bool,
    /// caller-declared purpose priority. higher goes first; waiting adds
    /// `priority_aging_secs` steps so a low priority request is not starved.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub priority: i32,
    /// live boost read from the caller's boost file while waiting; the better
    /// of it and `priority` orders the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boost: Option<i32>,
    /// memory (MiB) reserved against the machine's `heavy_memory_mib`
    /// budget while the grant is held. zero uses the heavy default.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub memory_mib: u64,
    /// the profile opted out of the memory budget and the memory-pressure
    /// gate: work that compiles nothing reserves none and shares with any holder.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory_exempt: bool,
    /// named resources: `name` is exclusive; `name=group` shares only with
    /// the same group. different groups and exclusive holders conflict.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// the heavy ancestor grant this quiet request replaces when it is
    /// admitted: the ancestor's grant converts to the quiet grant under one
    /// gate lock, so isolation never has a gap another request can fill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_of: Option<String>,
    /// configured execution profile the terms came from, for status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}
fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// the order key of a waiting request: priority plus one step per aging
/// period waited. aging of zero disables it.
fn effective_priority(entry: &WindowEntry, policy: &MachinePolicy, now_ms: u64) -> i64 {
    let base = i64::from(entry.priority.max(entry.boost.unwrap_or(i32::MIN)));
    let periods = match policy.priority_aging_secs {
        0 => 0,
        secs => now_ms.saturating_sub(entry.since_ms) / (secs * 1000),
    };
    let aged =
        base.saturating_add((periods as i64).saturating_mul(i64::from(policy.priority_aging_step)));
    match policy.priority_aging_ceiling {
        Some(ceiling) => aged.min(i64::from(ceiling).max(base)),
        None => aged,
    }
}

/// how long a grant has actually held; legacy grants have unknown held age.
pub fn held_ms(entry: &WindowEntry, now_ms: u64) -> Option<u64> {
    entry
        .granted_ms
        .map(|granted| now_ms.saturating_sub(granted))
}

pub(crate) fn exclusive_limit(lease: Option<u64>, ceiling: u64) -> Option<u64> {
    lease
        .into_iter()
        .chain([ceiling])
        .filter(|&limit| limit > 0)
        .min()
}

/// how long the request queued before its grant; `None` while pending and
/// for grants written before grant timestamps existed (never invented).
pub fn queued_ms(entry: &WindowEntry) -> Option<u64> {
    entry
        .granted_ms
        .map(|granted| granted.saturating_sub(entry.since_ms))
}

/// how long the granted command has run; `None` until the child starts and
/// for grants written before command-start timestamps existed (never
/// invented from the grant time, so queue delay never reads as execution).
pub fn run_ms(entry: &WindowEntry, now_ms: u64) -> Option<u64> {
    entry
        .command_started_ms
        .map(|started| now_ms.saturating_sub(started))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_idle_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) quiet_backfilled_head: Option<String>,
    /// capacity returned at a phase boundary; independent ownership still
    /// protects these commands until their wrapper finishes cleanup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub released: Vec<WindowEntry>,
    /// completed heavy runs still owe this core capacity. these reservations
    /// expire without a live holder, sleeper, or stopped command.
    #[serde(default)]
    pub cpu_repayments: Vec<CpuRepayment>,
    #[serde(default)]
    pub grants: Vec<WindowEntry>,
    /// waiting requests in arrival order.
    #[serde(default)]
    pub pending: Vec<WindowEntry>,
    /// last job-cpu census per held heavy grant, shared by every admission
    /// check so refused-at-once heavy and polling quiet read one idle
    /// history. absent in states written before idle lending existed.
    #[serde(default)]
    pub idle_samples: std::collections::HashMap<String, IdleSample>,
}

/// excess CPU repays at the command's admitted core rate. it counts only
/// toward heavy core fit, not live job counts or quiet drains.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpuRepayment {
    pub id: String,
    pub cores: u32,
    pub until_ms: u64,
}

/// what the machine looks like to admission right now.
#[derive(Debug, Clone)]
pub struct Measured {
    pub host: MeasuredHost,
    pub cores: u64,
    pub governor_paused_jobs: u32,
    /// idle the policy reserves for paused jobs to resume.
    pub recovery_idle_percent: f64,
    /// the daemon's fresh sample; `None` when it has none to give.
    pub cpu_idle_percent: Option<f64>,
    /// the existing GPU busy sample; `None` when the machine reports none.
    pub gpu_busy_percent: Option<f64>,
    pub free_disk_gib: Option<f64>,
    pub home_free_disk_gib: Option<f64>,
    pub memory_pressure: Option<MemoryPressureLevel>,
    pub memory_available_bytes: Option<u64>,
    /// one-minute load average, `None` when unreadable; judged only against
    /// the configured load cap.
    pub load_1m: Option<f64>,
    pub io_stalled_processes: Option<u32>,
    /// when the sample was taken, to age pending requests.
    pub now_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MeasuredHost {
    pub console_aqua: Option<bool>,
    pub job_volume: Option<PathBuf>,
    pub home_volume: Option<PathBuf>,
    pub(crate) admission: crate::window_policy::Decision,
}

/// how long a heavy grant's job must stay idle before its slot is lent.
pub const IDLE_HEAVY_LEND_MS: u64 = 0;

/// how often an admission check samples the held grants' jobs.
pub const IDLE_HEAVY_SAMPLE_MS: u64 = 0;

const HEAVY_CPU_AVERAGE_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct QuietWait {
    timeout_ms: Option<u64>,
}

impl QuietWait {
    pub fn new(timeout: Option<Duration>) -> Self {
        Self {
            timeout_ms: timeout.map(|limit| limit.as_millis().try_into().unwrap_or(u64::MAX)),
        }
    }

    pub(crate) fn limit(self, policy: &MachinePolicy) -> Option<Duration> {
        self.timeout_ms.map(Duration::from_millis).or_else(|| {
            (policy.quiet_exclusive_drain_secs > 0)
                .then(|| Duration::from_secs(policy.quiet_exclusive_drain_secs))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct HeavyCpuAverage {
    cores: f64,
    observed_ms: u64,
    fresh_until_ms: u64,
}

/// the last job-cpu census of one held heavy grant, plus its current idle
/// streak. the per-process map is a vec because json maps need string keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IdleSample {
    /// when this census was taken.
    pub at_ms: u64,
    /// cumulative cpu centiseconds per (pid, kernel start ms).
    pub cpu_cs: Vec<((u32, u64), u64)>,
    /// when the current idle streak began; none while the job works or before
    /// its second sample (one sample proves nothing about idleness).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since_ms: Option<u64>,
    /// when the job began averaging under the configured light-job cores,
    /// which lends its reservation to heavy requests only. none while it
    /// works harder or when no light threshold is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    average: Option<HeavyCpuAverage>,
}

impl WindowState {
    fn track_quiet_idle(&mut self, now_ms: u64) {
        if self.has_quiet() {
            self.quiet_idle_since_ms = None;
        } else {
            self.quiet_idle_since_ms.get_or_insert(now_ms);
        }
    }

    pub(crate) fn quiet_lend_max_ms(&self, policy: &MachinePolicy, now_ms: u64) -> Option<u64> {
        let lending = policy.quiet_lending?;
        (!self.has_quiet()
            && now_ms.saturating_sub(self.quiet_idle_since_ms?) >= lending.idle_ms.get())
        .then_some(lending.max_ms.get())
    }

    /// a quiet window is held or able to drain the host.
    pub(crate) fn has_quiet(&self) -> bool {
        self.grants
            .iter()
            .chain(&self.pending)
            .any(WindowEntry::quiet_barrier)
    }

    pub fn reserve_cpu_debt(&mut self, id: &str, cores: u32, debt_secs: f64, now_ms: u64) {
        self.cpu_repayments
            .retain(|debt| debt.id != id && debt.until_ms > now_ms);
        if debt_secs > 0.0 && debt_secs.is_finite() {
            let cores = cores.max(1);
            let repay_ms = (debt_secs * 1000.0 / f64::from(cores)).ceil() as u64;
            self.cpu_repayments.push(CpuRepayment {
                id: id.into(),
                cores,
                until_ms: now_ms.saturating_add(repay_ms),
            });
        }
    }

    /// fold one job-cpu census into the idle streaks, dropping streaks for
    /// grants no longer held. a job that used under
    /// [`crate::process_hygiene::IDLE_BURN_WORK_CORES`] since the previous
    /// sample extends its streak; any real work resets it.
    pub fn record_idle_samples(
        &mut self,
        totals: &std::collections::HashMap<String, std::collections::HashMap<(u32, u64), u64>>,
        now_ms: u64,
        light_cores: f64,
        sample_ms: u64,
    ) {
        self.idle_samples.retain(|id, _| {
            self.grants
                .iter()
                .any(|grant| grant.kind == WindowKind::Heavy && &grant.id == id)
        });
        for (id, after) in totals {
            let Some(grant) = self
                .grants
                .iter()
                .find(|grant| grant.kind == WindowKind::Heavy && &grant.id == id)
            else {
                continue;
            };
            match self.idle_samples.entry(id.clone()) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(IdleSample {
                        at_ms: now_ms,
                        cpu_cs: after.iter().map(|(key, cpu)| (*key, *cpu)).collect(),
                        ..IdleSample::default()
                    });
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    let previous = slot.get_mut();
                    let since = previous.at_ms;
                    let elapsed_ms = now_ms.saturating_sub(since);
                    if elapsed_ms < 10 {
                        continue;
                    }
                    let before: std::collections::HashMap<(u32, u64), u64> =
                        previous.cpu_cs.iter().cloned().collect();
                    let cores = crate::process_hygiene::descendant_cores_between(
                        &before, after, since, now_ms,
                    );
                    let fresh_ms = sample_ms.saturating_mul(2).max(HEAVY_CPU_AVERAGE_MS);
                    previous.average = (!grant.hold_cores
                        && grant.command_started_ms.is_some_and(|at| at <= since)
                        && !before.is_empty()
                        && !after.is_empty()
                        && elapsed_ms <= fresh_ms)
                        .then(|| {
                            let prior = previous.average.filter(|avg| since <= avg.fresh_until_ms);
                            let old = prior.map_or(f64::from(grant.cores), |avg| avg.cores);
                            let weight =
                                1.0 - (-(elapsed_ms as f64) / HEAVY_CPU_AVERAGE_MS as f64).exp();
                            HeavyCpuAverage {
                                cores: old + (cores - old) * weight,
                                observed_ms: prior
                                    .map_or(0, |avg| avg.observed_ms)
                                    .saturating_add(elapsed_ms),
                                fresh_until_ms: now_ms.saturating_add(fresh_ms),
                            }
                        });
                    previous.at_ms = now_ms;
                    previous.cpu_cs = after.iter().map(|(key, cpu)| (*key, *cpu)).collect();
                    if cores >= crate::process_hygiene::IDLE_BURN_WORK_CORES {
                        previous.idle_since_ms = None;
                    } else {
                        previous.idle_since_ms.get_or_insert(since);
                    }
                    // a job that polls or waits on remote work averages a
                    // little CPU forever; that is light, not working.
                    if light_cores > 0.0 && cores < light_cores {
                        previous.light_since_ms.get_or_insert(since);
                    } else {
                        previous.light_since_ms = None;
                    }
                }
            }
        }
    }

    /// heavy grants freshly proven idle for the whole lend period (engine
    /// `windows.idle_heavy_lend_ms`, [`IDLE_HEAVY_LEND_MS`] when unconfigured).
    /// a streak lends only on the check that just sampled it (`at_ms` is this
    /// check's `now_ms`), so a decision never rests on another check's stale
    /// streak while the job burns now.
    pub fn lent_grants(&self, now_ms: u64, lend_ms: u64) -> std::collections::HashSet<String> {
        self.lent(now_ms, lend_ms, None)
    }

    /// grants whose reservation a heavy request may sit beside: the idle ones
    /// [`Self::lent_grants`] lends, plus jobs that stayed under the light-job
    /// cores for the lend period. the sample may be up to `fresh_ms` old
    /// (both placement and heavy admission skip rescanning within
    /// `idle_heavy_sample_ms`, so both accept samples up to two intervals old;
    /// measured CPU still gates heavy admission, dropping only promised cores).
    pub fn lent_to_heavy(
        &self,
        now_ms: u64,
        lend_ms: u64,
        fresh_ms: u64,
    ) -> std::collections::HashSet<String> {
        self.lent(now_ms, lend_ms, Some(fresh_ms))
    }

    fn lent(
        &self,
        now_ms: u64,
        lend_ms: u64,
        fresh_ms: Option<u64>,
    ) -> std::collections::HashSet<String> {
        if lend_ms == 0 {
            return Default::default();
        }
        self.grants
            .iter()
            .filter(|grant| grant.kind == WindowKind::Heavy && !grant.hold_cores)
            .filter_map(|grant| {
                let sample = self.idle_samples.get(&grant.id)?;
                let (fresh, light_since) = match fresh_ms {
                    Some(max_age) => (
                        now_ms.saturating_sub(sample.at_ms) <= max_age,
                        sample.light_since_ms,
                    ),
                    None => (sample.at_ms == now_ms, None),
                };
                (fresh
                    && sample
                        .idle_since_ms
                        .into_iter()
                        .chain(light_since)
                        .any(|since| sample.at_ms.saturating_sub(since) >= lend_ms))
                .then(|| grant.id.clone())
            })
            .collect()
    }
}

impl WindowEntry {
    fn quiet_barrier(&self) -> bool {
        self.kind == WindowKind::Quiet && !self.unavailable
    }

    fn queued_quiet(&self, policy: &MachinePolicy, now_ms: u64) -> bool {
        self.quiet_barrier() && quiet_wait_remaining_ms(self, policy, now_ms) != Some(0)
    }
}

/// cores the counted heavy grants and repayments reserve once `lent` grants
/// stop holding theirs; what placement charges a host.
pub fn reserved_heavy_cores_beside(
    state: &WindowState,
    lent: &std::collections::HashSet<String>,
    now_ms: u64,
) -> u32 {
    reserved_heavy_cores(state, now_ms, Some(lent))
}

/// one job-cpu census for every held heavy grant: per-(pid, start) cumulative
/// cpu centiseconds. no heavy grant means no scan; a failed scan samples
/// nothing, which lends nothing.
pub fn sample_heavy_jobs(
    state: &WindowState,
    now_ms: u64,
    sample_ms: u64,
) -> std::collections::HashMap<String, std::collections::HashMap<(u32, u64), u64>> {
    if sample_ms == 0
        || state
            .grants
            .iter()
            .any(|grant| grant.kind == WindowKind::Quiet)
    {
        return Default::default();
    }
    let mut due = counted_heavy(&state.grants)
        .filter(|grant| {
            state
                .idle_samples
                .get(&grant.id)
                .is_none_or(|sample| now_ms.saturating_sub(sample.at_ms) >= sample_ms.max(10))
        })
        .peekable();
    if due.peek().is_none() {
        return Default::default();
    }
    let Ok(rows) = crate::process_hygiene::scan_ps() else {
        return Default::default();
    };
    due.map(|grant| {
        let cpu = crate::process_hygiene::window_job_cpu(&rows, grant.holder_pid, grant.pgid);
        (grant.id.clone(), cpu)
    })
    .collect()
}

/// `state` as a request sees it once `lent` grants stop holding slots.
pub fn without_lent(state: &WindowState, lent: &std::collections::HashSet<String>) -> WindowState {
    WindowState {
        quiet_idle_since_ms: state.quiet_idle_since_ms,
        quiet_backfilled_head: state.quiet_backfilled_head.clone(),
        grants: state
            .grants
            .iter()
            .filter(|grant| grant.kind != WindowKind::Heavy || !lent.contains(&grant.id))
            .cloned()
            .collect(),
        released: state.released.clone(),
        pending: state.pending.clone(),
        idle_samples: state.idle_samples.clone(),
        cpu_repayments: state.cpu_repayments.clone(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Grant,
    Drain(String),
    Wait(String),
    Refuse(String),
    Unavailable(String),
}

/// a long-lived development server holds no window: it runs until stopped,
/// so a grant for one never drains and starves every queued request behind
/// it. setup (install, build) runs in a window; the server itself runs
/// directly without one, as unenrolled work beside later grants.
///
/// the process is the selected script or subcommand. a later argument, a
/// word after `--`, or the operand of a flag is not that selection, so
/// `bun run test -- dev` and `bun run --cwd dev build` stay bounded work.
pub fn is_dev_server_command(argv: &[String]) -> bool {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    is_dev_server_words(&words)
}

/// flags whose next word is an operand (path, package, port), never the
/// selected script. `--flag=value` carries its operand in the same word.
const PACKAGE_VALUE_FLAGS: &[&str] = &[
    "--cwd",
    "--prefix",
    "--dir",
    "-C",
    "--config",
    "-c",
    "--filter",
    "-F",
    "--workspace",
    "-w",
    "--preload",
    "-r",
    "--require",
    "--import",
    "--shell",
    "--script-shell",
    "--conditions",
    "--env-file",
    "--port",
    "--userconfig",
    "--cache",
    "--cache-folder",
    "--registry",
    "--tsconfig-override",
    "--store-dir",
    "--state-dir",
    "--npmrc-auth-file",
    "--use-yarnrc",
    "--watch-kill-signal",
    "--elide-lines",
];

const CLI_VALUE_FLAGS: &[&str] = &[
    "--cwd",
    "--config",
    "-c",
    "--port",
    "-p",
    "--hostname",
    "-H",
    "--host",
    "--filter",
    "-F",
    "--dir",
    "-C",
    "--prefix",
    "--base",
    "--logLevel",
    "-l",
    "--configLoader",
    "--mode",
    "-m",
];

const DEV_SCRIPTS: &[&str] = &["dev", "develop", "serve", "preview", "start"];

pub(crate) fn is_dev_server_words(words: &[&str]) -> bool {
    if invocation_is_dev_server(words) {
        return true;
    }
    // wrappers re-exec after `--`, e.g. `bun src/env.ts -- bun scripts/dev/dev-inner.ts`.
    if let Some(index) = words.iter().position(|word| *word == "--") {
        return is_dev_server_words(&words[index + 1..]);
    }
    false
}

fn invocation_is_dev_server(words: &[&str]) -> bool {
    let Some((program, args)) = command_program(words) else {
        return false;
    };
    match program {
        "bun" | "npm" | "yarn" | "pnpm" | "npx" | "bunx" | "yarnpkg" | "node" | "deno" => {
            package_script(program, args).is_some_and(script_is_dev_server)
        }
        "vite" => vite_is_server(args),
        "next" => matches!(
            selected_positional(args, CLI_VALUE_FLAGS),
            Some("dev" | "start")
        ),
        "nuxt" | "astro" | "remix" | "one" => {
            selected_positional(args, CLI_VALUE_FLAGS) == Some("dev")
        }
        "expo" => selected_positional(args, CLI_VALUE_FLAGS) == Some("start"),
        "webpack" => selected_positional(args, CLI_VALUE_FLAGS) == Some("serve"),
        "hugo" => selected_positional(args, CLI_VALUE_FLAGS) == Some("server"),
        "jekyll" => {
            matches!(
                selected_positional(args, CLI_VALUE_FLAGS),
                Some("serve" | "server")
            )
        }
        "gatsby" => {
            matches!(
                selected_positional(args, CLI_VALUE_FLAGS),
                Some("develop" | "serve")
            )
        }
        "python" | "python3" => python_http_server(args),
        "serve" | "http-server" | "caddy" => !is_help_or_version(args, false),
        _ => false,
    }
}

/// package script or file basename of a long-lived server, never prepare/hygiene.
fn script_is_dev_server(script: &str) -> bool {
    let base = script.rsplit('/').next().unwrap_or(script);
    let stem = script_stem(base);
    if DEV_SCRIPTS.contains(&stem) {
        return true;
    }
    if let Some(rest) = stem.strip_prefix("dev-") {
        return !matches!(rest, "prepare" | "prereqs" | "hygiene");
    }
    stem.ends_with("-dev")
}

fn script_stem(base: &str) -> &str {
    let base = base.split(['?', '#']).next().unwrap_or(base);
    match base.rsplit_once('.') {
        Some((stem, "ts" | "js" | "mjs" | "cjs" | "mts" | "cts" | "tsx" | "jsx")) => stem,
        _ => base,
    }
}

/// program name and its arguments, after a leading `env`/`sudo` and `KEY=value`.
fn command_program<'a>(words: &'a [&'a str]) -> Option<(&'a str, &'a [&'a str])> {
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        if matches!(word, "env" | "sudo" | "nice" | "nohup") {
            i += 1;
            continue;
        }
        if let Some((key, _)) = word.split_once('=')
            && !word.starts_with('-')
            && !key.is_empty()
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            i += 1;
            continue;
        }
        break;
    }
    let program = words.get(i)?;
    let name = program.rsplit('/').next().unwrap_or(program);
    Some((name, &words[i + 1..]))
}

/// the package script this invocation runs. `run` selects the following
/// positional; bun/yarn/pnpm shorthand selects the first. words after that
/// script, including everything past `--`, are arguments to it.
fn package_script<'a>(program: &str, args: &'a [&'a str]) -> Option<&'a str> {
    let mut index = 0;
    let first = next_positional(args, &mut index, PACKAGE_VALUE_FLAGS)?;
    if first == "run" || first == "run-script" {
        return next_positional(args, &mut index, PACKAGE_VALUE_FLAGS);
    }
    if matches!(program, "bun" | "yarn" | "pnpm" | "yarnpkg") {
        return Some(first);
    }
    None
}

fn vite_is_server(args: &[&str]) -> bool {
    if is_help_or_version(args, true) {
        return false;
    }
    // watch builds stay up too. skip required option operands and stop at the
    // separator so a filename named --watch cannot turn a build into a server.
    if selected_positional(args, CLI_VALUE_FLAGS) != Some("build") {
        return true;
    }
    let mut watch = false;
    let mut index = 0;
    while index < args.len() {
        let word = args[index];
        if word == "--" {
            break;
        }
        index += 1;
        if CLI_VALUE_FLAGS.contains(&word)
            || matches!(
                word,
                "-f" | "--target" | "--outDir" | "--assetsDir" | "--assetsInlineLimit"
            )
        {
            index += usize::from(index < args.len());
        } else if matches!(word, "--watch" | "-w" | "--watch=true" | "-w=true") {
            watch = true;
        } else if matches!(word, "--watch=false" | "-w=false" | "--no-watch") {
            watch = false;
        }
    }
    watch
}

fn python_http_server(args: &[&str]) -> bool {
    if is_help_or_version(args, false) {
        return false;
    }
    let mut index = 0;
    while index < args.len() {
        let word = args[index];
        if word == "--" || word == "-c" || word.starts_with("-c=") {
            return false;
        }
        if word == "-m" || word == "--module" {
            return matches!(
                args.get(index + 1).copied(),
                Some("http.server" | "SimpleHTTPServer")
            );
        }
        if let Some(module) = word.strip_prefix("--module=") {
            return module == "http.server" || module == "SimpleHTTPServer";
        }
        index += 1;
    }
    false
}

/// `--help` / `--version` before `--` exits. `-v` is vite's version flag;
/// other tools use `-v` for something that can still be a server.
fn is_help_or_version(args: &[&str], short_v: bool) -> bool {
    for arg in args {
        if *arg == "--" {
            break;
        }
        if matches!(*arg, "--help" | "-h" | "--version" | "-V") || (short_v && *arg == "-v") {
            return true;
        }
    }
    false
}

fn selected_positional<'a>(args: &'a [&'a str], value_flags: &[&str]) -> Option<&'a str> {
    next_positional(args, &mut 0, value_flags)
}

fn next_positional<'a>(
    args: &'a [&'a str],
    index: &mut usize,
    value_flags: &[&str],
) -> Option<&'a str> {
    while *index < args.len() {
        let word = args[*index];
        if word == "--" {
            *index += 1;
            let selected = args.get(*index).copied();
            *index = args.len();
            return selected;
        }
        if word.starts_with('-') && word != "-" {
            let equals = word
                .split_once('=')
                .is_some_and(|(flag, _)| !flag.is_empty());
            *index += 1;
            if !equals && value_flags.contains(&word) && *index < args.len() && args[*index] != "--"
            {
                *index += 1;
            }
            continue;
        }
        let selected = word;
        *index += 1;
        return Some(selected);
    }
    None
}

/// heavy grants that count toward slots, cores and quiet drains: a held dev
/// server is unenrolled work that never drains, so admission ignores it and
/// the cpu floor and caller thresholds still gate beside it.
fn counted_heavy(grants: &[WindowEntry]) -> impl Iterator<Item = &WindowEntry> {
    grants.iter().filter(|grant| {
        grant.kind == WindowKind::Heavy
            && !is_dev_server_command(grant.argv.as_deref().unwrap_or_default())
    })
}

pub(crate) fn heavy_admission_counts(
    state: &WindowState,
    live_agents: u32,
) -> crate::machine::HeavyAdmissionCounts {
    let held_jobs = counted_heavy(&state.grants)
        .filter(|grant| !grant.id.starts_with("maintenance-"))
        .count();
    crate::machine::HeavyAdmissionCounts {
        live_agents,
        held_jobs: u32::try_from(held_jobs).unwrap_or(u32::MAX),
    }
}

/// caller-declared `--narrow` and policy-classified resource-sized probes.
pub(crate) fn light_heavy(entry: &WindowEntry) -> bool {
    entry.kind == WindowKind::Heavy && (entry.narrow || entry.resource_sized)
}

pub(crate) fn heavy_limit_blocker(
    policy: &MachinePolicy,
    counts: Option<crate::machine::HeavyAdmissionCounts>,
    light: bool,
) -> Option<String> {
    if light {
        return None;
    }
    let limits = policy.heavy_limits?;
    if limits.max_jobs == 0 {
        return None;
    }
    let Some(counts) = counts else {
        return Some("heavy admission counts are unavailable".into());
    };
    if counts.live_agents > limits.max_live_agents {
        return Some(format!(
            "{} live agents, over the {}-agent limit for heavy work",
            counts.live_agents, limits.max_live_agents
        ));
    }
    (counts.held_jobs >= limits.max_jobs).then(|| {
        format!(
            "{} heavy jobs held, at the {}-job limit",
            counts.held_jobs, limits.max_jobs
        )
    })
}

/// shared by local admission and placement snapshots, including completed
/// jobs whose excess CPU still reserves core capacity.
fn reserved_heavy_cores(
    state: &WindowState,
    now_ms: u64,
    lent: Option<&std::collections::HashSet<String>>,
) -> u32 {
    let counted = || {
        counted_heavy(&state.grants).filter(|grant| lent.is_none_or(|ids| !ids.contains(&grant.id)))
    };
    counted()
        // in-process maintenance joins the gate for quiet ordering; its cpu is the daemon's, which measured idle
        // still gates. counting it let an older daemon's pile of grants refuse the promotion that replaces it.
        .filter(|grant| !(grant.id.starts_with("maintenance-") && grant.pgid.is_none()))
        .map(|grant| charged_heavy_cores(state, grant, now_ms))
        .chain(
            state
                .cpu_repayments
                .iter()
                .filter(|debt| debt.until_ms > now_ms)
                // a finishing job records its debt under its grant's id before
                // the grant is removed; the live grant already reserves those
                // cores, so counting both reserved the job twice.
                .filter(|debt| counted().all(|grant| grant.id != debt.id))
                .map(|debt| debt.cores),
        )
        .fold(0u32, u32::saturating_add)
}

fn measured_heavy_cores(state: &WindowState, grant: &WindowEntry, now_ms: u64) -> Option<f64> {
    if grant.hold_cores {
        return None;
    }
    let sample = state.idle_samples.get(&grant.id)?;
    sample
        .average
        .filter(|avg| avg.observed_ms >= HEAVY_CPU_AVERAGE_MS && now_ms <= avg.fresh_until_ms)
        .map(|avg| avg.cores)
}

fn charged_heavy_cores(state: &WindowState, grant: &WindowEntry, now_ms: u64) -> u32 {
    let reserved = f64::from(grant.cores);
    // keep half the request for phases the census has not seen yet.
    measured_heavy_cores(state, grant, now_ms).map_or(grant.cores, |cores| {
        cores.clamp(reserved / 2.0, reserved).ceil() as u32
    })
}

/// heavy slots the counted grants occupy: a wide grant takes a slot,
/// `per_slot` narrow grants share one. services use the core budget instead.
fn heavy_slots_used<'a>(grants: impl Iterator<Item = &'a WindowEntry>, per_slot: u32) -> usize {
    let (narrow, wide) =
        grants
            .filter(|grant| !grant.service)
            .fold((0usize, 0), |(narrow, wide), grant| {
                (
                    narrow + usize::from(grant.narrow),
                    wide + usize::from(!grant.narrow),
                )
            });
    wide + narrow.div_ceil(per_slot.max(1) as usize)
}

/// block foreground admission and maintenance only during an active quiet window.
pub(crate) fn heavy_quiet_wait(state: &WindowState, now_ms: u64) -> Option<String> {
    if state
        .grants
        .iter()
        .any(|grant| grant.kind == WindowKind::Quiet)
    {
        return Some(held_quiet_summary(state, now_ms));
    }
    None
}

const MAX_QUIET_YIELDS: u32 = 1;

fn quiet_noise_hold_lapsed(quiet: &WindowEntry, policy: &MachinePolicy, now_ms: u64) -> bool {
    policy.quiet_noise_hold_secs > 0
        && now_ms.saturating_sub(quiet.since_ms)
            >= policy.quiet_noise_hold_secs.saturating_mul(1000)
}

pub(crate) fn quiet_noise_wait(
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
    reason: String,
) -> Decision {
    if quiet_noise_hold_lapsed(quiet, policy, now_ms) {
        Decision::Refuse(format!(
            "host did not get quiet within {}s ({reason}). Retry on a quieter host",
            policy.quiet_noise_hold_secs
        ))
    } else {
        Decision::Wait(reason)
    }
}

/// give outside noise one later heavy turn while the quiet request can still wait.
fn quiet_yields_to_heavy(
    state: &WindowState,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> bool {
    quiet.noise_wait
        && !quiet_noise_hold_lapsed(quiet, policy, now_ms)
        && quiet.yielded < MAX_QUIET_YIELDS
        && !counted_heavy(&state.grants).any(|grant| {
            quiet.successor_of.as_deref() != Some(&grant.id)
                && grant.granted_ms.is_none_or(|at| at >= quiet.since_ms)
        })
}

/// whether a quiet request still has heavy work to drain: every counted heavy
/// grant except its own ancestor and the narrow work the policy admits beside it.
pub(crate) fn quiet_is_draining(
    state: &WindowState,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
) -> bool {
    counted_heavy(&state.grants).any(|grant| {
        quiet.successor_of.as_deref() != Some(&grant.id) && drains_before_quiet(grant, policy)
    })
}

/// narrow work the policy admits beside a held quiet window is not drained
/// before one either.
fn drains_before_quiet(grant: &WindowEntry, policy: &MachinePolicy) -> bool {
    !(policy.quiet_admits_narrow && (grant.narrow || grant.resource_sized))
}

/// count a heavy grant that is about to take its turn through an earlier quiet
/// request's noise yield on that request, before the grant is recorded.
pub(crate) fn record_quiet_yield(
    state: &mut WindowState,
    heavy: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) {
    if heavy.movable {
        return;
    }
    let yielding = state.pending.iter().position(|p| {
        p.kind == WindowKind::Quiet
            && p.since_ms <= heavy.since_ms
            && quiet_yields_to_heavy(state, p, policy, now_ms)
    });
    if let Some(index) = yielding {
        state.pending[index].yielded += 1;
    }
}

/// idle lending cannot hide the heavy turn from the quiet drain.
pub(crate) fn retain_quiet_drain(
    state: &WindowState,
    view: &mut WindowState,
    policy: &MachinePolicy,
    now_ms: u64,
) {
    for quiet in &mut view.pending {
        if quiet.kind == WindowKind::Quiet && !quiet_yields_to_heavy(state, quiet, policy, now_ms) {
            quiet.noise_wait = false;
        }
    }
}

fn quiet_blocks_later_heavy(
    state: &WindowState,
    quiet: &WindowEntry,
    heavy: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> bool {
    // bounded narrow work can use the host while the head waits on outside load.
    !(light_heavy(heavy) && quiet.noise_wait)
        && (heavy.movable || !quiet_yields_to_heavy(state, quiet, policy, now_ms))
}

/// background maintenance has its own capacity admission, but must join the
/// window gate so an active quiet measurement blocks new maintenance.
pub(crate) struct BackgroundWindow(WindowEntry, BackgroundMode);

#[derive(Clone, Copy)]
enum BackgroundMode {
    Light,
    InProcess,
    Child { parallel: bool },
}

pub(crate) const BACKGROUND_CHILD_CORES: usize = 2;

// a release stays pending until the gate has written the new state.
static MAINTENANCE_RELEASES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackgroundDenial {
    Quiet,
    Busy,
}

impl BackgroundDenial {
    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::Quiet => "maintenance deferred for a quiet window",
            Self::Busy => "maintenance deferred: background window busy",
        }
    }
}

pub(crate) enum BackgroundAcquire {
    Granted(Box<BackgroundWindow>),
    Denied(BackgroundDenial),
}

fn background_denial(
    state: &WindowState,
    policy: &MachinePolicy,
    now: u64,
    me: &WindowEntry,
    mode: BackgroundMode,
) -> Option<BackgroundDenial> {
    let capped = !matches!(mode, BackgroundMode::Light);
    if heavy_quiet_wait(state, now).is_some()
        || state
            .pending
            .iter()
            .any(|entry| entry.queued_quiet(policy, now))
        || (capped
            && policy.quiet_lending.is_some()
            && state.quiet_lend_max_ms(policy, now).is_none())
    {
        return Some(BackgroundDenial::Quiet);
    }
    if crate::daemon_restart::launches_closed() {
        return Some(BackgroundDenial::Busy);
    }
    if capped {
        let same_command_limit = if matches!(mode, BackgroundMode::Child { parallel: true }) {
            BACKGROUND_CHILD_CORES
        } else {
            1
        };
        let mut same_command = 0;
        let mut child_cores = 0;
        for grant in state
            .grants
            .iter()
            .filter(|grant| grant.id.starts_with("maintenance-") && grant.id != me.id)
        {
            if grant.command == me.command {
                same_command += 1;
            }
            // reserve a child's core before spawn so simultaneous launches share the cap.
            if grant.maintenance_reserves_core || grant.pgid.is_some() {
                child_cores += grant.cores as usize;
            }
        }
        if same_command >= same_command_limit
            || child_cores + me.cores as usize > BACKGROUND_CHILD_CORES
        {
            return Some(BackgroundDenial::Busy);
        }
    }
    None
}

impl BackgroundWindow {
    pub(crate) fn try_acquire(command: &str) -> Result<Option<Self>> {
        Ok(
            match Self::acquire_outcome(command, BackgroundMode::InProcess)? {
                BackgroundAcquire::Granted(window) => Some(*window),
                BackgroundAcquire::Denied(_) => None,
            },
        )
    }

    pub(crate) fn try_acquire_child(command: &str, parallel: bool) -> Result<BackgroundAcquire> {
        Self::acquire_outcome(command, BackgroundMode::Child { parallel })
    }

    pub(crate) fn try_acquire_light(command: &str) -> Result<BackgroundAcquire> {
        Self::acquire_outcome(command, BackgroundMode::Light)
    }

    /// a grant released once its command spawns orders the launch after quiet
    /// work but bounds nothing after it, so the maintenance cap does not apply.
    pub(crate) fn try_acquire_launch(command: &str) -> Result<Option<Self>> {
        Ok(match Self::try_acquire_light(command)? {
            BackgroundAcquire::Granted(window) => Some(*window),
            BackgroundAcquire::Denied(_) => None,
        })
    }

    fn acquire_outcome(command: &str, mode: BackgroundMode) -> Result<BackgroundAcquire> {
        let pid = std::process::id();
        let now = crate::events::now_ms();
        let policy = configured_local_policy()?;
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let me = WindowEntry {
            id: format!("maintenance-{pid}-{now}-{serial}"),
            kind: WindowKind::Heavy,
            cores: 1,
            resource_sized: false,
            movable: false,
            priority: 0,
            boost: None,
            // an unsized heavy grant reserves the whole budget; maintenance is light.
            memory_mib: 1024,
            memory_exempt: false,
            scopes: Vec::new(),
            successor_of: None,
            hold_cores: true,
            profile: None,
            service: true,
            independent: None,
            holder_pid: pid,
            holder_started_ms: process_started_ms(pid)
                .context("reading maintenance process start")?,
            pgid: None,
            maintenance_reserves_core: matches!(mode, BackgroundMode::Child { .. }),
            members: Vec::new(),
            session: None,
            command: command.into(),
            argv: Some(Vec::new()),
            since_ms: now,
            granted_ms: Some(now),
            lease_ms: None,
            borrowed_quiet: false,
            command_started_ms: Some(now),
            waiting_for: None,
            quiet_wait: None,
            noise_wait: false,
            unavailable: false,
            yielded: 0,
            min_cpu_idle_percent: None,
            max_gpu_busy_percent: None,
            max_load_1m: None,
            narrow: false,
        };
        with_gate(|state| {
            if let Some(denial) = background_denial(state, &policy, now, &me, mode) {
                return BackgroundAcquire::Denied(denial);
            }
            let grant = Self(me.clone(), mode);
            state.grants.push(me);
            BackgroundAcquire::Granted(Box::new(grant))
        })
    }

    pub(crate) fn output(
        &self,
        command: std::process::Command,
        prepare: impl FnOnce(&mut std::process::Command),
    ) -> std::io::Result<std::process::Output> {
        self.output_within(command, prepare, None)
    }

    /// spawn `command` enrolled in its own process group tracked in this grant,
    /// so the grant outlives its holder while the group lives. the shell waits
    /// for enrollment before exec, so a holder death before tracking stops only
    /// the waiting shell (the target never starts). on track failure the shell
    /// is killed before exec, never a live target. the caller waits; unlike
    /// `output_within` this never aborts on quiet or timeout, for work quiet
    /// must drain rather than kill.
    pub(crate) fn spawn_tracked(
        &self,
        command: &std::process::Command,
        prepare: impl FnOnce(&mut std::process::Command),
        stdout: impl Into<std::process::Stdio>,
        stderr: impl Into<std::process::Stdio>,
    ) -> std::io::Result<std::process::Child> {
        use std::io::Write;
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;

        // exec the shell first so spawn returns; eof without acknowledgement cancels before exec.
        let mut held = std::process::Command::new("/bin/sh");
        held.args([
            "-c",
            "read -r enrolled && [ \"$enrolled\" = enrolled ] || exit 1; exec \"$@\" </dev/null",
            "maintenance",
        ]);
        held.arg(command.get_program()).args(command.get_args());
        if let Some(cwd) = command.get_current_dir() {
            held.current_dir(cwd);
        }
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                held.env(key, value);
            } else {
                held.env_remove(key);
            }
        }
        prepare(&mut held);
        held.process_group(0)
            .stdin(Stdio::piped())
            .stdout(stdout)
            .stderr(stderr);
        let mut child = held.spawn()?;
        let pgid = child.id();
        let attached = with_gate(|state| {
            if let Some(grant) = state.grants.iter_mut().find(|grant| grant.id == self.0.id) {
                grant.pgid = Some(pgid);
                grant.holder_pid = pgid;
                grant.holder_started_ms = process_started_ms(pgid).unwrap_or(0);
                grant.argv = Some(
                    std::iter::once(command.get_program())
                        .chain(command.get_args())
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect(),
                );
                grant.holder_started_ms > 0
            } else {
                false
            }
        });
        let released = match attached {
            Ok(true) => child
                .stdin
                .take()
                .expect("piped enrollment channel")
                .write_all(b"enrolled\n"),
            Ok(false) => Err(std::io::Error::other(
                "maintenance grant disappeared before child enrollment",
            )),
            Err(error) => Err(std::io::Error::other(format!(
                "enroll maintenance child: {error:#}"
            ))),
        };
        if let Err(error) = released {
            // the unreaped child owns this fresh group; failed enrollment must stop it before exec.
            unsafe { libc::kill(-(pgid as i32), libc::SIGKILL) };
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    }

    /// rejoin before continuing a pass after its enrolled command ends.
    pub(crate) fn resume_outcome(&self) -> Result<Option<BackgroundDenial>> {
        let policy = configured_local_policy()?;
        let now = crate::events::now_ms();
        with_gate(|state| {
            if let Some(denial) = background_denial(state, &policy, now, &self.0, self.1) {
                return Ok(Some(denial));
            }
            let mut grant = self.0.clone();
            grant.since_ms = now;
            grant.granted_ms = Some(now);
            grant.command_started_ms = Some(now);
            state.grants.retain(|entry| entry.id != grant.id);
            state.grants.push(grant);
            Ok(None)
        })?
    }

    /// like `output`, ending the group with `TimedOut` once `timeout` passes.
    pub(crate) fn output_within(
        &self,
        command: std::process::Command,
        prepare: impl FnOnce(&mut std::process::Command),
        timeout: Option<Duration>,
    ) -> std::io::Result<std::process::Output> {
        use std::io::Seek;

        // files keep captured output from blocking a child while we watch admission.
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        let mut child =
            self.spawn_tracked(&command, prepare, stdout.try_clone()?, stderr.try_clone()?)?;
        let pgid = child.id();
        let started = std::time::Instant::now();
        let status = (|| {
            loop {
                if let Some(status) = child.try_wait()?
                    && !crate::pty::process_group_alive(pgid)
                {
                    return Ok(status);
                }
                if timeout.is_some_and(|limit| started.elapsed() >= limit) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "maintenance command timed out",
                    ));
                }
                let state = snapshot().map_err(std::io::Error::other)?;
                if state
                    .pending
                    .iter()
                    .any(|entry| entry.kind == WindowKind::Quiet)
                    || state
                        .grants
                        .iter()
                        .any(|entry| entry.kind == WindowKind::Quiet)
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "maintenance deferred for a quiet window",
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })();
        if status.is_err() {
            // deletion is restartable; end its whole group before releasing admission.
            crate::session_resources::end_owned_group_within(&mut child, Duration::ZERO);
        }
        let status = status?;
        if let Some(denial) = self.resume_outcome().map_err(std::io::Error::other)? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                denial.detail(),
            ));
        }
        stdout.rewind()?;
        stderr.rewind()?;
        let mut output = std::process::Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        stdout.read_to_end(&mut output.stdout)?;
        stderr.read_to_end(&mut output.stderr)?;
        Ok(output)
    }

    fn release(&self, wait: Duration) -> Result<()> {
        MAINTENANCE_RELEASES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(self.0.id.clone());
        try_gate(wait, |_| ())?.context("the window admission gate stayed locked")
    }
}

impl Drop for BackgroundWindow {
    fn drop(&mut self) {
        if let Err(error) = self.release(GATE_WAIT) {
            tracing::warn!(%error, "cannot release maintenance window");
        }
    }
}

/// The admission rule, pure: may `me` (already in `state.pending`) be granted?
/// admission uses requested cores; slot sharing only affects occupancy reporting.
pub fn decide(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> Decision {
    if crate::daemon_restart::launches_closed() {
        return Decision::Wait("waiting for daemon restart".into());
    }
    // a dev server never holds a window, including a request queued before
    // this rule landed: it runs directly without one.
    if is_dev_server_command(me.argv.as_deref().unwrap_or_default()) {
        return Decision::Refuse(
            "a dev server holds its window until stopped; run setup in a window, then run the server directly without one"
                .into(),
        );
    }
    // probes use capacity that fits without joining the heavy queue.
    let light = light_heavy(me);
    // the governor resumes paused jobs once idle clears its recovery margin,
    // so a request that leaves idle above that margin takes nothing the
    // paused jobs need; only a request that would eat into it waits.
    let leaves_recovery_margin = measured
        .cpu_idle_percent
        .filter(|_| measured.cores > 0)
        .is_some_and(|idle| {
            idle - f64::from(me.cores) / measured.cores as f64 * 100.0
                >= measured.recovery_idle_percent
        });
    if me.kind == WindowKind::Heavy
        && !light
        && !leaves_recovery_margin
        && let Some(reason) = WindowSummary::recovery_blocker(measured.governor_paused_jobs)
    {
        return Decision::Wait(reason);
    }
    // quiet work drains heavy work instead of holding a cpu floor; memory and
    // disk hold both kinds.
    if let Some(reason) = console_aqua_blocker(&me.command, measured.host.console_aqua) {
        return Decision::Unavailable(reason);
    }
    let reading = crate::admission::Reading {
        cpu_idle_percent: measured.cpu_idle_percent,
        free_disk_gib: measured.free_disk_gib,
        free_disk_volume: measured.host.job_volume.as_deref(),
        home_free_disk_gib: measured.home_free_disk_gib,
        home_free_disk_volume: measured.host.home_volume.as_deref(),
        memory_available_bytes: measured.memory_available_bytes,
        memory_pressure: if me.memory_exempt {
            Some(MemoryPressureLevel::Normal)
        } else {
            measured.memory_pressure
        },
    };
    let floors = crate::admission::Floors {
        idle_percent: match me.kind {
            // a probe's own load is one short bounded command; the floor
            // exists so builds do not pile on, and a saturated host would
            // otherwise hold a one-second probe behind every larger request.
            WindowKind::Heavy => measured.host.admission.idle_floor(light),
            WindowKind::Quiet => 0.0,
        },
        available_memory_mib: available_memory_floor(me, policy),
        ..crate::placement::machine_floors(policy, "heavy-work")
    };
    if let Some(reason) = crate::admission::disk_blocker(reading, floors) {
        return Decision::Unavailable(reason);
    }
    // cores of earlier requests this one lets run first: `ahead_cores` runs
    // now beside held grants; `after_release_cores` runs once the largest ends.
    let mut ahead_cores = 0u32;
    let mut after_release_cores = 0u32;
    let held_cores = reserved_heavy_cores(state, measured.now_ms, None);
    match me.kind {
        WindowKind::Heavy => {
            if policy.heavy_windows == 0 {
                return Decision::Refuse("this machine takes no heavy windows".into());
            }
            // a request over the machine's cores never fits however long it waits.
            if measured.cores > 0 && u64::from(me.cores) > measured.cores {
                return Decision::Refuse(format!(
                    "{} cores requested, over the machine's {}",
                    me.cores, measured.cores
                ));
            }
            // a request over the budget above the idle floor never fits either,
            // however idle the host: refuse it so the caller picks a feasible
            // core count instead of queueing ahead of work that can run.
            let largest = crate::admission::max_request_cores(measured.cores, floors.idle_percent);
            if measured.cores > 0 && u64::from(me.cores) > largest {
                return Decision::Refuse(format!(
                    "{} cores requested, over the {largest} this machine can schedule with its {:.0}% idle floor (of {} cores)",
                    me.cores, floors.idle_percent, measured.cores
                ));
            }
            if !(light && policy.quiet_admits_narrow)
                && let Some(reason) = heavy_quiet_wait(state, measured.now_ms)
            {
                return Decision::Wait(reason);
            }
            let earlier_quiet = state
                .pending
                .iter()
                .take_while(|p| p.id != me.id)
                .find(|p| p.queued_quiet(policy, measured.now_ms));
            let quiet_blocker = earlier_quiet.filter(|quiet| {
                quiet_blocks_later_heavy(state, quiet, me, policy, measured.now_ms)
            });
            // a successor converts an existing holder and must be able to
            // finish the work the quiet request is already draining.
            if me.successor_of.is_none()
                && !(light && policy.quiet_admits_narrow)
                && let Some(quiet) = quiet_blocker
            {
                return Decision::Wait(earlier_quiet_reason(state, quiet, policy, measured.now_ms));
            }
            if let Some(reason) = browser_wait(me, policy) {
                return Decision::Wait(reason);
            }
            // the shared core budget below admits another window whenever its
            // expected cores fit above the idle floor and held reservations.
            // a fixed holder count would refuse idle hosts before that check.
            // a larger earlier request that cannot fit cannot use capacity a
            // smaller later one fits in, so the smaller one runs beside it
            // for a bounded time. an earlier request that fits does not hold
            // out a later one the idle host also fits: order is irrelevant
            // when both run. every floor still gates the smaller one.
            let fits_beside_blocked = |ahead: &WindowEntry| {
                if policy.heavy_backfill_secs == 0
                    || memory_wait(state, me, policy).is_some()
                    || memory_wait(state, ahead, policy).is_some()
                {
                    return false;
                }
                let drain_since = ahead.since_ms.saturating_add(backfill_patience_ms(policy));
                let patient = measured.now_ms >= drain_since;
                let quiet_allows = quiet_blocker.is_none();
                let fits_under = |cores| {
                    crate::admission::heavy_blocker(
                        reading,
                        floors,
                        crate::admission::Capacity {
                            total_cores: measured.cores,
                            held_cores: held_cores.saturating_add(ahead_cores),
                            requested_cores: cores,
                        },
                    )
                    .is_none()
                };
                let fits_after_release = |freed: f64, extra_cores: u32, held_after: u32| {
                    let cpu_idle_percent = reading
                        .cpu_idle_percent
                        .filter(|_| measured.cores > 0)
                        .map(|idle| {
                            let total = measured.cores as f64;
                            let busy_now = (100.0 - idle) / 100.0 * total;
                            let busy_after = (busy_now - freed).max(0.0) + f64::from(extra_cores);
                            ((total - busy_after) / total * 100.0).clamp(0.0, 100.0)
                        });
                    crate::admission::heavy_blocker(
                        crate::admission::Reading {
                            cpu_idle_percent,
                            ..reading
                        },
                        floors,
                        crate::admission::Capacity {
                            total_cores: measured.cores,
                            held_cores: held_after.saturating_add(extra_cores),
                            requested_cores: ahead.cores,
                        },
                    )
                    .is_none()
                };
                let me_fits = fits_under(me.cores);
                let ahead_fits = fits_under(ahead.cores);
                let smaller_fits = ahead.cores > me.cores && me_fits && !ahead_fits;
                if smaller_fits {
                    if !patient {
                        return true;
                    }
                    if quiet_allows {
                        if counted_heavy(&state.grants).all(|grant| grant.service) {
                            return true;
                        }
                        // even a full release cannot start the head while
                        // outside load consumes the capacity it needs.
                        let releasable_cores: f64 = counted_heavy(&state.grants)
                            .map(|grant| {
                                measured_heavy_cores(state, grant, measured.now_ms)
                                    .unwrap_or_default()
                                    .max(f64::from(grant.cores))
                            })
                            .sum();
                        if !fits_after_release(releasable_cores, 0, 0) {
                            return true;
                        }
                    }
                }
                // draining for the aged head only helps if the head's start
                // waits on a release. when the head fits beside this request
                // once the largest held grant ends, running it delays the head
                // not at all, so a long-held grant (a vm or active build)
                // cannot hold small requests behind it for its whole life.
                if patient
                    && quiet_allows
                    && smaller_fits
                    && let Some((largest, charge)) = counted_heavy(&state.grants)
                        .map(|grant| (grant, charged_heavy_cores(state, grant, measured.now_ms)))
                        .max_by_key(|(_, charge)| *charge)
                {
                    let largest_idle = state
                        .idle_samples
                        .get(&largest.id)
                        .is_some_and(|sample| sample.idle_since_ms.is_some());
                    let freed = measured_heavy_cores(state, largest, measured.now_ms).unwrap_or(
                        if largest_idle {
                            0.0
                        } else {
                            f64::from(largest.cores)
                        },
                    );
                    let fits_after = |extra_cores| {
                        fits_after_release(freed, extra_cores, held_cores.saturating_sub(charge))
                    };
                    let after_base = ahead_cores.saturating_add(after_release_cores);
                    if fits_after(after_base.saturating_add(me.cores)) {
                        after_release_cores = after_release_cores.saturating_add(ahead.cores);
                        return true;
                    }
                    if after_base > 0
                        && !fits_after(after_base)
                        && fits_after(ahead_cores.saturating_add(me.cores))
                    {
                        return true;
                    }
                }
                // both fit beside the held reservations at once, so granting
                // this one cannot starve the earlier one: each grant consumes
                // the shared budget before the next check, and passes stop as
                // soon as both no longer fit.
                let beside = (!patient || quiet_allows)
                    && me_fits
                    && ahead_fits
                    && fits_under(ahead.cores.saturating_add(me.cores));
                if beside {
                    // the earlier request runs first, so the requests behind
                    // it are judged against the capacity it leaves.
                    ahead_cores = ahead_cores.saturating_add(ahead.cores);
                }
                beside
            };
            if !light
                && let Some(who) =
                    heavy_ahead(state, me, policy, measured.now_ms, fits_beside_blocked)
            {
                return Decision::Wait(format!("an earlier heavy request goes first ({who})"));
            }
        }
        WindowKind::Quiet => {
            if let Some(reason) = measured.host.admission.quiet_refusal() {
                return Decision::Refuse(reason.to_owned());
            }
            if let Some(wait) = quiet_queue_wait(state, me, policy, measured) {
                return wait;
            }
            // caller timing thresholds gate the same grant decision without
            // holding a grant: the request keeps its queue position and waits.
            // a requested threshold is never satisfied by a missing sample.
            if let Some(minimum) = me.min_cpu_idle_percent {
                match measured.cpu_idle_percent {
                    None => {
                        return Decision::Wait(format!(
                            "no CPU idle sample for the requested {minimum:.0}% minimum idle"
                        ));
                    }
                    Some(idle) if idle < minimum => {
                        return Decision::Wait(format!(
                            "CPU idle {idle:.0}% is under the requested {minimum:.0}% minimum"
                        ));
                    }
                    _ => {}
                }
            }
            if let Some(maximum) = me.max_load_1m {
                match measured.load_1m.filter(|load| load.is_finite()) {
                    None => {
                        return Decision::Wait(format!(
                            "no one-minute load sample for the requested {maximum:.2} maximum"
                        ));
                    }
                    Some(load) if load > maximum => {
                        return Decision::Wait(format!(
                            "one-minute load {load:.2} is over the requested {maximum:.2} maximum"
                        ));
                    }
                    _ => {}
                }
            }
            if let Some(maximum) = me.max_gpu_busy_percent {
                match measured.gpu_busy_percent {
                    None => {
                        return Decision::Wait(format!(
                            "no GPU busy sample for the requested {maximum:.0}% maximum busy"
                        ));
                    }
                    Some(busy) if busy > maximum => {
                        return Decision::Wait(format!(
                            "GPU busy {busy:.0}% is over the requested {maximum:.0}% maximum"
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(reason) = admission_scope_wait(state, me, policy, measured) {
        return Decision::Wait(reason);
    }
    if let Some(reason) = memory_wait(state, me, policy) {
        return Decision::Wait(reason);
    }
    let blocker = match me.kind {
        WindowKind::Quiet => crate::admission::blocker(reading, floors),
        WindowKind::Heavy => crate::admission::heavy_blocker(
            reading,
            floors,
            crate::admission::Capacity {
                total_cores: measured.cores,
                held_cores: held_cores.saturating_add(ahead_cores),
                requested_cores: me.cores,
            },
        ),
    };
    if me.kind == WindowKind::Heavy
        && !light
        && blocker.is_none()
        && let Some(reason) = measured.host.admission.wait()
    {
        return Decision::Wait(reason.to_owned());
    }
    match blocker {
        Some(reason) => Decision::Wait(reason),
        None => Decision::Grant,
    }
}

pub(crate) fn quiet_queue_wait(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> Option<Decision> {
    if state
        .grants
        .iter()
        .any(|grant| grant.kind == WindowKind::Quiet)
    {
        return Some(Decision::Wait("another quiet window is held".into()));
    }
    let passed = successor_passes(state, me, policy, measured);
    let earlier = || state.pending.iter().take_while(|entry| entry.id != me.id);
    if passed.is_none()
        && let Some(entry) = earlier().find(|entry| entry.queued_quiet(policy, measured.now_ms))
        && !simulator_claim_outranks(policy, me, entry)
    {
        return Some(Decision::Wait(earlier_quiet_reason(
            state,
            entry,
            policy,
            measured.now_ms,
        )));
    }
    if let Some(entry) = earlier().find(|entry| {
        entry.kind == WindowKind::Heavy
            && !light_heavy(entry)
            && !passed
                .as_ref()
                .is_some_and(|ids| ids.contains(&entry.id.as_str()))
    }) && quiet_backfill_head(state, me, policy, measured).is_none()
    {
        return Some(Decision::Wait(format!(
            "an earlier heavy request goes first ({}, waiting {})",
            holder_label(entry),
            age(measured.now_ms, entry.since_ms)
        )));
    }
    if quiet_is_draining(state, me, policy) {
        let draining = counted_heavy(&state.grants)
            .filter(|grant| me.successor_of.as_deref() != Some(&grant.id));
        return Some(Decision::Drain(format!(
            "draining {}",
            held_heavy_summary(draining, measured.now_ms)
        )));
    }
    None
}

pub(crate) fn quiet_backfill_head<'a>(
    state: &'a WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> Option<&'a str> {
    if me.kind != WindowKind::Quiet || me.successor_of.is_some() || me.lease_ms.unwrap_or(0) == 0 {
        return None;
    }
    let available = measured.memory_available_bytes?;
    let mut earlier_heavy = state
        .pending
        .iter()
        .take_while(|entry| entry.id != me.id)
        .filter(|entry| entry.kind == WindowKind::Heavy && !light_heavy(entry));
    let head = earlier_heavy.next()?;
    let lacks_memory =
        |entry| available < available_memory_floor(entry, policy).saturating_mul(1024 * 1024);
    (state.quiet_backfilled_head.as_deref() != Some(&head.id)
        && lacks_memory(head)
        && earlier_heavy.all(lacks_memory))
    .then_some(head.id.as_str())
}

pub(crate) fn simulator_heavy_wait(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> Option<String> {
    heavy_quiet_wait(state, now_ms).or_else(|| {
        if me.successor_of.is_some() {
            return None;
        }
        state
            .pending
            .iter()
            .take_while(|entry| entry.id != me.id)
            .find(|entry| entry.queued_quiet(policy, now_ms))
            .filter(|entry| !(light_heavy(me) && entry.noise_wait))
            .map(|entry| earlier_quiet_reason(state, entry, policy, now_ms))
    })
}

/// the earlier requests a quiet successor passes, or `None` when `me` is no
/// successor or its ancestor grant is gone. the ancestor stays held until the
/// successor is admitted, so a conflicting waiter cannot use the capacity
/// the successor is trying to return. runnable heavy work keeps its place.
fn successor_passes<'a>(
    state: &'a WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> Option<Vec<&'a str>> {
    let ancestor = me.successor_of.as_deref()?;
    if !state.grants.iter().any(|grant| grant.id == ancestor) {
        return None;
    }
    Some(
        state
            .pending
            .iter()
            .take_while(|p| p.id != me.id)
            .filter(|p| {
                p.kind == WindowKind::Quiet || decide(state, p, policy, measured) != Decision::Grant
            })
            .map(|p| p.id.as_str())
            .collect(),
    )
}

/// the named-scope blocker of `me`, judged on the same queue the decision
/// used: a successor does not wait on a scope claim of a request it passes.
pub(crate) fn admission_scope_wait(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> Option<String> {
    if me.scopes.is_empty() {
        return None;
    }
    let passed = successor_passes(state, me, policy, measured).unwrap_or_default();
    scope_wait(state, me, &passed)
}

/// how long a larger request that does not fit can be passed by smaller ones
/// that do, from `heavy_backfill_secs`. past it, held reservations drain for
/// the larger request once doing so could let it run. zero keeps
/// strict arrival order and disables both passes.
fn backfill_patience_ms(policy: &MachinePolicy) -> u64 {
    policy.heavy_backfill_secs.saturating_mul(1000)
}

/// the heavy request ahead of `me` by priority, then arrival. aging adds a
/// step per configured period, so equal-age requests keep arrival order.
fn heavy_ahead(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
    mut passes: impl FnMut(&WindowEntry) -> bool,
) -> Option<String> {
    let mine = effective_priority(me, policy, now_ms);
    let my_place = state.pending.iter().position(|p| p.id == me.id);
    state
        .pending
        .iter()
        .enumerate()
        .filter(|(_, p)| p.kind == WindowKind::Heavy && !light_heavy(p) && p.id != me.id)
        // a later heavy request cannot overtake an earlier quiet request and
        // deadlock a heavy predecessor that quiet itself is waiting for.
        .filter(|(place, heavy)| {
            !my_place.is_some_and(|mine| {
                mine < *place
                    && state.pending[mine + 1..*place].iter().any(|p| {
                        p.queued_quiet(policy, now_ms)
                            && quiet_blocks_later_heavy(state, p, heavy, policy, now_ms)
                    })
            })
        })
        // a later priority request cannot hold up the scope predecessor it
        // must wait for itself. otherwise opposite groups deadlock.
        .filter(|(_, p)| scope_wait(state, p, &[]).is_none())
        .find(|(place, p)| {
            let theirs = effective_priority(p, policy, now_ms);
            (theirs > mine || (theirs == mine && my_place.is_none_or(|mine| *place < mine)))
                && !passes(p)
        })
        .map(|(_, p)| format!("{}, waiting {}", holder_label(p), age(now_ms, p.since_ms)))
}

fn scope_parts(scope: &str) -> (&str, Option<&str>) {
    match scope.split_once('=') {
        Some((name, group)) => (name, Some(group)),
        None => (scope, None),
    }
}

/// validate flags and profile terms before routing or ancestor reuse.
pub(crate) fn validate_scopes(scopes: &[String]) -> Result<()> {
    for (index, scope) in scopes.iter().enumerate() {
        let (name, group) = scope_parts(scope);
        if name.is_empty() || group.is_some_and(|group| group.is_empty() || group.contains('=')) {
            bail!("scope must be NAME or NAME=GROUP with nonempty names: {scope:?}");
        }
        if scopes[..index].iter().any(|other| {
            let (other_name, other_group) = scope_parts(other);
            name == other_name && group != other_group
        }) {
            bail!("scope {name} requests more than one group or exclusivity");
        }
    }
    Ok(())
}

/// an exclusive ancestor covers every group; a grouped ancestor covers only
/// its own group, and cannot supply exclusive ownership to a nested command.
pub(crate) fn scope_covers(held: &str, requested: &str) -> bool {
    let (held_name, held_group) = scope_parts(held);
    let (name, group) = scope_parts(requested);
    held_name == name && (held_group.is_none() || held_group == group)
}

/// a conflicting scope held by another grant, or claimed by an earlier
/// request, keeps `me` waiting. compatible holders share, but cannot pass a
/// queued opposite group. a successor's own ancestor is not a rival.
fn scope_wait(state: &WindowState, me: &WindowEntry, passed: &[&str]) -> Option<String> {
    if me.scopes.is_empty() {
        return None;
    }
    let shared = |other: &WindowEntry| {
        me.scopes.iter().find(|scope| {
            let (name, group) = scope_parts(scope);
            other.scopes.iter().any(|other| {
                let (other_name, other_group) = scope_parts(other);
                name == other_name
                    && (group.is_none() || other_group.is_none() || group != other_group)
            })
        })
    };
    let rival =
        |other: &&WindowEntry| other.id != me.id && me.successor_of.as_deref() != Some(&other.id);
    if let Some((scope, holder)) = state
        .grants
        .iter()
        .filter(rival)
        .find_map(|grant| shared(grant).map(|scope| (scope, grant)))
    {
        return Some(format!("scope {scope} is held by {}", holder_label(holder)));
    }
    state
        .pending
        .iter()
        .take_while(|p| p.id != me.id)
        .filter(rival)
        .filter(|p| !p.unavailable)
        .filter(|p| !passed.contains(&p.id.as_str()))
        .filter(|p| !(light_heavy(me) && p.kind == WindowKind::Quiet && p.noise_wait))
        .find_map(|p| shared(p).map(|scope| (scope, p)))
        .map(|(scope, p)| {
            format!(
                "scope {scope} is claimed by an earlier request ({})",
                holder_label(p)
            )
        })
}

/// a command that launches a browser waits while every browser lane on this
/// host is held: granted anyway it would sit on a slot until its own deadline.
/// a ticket counts while its process lives; the launcher prunes dead ones.
fn browser_wait(me: &WindowEntry, policy: &MachinePolicy) -> Option<String> {
    let gate = policy.browser_admission.as_ref()?;
    if !gate.matches_command(&me.command) {
        return None;
    }
    let live = fs::read_dir(&gate.dir)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| name.split('-').next()?.parse::<i32>().ok())
        .filter(|&pid| {
            // SAFETY: signal 0 only probes whether the pid exists.
            let exists = unsafe { libc::kill(pid, 0) } == 0;
            exists || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        })
        .count();
    let limit = gate.limit.map_or_else(
        || {
            // machine-wide like the launcher's os.cpus(), not this process's affinity
            // SAFETY: sysconf only reads a system constant.
            let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as usize;
            (cpus / 3).max(2)
        },
        |limit| limit as usize,
    );
    (live >= limit).then(|| format!("{live} of {limit} browser lanes are held on this host"))
}

/// reservations beyond the machine's configured memory budget wait. no
/// budget configured means reservations are recorded but never gate.
fn memory_reservation(entry: &WindowEntry, budget: u64) -> u64 {
    if entry.memory_exempt {
        0
    } else if entry.kind == WindowKind::Heavy && entry.memory_mib == 0 {
        budget
    } else {
        entry.memory_mib
    }
}

/// an unsized heavy request takes the whole memory budget, so any memory a
/// non-service grant holds makes it wait; placement reads this to pass over
/// a builder whose idle cores it could not use.
pub fn heavy_memory_full(state: &WindowState, policy: &MachinePolicy) -> bool {
    policy.heavy_memory_mib.is_some_and(|budget| {
        state
            .grants
            .iter()
            .filter(|grant| !grant.service)
            .any(|grant| memory_reservation(grant, budget) > 0)
    })
}

fn available_memory_floor(me: &WindowEntry, policy: &MachinePolicy) -> u64 {
    if me.memory_exempt || policy.minimum_available_memory_mib == 0 {
        return 0;
    }
    policy
        .minimum_available_memory_mib
        .saturating_add(if me.successor_of.is_none() {
            me.memory_mib
        } else {
            0
        })
}

fn memory_wait(state: &WindowState, me: &WindowEntry, policy: &MachinePolicy) -> Option<String> {
    let budget = policy.heavy_memory_mib?;
    let reservation = |entry: &WindowEntry| memory_reservation(entry, budget);
    let requested = reservation(me);
    if requested == 0 {
        return None;
    }
    // an unsized request takes the budget to exclude other heavy work; a
    // service grant the daemon renews would otherwise hold it back forever.
    let exclusive = me.kind == WindowKind::Heavy && me.memory_mib == 0;
    let held: u64 = state
        .grants
        .iter()
        .filter(|grant| grant.id != me.id && me.successor_of.as_deref() != Some(&grant.id))
        .filter(|grant| !(exclusive && grant.service))
        .map(reservation)
        .fold(0u64, u64::saturating_add);
    (held.saturating_add(requested) > budget).then(|| {
        format!(
            "{} MiB reserved of the {budget} MiB budget, under the {} MiB requested",
            held, requested
        )
    })
}

/// whether a heavy wait rests on the CPU idle sample alone: the same request
/// on a fully idle CPU would be granted, so the sample deserves confirming.
pub fn waits_on_cpu_idle(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> bool {
    let idle = Measured {
        cpu_idle_percent: Some(100.0),
        ..measured.clone()
    };
    me.kind == WindowKind::Heavy && decide(state, me, policy, &idle) == Decision::Grant
}

/// whether a quiet wait rests on outside CPU or GPU noise alone: the same
/// request on a silent machine would be granted.
pub fn quiet_waits_on_noise(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> bool {
    let silent = Measured {
        cpu_idle_percent: measured.cpu_idle_percent.map(|_| 100.0),
        gpu_busy_percent: measured.gpu_busy_percent.map(|_| 0.0),
        load_1m: measured
            .load_1m
            .filter(|load| load.is_finite())
            .map(|_| 0.0),
        ..measured.clone()
    };
    me.kind == WindowKind::Quiet && decide(state, me, policy, &silent) == Decision::Grant
}

/// the live holder handles its deadline. orphaned quiet and lent grants keep
/// blocking until their recorded work has been ended.
pub(crate) fn expired_grants(
    state: &WindowState,
    now_ms: u64,
) -> impl Iterator<Item = &WindowEntry> {
    state
        .grants
        .iter()
        .filter(|grant| grant.kind == WindowKind::Quiet || grant.borrowed_quiet)
        .filter(move |grant| {
            held_ms(grant, now_ms)
                .zip(grant.lease_ms)
                .is_some_and(|(age, lease)| age > lease)
                && !holder_alive(grant.holder_pid, grant.holder_started_ms)
        })
}

/// tracked maintenance groups whose scheduler died. only a live scheduler ends
/// its group for quiet, so a waiting quiet request ends these instead; git
/// handles TERM. a leader started before its grant is a reused pid.
pub fn orphaned_maintenance_groups(state: &WindowState) -> Vec<u32> {
    state
        .grants
        .iter()
        .filter(|grant| grant.id.starts_with("maintenance-"))
        .filter_map(|grant| Some((grant.pgid?, grant.granted_ms?)))
        .filter(|&(pgid, granted)| {
            crate::session::pid_parent(pgid) == Some(1)
                && process_started_ms(pgid).is_some_and(|started| started >= granted)
        })
        .map(|(pgid, _)| pgid)
        .collect()
}

/// zero leaves the admission deadline unconfigured. an expired waiter no
/// longer blocks other work even before its owner next checks the gate.
/// how much longer a pending quiet request keeps heavy work behind it, or
/// `None` when neither the machine nor the request bounds its wait.
fn quiet_wait_remaining_ms(
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> Option<u64> {
    quiet
        .quiet_wait
        .unwrap_or_default()
        .limit(policy)
        .map(|limit| {
            u64::try_from(limit.as_millis())
                .unwrap_or(u64::MAX)
                .saturating_sub(now_ms.saturating_sub(quiet.since_ms))
        })
}

/// names the quiet request ahead, the held jobs and its admission deadline.
fn earlier_quiet_reason(
    state: &WindowState,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> String {
    let deadline = match quiet_wait_remaining_ms(quiet, policy, now_ms) {
        Some(ms) => format!(", admission deadline in {}", age(ms, 0)),
        None => ", admission deadline unset".into(),
    };
    format!(
        "an earlier quiet request goes first ({}, waiting {}, draining {}{deadline})",
        holder_label(quiet),
        age(now_ms, quiet.since_ms),
        held_heavy_summary(counted_heavy(&state.grants), now_ms),
    )
}

/// whether a pending quiet request's outside-tree CPU sample can change its
/// place: only the first live quiet request is admitted next, and only its
/// sample is needed for admission. a successor passes earlier requests and its
/// ancestor grant, but an unrelated quiet holder still blocks sampling. on a
/// host that isolates simulators for quiet, a later waiter that inherited this
/// host's live simulator claim also samples, so it can go before an earlier
/// quiet that would otherwise drain that device.
pub fn quiet_needs_sample(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> bool {
    if state.grants.iter().any(|grant| {
        grant.kind == WindowKind::Quiet && me.successor_of.as_deref() != Some(&grant.id)
    }) {
        return false;
    }
    me.successor_of
        .as_ref()
        .is_some_and(|id| state.grants.iter().any(|grant| &grant.id == id))
        || state
            .pending
            .iter()
            .find(|p| p.queued_quiet(policy, now_ms))
            .is_none_or(|first| first.id == me.id || simulator_claim_outranks(policy, me, first))
}

fn simulator_claim_outranks(
    policy: &MachinePolicy,
    me: &WindowEntry,
    earlier: &WindowEntry,
) -> bool {
    policy.quiet_blocks_simulators && {
        let claims = crate::session_resources::read_sim_claims().unwrap_or_default();
        crate::session_resources::SimulatorOwner::for_entry(me).outranks(
            &crate::session_resources::SimulatorOwner::for_entry(earlier),
            &claims,
        )
    }
}

/// who holds or asked for a window, so a waiter can name the owner to ask.
fn holder_label(entry: &WindowEntry) -> String {
    // inspect only a bounded prefix; the full command remains in window status.
    let prefix: String = entry.command.chars().take(121).collect();
    let (preview, truncated) = crate::mailbox::truncate_preview(&prefix, 120);
    let command = preview.split_whitespace().collect::<Vec<_>>().join(" ");
    let details = if truncated || command != entry.command {
        " (full command: tm machine windows --json)"
    } else {
        ""
    };
    match &entry.session {
        Some(session) => format!("{session}: {command}{details}"),
        None => format!("pid {}: {command}{details}", entry.holder_pid),
    }
}

fn age(now_ms: u64, since_ms: u64) -> String {
    let secs = now_ms.saturating_sub(since_ms) / 1000;
    if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// the held quiet window a heavy request waits on. exclusivity holds it to
/// one; a second can only ever appear mid-handoff, so all are named.
fn held_quiet_summary(state: &WindowState, now_ms: u64) -> String {
    let held: Vec<String> = state
        .grants
        .iter()
        .filter(|grant| grant.kind == WindowKind::Quiet)
        .map(|grant| match grant.granted_ms {
            Some(granted) => {
                format!("{} for {}", holder_label(grant), age(now_ms, granted))
            }
            None => format!("{} (held age unknown)", holder_label(grant)),
        })
        .collect();
    match held.as_slice() {
        [] => "a quiet window is held".into(),
        [one] => format!("a quiet window is held by {one}"),
        many => format!("quiet windows are held by {}", many.join("; ")),
    }
}

/// the held heavy windows a quiet request drains, oldest known grant first,
/// then legacy grants with unknown age. the wait ends when the last one does.
/// a held dev server never drains, so it is not named as a blocker.
fn held_heavy_summary<'a>(grants: impl Iterator<Item = &'a WindowEntry>, now_ms: u64) -> String {
    let mut held: Vec<_> = grants.collect();
    held.sort_by_key(|grant| (grant.granted_ms.is_none(), grant.granted_ms));
    match held.as_slice() {
        [] => "no heavy window is held".into(),
        held => format!(
            "{} heavy window(s) held: {}",
            held.len(),
            held.iter()
                .map(|grant| match grant.granted_ms {
                    Some(granted) => {
                        format!("{} for {}", holder_label(grant), age(now_ms, granted))
                    }
                    None => format!("{} (held age unknown)", holder_label(grant)),
                })
                .collect::<Vec<_>>()
                .join("; ")
        ),
    }
}

pub fn windows_dir() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("windows"))
}

pub(crate) type StateStamp = WindowStateStamp;

/// cheap change stamp for `windows/state.json` (one stat, no lock or parse).
pub(crate) fn current_state_stamp() -> Option<StateStamp> {
    let meta = fs::metadata(windows_dir().ok()?.join("state.json")).ok()?;
    Some(state_stamp(&meta))
}

/// how long a gate call other than an admission attempt waits for the lock
/// before failing; the lock is held for milliseconds, so this is a stuck owner.
pub(crate) const GATE_WAIT: Duration = Duration::from_secs(30);

/// Run `f` over the window state under the admission gate, after dropping
/// entries whose tracked work is gone. The state is written
/// back only when it changed. Fails when the gate stays busy past
/// [`GATE_WAIT`].
pub fn with_gate<T>(f: impl FnOnce(&mut WindowState) -> T) -> Result<T> {
    try_gate(GATE_WAIT, f)?.ok_or_else(|| {
        anyhow::anyhow!(
            "the window admission gate stayed locked for {}s",
            GATE_WAIT.as_secs()
        )
    })
}

/// [`with_gate`], waiting at most `wait` for the lock; `None` when it stayed
/// busy, so a caller with its own deadline can count that as waiting.
pub fn try_gate<T>(wait: Duration, f: impl FnOnce(&mut WindowState) -> T) -> Result<Option<T>> {
    use std::os::unix::io::AsRawFd;
    let dir = windows_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    // a rendezvous file never replaced, so every process locks the same inode.
    let lock_path = dir.join("admission.lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    // flock has no timed form: try without blocking until `wait` runs out.
    let until = Instant::now() + wait;
    loop {
        // safety: `lock` owns the descriptor for this whole call; closing it
        // releases the lock on every return path.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(error).with_context(|| format!("lock {}", lock_path.display()));
        }
        if Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    stamp_gate_holder(&lock);
    // the stamp is cleared on every exit, including an unreadable or
    // unwritable state, so a waiter never blames a finished holder.
    let _unstamp = UnstampOnDrop(&lock);
    let state_path = dir.join("state.json");
    let before = read_state(&state_path)?;
    let mut state = before.clone();
    state.released.retain(entry_alive);
    state.grants.retain(entry_alive);
    state.pending.retain(entry_alive);
    let releases = MAINTENANCE_RELEASES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if !releases.is_empty() {
        state.grants.retain_mut(|grant| {
            if !releases.contains(&grant.id) {
                return true;
            }
            if grant.pgid.is_some_and(crate::pty::process_group_alive) {
                // only the surviving child group owns the released reservation.
                grant.holder_pid = 0;
                grant.holder_started_ms = 0;
                return true;
            }
            false
        });
    }
    state
        .cpu_repayments
        .retain(|debt| debt.until_ms > crate::events::now_ms());
    let was_quiet = state.has_quiet();
    state.track_quiet_idle(crate::events::now_ms());
    let out = f(&mut state);
    if state
        .quiet_backfilled_head
        .as_ref()
        .is_some_and(|head| !state.pending.iter().any(|entry| &entry.id == head))
    {
        state.quiet_backfilled_head = None;
    }
    state.track_quiet_idle(crate::events::now_ms());
    if state != before {
        write_state(&state_path, &state)?;
    }
    if !releases.is_empty() {
        MAINTENANCE_RELEASES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id| !releases.contains(id));
    }
    crate::quiet_pause::reconcile(&dir, was_quiet, &state);
    Ok(Some(out))
}

struct UnstampOnDrop<'a>(&'a fs::File);

impl Drop for UnstampOnDrop<'_> {
    fn drop(&mut self) {
        let _ = self.0.set_len(0);
    }
}

/// record who holds the gate in the lock file itself, so a waiter whose lock
/// attempt times out can name the holder. best effort: the lock is the
/// authority and the stamp only explains it.
fn stamp_gate_holder(lock: &fs::File) {
    let argv: Vec<String> = std::env::args().take(4).collect();
    let label: String = argv.join(" ").chars().take(80).collect();
    let _ = lock.set_len(0);
    let _ = (&*lock).write_all(format!("pid {}: {label}", std::process::id()).as_bytes());
}

/// who holds the admission gate right now, read after a lock attempt timed
/// out; `None` when the holder has not stamped yet or released since.
pub fn gate_holder() -> Option<String> {
    let stamp = fs::read_to_string(windows_dir().ok()?.join("admission.lock")).ok()?;
    let stamp = stamp.trim();
    (!stamp.is_empty()).then(|| stamp.to_string())
}

/// continue what a quiet window stopped once its holder died without a gate
/// call of its own; a stat while nothing is stopped.
pub fn recover_quiet_pause() {
    if windows_dir().is_ok_and(|dir| crate::quiet_pause::journal_exists(&dir))
        && snapshot().is_ok_and(|state| !state.has_quiet())
    {
        let _ = try_gate(Duration::from_millis(200), |_| ());
    }
}

/// a daemon that re-execs keeps its pid and start time, so a maintenance grant
/// its previous incarnation left behind still reads as held by a live holder and
/// blocks quiet windows for good. call once at boot, before any task of this
/// process can hold one.
pub fn release_inherited_maintenance_grants() {
    let pid = std::process::id();
    let Some(started) = process_started_ms(pid) else {
        return;
    };
    let released = with_gate(|state| {
        let before = state.grants.len();
        state.grants.retain(|grant| {
            !(grant.id.starts_with("maintenance-")
                && grant.holder_pid == pid
                && grant.holder_started_ms == started
                && grant.pgid.is_none())
                && entry_alive(grant)
        });
        before - state.grants.len()
    });
    match released {
        Ok(0) => {}
        Ok(count) => tracing::warn!(
            count,
            "released maintenance grants inherited across a restart"
        ),
        Err(error) => tracing::warn!(%error, "cannot release inherited maintenance grants"),
    }
}

/// the current state with dead entries left out, read without the gate: the
/// state file is only ever replaced whole, so a reader (the daemon's load
/// sample) never waits on a gate owner.
pub fn snapshot() -> Result<WindowState> {
    let mut state = read_state(&windows_dir()?.join("state.json"))?;
    state.released.retain(entry_alive);
    state.grants.retain(entry_alive);
    state.pending.retain(entry_alive);
    state
        .cpu_repayments
        .retain(|debt| debt.until_ms > crate::events::now_ms());
    Ok(state)
}

pub(crate) fn load_snapshot(
    policy: &MachinePolicy,
    settings: &crate::config_engine::WindowsSettings,
) -> Result<WindowState> {
    let state = snapshot()?;
    let now_ms = crate::events::now_ms();
    let totals = sample_heavy_jobs(&state, now_ms, settings.idle_heavy_sample_ms);
    if !totals.is_empty()
        || (policy.quiet_lending.is_some()
            && !state.has_quiet()
            && state.quiet_idle_since_ms.is_none())
    {
        return Ok(try_gate(Duration::ZERO, |state| {
            state.record_idle_samples(
                &totals,
                now_ms,
                settings.idle_heavy_light_cores,
                settings.idle_heavy_sample_ms,
            );
            state.clone()
        })?
        .unwrap_or(state));
    }
    Ok(state)
}

/// a quiet measurement holds the host or waits for it: daemon background work
/// that would spawn heavy children defers now, since it would contaminate the
/// timing, and a fresh run would make a waiting measurement drain it first.
/// an unreadable gate reads as not active; acquisition handles that case.
pub(crate) fn quiet_active() -> bool {
    recover_quiet_pause();
    snapshot().is_ok_and(|state| state.has_quiet())
}

/// a quiet grant is held now. an explicit, time-boxed operator command yields
/// only to this: a host whose quiet queue never empties would otherwise refuse
/// it forever.
pub(crate) fn quiet_held() -> bool {
    recover_quiet_pause();
    snapshot().is_ok_and(|state| state.grants.iter().any(WindowEntry::quiet_barrier))
}

/// a hidden command's executor and wrapper start before its body can ask for
/// admission. keep that startup outside another session's held quiet grant.
pub(crate) fn quiet_launch_blocker(owners: &[String]) -> Option<String> {
    recover_quiet_pause();
    let grant = snapshot().ok()?.grants.into_iter().find(|grant| {
        grant.kind == WindowKind::Quiet
            && !grant
                .session
                .as_ref()
                .is_some_and(|session| owners.contains(session))
    })?;
    let holder = match grant.session {
        Some(session) => format!("session {session}"),
        None => format!("pid {}", grant.holder_pid),
    };
    Some(format!(
        "waiting for quiet window {} held by {holder}",
        grant.id
    ))
}

/// the identities held quiet windows published as their command's members.
pub(crate) fn quiet_members(state: &WindowState) -> std::collections::HashSet<(u32, u64)> {
    state
        .grants
        .iter()
        .filter(|entry| {
            entry.kind == WindowKind::Quiet
                && holder_alive(entry.holder_pid, entry.holder_started_ms)
        })
        .flat_map(|entry| entry.members.iter().copied())
        .collect()
}

/// nearest live ancestor's grant; an inherited environment marker is not authority.
pub(crate) fn ancestor_window(pid: u32) -> Result<Option<WindowKind>> {
    Ok(ancestor_grant(pid)?.map(|grant| grant.kind))
}

pub(crate) fn try_restart(restarting: bool, close: impl FnOnce() -> Result<()>) -> Result<bool> {
    Ok(try_gate(Duration::ZERO, |state| -> Result<bool> {
        if !restarting
            && state
                .grants
                .iter()
                .any(|entry| entry.kind == WindowKind::Quiet)
        {
            return Ok(false);
        }
        close()?;
        Ok(true)
    })?
    .transpose()?
    .unwrap_or(false))
}

/// the nearest live ancestor's granted entry, verified by kernel start identity.
pub(crate) fn ancestor_grant(pid: u32) -> Result<Option<WindowEntry>> {
    Ok(ancestor_entry(pid, &snapshot()?.grants))
}

fn ancestor_entry(pid: u32, entries: &[WindowEntry]) -> Option<WindowEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut ancestor = crate::session::pid_parent(pid);
    while let Some(pid) = ancestor {
        if pid <= 1 || !seen.insert(pid) {
            break;
        }
        if let Some(grant) = entries.iter().find(|grant| {
            grant.holder_pid == pid
                // maintenance reservations belong to a daemon task, not every
                // unrelated command that daemon launches while it holds one.
                && grant.argv.as_ref().is_some_and(|argv| !argv.is_empty())
                && grant.granted_ms.is_some()
                && holder_alive(pid, grant.holder_started_ms)
        }) {
            return Some(grant.clone());
        }
        ancestor = crate::session::pid_parent(pid);
    }
    // work backgrounded out of the command is reparented, but a live member of
    // the grant's process group is still bounded by it: the pgid cannot be
    // reused while a member lives, and the holder kills the group at the end.
    #[cfg(unix)]
    {
        let group = unsafe { libc::getpgid(pid as i32) };
        if group > 1 {
            return entries
                .iter()
                .find(|grant| {
                    grant.pgid == Some(group as u32)
                        && grant.argv.as_ref().is_some_and(|argv| !argv.is_empty())
                        && grant.granted_ms.is_some()
                        && (grant.service
                            || holder_alive(grant.holder_pid, grant.holder_started_ms))
                })
                .cloned();
        }
    }
    None
}

/// read-only authority for cleanup, including owners continuing after phase
/// release; pending requests and legacy grants never transfer ownership.
/// an unavailable registry cannot authorize cleanup of possible transfers.
pub(crate) fn independent_grants() -> Result<Vec<WindowEntry>> {
    let path = windows_dir()?.join("state.json");
    // admission may initialize missing state, but cleanup must distinguish a
    // verified empty registry from one that disappeared or cannot be read.
    let raw = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let state = parse_state(&path, &raw)?;
    Ok(state
        .grants
        .into_iter()
        .chain(state.released)
        .filter(|grant| {
            let Some(owner) = &grant.independent else {
                return false;
            };
            grant.kind == WindowKind::Heavy
                && grant.cores > 0
                && grant.granted_ms.is_some()
                && grant.command_started_ms.is_some_and(|started| {
                    owner.max_ms > 0
                        && started.saturating_add(owner.max_ms) > crate::events::now_ms()
                })
                && owner.command_started_ms > 0
                && holder_alive(grant.holder_pid, grant.holder_started_ms)
                && grant
                    .pgid
                    .is_some_and(|pid| holder_alive(pid, owner.command_started_ms))
        })
        .collect())
}

type WindowStateStamp = (u64, u64, u64, i64, i64, i64, i64);

fn state_cache()
-> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, (WindowStateStamp, WindowState)>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, (WindowStateStamp, WindowState)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn state_stamp(meta: &fs::Metadata) -> WindowStateStamp {
    use std::os::unix::fs::MetadataExt;
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

fn read_state(path: &Path) -> Result<WindowState> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            state_cache().lock().unwrap().remove(path);
            return Ok(WindowState::default());
        }
        Err(error) => return Err(error).with_context(|| format!("stat {}", path.display())),
    };
    let stamp = state_stamp(&meta);
    if let Some((cached_stamp, cached_state)) = state_cache().lock().unwrap().get(path)
        && *cached_stamp == stamp
    {
        return Ok(cached_state.clone());
    }
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            state_cache().lock().unwrap().remove(path);
            return Ok(WindowState::default());
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let parsed = parse_state(path, &raw)?;
    if let Ok(after) = fs::metadata(path) {
        let after_stamp = state_stamp(&after);
        if after_stamp == stamp {
            state_cache()
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), (stamp, parsed.clone()));
        }
    }
    Ok(parsed)
}

fn parse_state(path: &Path, raw: &str) -> Result<WindowState> {
    let mut state: WindowState =
        serde_json::from_str(raw).with_context(|| format!("parse {}", path.display()))?;
    for entry in state.grants.iter_mut().chain(state.pending.iter_mut()) {
        entry
            .argv
            .get_or_insert_with(|| entry.command.split_whitespace().map(String::from).collect());
    }
    Ok(state)
}

fn write_state(path: &Path, state: &WindowState) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let mut file = fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    file.write_all(&serde_json::to_vec_pretty(state)?)?;
    // atomic replacement publishes the whole state before the gate unlocks.
    // these leases track live processes, so they need no power-loss durability:
    // a reboot ends their holders too. sync_all forces a device flush on macOS
    // and makes every changing wait reason hold up the entire admission queue.
    fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    state_cache().lock().unwrap().remove(path);
    Ok(())
}

fn entry_alive(entry: &WindowEntry) -> bool {
    // a daemon's passive label owns no work after its enrolled group ends.
    if entry.service
        && entry.argv.as_ref().is_some_and(Vec::is_empty)
        && let Some(pgid) = entry.pgid
    {
        return crate::pty::process_group_alive(pgid);
    }
    holder_alive(entry.holder_pid, entry.holder_started_ms)
        || entry.pgid.is_some_and(crate::pty::process_group_alive)
        || ((entry.kind == WindowKind::Quiet || entry.borrowed_quiet)
            && entry
                .members
                .iter()
                .any(|&(pid, start)| holder_alive(pid, start)))
}

pub(crate) fn holder_alive(pid: u32, started_ms: u64) -> bool {
    crate::session::pid_is_live(pid) && process_started_ms(pid) == Some(started_ms)
}

#[cfg(target_os = "macos")]
pub fn process_started_ms(pid: u32) -> Option<u64> {
    crate::session::proc_bsdinfo(pid).map(|info| bsdinfo_started_ms(&info))
}

#[cfg(target_os = "macos")]
pub(crate) fn bsdinfo_started_ms(info: &libc::proc_bsdinfo) -> u64 {
    info.pbi_start_tvsec
        .saturating_mul(1_000)
        .saturating_add(info.pbi_start_tvusec / 1_000)
}

#[cfg(not(target_os = "macos"))]
pub fn process_started_ms(pid: u32) -> Option<u64> {
    // the start time in clock ticks since boot, field 22 of /proc/<pid>/stat;
    // only equality matters here, so ticks stand in for milliseconds.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = &stat[stat.rfind(')')? + 1..];
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

/// GUI and simulator work cannot draw without a live console Aqua session.
pub(crate) fn console_aqua_blocker(command: &str, aqua: Option<bool>) -> Option<String> {
    (aqua == Some(false) && tm_policy::needs_console_aqua(command))
        .then(|| "console has no live Aqua session; restoring it needs a console login".into())
}

pub(crate) fn screen_recording_refusal(grant: Option<bool>) -> Option<&'static str> {
    match grant {
        Some(true) => None,
        Some(false) => Some("tm-agent lacks macOS Screen Recording permission"),
        None => Some("tm-agent Screen Recording permission is unknown"),
    }
}

pub(crate) fn claims_screen_recording(scopes: &[String]) -> bool {
    scopes
        .iter()
        .any(|scope| scope_parts(scope).0 == "macos-screen-recording")
}

/// The volume a heavy window's job uses: the declared heavy data dir, which
/// must exist, else home.
pub fn job_volume(policy: &MachinePolicy) -> Result<PathBuf> {
    let volume = match &policy.heavy_data_dir {
        Some(dir) if dir.is_dir() => dir.clone(),
        Some(dir) => bail!(
            "heavy data dir {} is not mounted; heavy windows here need it",
            dir.display()
        ),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?),
    };
    tm_machine::storage::ensure_destination_mounts(&volume, &policy.storage_mounts)?;
    Ok(volume)
}

/// free space on the configured job volume, shared by placement and admission.
pub fn disk_free_bytes(policy: &MachinePolicy) -> Result<u64> {
    let volume = job_volume(policy)?;
    crate::machine::disk_free_bytes_at(&volume)
        .with_context(|| format!("read free disk space on {}", volume.display()))
}

pub fn measure(policy: &MachinePolicy) -> Result<Measured> {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let load = tm_machine::machine::current_admission_load();
    let volume = job_volume(policy)?;
    let (free_disk_bytes, job_volume) = tm_machine::storage::free_space_at(&volume)
        .with_context(|| format!("read free disk space on {}", volume.display()))?;
    let home_volume = if policy.heavy_data_dir.is_none() {
        Some(job_volume.clone())
    } else {
        std::env::var_os("HOME")
            .as_deref()
            .map(Path::new)
            .and_then(crate::machine::disk_mount_at)
    };
    Ok(Measured {
        host: MeasuredHost {
            console_aqua: load
                .as_ref()
                .map_or_else(crate::machine::console_aqua_session, |load| {
                    load.console_aqua
                }),
            job_volume: Some(job_volume),
            home_volume,
            admission: Default::default(),
        },
        cores: load.as_ref().map_or(0, |load| load.cores),
        governor_paused_jobs: crate::governor::paused_jobs()?,
        recovery_idle_percent: 0.0,
        // timing admission uses the current sample, not the daemon's older
        // placement ranking. unavailable readings remain unknown.
        cpu_idle_percent: load.as_ref().and_then(|load| load.cpu_idle_percent),
        gpu_busy_percent: load.as_ref().and_then(|load| load.gpu_busy_percent),
        free_disk_gib: Some(free_disk_bytes as f64 / GIB),
        home_free_disk_gib: load
            .as_ref()
            .and_then(|load| load.home_disk_free_bytes)
            .map(|bytes| bytes as f64 / GIB),
        memory_pressure: crate::machine::current_memory_pressure(),
        memory_available_bytes: load.as_ref().and_then(|load| load.memory_available_bytes),
        load_1m: load.as_ref().map(|load| load.load_1m),
        io_stalled_processes: load.as_ref().and_then(|load| load.io_stalled_processes),
        now_ms: crate::events::now_ms(),
    })
}

/// this machine's resolved policy from the runtime engine.
pub fn configured_local_policy() -> Result<MachinePolicy> {
    let engine = crate::config_engine::runtime_global_engine()?;
    let machine = crate::machine::Machine::load_or_init().context("loading machine identity")?;
    Ok(engine.machine_policy(machine.id(), machine.label()))
}

/// the policy a launch here runs under: the configured storage paths, or the
/// internal fallback root while those paths stall.
pub fn local_policy() -> Result<MachinePolicy> {
    let mut policy = configured_local_policy()?;
    let stalled = crate::storage_admission::read(&policy);
    crate::storage_admission::apply_fallback(&mut policy, &stalled)?;
    Ok(policy)
}

/// the floors a worktree write holds its destination volume (and HOME) to,
/// resolved once so a long write can re-measure free space cheaply. one check
/// before an install is outrun by the install, so hydration and each setup
/// command re-run `check` while they write.
pub(crate) struct WorktreeDiskGuard {
    target: PathBuf,
    home: PathBuf,
    target_floor: f64,
    home_floor: f64,
}

impl WorktreeDiskGuard {
    pub(crate) fn resolve(target: &Path) -> Result<Self> {
        let policy = local_policy()?;
        tm_machine::storage::ensure_destination_mounts(target, &policy.storage_mounts)?;
        Ok(Self {
            target: target.to_path_buf(),
            home: crate::paths::login_home_dir()?,
            target_floor: policy.minimum_free_disk_gib,
            home_floor: policy.minimum_home_free_disk_gib,
        })
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.check_estimated(0)
    }

    pub(crate) fn check_with_headroom(&self, estimate: impl FnOnce() -> Result<u64>) -> Result<()> {
        self.check()?;
        if self.target_floor <= 0.0 && self.home_floor <= 0.0 {
            return Ok(());
        }
        self.check_estimated(estimate()?)
    }

    pub(crate) fn check_estimated(&self, estimated_bytes: u64) -> Result<()> {
        use std::os::unix::fs::MetadataExt;

        let destination_dev = if estimated_bytes > 0 {
            let destination = self
                .target
                .ancestors()
                .find(|path| path.exists())
                .context("find worktree destination volume")?;
            Some(fs::metadata(destination)?.dev())
        } else {
            None
        };
        for (path, floor) in [
            (self.target.as_path(), self.target_floor),
            (self.home.as_path(), self.home_floor),
        ] {
            if floor <= 0.0 {
                continue;
            }
            let ancestor = path
                .ancestors()
                .find(|candidate| candidate.exists())
                .with_context(|| format!("find volume for {}", path.display()))?;
            let real = fs::canonicalize(ancestor)?;
            let device = fs::metadata(&real)?.dev();
            // finding the mount point walks every ancestor, only for diagnostics.
            // each successful per-entry check still takes its fresh sample.
            let free = crate::machine::disk_free_bytes_at(&real).with_context(|| {
                format!(
                    "read free disk space on {}",
                    crate::disk_cache::mount_point(&real, device).display()
                )
            })?;
            let headroom = if Some(fs::metadata(&real)?.dev()) == destination_dev {
                estimated_bytes
            } else {
                0
            };
            let reading = crate::admission::Reading {
                free_disk_gib: Some(free.saturating_sub(headroom) as f64 / 2f64.powi(30)),
                ..Default::default()
            };
            let floors = crate::admission::Floors {
                kind: "worktree",
                idle_percent: 0.0,
                free_disk_gib: floor,
                home_free_disk_gib: 0.0,
                available_memory_mib: 0,
            };
            if let Some(reason) = crate::admission::disk_blocker(reading, floors) {
                let volume = crate::disk_cache::mount_point(&real, device);
                let reason = if headroom > 0 {
                    format!(
                        "{:.3} GiB free, estimated checkout and hydration need {:.3} MiB, configured floor {floor} GiB ({reason} after estimated writes); write not started",
                        free as f64 / 2f64.powi(30),
                        headroom as f64 / 2f64.powi(20)
                    )
                } else {
                    reason
                };
                if path == self.home.as_path() {
                    bail!(
                        "worktree refused: the home volume {} is under its own floor ({reason}); this floor protects HOME for every worktree, so `--root` cannot avoid it. free space on {} or use another machine with `tm run --machine <machine> --worktree <slug>`",
                        volume.display(),
                        volume.display()
                    );
                }
                bail!(
                    "worktree refused on volume {} (destination {}): {reason}; free space on this volume or choose another root with `tm git worktree add --root <path>` or another machine with `tm run --machine <machine> --worktree <slug>`",
                    volume.display(),
                    path.display()
                );
            }
        }
        Ok(())
    }
}

/// `emulator_heavy` slots held by claimed emulators count as held heavy
/// windows, so placement reads the same occupancy admission does.
/// `per_slot` is the configured narrow grants per heavy slot.
pub fn summarize(
    state: &WindowState,
    policy: &MachinePolicy,
    emulator_heavy: u32,
    per_slot: u32,
    governor_paused_jobs: u32,
) -> WindowSummary {
    let count = |list: &[WindowEntry], kind| list.iter().filter(|e| e.kind == kind).count() as u32;
    let now_ms = crate::events::now_ms();
    let quiet_grant = state
        .grants
        .iter()
        .find(|grant| grant.kind == WindowKind::Quiet);
    let heavy_queue = || {
        state
            .pending
            .iter()
            .filter(|entry| entry.kind == WindowKind::Heavy && !light_heavy(entry))
    };
    WindowSummary {
        governor_paused_jobs,
        heavy_held: heavy_slots_used(counted_heavy(&state.grants), per_slot) as u32
            + emulator_heavy,
        heavy_reserved_cores: reserved_heavy_cores(state, now_ms, None),
        heavy_waiting: heavy_queue().count() as u32,
        heavy_waiting_cores: heavy_queue()
            .map(|entry| entry.cores)
            .fold(0u32, u32::saturating_add),
        heavy_waiting_priority: heavy_queue()
            .map(|entry| effective_priority(entry, policy, now_ms))
            .max(),
        quiet: quiet_grant.is_some(),
        quiet_waiting: count(&state.pending, WindowKind::Quiet) > 0,
        // placement must not treat a quiet request's local noise-yield turn as
        // open capacity for movable heavy work; only pinned local work keeps it.
        quiet_blocks_heavy: Some(
            state
                .pending
                .iter()
                .any(|entry| entry.queued_quiet(policy, now_ms)),
        ),
        heavy_slots: Some(policy.heavy_windows),
        heavy_admission_counts: None,
        heavy_memory_full: false,
        // the grant's own timestamp, never the request age; legacy grants
        // carry none and placement treats their age as unknown.
        quiet_granted_ms: quiet_grant.and_then(|grant| grant.granted_ms),
        quiet_lease_ms: quiet_grant.and_then(|grant| grant.lease_ms),
        quiet_lend_max_ms: state.quiet_lend_max_ms(policy, now_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_windows_check_console_admission_and_recover_owned_grants() {
        {
            assert_eq!(
                console_aqua_blocker("xcrun simctl boot x", Some(false)).as_deref(),
                Some("console has no live Aqua session; restoring it needs a console login")
            );
            assert!(console_aqua_blocker("xcrun simctl boot x", Some(true)).is_none());
            assert!(console_aqua_blocker("bun check:types", Some(false)).is_none());
            assert!(console_aqua_blocker("x", Some(false)).is_none());
        }

        {
            crate::test_env::with_temp_team_machine_home(|_| {
                let pid = std::process::id();
                let mut quiet = entry("q", WindowKind::Quiet);
                quiet.holder_pid = pid;
                quiet.holder_started_ms = process_started_ms(pid).expect("own start");
                quiet.session = Some("holder".into());
                with_gate(|state| state.pending.push(quiet)).expect("queue quiet");
                assert!(quiet_launch_blocker(&[]).is_none());
                with_gate(|state| {
                    let quiet = state.pending.remove(0);
                    state.grants.push(quiet);
                })
                .expect("grant quiet");
                assert!(quiet_launch_blocker(&[]).is_some());
                assert!(quiet_launch_blocker(&["holder".into()]).is_none());
            });
        }

        {
            crate::test_env::with_temp_team_machine_home(|_| {
                // a re-exec keeps pid and start time, so the leaked grant reads as live.
                std::mem::forget(
                    BackgroundWindow::try_acquire("pty retention")
                        .unwrap()
                        .unwrap(),
                );
                assert_eq!(snapshot().unwrap().grants.len(), 1);
                release_inherited_maintenance_grants();
                assert!(snapshot().unwrap().grants.is_empty());
            });
        }

        {
            let mut env = crate::test_env::EnvGuard::new();
            let home = env.set_temp_state_home();
            let pid = std::process::id();
            let start = super::process_started_ms(pid).unwrap();
            // reader-only metadata controls; this does not grant or exempt a process.
            let mut valid = entry("transfer", WindowKind::Heavy);
            valid.cores = 1;
            valid.holder_pid = pid;
            valid.holder_started_ms = start;
            valid.pgid = Some(pid);
            valid.granted_ms = Some(crate::events::now_ms());
            valid.command_started_ms = valid.granted_ms;
            valid.independent = Some(super::IndependentWindow {
                max_ms: 60_000,
                command_started_ms: start,
            });
            let dir = home.join("windows");
            std::fs::create_dir_all(&dir).unwrap();
            super::write_state(
                &dir.join("state.json"),
                &super::WindowState {
                    grants: vec![valid.clone()],
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(
                super::independent_grants().unwrap().len(),
                1,
                "reader accepts intact metadata before negative controls"
            );
            for change in 0..12 {
                let mut grant = valid.clone();
                match change {
                    0 => grant.independent = None,
                    1 => grant.kind = WindowKind::Quiet,
                    2 => grant.cores = 0,
                    3 => grant.granted_ms = None,
                    4 => grant.command_started_ms = None,
                    5 => grant.independent.as_mut().unwrap().max_ms = 0,
                    6 => grant.independent.as_mut().unwrap().command_started_ms = 0,
                    7 => grant.holder_started_ms += 1,
                    8 => grant.independent.as_mut().unwrap().command_started_ms += 1,
                    9 => grant.pgid = None,
                    10 => grant.command_started_ms = Some(0),
                    _ => {}
                }
                let mut state = super::WindowState::default();
                if change == 11 {
                    state.pending.push(grant);
                } else {
                    state.grants.push(grant);
                }
                super::write_state(&dir.join("state.json"), &state).unwrap();
                assert!(
                    super::independent_grants().unwrap().is_empty(),
                    "invalid transfer case {change}"
                );
            }
            std::fs::write(dir.join("state.json"), "unreadable ownership").unwrap();
            assert!(super::independent_grants().is_err());
            std::fs::remove_file(dir.join("state.json")).unwrap();
            assert!(super::independent_grants().is_err());
        }

        {
            let engine: crate::config_engine::EngineFile =
                serde_yaml::from_str("schema: 1\n").unwrap();
            let policy = crate::config_engine::machine_policy(
                &engine.placement,
                &engine.machines,
                "test",
                "test",
            );
            let mut measured = Measured {
                cores: 16,
                host: MeasuredHost {
                    admission: serde_json::from_value(serde_json::json!({
                        "decision": "wait", "reason": "load is over its per core limit",
                        "heavy_idle_percent": 0.0,
                    }))
                    .unwrap(),
                    ..Default::default()
                },
                governor_paused_jobs: 0,
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(100.0),
                gpu_busy_percent: Some(0.0),
                free_disk_gib: Some(100.0),
                home_free_disk_gib: Some(100.0),
                memory_pressure: Some(MemoryPressureLevel::Normal),
                memory_available_bytes: Some(8 * 1024 * 1024 * 1024),
                load_1m: Some(59.6),
                io_stalled_processes: None,
                now_ms: 1_000,
            };
            let mut build = entry("build", WindowKind::Heavy);
            build.cores = 2;
            let mut state = WindowState::default();
            state.pending = vec![build.clone()];
            let Decision::Wait(reason) = decide(&state, &build, &policy, &measured) else {
                panic!("a policy wait must hold a heavy grant");
            };
            assert!(reason.contains("per core limit"), "{reason}");
            let mut probe = build.clone();
            probe.narrow = true;
            assert_eq!(decide(&state, &probe, &policy, &measured), Decision::Grant);
            measured.load_1m = Some(30.0);
            measured.host.admission = Default::default();
            assert_eq!(decide(&state, &build, &policy, &measured), Decision::Grant);
            let mut holder = entry("holder", WindowKind::Heavy);
            holder.cores = 16;
            holder.command_started_ms = Some(measured.now_ms);
            state.grants.push(holder.clone());
            let totals = |cpu_cs| [(holder.id.clone(), [((1, 100), cpu_cs)].into())].into();
            let sample_ms = 10_000;
            for interval in 0..=6 {
                measured.now_ms = 1_000 + interval * sample_ms;
                state.record_idle_samples(
                    &totals(interval * 1_000),
                    measured.now_ms,
                    0.0,
                    sample_ms,
                );
                if interval < 3 {
                    assert!(matches!(
                        decide(&state, &build, &policy, &measured),
                        Decision::Wait(_)
                    ));
                }
            }
            assert_eq!(decide(&state, &build, &policy, &measured), Decision::Grant);
            assert_eq!(
                reserved_heavy_cores_beside(&state, &Default::default(), measured.now_ms),
                8
            );
            assert!(matches!(
                decide(
                    &state,
                    &build,
                    &policy,
                    &Measured {
                        cpu_idle_percent: Some(5.0),
                        ..measured.clone()
                    },
                ),
                Decision::Wait(_)
            ));
            assert!(matches!(
                decide(
                    &state,
                    &build,
                    &policy,
                    &Measured {
                        now_ms: measured.now_ms + 30_001,
                        ..measured.clone()
                    },
                ),
                Decision::Wait(_)
            ));
            state.grants[0].hold_cores = true;
            assert!(matches!(
                decide(&state, &build, &policy, &measured),
                Decision::Wait(_)
            ));
        }

        {
            let engine: crate::config_engine::EngineFile =
                serde_yaml::from_str("schema: 1\n").unwrap();
            let mut policy = crate::config_engine::machine_policy(
                &engine.placement,
                &engine.machines,
                "test",
                "test",
            );
            policy.quiet_exclusive_drain_secs = 60;
            policy.minimum_available_memory_mib = 2048;
            let measured = Measured {
                cores: 16,
                host: MeasuredHost::default(),
                governor_paused_jobs: 0,
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(100.0),
                gpu_busy_percent: Some(0.0),
                free_disk_gib: Some(100.0),
                home_free_disk_gib: Some(100.0),
                memory_pressure: Some(MemoryPressureLevel::Normal),
                memory_available_bytes: Some(8 * 1024 * 1024 * 1024),
                load_1m: None,
                io_stalled_processes: None,
                now_ms: 1_000,
            };
            let mut earlier = entry("earlier", WindowKind::Heavy);
            earlier.cores = 1;
            earlier.memory_mib = 4700;
            let mut quiet = entry("quiet", WindowKind::Quiet);
            quiet.lease_ms = Some(60_000);
            let mut later = entry("later", WindowKind::Heavy);
            later.cores = 1;
            later.priority = 10;
            let mut state = WindowState::default();
            state.pending = vec![earlier.clone(), quiet.clone(), later.clone()];
            assert_eq!(
                decide(&state, &earlier, &policy, &measured),
                Decision::Grant
            );
            assert!(matches!(
                decide(&state, &quiet, &policy, &measured),
                Decision::Wait(_)
            ));
            let memory_blocked = Measured {
                memory_available_bytes: Some(5609 * 1024 * 1024),
                ..measured.clone()
            };
            assert!(matches!(
                decide(&state, &earlier, &policy, &memory_blocked),
                Decision::Wait(_)
            ));
            assert_eq!(
                decide(&state, &quiet, &policy, &memory_blocked),
                Decision::Grant
            );
            state.quiet_backfilled_head =
                quiet_backfill_head(&state, &quiet, &policy, &memory_blocked).map(str::to_owned);
            assert!(matches!(
                decide(&state, &quiet, &policy, &memory_blocked),
                Decision::Wait(_)
            ));
            assert_eq!(
                decide(&state, &earlier, &policy, &measured),
                Decision::Grant
            );
            assert!(matches!(
                decide(&state, &later, &policy, &measured),
                Decision::Wait(_)
            ));
            state.pending.remove(0);
            state.grants.push(earlier.clone());
            for mode in 0..3 {
                let mut request = later.clone();
                request.narrow = mode == 1;
                request.service = mode == 2;
                assert!(matches!(
                    decide(&state, &request, &policy, &measured),
                    Decision::Wait(_)
                ));
            }
            // a machine that admits narrow work beside a measurement lets it pass a
            // queued quiet request, and that request does not drain it.
            let mut admitting = policy.clone();
            admitting.quiet_admits_narrow = true;
            let mut chore = later.clone();
            chore.narrow = true;
            assert_eq!(
                decide(&state, &chore, &admitting, &measured),
                Decision::Grant
            );
            let mut beside = state.clone();
            beside.grants = vec![chore];
            assert_eq!(
                decide(&beside, &quiet, &admitting, &measured),
                Decision::Grant
            );

            let mut blocked = quiet.clone();
            blocked.scopes.push("device".into());
            blocked.noise_wait = true;
            blocked.yielded = MAX_QUIET_YIELDS;
            let mut probe = later.clone();
            probe.narrow = true;
            probe.scopes = blocked.scopes.clone();
            let mut busy = state.clone();
            busy.pending = vec![blocked.clone(), probe.clone()];
            busy.grants.clear();
            assert_eq!(decide(&busy, &probe, &policy, &measured), Decision::Grant);
            assert_eq!(
                simulator_heavy_wait(&busy, &probe, &policy, measured.now_ms),
                None
            );
            assert!(matches!(
                decide(&busy, &later, &policy, &measured),
                Decision::Wait(_)
            ));
            blocked.noise_wait = false;
            busy.pending[0] = blocked.clone();
            assert!(matches!(
                decide(&busy, &probe, &policy, &measured),
                Decision::Wait(_)
            ));
            busy.grants.push(blocked);
            assert!(matches!(
                decide(&busy, &probe, &policy, &measured),
                Decision::Wait(_)
            ));

            let mut disk_policy = policy.clone();
            disk_policy.minimum_home_free_disk_gib = 20.0;
            let low_disk = Measured {
                home_free_disk_gib: Some(19.0),
                ..measured.clone()
            };
            busy.grants.clear();
            assert!(matches!(
                decide(&busy, &busy.pending[0], &disk_policy, &low_disk),
                Decision::Unavailable(_)
            ));
            busy.pending[0].unavailable = true;
            assert_eq!(decide(&busy, &later, &policy, &low_disk), Decision::Grant);

            let mut successor = later.clone();
            successor.successor_of = Some(earlier.id.clone());
            assert_eq!(
                decide(&state, &successor, &policy, &measured),
                Decision::Grant
            );

            // movable heavy work cannot consume a quiet request's noise-yield turn,
            // and placement sees the waiting quiet request as blocking heavy work
            // while pinned local heavy work still gets that single turn.
            let mut yielding_quiet = quiet.clone();
            yielding_quiet.since_ms = crate::events::now_ms();
            yielding_quiet.noise_wait = true;
            yielding_quiet.yielded = 0;
            let mut movable_heavy = later.clone();
            movable_heavy.since_ms = yielding_quiet.since_ms + 1;
            movable_heavy.movable = true;
            let mut pinned_heavy = later.clone();
            pinned_heavy.since_ms = yielding_quiet.since_ms + 1;
            let mut yield_state = WindowState {
                grants: Vec::new(),
                pending: vec![yielding_quiet, movable_heavy.clone(), pinned_heavy.clone()],
                ..WindowState::default()
            };
            let now_measured = Measured {
                now_ms: pinned_heavy.since_ms + 1,
                ..measured.clone()
            };
            assert!(matches!(
                decide(&yield_state, &movable_heavy, &policy, &now_measured),
                Decision::Wait(_)
            ));
            let summary = summarize(&yield_state, &policy, 0, 0, 1);
            assert_eq!(summary.quiet_blocks_heavy, Some(true));
            record_quiet_yield(
                &mut yield_state,
                &movable_heavy,
                &policy,
                now_measured.now_ms,
            );
            assert_eq!(yield_state.pending[0].yielded, 0);
            assert_eq!(
                decide(&yield_state, &pinned_heavy, &policy, &now_measured),
                Decision::Grant
            );
            record_quiet_yield(
                &mut yield_state,
                &pinned_heavy,
                &policy,
                now_measured.now_ms,
            );
            assert_eq!(yield_state.pending[0].yielded, 1);
            let after_deadline = Measured {
                now_ms: 61_000,
                ..measured.clone()
            };
            let mut quiet = quiet;
            quiet.quiet_wait = Some(QuietWait::new(None));
            state.pending[0] = quiet;
            assert_eq!(
                decide(&state, &later, &policy, &after_deadline),
                Decision::Grant
            );
        }

        {
            let mut env = crate::test_env::EnvGuard::new();
            let home = env.set_temp_state_home();
            let claims = home.join("claims.tsv");
            std::fs::write(
                &claims,
                "DBFA0868-B259-43AD-B154-181893C8FB76\tiPhone 17 Pro\tr359970\t\t1\n",
            )
            .unwrap();
            env.set_var("SIM_CLAIM_FILE", &claims);
            let engine: crate::config_engine::EngineFile =
                serde_yaml::from_str("schema: 1\n").unwrap();
            let mut policy = crate::config_engine::machine_policy(
                &engine.placement,
                &engine.machines,
                "test",
                "test",
            );
            policy.quiet_blocks_simulators = true;
            let measured = Measured {
                cores: 16,
                host: MeasuredHost::default(),
                governor_paused_jobs: 0,
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(100.0),
                gpu_busy_percent: Some(0.0),
                free_disk_gib: Some(100.0),
                home_free_disk_gib: Some(100.0),
                memory_pressure: Some(MemoryPressureLevel::Normal),
                memory_available_bytes: Some(8 * 1024 * 1024 * 1024),
                load_1m: None,
                io_stalled_processes: None,
                now_ms: 1_000,
            };
            let mut foreign = entry("foreign", WindowKind::Quiet);
            foreign.session = Some("other".into());
            let mut owner = entry("owner", WindowKind::Quiet);
            owner.session = Some("r359970".into());
            let mut state = WindowState::default();
            state.pending = vec![foreign.clone(), owner.clone()];
            assert_eq!(
                super::decide(&state, &owner, &policy, &measured),
                Decision::Grant
            );
            assert!(super::quiet_needs_sample(
                &state,
                &owner,
                &policy,
                measured.now_ms
            ));
            std::fs::write(&claims, "").unwrap();
            assert!(matches!(
                super::decide(&state, &owner, &policy, &measured),
                Decision::Wait(_)
            ));
            assert!(!super::quiet_needs_sample(
                &state,
                &owner,
                &policy,
                measured.now_ms
            ));
        }

        {
            let engine: crate::config_engine::EngineFile =
                serde_yaml::from_str("schema: 1\n").unwrap();
            let mut policy = crate::config_engine::machine_policy(
                &engine.placement,
                &engine.machines,
                "test",
                "test",
            );
            policy.heavy_memory_mib = Some(6144);
            let now_ms = backfill_patience_ms(&policy) + 20;
            let measured = Measured {
                cores: 8,
                host: MeasuredHost::default(),
                governor_paused_jobs: 0,
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(100.0),
                gpu_busy_percent: None,
                free_disk_gib: Some(100.0),
                home_free_disk_gib: Some(100.0),
                memory_pressure: Some(MemoryPressureLevel::Normal),
                memory_available_bytes: Some(8 * 1024 * 1024 * 1024),
                load_1m: None,
                io_stalled_processes: None,
                now_ms,
            };
            let mut holder = entry("holder", WindowKind::Heavy);
            holder.cores = 1;
            holder.memory_mib = 2048;
            holder.granted_ms = Some(10);
            let mut full = entry("full", WindowKind::Heavy);
            full.cores = 1;
            let mut narrow = entry("narrow", WindowKind::Heavy);
            narrow.cores = 1;
            narrow.narrow = true;
            narrow.memory_mib = 2048;
            let mut state = WindowState::default();
            state.grants.push(holder.clone());
            state.pending = vec![full.clone(), narrow.clone()];
            assert!(matches!(
                decide(&state, &full, &policy, &measured),
                Decision::Wait(_)
            ));
            assert_eq!(decide(&state, &narrow, &policy, &measured), Decision::Grant);

            let mut backfill = narrow.clone();
            backfill.id = "backfill".into();
            backfill.granted_ms = Some(now_ms);
            state.grants.push(backfill);
            policy.heavy_backfill_secs = 0;
            assert_eq!(decide(&state, &narrow, &policy, &measured), Decision::Grant);
            narrow.memory_mib = 3072;
            assert!(matches!(
                decide(&state, &narrow, &policy, &measured),
                Decision::Wait(_)
            ));

            state.grants.pop();
            full.memory_mib = 8192;
            let mut successor = entry("successor", WindowKind::Quiet);
            successor.successor_of = Some(holder.id);
            state.pending = vec![full, successor.clone()];
            assert_eq!(
                decide(&state, &successor, &policy, &measured),
                Decision::Grant
            );
        }
    }

    // admission reads the real daemon-restart marker; a deploy restarting the
    // host's daemon mid-run would close launches under every pure decision test.
    fn decide(
        state: &WindowState,
        me: &WindowEntry,
        policy: &MachinePolicy,
        measured: &Measured,
    ) -> Decision {
        crate::test_env::with_temp_team_machine_home(|_| super::decide(state, me, policy, measured))
    }

    pub(super) fn entry(id: &str, kind: WindowKind) -> WindowEntry {
        WindowEntry {
            id: id.into(),
            kind,
            cores: 0,
            independent: None,
            holder_pid: 1,
            holder_started_ms: 0,
            pgid: None,
            maintenance_reserves_core: false,
            members: Vec::new(),
            session: None,
            command: "x".into(),
            argv: Some(Vec::new()),
            since_ms: 0,
            granted_ms: None,
            lease_ms: None,
            borrowed_quiet: false,
            command_started_ms: None,
            waiting_for: None,
            quiet_wait: None,
            noise_wait: false,
            unavailable: false,
            yielded: 0,
            min_cpu_idle_percent: None,
            max_gpu_busy_percent: None,
            max_load_1m: None,
            narrow: false,
            resource_sized: false,
            movable: false,
            priority: 0,
            boost: None,
            memory_mib: 0,
            memory_exempt: false,
            scopes: Vec::new(),
            successor_of: None,
            hold_cores: false,
            profile: None,
            service: false,
        }
    }
}
