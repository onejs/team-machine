//! per-machine resource windows (docs/placement.md) granted from policy, so no agent asks a person for a build slot or a quiet measurement.
//!
//! `heavy` admits by requested cores (`heavy_windows = 0` disables it) and refuses while the machine is under its CPU floor or cannot fit the cores beside all consumers and reservations. a held heavy job idle for [`IDLE_HEAVY_LEND_MS`] lends its slot to heavy and quiet waiters, still subject to the CPU, disk and memory floors; idle streaks live in the gate state, sampled by every admission check. `quiet` is exclusive once granted, and a waiting quiet request drains later heavy work; later quiet requests wait behind queued heavy work, except one bounded quiet run may pass a queue whose earlier heavy requests lack memory. quiet holds end when the command exits or its max duration passes. on Macs with quiet simulator isolation, quiet also drains simulator claims and shuts down idle foreign claimed devices unless a window on this host owns the claim.
//!
//! one admission gate, not bare flock: grants and pending requests live in `windows/state.json` and every check-and-grant, release and cleanup runs under one short exclusive flock on `windows/admission.lock`. flock alone has no writer priority (a queued exclusive lock lets new shared locks through on macOS), so the pending quiet request is explicit state.
//!
//! a grant is live while its holder (pid and kernel start time) lives or any process remains in the command's process group: a holder killed outright leaves its command running, and that command still holds the slot. an authenticated phase release returns capacity early while the wrapper keeps supervising cleanup.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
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

pub fn argv_is_quiet_window(args: &str) -> bool {
    argv_window_kind(args) == Some("quiet")
}

/// the window kind a `tm window run <kind>` or `tm run --window <kind>` command takes; a flag `tm window run` grows must be listed here, or the holder loses its isolation and the measurement's descendants are stopped.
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndependentWindow {
    pub max_ms: u64,
    pub command_started_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct QuietBlocker {
    pub id: String,
    pub since_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowEntry {
    pub id: String,
    pub kind: WindowKind,
    #[serde(default)]
    pub cores: u32,
    /// policy-classified narrow probe; like a `narrow` grant it skips the governor-pause barrier and the heavy queue, but still obeys active quiet windows, queue order and resource fit.
    #[serde(default)]
    pub resource_sized: bool,
    /// the command's placement rule needs a logged-in macOS console.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_console: bool,
    /// policy-classified movable heavy work (`remote` or `portable`): must not consume a queued quiet request's noise-yield turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub movable: bool,
    /// caller-declared service provisioning: holds a queue place even without --wait, so under a held quiet window it waits in line. held services reserve cores and drain for quiet work, but consume no build slots.
    #[serde(default)]
    pub service: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub independent: Option<IndependentWindow>,
    pub holder_pid: u32,
    pub holder_started_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) maintenance_reserves_core: bool,
    /// a quiet window's workload by pid and kernel start identity; a process that detaches to pid 1 stays a member and is never governed as outside work. a heavy window lists only the descendants that detached, so its CPU sample can start from them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<(u32, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub command: String,
    /// `command` without folders, numbers and hashes, so runs of one job share a name ([`job_kind`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_kind: String,
    /// what runs of this [`WindowEntry::job_kind`] needed before; caps the memory booked, never raises it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_memory_mib: Option<u64>,
    /// the argument vector (`command` is its space-joined display form). `Some(empty)` for a label that is not a launched command (maintenance windows). [`read_state`] fills `None` from a whitespace split of `command`, so no consumer sees it.
    #[serde(default)]
    pub argv: Option<Vec<String>>,
    /// when the request arrived, for queue age; held age reads [`WindowEntry::granted_ms`] so queued time never counts as held time.
    pub since_ms: u64,
    /// when the grant was admitted; `None` for pending requests and legacy grants (age unknown, never invented).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub borrowed_quiet: bool,
    /// when the granted command's child started, stamped after spawn; `None` while waiting to spawn and for legacy grants (never invented from the grant time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_started_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) quiet_blocker: Option<QuietBlocker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_wait: Option<QuietWait>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub noise_wait: bool,
    /// since when nothing but the host's own noise holds this quiet request; starts again whenever another window is held or goes first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alone_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
    /// held back by the host's scripted quiet schedule (debounce / cooldown); does not block heavy work or trigger pre-grant backgrounding until cleared.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet_deferred: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub yielded: u32,
    /// caller timing thresholds for a quiet request: wait for at least this much CPU idle and at most this much GPU busy; `None` means the sample never gates the grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cpu_idle_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_gpu_busy_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_load_1m: Option<f64>,
    /// a heavy grant its caller declared narrow (a bounded probe): narrow grants share reported slots; cores still reserve.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub narrow: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_cores: bool,
    /// higher goes first; waiting adds `priority_aging_secs` steps so a low priority request is not starved.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boost: Option<i32>,
    /// memory (MiB) reserved while held; zero uses the default for full heavy work.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub memory_mib: u64,
    /// the profile opted out of the memory budget and pressure gate: work that compiles nothing reserves none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory_exempt: bool,
    /// `name` is exclusive; `name=group` shares only with the same group.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// the heavy ancestor grant this quiet request replaces on admission: converted under one gate lock, so isolation never has a gap another request can fill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_of: Option<String>,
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

pub(crate) const UNNICED_PRIORITY: i32 = 95;
pub(crate) const MAX_QUIET_BACKGROUND_HEAVY_MS: u64 = 120_000;

pub(crate) fn asked_priority(entry: &WindowEntry) -> i32 {
    entry.priority.max(entry.boost.unwrap_or(i32::MIN))
}

/// priority plus one step per aging period waited; zero disables aging.
pub(crate) fn effective_priority(entry: &WindowEntry, policy: &MachinePolicy, now_ms: u64) -> i64 {
    let base = i64::from(asked_priority(entry));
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

pub fn queued_ms(entry: &WindowEntry) -> Option<u64> {
    entry
        .granted_ms
        .map(|granted| granted.saturating_sub(entry.since_ms))
}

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
    /// capacity returned at a phase boundary; independent ownership still protects these commands until their wrapper finishes cleanup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub released: Vec<WindowEntry>,
    /// completed heavy runs still owe this core capacity; expires without a live holder, sleeper or stopped command.
    #[serde(default)]
    pub cpu_repayments: Vec<CpuRepayment>,
    #[serde(default)]
    pub grants: Vec<WindowEntry>,
    #[serde(default)]
    pub pending: Vec<WindowEntry>,
    /// last job-cpu census per held heavy grant, shared by every admission check so refused-at-once heavy and polling quiet read one idle history.
    #[serde(default)]
    pub idle_samples: std::collections::HashMap<String, IdleSample>,
    /// bounded mechanical history of recent completed quiet grants (newest last), passed as raw facts to the window policy script.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_quiet_runs: Vec<crate::window_policy::QuietRunRecord>,
}

/// excess CPU repays at the command's admitted core rate, counting only toward heavy core fit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpuRepayment {
    pub id: String,
    pub cores: u32,
    pub until_ms: u64,
}

#[derive(Debug, Clone)]
pub struct Measured {
    pub host: MeasuredHost,
    pub cores: u64,
    pub governor_paused_jobs: u32,
    pub recovery_idle_percent: f64,
    pub cpu_idle_percent: Option<f64>,
    pub gpu_busy_percent: Option<f64>,
    pub free_disk_gib: Option<f64>,
    pub home_free_disk_gib: Option<f64>,
    pub memory_pressure: Option<MemoryPressureLevel>,
    pub memory_available_bytes: Option<u64>,
    /// one-minute load average, judged only against the configured load cap.
    pub load_1m: Option<f64>,
    pub io_stalled_processes: Option<u32>,
    pub now_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MeasuredHost {
    pub console_aqua: Option<bool>,
    pub job_volume: Option<PathBuf>,
    pub home_volume: Option<PathBuf>,
    /// used share of the job volume, sampled only when it is not HOME's filesystem.
    pub external_used_percent: Option<f64>,
    pub(crate) admission: crate::window_policy::Decision,
}

pub const IDLE_HEAVY_LEND_MS: u64 = 0;

pub const IDLE_HEAVY_SAMPLE_MS: u64 = 0;

const HEAVY_CPU_AVERAGE_MS: u64 = 120_000;
const HEAVY_CPU_FRESH_MS: u64 = 30_000;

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

/// the last job-cpu census of one held heavy grant plus its idle streak (a vec because json maps need string keys).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IdleSample {
    pub at_ms: u64,
    pub cpu_cs: Vec<((u32, u64), u64)>,
    /// cumulative own and reaped children's CPU across the grant tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_cpu_cs: Option<u64>,
    /// none while the job works or before its second sample (one sample proves nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since_ms: Option<u64>,
    /// when the job began averaging under the light-job cores; lends its reservation to heavy requests only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    average: Option<HeavyCpuAverage>,
}

const MAX_RECENT_QUIET_RUNS: usize = 16;

impl WindowState {
    // admission lets unrelated work pass a request waiting for a scope.
    fn capacity_queue(&self) -> impl Iterator<Item = &WindowEntry> {
        self.pending
            .iter()
            .filter(|entry| scope_wait(self, entry, &[]).is_none())
    }

    pub(crate) fn heavy_queue(&self) -> impl Iterator<Item = &WindowEntry> {
        self.capacity_queue().filter(|entry| entry.heavy_barrier())
    }

    // a recording in debounce or cooldown has not stopped ordinary work yet,
    // but the queue is no longer idle enough to lend the host.
    pub(crate) fn quiet_requested(&self) -> bool {
        self.grants
            .iter()
            .chain(&self.pending)
            .any(|entry| entry.kind == WindowKind::Quiet && !entry.unavailable)
    }

    fn track_quiet_idle(&mut self, now_ms: u64) {
        if self.quiet_requested() {
            self.quiet_idle_since_ms = None;
        } else {
            self.quiet_idle_since_ms.get_or_insert(now_ms);
        }
    }

    pub(crate) fn record_quiet_run(&mut self, started_ms: u64, ended_ms: u64) {
        self.recent_quiet_runs
            .push(crate::window_policy::QuietRunRecord {
                started_ms,
                ended_ms: ended_ms.max(started_ms),
            });
        if self.recent_quiet_runs.len() > MAX_RECENT_QUIET_RUNS {
            let excess = self.recent_quiet_runs.len() - MAX_RECENT_QUIET_RUNS;
            self.recent_quiet_runs.drain(0..excess);
        }
    }

    pub(crate) fn quiet_lend_max_ms(&self, policy: &MachinePolicy, now_ms: u64) -> Option<u64> {
        let lending = policy.quiet_lending?;
        (!self.quiet_requested()
            && now_ms.saturating_sub(self.quiet_idle_since_ms?) >= lending.idle_ms.get())
        .then_some(lending.max_ms.get())
    }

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

    /// fold one census into the idle streaks, dropping grants no longer held. a job using under [`crate::process_hygiene::IDLE_BURN_WORK_CORES`] since the last sample extends its streak; real work resets it.
    pub fn record_idle_samples(
        &mut self,
        totals: &std::collections::HashMap<String, crate::process_hygiene::WindowCpuSample>,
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
                        cpu_cs: after.live.iter().map(|(key, cpu)| (*key, *cpu)).collect(),
                        tree_cpu_cs: after.tree_cpu_cs,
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
                    let live_cores = crate::process_hygiene::descendant_cores_between(
                        &before,
                        &after.live,
                        since,
                        now_ms,
                    );
                    let tree_cores = match (previous.tree_cpu_cs, after.tree_cpu_cs) {
                        (Some(prev_tree), Some(curr_tree)) => {
                            let elapsed_cs = elapsed_ms / 10;
                            if elapsed_cs > 0 {
                                curr_tree.saturating_sub(prev_tree) as f64 / elapsed_cs as f64
                            } else {
                                0.0
                            }
                        }
                        _ => 0.0,
                    };
                    let cores = live_cores.max(tree_cores);
                    let fresh_ms = sample_ms.saturating_mul(2).max(HEAVY_CPU_FRESH_MS);
                    previous.average = (!grant.hold_cores
                        && grant.command_started_ms.is_some_and(|at| at <= since)
                        && !before.is_empty()
                        && !after.live.is_empty()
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
                    previous.cpu_cs = after.live.iter().map(|(key, cpu)| (*key, *cpu)).collect();
                    previous.tree_cpu_cs = after.tree_cpu_cs;
                    if cores >= crate::process_hygiene::IDLE_BURN_WORK_CORES {
                        previous.idle_since_ms = None;
                    } else {
                        previous.idle_since_ms.get_or_insert(since);
                    }
                    if light_cores > 0.0 && cores < light_cores {
                        previous.light_since_ms.get_or_insert(since);
                    } else {
                        previous.light_since_ms = None;
                    }
                }
            }
        }
    }

    /// heavy grants freshly proven idle for the whole lend period (`windows.idle_heavy_lend_ms`). a streak lends only on the check that just sampled it, so a decision never rests on another check's stale streak.
    pub fn lent_grants(&self, now_ms: u64, lend_ms: u64) -> std::collections::HashSet<String> {
        self.lent(now_ms, lend_ms, None)
    }

    /// grants whose reservation a heavy request may sit beside: those [`Self::lent_grants`] lends plus jobs under the light-job cores for the lend period. the sample may be up to `fresh_ms` old; measured CPU still gates heavy admission, dropping only promised cores.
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
    pub(crate) fn record_quiet_blocker(&mut self, id: Option<String>, now_ms: u64) {
        if self.quiet_blocker.as_ref().map(|b| &b.id) != id.as_ref() {
            self.quiet_blocker = id.map(|id| QuietBlocker {
                id,
                since_ms: now_ms,
            });
        }
    }

    pub(crate) fn command_preview(&self) -> String {
        let prefix: String = self.command.chars().take(121).collect();
        let (preview, _) = crate::mailbox::truncate_preview(&prefix, 120);
        preview.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn heavy_barrier(&self) -> bool {
        self.kind == WindowKind::Heavy && !self.unavailable && !light_heavy(self)
    }

    fn quiet_barrier(&self) -> bool {
        self.kind == WindowKind::Quiet && !self.unavailable && !self.quiet_deferred
    }

    /// a quiet window longer than the ordinary limit, whose samples any upkeep beside it would spoil.
    pub(crate) fn needs_isolation(&self) -> bool {
        self.kind == WindowKind::Quiet
            && self
                .lease_ms
                .is_some_and(|lease| lease > ORDINARY_QUIET_MAX_MS)
    }

    fn queued_quiet(&self, policy: &MachinePolicy, now_ms: u64) -> bool {
        self.quiet_barrier() && quiet_wait_remaining_ms(self, policy, now_ms) != Some(0)
    }
}

/// one job-cpu census for every held heavy grant; a failed scan samples nothing, which lends nothing.
pub fn sample_heavy_jobs(
    state: &WindowState,
    now_ms: u64,
    sample_ms: u64,
) -> std::collections::HashMap<String, crate::process_hygiene::WindowCpuSample> {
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
    let sample = crate::process_hygiene::window_cpu_sampler(&rows);
    due.map(|grant| {
        (
            grant.id.clone(),
            sample(grant.holder_pid, grant.pgid, &grant.members),
        )
    })
    .collect()
}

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
        recent_quiet_runs: state.recent_quiet_runs.clone(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Grant,
    Wait(String),
    Refuse(String),
    Unavailable(String),
}

/// heavy grants that count toward slots, cores and quiet drains.
fn counted_heavy(grants: &[WindowEntry]) -> impl Iterator<Item = &WindowEntry> {
    grants
        .iter()
        .filter(|grant| grant.kind == WindowKind::Heavy)
}

pub(crate) fn heavy_admission_counts(
    state: &WindowState,
    live_agents: u32,
) -> crate::machine::HeavyAdmissionCounts {
    let held_jobs = counted_heavy(&state.grants)
        .filter(|grant| {
            !grant.service && !light_heavy(grant) && !grant.id.starts_with("maintenance-")
        })
        .count();
    crate::machine::HeavyAdmissionCounts {
        live_agents,
        held_jobs: u32::try_from(held_jobs).unwrap_or(u32::MAX),
    }
}

pub(crate) fn light_heavy(entry: &WindowEntry) -> bool {
    entry.kind == WindowKind::Heavy && (entry.narrow || entry.resource_sized)
}

pub(crate) fn heavy_limit_blocker(
    policy: &MachinePolicy,
    counts: Option<crate::machine::HeavyAdmissionCounts>,
    light: bool,
    service: bool,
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
    (!service && counts.held_jobs >= limits.max_jobs).then(|| {
        format!(
            "{} heavy jobs held, at the {}-job limit",
            counts.held_jobs, limits.max_jobs
        )
    })
}

fn reserved_heavy_cores(
    state: &WindowState,
    now_ms: u64,
    settings: &crate::config_engine::WindowsSettings,
    cpu_idle_percent: Option<f64>,
) -> u32 {
    let lent = state.lent_to_heavy(
        now_ms,
        settings.idle_heavy_lend_ms,
        settings.idle_heavy_sample_ms.saturating_mul(2),
    );
    let counted = || counted_heavy(&state.grants).filter(|grant| !lent.contains(&grant.id));
    // mirror chargedHeavyCores in rules/window.ts for placement.
    let idle = cpu_idle_percent.unwrap_or_default();
    counted()
        // in-process maintenance joins the gate for quiet ordering; its cpu is the daemon's, which measured idle still gates, so counting it would refuse the promotion that replaces it.
        .filter(|grant| !(grant.id.starts_with("maintenance-") && grant.pgid.is_none()))
        .map(|grant| {
            let Some(avg) = measured_heavy_cores(state, grant, now_ms) else {
                return grant.cores;
            };
            let booked = f64::from(grant.cores);
            if avg <= booked / 4.0 {
                grant.cores.div_ceil(4)
            } else if idle >= 20.0 && avg <= booked / 2.0 {
                avg.ceil() as u32
            } else if idle > 30.0 {
                grant
                    .cores
                    .min(avg.ceil().max((2.0 * avg - booked / 2.0).floor()) as u32)
            } else {
                grant.cores
            }
        })
        .chain(
            state
                .cpu_repayments
                .iter()
                .filter(|debt| debt.until_ms > now_ms)
                // a finishing job records its debt under its grant's id before the grant is removed; the live grant already reserves those cores.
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

/// a wide grant takes a slot, `per_slot` narrow grants share one; services use the core budget instead.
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

fn quiet_noise_hold_lapsed(
    alone_since_ms: Option<u64>,
    policy: &MachinePolicy,
    now_ms: u64,
) -> bool {
    policy.quiet_noise_hold_secs > 0
        && alone_since_ms.is_some_and(|since| {
            now_ms.saturating_sub(since) >= policy.quiet_noise_hold_secs.saturating_mul(1000)
        })
}

pub(crate) fn quiet_noise_wait(
    alone_since_ms: Option<u64>,
    policy: &MachinePolicy,
    now_ms: u64,
    reason: String,
) -> Decision {
    if quiet_noise_hold_lapsed(alone_since_ms, policy, now_ms) {
        Decision::Refuse(format!(
            "host did not get quiet within {}s ({reason}). Retry on a quieter host",
            policy.quiet_noise_hold_secs
        ))
    } else {
        Decision::Wait(reason)
    }
}

fn quiet_yields_to_heavy(
    state: &WindowState,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> bool {
    quiet.noise_wait
        && !quiet_noise_hold_lapsed(quiet.alone_since_ms, policy, now_ms)
        && quiet.yielded < MAX_QUIET_YIELDS
        && !counted_heavy(&state.grants).any(|grant| {
            quiet.successor_of.as_deref() != Some(&grant.id)
                && grant.granted_ms.is_none_or(|at| at >= quiet.since_ms)
        })
}

pub(crate) fn quiet_background_heavy_cap_ms(policy: &MachinePolicy) -> Option<u64> {
    if !policy.quiet_background_jobs {
        return None;
    }
    let cfg = policy.quiet_background_heavy?;
    Some(cfg.max_ms.get().min(MAX_QUIET_BACKGROUND_HEAVY_MS))
}

pub(crate) fn quiet_may_yield_heavy(quiet: &WindowEntry, policy: &MachinePolicy) -> bool {
    quiet.quiet_barrier() && quiet_requests_background_heavy(quiet, policy)
}

// scheduling decides whether to defer this request, so it cannot use the previous deferral.
pub(crate) fn quiet_requests_background_heavy(quiet: &WindowEntry, policy: &MachinePolicy) -> bool {
    let Some(cap_ms) = quiet_background_heavy_cap_ms(policy) else {
        return false;
    };
    let min_priority = policy
        .quiet_background_heavy
        .map_or(1, |cfg| cfg.min_priority);
    quiet
        .lease_ms
        .is_some_and(|lease| lease > 0 && lease <= cap_ms)
        && asked_priority(quiet) >= min_priority
}

/// structural eligibility for a held heavy grant to yield via efficiency-core
/// priority during a short bounded quiet walk. preserves release/CI priority,
/// services, maintenance, lending, independent producers, scoped/console/capture
/// work, hold-cores grants and unowned (`session: None`) jobs.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn grant_eligible_to_yield_structurally(grant: &WindowEntry) -> bool {
    grant.kind == WindowKind::Heavy
        && asked_priority(grant) < UNNICED_PRIORITY
        && !grant.service
        && !grant.id.starts_with("maintenance-")
        && !grant.borrowed_quiet
        && grant.independent.is_none()
        && grant.scopes.is_empty()
        && !grant.requires_console
        && !grant.hold_cores
        && grant.session.is_some()
}

pub(crate) fn grant_yields_to_quiet(grant: &WindowEntry) -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::governor::quiet_priority::grant_yields_to_quiet(grant)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = grant;
        false
    }
}

pub(crate) fn grant_drains_before_quiet(
    grant: &WindowEntry,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
) -> bool {
    grant_drains_before_quiet_with(grant, quiet, policy, grant_yields_to_quiet)
}

fn grant_drains_before_quiet_with(
    grant: &WindowEntry,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    grant_yields: impl Fn(&WindowEntry) -> bool,
) -> bool {
    quiet.successor_of.as_deref() != Some(&grant.id)
        && drains_before_quiet(grant, policy)
        && !(quiet_may_yield_heavy(quiet, policy) && grant_yields(grant))
}

pub(crate) fn quiet_is_draining(
    state: &WindowState,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
) -> bool {
    quiet_is_draining_with(state, quiet, policy, grant_yields_to_quiet)
}

pub(crate) fn quiet_is_draining_with(
    state: &WindowState,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    grant_yields: impl Fn(&WindowEntry) -> bool,
) -> bool {
    counted_heavy(&state.grants)
        .any(|grant| grant_drains_before_quiet_with(grant, quiet, policy, &grant_yields))
}

fn drains_before_quiet(grant: &WindowEntry, policy: &MachinePolicy) -> bool {
    !(policy.quiet_admits_narrow && (grant.narrow || grant.resource_sized))
}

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

/// the lease ordinary quiet windows stay within; only a longer profile goes past it.
const ORDINARY_QUIET_MAX_MS: u64 = 600_000;

/// a quiet window that needs isolation is held, or is the next to start.
fn isolated_quiet_next(state: &WindowState, policy: &MachinePolicy, now_ms: u64) -> bool {
    state.grants.iter().any(WindowEntry::needs_isolation)
        || quiet_head(state.pending.iter(), policy, now_ms, None)
            .is_some_and(|head| head.needs_isolation() && !quiet_is_draining(state, head, policy))
}

/// maintenance has its own capacity admission but must join the gate so an active quiet measurement blocks it.
pub(crate) struct BackgroundWindow(WindowEntry, BackgroundMode);

#[derive(Clone, Copy)]
enum BackgroundMode {
    Scheduled,
    Light,
    InProcess,
    QuietIdleInProcess,
    Child { parallel: bool, disk_pressure: bool },
}

pub(crate) const BACKGROUND_CHILD_CORES: usize = 2;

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

fn quiet_starting(state: &WindowState, policy: &MachinePolicy, now: u64) -> bool {
    state.pending.iter().any(|entry| {
        entry.queued_quiet(policy, now)
            && (entry.noise_wait || !quiet_is_draining(state, entry, policy))
    })
}

fn background_denial(
    state: &WindowState,
    policy: &MachinePolicy,
    now: u64,
    me: &WindowEntry,
    mode: BackgroundMode,
) -> Option<BackgroundDenial> {
    let capped = !matches!(mode, BackgroundMode::Light | BackgroundMode::Scheduled);
    // a measuring host starts schedules at background priority, which its short measurements tolerate.
    if matches!(mode, BackgroundMode::Scheduled) && policy.measures_only() {
        if isolated_quiet_next(state, policy, now) {
            return Some(BackgroundDenial::Quiet);
        }
        return crate::daemon_restart::launches_closed().then_some(BackgroundDenial::Busy);
    }
    // scheduled hooks and cleanup children apply their own quiet gate; let them
    // through while quiet waiters are only draining behind a held heavy job,
    // while keeping full exclusion during held quiet grants and active sampling.
    // long non-interruptible in-process syncs also defer for queued quiet breaks
    // so they cannot overrun into the next walk.
    let blocked_by_pending_quiet = match mode {
        BackgroundMode::Scheduled | BackgroundMode::Child { .. } => {
            quiet_starting(state, policy, now)
        }
        BackgroundMode::QuietIdleInProcess => state.quiet_requested(),
        BackgroundMode::InProcess | BackgroundMode::Light => state
            .pending
            .iter()
            .any(|entry| entry.queued_quiet(policy, now)),
    };
    // interruptible drains can use a batch break even when queued recordings preclude loans.
    let drain_gap = matches!(
        mode,
        BackgroundMode::Child {
            disk_pressure: true,
            ..
        }
    ) && state.quiet_requested()
        && !state.has_quiet();
    if heavy_quiet_wait(state, now).is_some()
        || blocked_by_pending_quiet
        || (capped
            && policy.quiet_lending.is_some()
            && !drain_gap
            && state.quiet_lend_max_ms(policy, now).is_none())
    {
        return Some(BackgroundDenial::Quiet);
    }
    if crate::daemon_restart::launches_closed() {
        return Some(BackgroundDenial::Busy);
    }
    if capped {
        let same_command_limit = if matches!(mode, BackgroundMode::Child { parallel: true, .. }) {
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

    pub(crate) fn try_acquire_quiet_idle(command: &str) -> Result<Option<Self>> {
        Ok(
            match Self::acquire_outcome(command, BackgroundMode::QuietIdleInProcess)? {
                BackgroundAcquire::Granted(window) => Some(*window),
                BackgroundAcquire::Denied(_) => None,
            },
        )
    }

    pub(crate) fn try_acquire_child(
        command: &str,
        parallel: bool,
        disk_pressure: bool,
    ) -> Result<BackgroundAcquire> {
        Self::acquire_outcome(
            command,
            BackgroundMode::Child {
                parallel,
                disk_pressure,
            },
        )
    }

    pub(crate) fn try_acquire_scheduled(command: &str) -> Result<Option<Self>> {
        Ok(
            match Self::acquire_outcome(command, BackgroundMode::Scheduled)? {
                BackgroundAcquire::Granted(window) => Some(*window),
                BackgroundAcquire::Denied(_) => None,
            },
        )
    }

    pub(crate) fn try_acquire_light(command: &str) -> Result<BackgroundAcquire> {
        Self::acquire_outcome(command, BackgroundMode::Light)
    }

    /// released once its command spawns: orders the launch after quiet work but bounds nothing after, so the maintenance cap does not apply.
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
            requires_console: false,
            movable: false,
            priority: 0,
            boost: None,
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
            job_kind: String::new(),
            expected_memory_mib: None,
            argv: Some(Vec::new()),
            since_ms: now,
            granted_ms: Some(now),
            lease_ms: None,
            borrowed_quiet: false,
            command_started_ms: Some(now),
            waiting_for: None,
            quiet_blocker: None,
            quiet_wait: None,
            noise_wait: false,
            alone_since_ms: None,
            unavailable: false,
            quiet_deferred: false,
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

    /// spawn `command` enrolled in its own process group tracked in this grant, so the grant outlives its holder while the group lives. the shell waits for enrollment before exec, so a holder death before tracking stops only the waiting shell; on track failure it is killed before exec. unlike `output_within` this never aborts on quiet or timeout, for work quiet must drain rather than kill.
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
            unsafe { libc::kill(-(pgid as i32), libc::SIGKILL) };
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    }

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

    pub(crate) fn output_within(
        &self,
        command: std::process::Command,
        prepare: impl FnOnce(&mut std::process::Command),
        timeout: Option<Duration>,
    ) -> std::io::Result<std::process::Output> {
        use std::io::Seek;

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
                if state.has_quiet() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "maintenance deferred for a quiet window",
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })();
        if status.is_err() {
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

#[derive(Debug, Clone)]
pub(crate) struct HeavyAdmitOutcome {
    pub decision: Decision,
    pub waits_on_cpu_idle: bool,
    pub beside_idle: bool,
    pub draining_whole_host_head: Option<String>,
    pub quiet_blocker: Option<String>,
}

impl HeavyAdmitOutcome {
    pub(crate) fn blocked(decision: Decision) -> Self {
        Self {
            decision,
            waits_on_cpu_idle: false,
            beside_idle: false,
            draining_whole_host_head: None,
            quiet_blocker: None,
        }
    }
}

fn admit_heavy_entry(
    entry: &WindowEntry,
    quiet_yields_heavy: bool,
) -> crate::window_policy::AdmitHeavyEntry<'_> {
    crate::window_policy::AdmitHeavyEntry {
        id: &entry.id,
        kind: entry.kind,
        cores: entry.cores,
        narrow: entry.narrow,
        resource_sized: entry.resource_sized,
        requires_console: entry.requires_console,
        movable: entry.movable,
        service: entry.service,
        holder_pid: entry.holder_pid,
        pgid: entry.pgid,
        session: entry.session.as_deref(),
        command: &entry.command,
        since_ms: entry.since_ms,
        granted_ms: entry.granted_ms,
        quiet_wait: entry.quiet_wait,
        noise_wait: entry.noise_wait,
        alone_since_ms: entry.alone_since_ms,
        unavailable: entry.unavailable,
        quiet_deferred: entry.quiet_deferred,
        yielded: entry.yielded,
        priority: entry.priority,
        boost: entry.boost,
        memory_mib: entry.memory_mib,
        expected_memory_mib: entry.expected_memory_mib,
        memory_exempt: entry.memory_exempt,
        scopes: &entry.scopes,
        successor_of: entry.successor_of.as_deref(),
        hold_cores: entry.hold_cores,
        quiet_yields_heavy,
    }
}

fn admission_queue<'a>(
    state: &'a WindowState,
    policy: &MachinePolicy,
) -> crate::window_policy::AdmitHeavyQueue<'a> {
    crate::window_policy::AdmitHeavyQueue {
        grants: state
            .grants
            .iter()
            .map(|entry| admit_heavy_entry(entry, false))
            .collect(),
        pending: state
            .pending
            .iter()
            .map(|entry| {
                let yields = quiet_may_yield_heavy(entry, policy)
                    && !quiet_is_draining(state, entry, policy);
                admit_heavy_entry(entry, yields)
            })
            .collect(),
        idle_samples: state
            .idle_samples
            .iter()
            .map(|(id, sample)| {
                (
                    id.as_str(),
                    crate::window_policy::AdmitHeavyIdleSample {
                        at_ms: sample.at_ms,
                        idle_since_ms: sample.idle_since_ms,
                        light_since_ms: sample.light_since_ms,
                        average: sample.average.map(|avg| {
                            crate::window_policy::AdmitHeavyIdleAverage {
                                cores: avg.cores,
                                observed_ms: avg.observed_ms,
                                fresh_until_ms: avg.fresh_until_ms,
                            }
                        }),
                    },
                )
            })
            .collect(),
        cpu_repayments: &state.cpu_repayments,
    }
}

pub(crate) fn admission_policy(
    policy: &MachinePolicy,
    idle_heavy_lend_ms: u64,
    idle_heavy_sample_ms: u64,
    live_agents: Option<u32>,
) -> crate::window_policy::AdmitHeavyPolicy {
    crate::window_policy::AdmitHeavyPolicy {
        heavy_windows: policy.heavy_windows,
        heavy_memory_mib: policy.heavy_memory_mib,
        heavy_unsized_memory_mib_per_core: policy.heavy_unsized_memory_mib_per_core,
        minimum_available_memory_mib: policy.minimum_available_memory_mib,
        minimum_free_disk_gib: policy.heavy_start_free_disk_gib(),
        minimum_home_free_disk_gib: policy.minimum_home_free_disk_gib,
        maximum_external_disk_used_percent: policy.maximum_external_disk_used_percent,
        whole_host_idle_percent: policy.whole_host_idle_percent,
        priority_aging_secs: policy.priority_aging_secs,
        priority_aging_step: policy.priority_aging_step,
        priority_aging_ceiling: policy.priority_aging_ceiling,
        heavy_backfill_secs: policy.heavy_backfill_secs,
        quiet_admits_narrow: policy.quiet_admits_narrow,
        quiet_exclusive_drain_secs: policy.quiet_exclusive_drain_secs,
        quiet_noise_hold_secs: policy.quiet_noise_hold_secs,
        idle_heavy_lend_ms,
        idle_heavy_sample_ms,
        heavy_limits: policy.heavy_limits,
        live_agents,
    }
}

pub(crate) fn decide_heavy_full(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
    idle_heavy_lend_ms: u64,
    idle_heavy_sample_ms: u64,
    live_agents: Option<u32>,
) -> Result<HeavyAdmitOutcome> {
    if crate::daemon_restart::launches_closed() {
        return Ok(HeavyAdmitOutcome::blocked(Decision::Wait(
            "waiting for daemon restart".into(),
        )));
    }
    let rule_state = crate::window_policy::AdmitHeavyState {
        queue: admission_queue(state, policy),
        measured: crate::window_policy::AdmitHeavyMeasured {
            now_ms: measured.now_ms,
            cores: measured.cores,
            governor_paused_jobs: measured.governor_paused_jobs,
            recovery_idle_percent: measured.recovery_idle_percent,
            cpu_idle_percent: measured.cpu_idle_percent,
            free_disk_gib: measured.free_disk_gib,
            free_disk_volume: measured
                .host
                .job_volume
                .as_ref()
                .map(|path| path.display().to_string()),
            home_free_disk_gib: measured.home_free_disk_gib,
            home_free_disk_volume: measured
                .host
                .home_volume
                .as_ref()
                .map(|path| path.display().to_string()),
            external_disk_used_percent: measured.host.external_used_percent,
            memory_pressure: measured.memory_pressure,
            memory_available_bytes: measured.memory_available_bytes,
            console_aqua: measured.host.console_aqua,
            host_admission: measured.host.admission.host_admission(),
        },
        policy: admission_policy(
            policy,
            idle_heavy_lend_ms,
            idle_heavy_sample_ms,
            live_agents,
        ),
    };
    let verdict = crate::window_policy::admit_heavy(&rule_state, admit_heavy_entry(me, false))?;
    let decision = match verdict.decision {
        crate::window_policy::AdmitHeavyVerdict::Allow => Decision::Grant,
        crate::window_policy::AdmitHeavyVerdict::Wait => Decision::Wait(verdict.reason),
        crate::window_policy::AdmitHeavyVerdict::Refuse => Decision::Refuse(verdict.reason),
        crate::window_policy::AdmitHeavyVerdict::Unavailable => {
            Decision::Unavailable(verdict.reason)
        }
    };
    Ok(HeavyAdmitOutcome {
        decision,
        waits_on_cpu_idle: verdict.waits_on_cpu_idle,
        beside_idle: !verdict.lend_from.is_empty(),
        draining_whole_host_head: verdict.draining_whole_host_head,
        quiet_blocker: verdict.quiet_blocker,
    })
}

pub fn decide(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> Decision {
    if crate::daemon_restart::launches_closed() {
        return Decision::Wait("waiting for daemon restart".into());
    }
    if me.kind == WindowKind::Heavy {
        return match decide_heavy_full(state, me, policy, measured, 0, 0, None) {
            Ok(outcome) => outcome.decision,
            Err(error) => Decision::Wait(format!("heavy window policy unavailable: {error:#}")),
        };
    }
    decide_quiet(state, me, policy, measured)
}

fn decide_quiet(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
) -> Decision {
    if let Some(budget) = policy.heavy_memory_mib {
        let requested = memory_reservation(me, budget, policy);
        if requested > budget {
            return Decision::Refuse(format!(
                "{requested} MiB requested, over the machine's {budget} MiB reservation budget"
            ));
        }
    }
    if let Some(reason) =
        crate::placement::console_aqua_refusal(me.requires_console, measured.host.console_aqua)
    {
        return Decision::Unavailable(reason);
    }
    let reading = crate::admission::Reading {
        cpu_idle_percent: measured.cpu_idle_percent,
        free_disk_gib: measured.free_disk_gib,
        free_disk_volume: measured.host.job_volume.as_deref(),
        home_free_disk_gib: measured.home_free_disk_gib,
        home_free_disk_volume: measured.host.home_volume.as_deref(),
        external_disk_used_percent: measured.host.external_used_percent,
        memory_available_bytes: measured.memory_available_bytes,
        memory_pressure: if me.memory_exempt {
            Some(MemoryPressureLevel::Normal)
        } else {
            measured.memory_pressure
        },
    };
    let floors = crate::admission::Floors {
        idle_percent: 0.0,
        available_memory_mib: available_memory_floor(me, policy),
        ..crate::placement::machine_floors(policy, "heavy-work")
    };
    if let Some(reason) = crate::admission::disk_blocker(reading, floors) {
        return Decision::Unavailable(reason);
    }
    if let Some(reason) = measured.host.admission.quiet_refusal() {
        return Decision::Refuse(reason.to_owned());
    }
    if let Some(reason) = measured.host.admission.quiet_wait() {
        return Decision::Wait(reason.to_owned());
    }
    if let Some(wait) = quiet_queue_wait(state, me, policy, measured) {
        return wait;
    }
    // caller timing thresholds gate the grant without holding it: the request keeps its queue position, and a missing sample never satisfies a threshold.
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
    if let Some(reason) = admission_scope_wait(state, me, policy, measured) {
        return Decision::Wait(reason);
    }
    if let Some(reason) = memory_wait(state, me, policy) {
        return Decision::Wait(reason);
    }
    match crate::admission::blocker(reading, floors) {
        Some(reason) => Decision::Wait(reason),
        None => Decision::Grant,
    }
}

/// the quiet request admitted next: highest asked priority, oldest on a tie. a later request never passes an earlier one across queued heavy work it must itself wait for, since that work waits on the earlier one.
fn quiet_head<'a>(
    queue: impl Iterator<Item = &'a WindowEntry>,
    policy: &MachinePolicy,
    now_ms: u64,
    me: Option<&str>,
) -> Option<&'a WindowEntry> {
    let mut head: Option<&WindowEntry> = None;
    for entry in queue {
        if Some(entry.id.as_str()) == me || entry.queued_quiet(policy, now_ms) {
            if head.is_none_or(|head| asked_priority(entry) > asked_priority(head)) {
                head = Some(entry);
            }
        } else if head.is_some()
            && entry.kind == WindowKind::Heavy
            && (entry.heavy_barrier() || !entry.scopes.is_empty())
        {
            break;
        }
    }
    head
}

/// the quiet request `me` waits behind, if it is not next itself.
fn quiet_ahead<'a>(
    state: &'a WindowState,
    me: &'a WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> Option<&'a WindowEntry> {
    let queued = state.pending.iter().any(|entry| entry.id == me.id);
    let queue = state.pending.iter().chain((!queued).then_some(me));
    quiet_head(queue, policy, now_ms, Some(&me.id))
        .filter(|head| head.id != me.id && !simulator_claim_outranks(policy, me, head))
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
    let mut earlier = state.pending.iter().take_while(|entry| entry.id != me.id);
    if passed.is_none()
        && let Some(entry) = quiet_ahead(state, me, policy, measured.now_ms)
    {
        return Some(Decision::Wait(earlier_quiet_reason(
            state,
            entry,
            policy,
            measured.now_ms,
        )));
    }
    if let Some(entry) = earlier.find(|entry| {
        entry.heavy_barrier()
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
            .filter(|grant| grant_drains_before_quiet(grant, me, policy));
        return Some(Decision::Wait(format!(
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
    quiet_backfill_head_with(state, me, policy, measured, grant_yields_to_quiet)
}

fn quiet_backfill_head_with<'a>(
    state: &'a WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    measured: &Measured,
    grant_yields: impl Fn(&WindowEntry) -> bool,
) -> Option<&'a str> {
    if me.kind != WindowKind::Quiet || me.successor_of.is_some() || me.lease_ms.unwrap_or(0) == 0 {
        return None;
    }
    let earlier_heavy: Vec<_> = state
        .pending
        .iter()
        .take_while(|entry| entry.id != me.id)
        .filter(|entry| entry.heavy_barrier())
        .collect();
    let head = *earlier_heavy.first()?;
    if state.quiet_backfilled_head.as_deref() == Some(&head.id) {
        return None;
    }
    if let Some(available) = measured.memory_available_bytes {
        let lacks_memory = |entry: &&WindowEntry| {
            available < available_memory_floor(entry, policy).saturating_mul(1024 * 1024)
        };
        if earlier_heavy.iter().all(lacks_memory) {
            return Some(head.id.as_str());
        }
    }
    // allow at most one bounded short quiet walk to pass blocked non-release heavy
    // waiters when currently held heavy grants can yield to efficiency cores.
    if quiet_may_yield_heavy(me, policy)
        && counted_heavy(&state.grants).next().is_some()
        && !quiet_is_draining_with(state, me, policy, grant_yields)
        && earlier_heavy
            .iter()
            .all(|entry| asked_priority(entry) < UNNICED_PRIORITY && entry.waiting_for.is_some())
    {
        return Some(head.id.as_str());
    }
    None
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
        let earlier = state.pending.iter().take_while(|entry| entry.id != me.id);
        quiet_head(earlier, policy, now_ms, None)
            .filter(|entry| !(light_heavy(me) && entry.noise_wait))
            .map(|entry| earlier_quiet_reason(state, entry, policy, now_ms))
    })
}

/// or `None` when `me` is no successor or its ancestor grant is gone. the ancestor stays held until the successor is admitted, so a conflicting waiter cannot use capacity it is returning.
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

fn scope_parts(scope: &str) -> (&str, Option<&str>) {
    match scope.split_once('=') {
        Some((name, group)) => (name, Some(group)),
        None => (scope, None),
    }
}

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

pub(crate) fn scope_covers(held: &str, requested: &str) -> bool {
    let (held_name, held_group) = scope_parts(held);
    let (name, group) = scope_parts(requested);
    held_name == name && (held_group.is_none() || held_group == group)
}

/// a conflicting scope held by another grant, or claimed by an earlier request, keeps `me` waiting; compatible holders share but cannot pass a queued opposite group. a successor's own ancestor is no rival.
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
        .filter(|p| !p.unavailable && !p.quiet_deferred)
        .filter(|p| !passed.contains(&p.id.as_str()))
        // quiet requests are exclusive, so quiet_head alone orders them.
        .filter(|p| !(me.kind == WindowKind::Quiet && p.kind == WindowKind::Quiet))
        .filter(|p| !(light_heavy(me) && p.kind == WindowKind::Quiet && p.noise_wait))
        .find_map(|p| shared(p).map(|scope| (scope, p)))
        .map(|(scope, p)| {
            format!(
                "scope {scope} is claimed by an earlier request ({})",
                holder_label(p)
            )
        })
}

/// the name runs of one job share, whatever their folders, versions and commits.
pub(crate) fn job_kind(command: &str) -> String {
    static FOLDERS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"[^\s'"=;]*/"#).expect("folder pattern"));
    static NUMBERS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\b[0-9a-f]{7,}\b|[0-9]+").expect("number pattern"));
    let named = FOLDERS.replace_all(command, "");
    let kind = NUMBERS.replace_all(&named, "#");
    let kind = kind.split_whitespace().collect::<Vec<_>>().join(" ");
    kind.chars().take(300).collect()
}

/// the memory configured scripts expect of a job kind, from `state/window-memory.json` (`{kind: MiB}`); without an entry the job books what it asks.
pub(crate) fn expected_memory_mib(kind: &str) -> Option<u64> {
    let bytes = fs::read(
        crate::paths::state_dir()
            .ok()?
            .join("state/window-memory.json"),
    )
    .ok()?;
    serde_json::from_slice::<std::collections::HashMap<String, u64>>(&bytes)
        .ok()?
        .remove(kind)
}

pub(crate) fn memory_reservation(entry: &WindowEntry, budget: u64, policy: &MachinePolicy) -> u64 {
    if entry.memory_exempt {
        return 0;
    }
    let asked = if entry.kind == WindowKind::Heavy && !light_heavy(entry) && entry.memory_mib == 0 {
        policy
            .heavy_unsized_memory_mib_per_core
            .map_or(budget, |per_core| {
                per_core
                    .saturating_mul(u64::from(entry.cores.max(1)))
                    .min(budget)
            })
    } else {
        entry.memory_mib
    };
    entry
        .expected_memory_mib
        .map_or(asked, |expected| expected.min(asked))
}

/// without a per-core default an unsized heavy request takes the whole memory budget, so any memory a non-service grant holds makes it wait; placement reads this to pass over a builder whose idle cores it could not use.
pub fn heavy_memory_full(state: &WindowState, policy: &MachinePolicy) -> bool {
    policy.heavy_unsized_memory_mib_per_core.is_none()
        && policy.heavy_memory_mib.is_some_and(|budget| {
            state
                .grants
                .iter()
                .filter(|grant| !grant.service)
                .any(|grant| memory_reservation(grant, budget, policy) > 0)
        })
}

/// what placement can still promise of the heavy memory budget, counting queued requests as it does for cores.
pub fn heavy_free_memory_mib(state: &WindowState, policy: &MachinePolicy) -> Option<u64> {
    let budget = policy.heavy_memory_mib?;
    let reserved = state
        .grants
        .iter()
        .chain(state.capacity_queue().filter(|entry| !entry.unavailable))
        .map(|entry| memory_reservation(entry, budget, policy))
        .fold(0u64, u64::saturating_add);
    Some(budget.saturating_sub(reserved))
}

fn available_memory_floor(me: &WindowEntry, policy: &MachinePolicy) -> u64 {
    if me.memory_exempt || policy.minimum_available_memory_mib == 0 {
        return 0;
    }
    policy
        .minimum_available_memory_mib
        .saturating_add(if me.successor_of.is_none() {
            me.expected_memory_mib
                .map_or(me.memory_mib, |expected| expected.min(me.memory_mib))
        } else {
            0
        })
}

fn memory_wait(state: &WindowState, me: &WindowEntry, policy: &MachinePolicy) -> Option<String> {
    let budget = policy.heavy_memory_mib?;
    let reservation = |entry: &WindowEntry| memory_reservation(entry, budget, policy);
    let requested = reservation(me);
    if requested == 0 {
        return None;
    }
    let exclusive = me.kind == WindowKind::Heavy
        && me.memory_mib == 0
        && me.expected_memory_mib.is_none()
        && policy.heavy_unsized_memory_mib_per_core.is_none();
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

/// zero leaves the admission deadline unconfigured. how much longer a pending quiet request keeps heavy work behind it, or `None` when neither machine nor request bounds its wait.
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

/// only the head quiet request is admitted next, so only its outside-tree CPU sample matters. a successor passes queued requests and its ancestor, but an unrelated quiet holder still blocks sampling; on a host isolating simulators, a waiter that inherited this host's live simulator claim also samples.
pub fn quiet_needs_sample(
    state: &WindowState,
    me: &WindowEntry,
    policy: &MachinePolicy,
    now_ms: u64,
) -> bool {
    if !me.quiet_barrier() {
        return false;
    }
    if state.grants.iter().any(|grant| {
        grant.kind == WindowKind::Quiet && me.successor_of.as_deref() != Some(&grant.id)
    }) {
        return false;
    }
    me.successor_of
        .as_ref()
        .is_some_and(|id| state.grants.iter().any(|grant| &grant.id == id))
        || quiet_ahead(state, me, policy, now_ms).is_none()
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

fn holder_label(entry: &WindowEntry) -> String {
    let command = entry.command_preview();
    match &entry.session {
        Some(session) => format!("{session}: {command}"),
        None => format!("pid {}: {command}", entry.holder_pid),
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

/// the end of this host's quiet loan (lend-quiet.ts), while one runs
pub(crate) fn quiet_loan_until_ms(machine_id: &str, now_ms: u64) -> Option<u64> {
    let path = crate::paths::state_dir()
        .ok()?
        .join("state/quiet-grant-until");
    let marker = fs::read_to_string(path).ok()?;
    let (host, expiry) = marker.trim().split_once(' ')?;
    let until = expiry.parse().ok()?;
    (host == machine_id && until > now_ms).then_some(until)
}

pub(crate) type StateStamp = WindowStateStamp;

pub(crate) fn current_state_stamp() -> Option<StateStamp> {
    let meta = fs::metadata(windows_dir().ok()?.join("state.json")).ok()?;
    Some(state_stamp(&meta))
}

pub(crate) const GATE_WAIT: Duration = Duration::from_secs(30);

/// run `f` over the window state under the admission gate after dropping entries whose tracked work is gone; written back only when changed. fails when the gate stays busy past [`GATE_WAIT`].
pub fn with_gate<T>(f: impl FnOnce(&mut WindowState) -> T) -> Result<T> {
    try_gate(GATE_WAIT, f)?.ok_or_else(|| {
        anyhow::anyhow!(
            "the window admission gate stayed locked for {}s, last by {}",
            GATE_WAIT.as_secs(),
            gate_holder().as_deref().unwrap_or("an unnamed process")
        )
    })
}

pub fn try_gate<T>(wait: Duration, f: impl FnOnce(&mut WindowState) -> T) -> Result<Option<T>> {
    use std::os::unix::io::AsRawFd;
    let dir = windows_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let lock_path = dir.join("admission.lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    let until = Instant::now() + wait;
    loop {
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
    let _unstamp = UnstampOnDrop(&lock);
    let state_path = dir.join("state.json");
    let before = read_state(&state_path)?;
    let mut state = before.clone();
    let active_quiet = state
        .grants
        .iter()
        .find(|grant| grant.kind == WindowKind::Quiet)
        .map(|grant| (grant.id.clone(), grant.granted_ms.unwrap_or(grant.since_ms)));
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
    let now_after = crate::events::now_ms();
    if let Some((grant_id, started_ms)) = active_quiet
        && !state.grants.iter().any(|grant| grant.id == grant_id)
    {
        state.record_quiet_run(started_ms, now_after);
    }
    state.track_quiet_idle(now_after);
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

/// record who holds the gate in the lock file so a waiter whose attempt times out can name the holder; best effort, the lock is the authority.
fn stamp_gate_holder(lock: &fs::File) {
    let argv: Vec<String> = std::env::args().take(4).collect();
    let label: String = argv.join(" ").chars().take(80).collect();
    let _ = lock.set_len(0);
    let _ = (&*lock).write_all(format!("pid {}: {label}", std::process::id()).as_bytes());
}

pub fn gate_holder() -> Option<String> {
    let stamp = fs::read_to_string(windows_dir().ok()?.join("admission.lock")).ok()?;
    let stamp = stamp.trim();
    (!stamp.is_empty()).then(|| stamp.to_string())
}

pub fn recover_quiet_pause() {
    if windows_dir().is_ok_and(|dir| crate::quiet_pause::journal_exists(&dir))
        && snapshot().is_ok_and(|state| !state.has_quiet())
    {
        let _ = try_gate(Duration::from_millis(200), |_| ());
    }
}

/// a daemon that re-execs keeps its pid and start time, so a maintenance grant its previous incarnation left behind reads as held and blocks quiet windows for good. call once at boot.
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

/// read without the gate: the state file is only ever replaced whole, so a reader never waits on a gate owner.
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
            && !state.quiet_requested()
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

/// daemon background work that would spawn heavy children defers while a quiet measurement holds or waits for the host, since it would contaminate the timing. an unreadable gate reads as not active.
pub(crate) fn quiet_active() -> bool {
    recover_quiet_pause();
    snapshot().is_ok_and(|state| state.has_quiet())
}

/// true when a quiet measurement is held or queued, including during a batch break.
pub(crate) fn quiet_requested() -> bool {
    recover_quiet_pause();
    snapshot().is_ok_and(|state| state.quiet_requested())
}

/// an explicit, time-boxed operator command yields only to a held quiet grant, or a host whose quiet queue never empties would refuse it forever.
pub(crate) fn quiet_held() -> bool {
    recover_quiet_pause();
    snapshot().is_ok_and(|state| state.grants.iter().any(WindowEntry::quiet_barrier))
}

/// a quiet run is held or next to start, not one still waiting behind a heavy job.
pub(crate) fn quiet_held_or_starting() -> bool {
    recover_quiet_pause();
    let Ok(policy) = configured_local_policy() else {
        return quiet_active();
    };
    let now = crate::events::now_ms();
    snapshot().is_ok_and(|state| {
        heavy_quiet_wait(&state, now).is_some() || quiet_starting(&state, &policy, now)
    })
}

pub(crate) fn quiet_launch_blocker(owners: &[String]) -> Option<String> {
    recover_quiet_pause();
    let grant = snapshot().ok()?.grants.into_iter().find(|grant| {
        grant.kind == WindowKind::Quiet
            && !grant
                .session
                .as_ref()
                .is_some_and(|session| owners.contains(session))
    })?;
    // try_restart closes admission only under its own quiet grant. that grant
    // cannot end until commands already accepted by the daemon have drained.
    if crate::daemon_restart::launches_closed() {
        return None;
    }
    let holder = match grant.session {
        Some(session) => format!("session {session}"),
        None => format!("pid {}", grant.holder_pid),
    };
    Some(format!(
        "waiting for quiet window {} held by {holder}",
        grant.id
    ))
}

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

pub(crate) fn try_restart(
    restarting: bool,
    requester: u32,
    close: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    Ok(try_gate(Duration::ZERO, |state| -> Result<bool> {
        // a restart requested from inside a quiet window is that window's own work, so only another command's quiet run holds it back.
        let own = ancestor_entry(requester, &state.grants).map(|grant| grant.id);
        if !restarting
            && state
                .grants
                .iter()
                .any(|entry| entry.kind == WindowKind::Quiet && Some(&entry.id) != own.as_ref())
        {
            return Ok(false);
        }
        close()?;
        Ok(true)
    })?
    .transpose()?
    .unwrap_or(false))
}

pub(crate) fn ancestor_grant(pid: u32) -> Result<Option<WindowEntry>> {
    Ok(ancestor_entry(pid, &snapshot()?.grants))
}

/// a released quiet lease no longer bounds its command, nor a window that command asks for.
pub(crate) fn ancestor_released_quiet(pid: u32) -> Result<bool> {
    Ok(ancestor_entry(pid, &snapshot()?.released)
        .is_some_and(|entry| entry.kind == WindowKind::Quiet))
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
                && grant.argv.as_ref().is_some_and(|argv| !argv.is_empty())
                && grant.granted_ms.is_some()
                && holder_alive(pid, grant.holder_started_ms)
        }) {
            return Some(grant.clone());
        }
        ancestor = crate::session::pid_parent(pid);
    }
    // work backgrounded out of the command is reparented but a live member of the grant's process group is still bounded by it: the pgid cannot be reused while a member lives.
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

/// read-only authority for cleanup, including owners continuing after phase release; an unavailable registry cannot authorize cleanup of possible transfers.
pub(crate) fn independent_grants() -> Result<Vec<WindowEntry>> {
    let path = windows_dir()?.join("state.json");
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
    // atomic replacement publishes the whole state before the gate unlocks. these leases track live processes and need no power-loss durability; sync_all forces a device flush on macOS and would hold up the whole admission queue.
    fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    state_cache().lock().unwrap().remove(path);
    Ok(())
}

fn entry_alive(entry: &WindowEntry) -> bool {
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
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = &stat[stat.rfind(')')? + 1..];
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

/// wall clock start of a process. `process_started_ms` counts clock ticks since boot on linux.
pub(crate) fn process_began(pid: u32) -> Option<std::time::SystemTime> {
    let started = process_started_ms(pid)?;
    #[cfg(target_os = "macos")]
    let since_epoch = std::time::Duration::from_millis(started);
    #[cfg(not(target_os = "macos"))]
    let since_epoch = {
        let stat = fs::read_to_string("/proc/stat").ok()?;
        let boot: u64 = stat
            .lines()
            .find_map(|line| line.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        std::time::Duration::from_secs(boot + started.checked_div(ticks)?)
    };
    Some(std::time::UNIX_EPOCH + since_epoch)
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

/// whether `volume` is HOME's filesystem; `None` when either identity is unreadable.
pub fn work_disk_is_home(volume: &Path) -> Option<bool> {
    let home = std::env::var_os("HOME")?;
    let home = tm_machine::storage::filesystem_id_at(Path::new(&home))?;
    Some(tm_machine::storage::filesystem_id_at(volume)? == home)
}

pub fn disk_free_bytes(policy: &MachinePolicy) -> Result<u64> {
    let volume = job_volume(policy)?;
    crate::machine::disk_free_bytes_at(&volume)
        .with_context(|| format!("read free disk space on {}", volume.display()))
}

pub fn measure(
    policy: &MachinePolicy,
    confirmation: Option<&mut tm_machine::machine::CpuIdleWindow>,
) -> Result<Measured> {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let load = tm_machine::machine::current_admission_load(confirmation);
    let volume = job_volume(policy)?;
    let (total_disk_bytes, free_disk_bytes) = tm_machine::storage::capacity_at(&volume)
        .with_context(|| format!("read free disk space on {}", volume.display()))?;
    let job_volume = crate::machine::disk_mount_at(&volume).unwrap_or_else(|| volume.clone());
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
            external_used_percent: (work_disk_is_home(&volume) == Some(false))
                .then(|| crate::admission::used_percent(free_disk_bytes, total_disk_bytes))
                .flatten(),
            admission: Default::default(),
        },
        cores: load.as_ref().map_or(0, |load| load.cores),
        governor_paused_jobs: crate::governor::paused_jobs()?,
        recovery_idle_percent: 0.0,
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

pub fn configured_local_policy() -> Result<MachinePolicy> {
    let engine = crate::config_engine::runtime_global_engine()?;
    let machine = crate::machine::Machine::load_or_init().context("loading machine identity")?;
    Ok(engine.machine_policy(machine.id(), machine.label()))
}

pub fn local_policy() -> Result<MachinePolicy> {
    let mut policy = configured_local_policy()?;
    let stalled = crate::storage_admission::read(&policy);
    crate::storage_admission::apply_fallback(&mut policy, &stalled)?;
    Ok(policy)
}

/// the floors a worktree write holds its destination volume (and HOME) to; a long write re-measures free space cheaply, since one check before an install is outrun by the install.
pub(crate) struct WorktreeDiskGuard {
    target: PathBuf,
    home: PathBuf,
    target_floor: f64,
    home_floor: f64,
    /// used-percent cap on the target volume when it is not HOME's filesystem.
    external_cap: f64,
}

impl WorktreeDiskGuard {
    pub(crate) fn resolve(target: &Path) -> Result<Self> {
        Self::resolve_for(target, false)
    }

    /// a person's own request is held to the launch floors their admission rule sets.
    pub(crate) fn resolve_for(target: &Path, person: bool) -> Result<Self> {
        let policy = local_policy()?;
        let rule = person
            .then(|| crate::placement::LaunchRole::Human.rule(&policy))
            .flatten()
            .filter(|rule| rule.mode != crate::config_engine::LaunchAdmissionMode::Deny);
        tm_machine::storage::ensure_destination_mounts(target, &policy.storage_mounts)?;
        Ok(Self {
            target: target.to_path_buf(),
            home: crate::paths::login_home_dir()?,
            target_floor: rule
                .and_then(|rule| rule.minimum_free_disk_gib)
                .unwrap_or(policy.minimum_free_disk_gib),
            home_floor: rule
                .and_then(|rule| rule.minimum_home_free_disk_gib)
                .unwrap_or(policy.minimum_home_free_disk_gib),
            external_cap: if rule.is_some() {
                0.0
            } else {
                policy.maximum_external_disk_used_percent
            },
        })
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.check_estimated(0)
    }

    pub(crate) fn check_with_headroom(&self, estimate: impl FnOnce() -> Result<u64>) -> Result<()> {
        self.check()?;
        if self.target_floor <= 0.0 && self.home_floor <= 0.0 && self.external_cap <= 0.0 {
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
        for (path, floor, cap) in [
            (self.target.as_path(), self.target_floor, self.external_cap),
            (self.home.as_path(), self.home_floor, 0.0),
        ] {
            if floor <= 0.0 && cap <= 0.0 {
                continue;
            }
            let ancestor = path
                .ancestors()
                .find(|candidate| candidate.exists())
                .with_context(|| format!("find volume for {}", path.display()))?;
            let real = fs::canonicalize(ancestor)?;
            let device = fs::metadata(&real)?.dev();
            let volume = || crate::disk_cache::mount_point(&real, device);
            let (total, free) = tm_machine::storage::capacity_at(&real)
                .with_context(|| format!("read free disk space on {}", volume().display()))?;
            let headroom = if Some(device) == destination_dev {
                estimated_bytes
            } else {
                0
            };
            let external = cap > 0.0 && device != fs::metadata(&self.home)?.dev();
            let reading = crate::admission::Reading {
                free_disk_gib: Some(free.saturating_sub(headroom) as f64 / 2f64.powi(30)),
                external_disk_used_percent: external
                    .then(|| crate::admission::used_percent(free.saturating_sub(headroom), total))
                    .flatten(),
                ..Default::default()
            };
            let floors = crate::admission::Floors {
                kind: "worktree",
                idle_percent: 0.0,
                free_disk_gib: floor,
                home_free_disk_gib: 0.0,
                max_external_disk_used_percent: cap,
                available_memory_mib: 0,
                whole_host_idle_percent: None,
            };
            if let Some(reason) = crate::admission::disk_blocker(reading, floors) {
                let volume = volume();
                let reason = if headroom > 0 {
                    format!(
                        "{:.3} GiB free, estimated checkout and hydration need {:.3} MiB ({reason} after estimated writes); write not started",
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

// a wait message can contain another user's command. only fixed labels leave this host.
fn heavy_wait_reason(reason: Option<&str>) -> &'static str {
    let Some(reason) = reason else {
        return "pending";
    };
    let rest = reason.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    if rest.starts_with(" cores free (CPU ") {
        return "core_fit";
    }
    if rest.starts_with(" cores reserved ") {
        return "core_reservation";
    }
    if rest.starts_with(" MiB reserved ") {
        return "memory_reservation";
    }
    if rest.starts_with(" processes are stalled in disk wait") {
        return "disk_stall";
    }
    if rest.starts_with(" heavy jobs held, ") || reason.starts_with("draining ") {
        return "heavy_held";
    }
    match reason {
        r if r.starts_with("an earlier heavy request")
            || r.starts_with("a higher-priority heavy request") =>
        {
            "queue_order"
        }
        r if r.starts_with("an earlier quiet request")
            || r.starts_with("a quiet ")
            || r.starts_with("quiet windows ") =>
        {
            "quiet"
        }
        r if r.starts_with("available memory ") || r.starts_with("memory pressure ") => "memory",
        r if r.starts_with("CPU ") => "cpu",
        r if r.starts_with("1m load ") => "load",
        r if r.starts_with("beast2 disk stall ") || r.starts_with("the drive stalls ") => {
            "disk_stall"
        }
        r if r.starts_with("free disk ")
            || r.starts_with("HOME free disk ")
            || r.starts_with("external volume")
            || r.starts_with("beast2 root has ") =>
        {
            "disk_space"
        }
        "a release or gate holds this Mac"
        | "release parts hold this machine"
        | "a whole-host release waits for this machine" => "release",
        "a landing check waits for room here" | "yielding to a CI lane waiter short of CPU" => {
            "ci_priority"
        }
        "publishing holds its share of this builder"
        | "low priority builds hold their share of this builder" => "builder_share",
        r if r.starts_with("beast3 runs ") && r.contains(" low-priority ") => "builder_share",
        _ => "other",
    }
}

/// `emulator_heavy` slots held by claimed emulators count as held heavy windows, so placement reads the same occupancy as admission.
pub fn summarize(
    state: &WindowState,
    policy: &MachinePolicy,
    emulator_heavy: u32,
    settings: &crate::config_engine::WindowsSettings,
    governor_paused_jobs: u32,
    cpu_idle_percent: Option<f64>,
) -> WindowSummary {
    let count = |list: &[WindowEntry], kind| list.iter().filter(|e| e.kind == kind).count() as u32;
    let now_ms = crate::events::now_ms();
    let quiet_grant = state
        .grants
        .iter()
        .find(|grant| grant.kind == WindowKind::Quiet);
    let waiting: Vec<_> = state.heavy_queue().collect();
    let mut heavy_wait_reasons = std::collections::BTreeMap::new();
    for entry in &waiting {
        let reason = heavy_wait_reason(entry.waiting_for.as_deref());
        *heavy_wait_reasons.entry(reason.to_owned()).or_default() += 1;
    }
    WindowSummary {
        heavy_wait_reasons,
        governor_paused_jobs,
        heavy_hold: None,
        heavy_held: heavy_slots_used(
            counted_heavy(&state.grants),
            settings.narrow_grants_per_slot,
        ) as u32
            + emulator_heavy,
        heavy_reserved_cores: reserved_heavy_cores(state, now_ms, settings, cpu_idle_percent),
        heavy_waiting: waiting.len() as u32,
        heavy_queue: (!waiting.is_empty()).then(|| {
            let mut queue = admission_queue(state, policy);
            // resolve scope conflicts here so neither commands nor scope names leave the host.
            queue.pending = waiting
                .iter()
                .map(|entry| admit_heavy_entry(entry, false))
                .collect();
            for entry in queue.grants.iter_mut().chain(&mut queue.pending) {
                entry.command = "heavy work";
                entry.session = None;
                entry.scopes = &[];
            }
            serde_json::json!(queue)
        }),
        heavy_waiting_cores: waiting
            .iter()
            .map(|entry| entry.cores)
            .fold(0, u32::saturating_add),
        heavy_waiting_priority: waiting
            .iter()
            .map(|entry| effective_priority(entry, policy, now_ms))
            .max(),
        quiet: quiet_grant.is_some(),
        quiet_waiting: count(&state.pending, WindowKind::Quiet) > 0,
        quiet_queued: count(&state.pending, WindowKind::Quiet),
        oldest_waiting_since_ms: state.pending.iter().map(|entry| entry.since_ms).min(),
        oldest_active_since_ms: state
            .grants
            .iter()
            .filter(|entry| !entry.service && entry.command_started_ms.is_some())
            .map(|entry| entry.since_ms)
            .min(),
        // placement must not treat a quiet request's noise-yield turn as open capacity for movable heavy work.
        quiet_blocks_heavy: Some(
            state
                .pending
                .iter()
                .any(|entry| entry.queued_quiet(policy, now_ms)),
        ),
        heavy_slots: Some(policy.heavy_windows),
        heavy_admission_counts: None,
        heavy_memory_full: false,
        heavy_free_memory_mib: None,
        quiet_granted_ms: quiet_grant.and_then(|grant| grant.granted_ms),
        quiet_lease_ms: quiet_grant.and_then(|grant| grant.lease_ms),
        quiet_loan_until_ms: None,
        quiet_lend_max_ms: state.quiet_lend_max_ms(policy, now_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_windows_check_console_admission_and_recover_owned_grants() {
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
            measured.host.admission = serde_json::from_value(serde_json::json!({
                "decision": "wait", "reason": "load is over its per core limit",
                "heavy_idle_percent": 0.0, "pass_priority": 95,
            }))
            .unwrap();
            assert!(matches!(
                decide(&state, &build, &policy, &measured),
                Decision::Wait(_)
            ));
            let mut small = measured.clone();
            small.host.admission = serde_json::from_value(serde_json::json!({
                "decision": "wait", "reason": "a release part runs here",
                "heavy_idle_percent": 0.0, "pass_priority": 95, "pass_cores": 2,
            }))
            .unwrap();
            assert_eq!(decide(&state, &build, &policy, &small), Decision::Grant);
            let mut release = build.clone();
            release.id = "release".into();
            release.priority = 95;
            state.pending.push(release.clone());
            assert_eq!(
                decide(&state, &release, &policy, &measured),
                Decision::Grant
            );
            // aged to the same priority the earlier request goes first, unless the policy holds only it.
            let mut aging = policy.clone();
            aging.priority_aging_secs = 1;
            aging.priority_aging_step = 95;
            aging.priority_aging_ceiling = Some(95);
            aging.heavy_backfill_secs = 0;
            assert_eq!(decide(&state, &release, &aging, &measured), Decision::Grant);
            let open = Measured {
                host: Default::default(),
                ..measured.clone()
            };
            assert!(matches!(
                decide(&state, &release, &aging, &open),
                Decision::Wait(_)
            ));
            release.cores = 17;
            assert!(matches!(
                decide(&state, &release, &policy, &measured),
                Decision::Refuse(_)
            ));
            state.pending.pop();
            measured.load_1m = Some(30.0);
            measured.host.admission = Default::default();
            assert_eq!(decide(&state, &build, &policy, &measured), Decision::Grant);
            let mut holder = entry("holder", WindowKind::Heavy);
            holder.cores = 16;
            holder.command_started_ms = Some(measured.now_ms);
            state.grants.push(holder.clone());
            let totals = |cpu_cs| {
                [(
                    holder.id.clone(),
                    crate::process_hygiene::WindowCpuSample {
                        live: [((1, 100), cpu_cs)].into(),
                        tree_cpu_cs: None,
                    },
                )]
                .into()
            };
            let sample_ms = 10_000;
            for interval in 0..=24 {
                measured.now_ms = 1_000 + interval * sample_ms;
                state.record_idle_samples(
                    &totals(interval * 1_000),
                    measured.now_ms,
                    0.0,
                    sample_ms,
                );
                if interval < 12 {
                    assert!(matches!(
                        decide(&state, &build, &policy, &measured),
                        Decision::Wait(_)
                    ));
                }
            }
            assert_eq!(decide(&state, &build, &policy, &measured), Decision::Grant);
            assert_eq!(
                reserved_heavy_cores(
                    &state,
                    measured.now_ms,
                    &Default::default(),
                    measured.cpu_idle_percent
                ),
                4
            );
            let mut fresh = build.clone();
            fresh.since_ms = measured.now_ms;
            assert!(matches!(
                decide(
                    &state,
                    &fresh,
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
                assert_eq!(
                    decide(&state, &request, &policy, &measured) == Decision::Grant,
                    request.narrow
                );
            }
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
            let mut capped = policy.clone();
            capped.maximum_external_disk_used_percent = 80.0;
            let full_external = Measured {
                host: MeasuredHost {
                    job_volume: Some("/Volumes/Air-2TB".into()),
                    external_used_percent: Some(80.0),
                    ..measured.host.clone()
                },
                ..measured.clone()
            };
            assert_eq!(
                decide(&busy, &probe, &capped, &full_external),
                Decision::Unavailable(
                    "external volume /Volumes/Air-2TB is 80.0% used, at or over the 80% cap".into()
                )
            );
            let below = Measured {
                host: MeasuredHost {
                    external_used_percent: Some(79.9),
                    ..full_external.host.clone()
                },
                ..measured.clone()
            };
            assert!(!matches!(
                decide(&busy, &probe, &capped, &below),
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
            let summary = summarize(&yield_state, &policy, 0, &Default::default(), 1, None);
            assert_eq!(summary.quiet_blocks_heavy, Some(true));
            assert_eq!(
                summary.oldest_waiting_since_ms,
                Some(pinned_heavy.since_ms - 1)
            );
            let mut running = movable_heavy.clone();
            let mut unstarted = pinned_heavy.clone();
            running.since_ms -= 5;
            running.command_started_ms = Some(now_measured.now_ms);
            unstarted.since_ms = running.since_ms - 1;
            yield_state.grants = vec![unstarted, running.clone()];
            assert_eq!(
                summarize(&yield_state, &policy, 0, &Default::default(), 0, None)
                    .oldest_active_since_ms,
                Some(running.since_ms),
            );
            yield_state.grants.clear();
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
            assert_eq!(
                decide(&state, &full, &policy, &measured),
                Decision::Refuse(
                    "8192 MiB requested, over the machine's 6144 MiB reservation budget".into()
                )
            );
            let mut successor = entry("successor", WindowKind::Quiet);
            successor.successor_of = Some(holder.id);
            state.pending = vec![full, successor.clone()];
            assert_eq!(
                decide(&state, &successor, &policy, &measured),
                Decision::Grant
            );

            // three jobs hold 66 of 96, so a 40 waits: a 20 of lower priority would keep it waiting.
            policy.heavy_backfill_secs = 600;
            policy.heavy_memory_mib = Some(96);
            state.grants = ["one", "two", "three"]
                .map(|id| {
                    let mut grant = entry(id, WindowKind::Heavy);
                    grant.cores = 1;
                    grant.memory_mib = 22;
                    grant.granted_ms = Some(10);
                    grant
                })
                .to_vec();
            let mut release = entry("release", WindowKind::Heavy);
            release.cores = 1;
            release.memory_mib = 40;
            release.priority = 98;
            release.since_ms = now_ms;
            let mut build = release.clone();
            build.id = "build".into();
            build.memory_mib = 20;
            state.pending = vec![release, build.clone()];
            assert_eq!(decide(&state, &build, &policy, &measured), Decision::Grant);
            build.priority = 95;
            assert!(matches!(
                decide(&state, &build, &policy, &measured),
                Decision::Wait(_)
            ));
            build.memory_mib = 8;
            assert_eq!(decide(&state, &build, &policy, &measured), Decision::Grant);
        }

        // outside work keeps this host busy, so only the wait itself can start the request.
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
                host: MeasuredHost::default(),
                governor_paused_jobs: 0,
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(3.0),
                gpu_busy_percent: None,
                free_disk_gib: Some(100.0),
                home_free_disk_gib: Some(100.0),
                memory_pressure: Some(MemoryPressureLevel::Normal),
                memory_available_bytes: Some(8 * 1024 * 1024 * 1024),
                load_1m: None,
                io_stalled_processes: None,
                now_ms: backfill_patience_ms(&policy) + 20,
            };
            let mut holder = entry("holder", WindowKind::Heavy);
            holder.cores = 6;
            holder.granted_ms = Some(10);
            let mut waiting = entry("waiting", WindowKind::Heavy);
            waiting.cores = 8;
            let mut state = WindowState::default();
            state.grants.push(holder);
            state.pending = vec![waiting.clone()];
            assert!(matches!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Wait(_)
            ));
            measured.now_ms = waiting.since_ms + 2 * backfill_patience_ms(&policy);
            assert_eq!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Grant
            );
            waiting.cores = 12;
            assert!(matches!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Wait(_)
            ));
            // a quarter of the host or less stops waiting on that CPU after 20 s.
            measured.now_ms = waiting.since_ms + SMALL_HEAVY_OVERDUE_MS - 1;
            waiting.cores = 4;
            assert!(matches!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Wait(_)
            ));
            measured.now_ms = waiting.since_ms + SMALL_HEAVY_OVERDUE_MS;
            assert_eq!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Grant
            );
            waiting.cores = 6;
            assert!(matches!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Wait(_)
            ));
            waiting.cores = 4;
            state.grants[0].cores = 14;
            assert!(matches!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Wait(_)
            ));
            // overdue admission ignores measured CPU idle, so it must count nominal held cores
            // rather than measured-shrunk charges and never oversubscribe a busy host.
            state.idle_samples.insert(
                state.grants[0].id.clone(),
                IdleSample {
                    at_ms: measured.now_ms,
                    cpu_cs: Vec::new(),
                    tree_cpu_cs: None,
                    idle_since_ms: None,
                    light_since_ms: None,
                    average: Some(HeavyCpuAverage {
                        cores: 1.0,
                        observed_ms: HEAVY_CPU_AVERAGE_MS,
                        fresh_until_ms: measured.now_ms + HEAVY_CPU_AVERAGE_MS,
                    }),
                },
            );
            assert!(matches!(
                decide(&state, &waiting, &policy, &measured),
                Decision::Wait(_)
            ));
        }

        // replay beast2 10:08:16Z: 48 older active cores + five 16-core shards setting up
        // for 61-72s must not admit a 24-core producer or two more 16-core shards.
        {
            let engine: crate::config_engine::EngineFile =
                serde_yaml::from_str("schema: 1\n").unwrap();
            let mut policy = crate::config_engine::machine_policy(
                &engine.placement,
                &engine.machines,
                "test",
                "test",
            );
            policy.heavy_windows = 16;
            let mut state = WindowState::default();
            let mut measured = Measured {
                cores: 128,
                host: MeasuredHost::default(),
                governor_paused_jobs: 0,
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(60.0),
                gpu_busy_percent: None,
                free_disk_gib: Some(200.0),
                home_free_disk_gib: Some(200.0),
                memory_pressure: Some(MemoryPressureLevel::Normal),
                memory_available_bytes: Some(256 * 1024 * 1024 * 1024),
                load_1m: None,
                io_stalled_processes: None,
                now_ms: 1_000,
            };
            let mut older = entry("older-work", WindowKind::Heavy);
            older.cores = 48;
            older.command_started_ms = Some(1_000);
            state.grants.push(older.clone());
            // older work ran hot for 3 minutes before the shards arrived.
            let sample_ms = 10_000;
            let mut older_cpu_cs = 0u64;
            for step in 0..=18 {
                measured.now_ms = 1_000 + step * sample_ms;
                if step > 0 {
                    older_cpu_cs += 48 * (sample_ms / 10);
                }
                let sample = [(
                    older.id.clone(),
                    crate::process_hygiene::WindowCpuSample {
                        live: [((1, 100), older_cpu_cs)].into(),
                        tree_cpu_cs: None,
                    },
                )]
                .into();
                state.record_idle_samples(&sample, measured.now_ms, 0.0, sample_ms);
            }
            let shard_start = measured.now_ms;
            let mut shard_ids = Vec::new();
            for i in 0..5 {
                let mut shard = entry(&format!("shard-{i}"), WindowKind::Heavy);
                shard.cores = 16;
                shard.command_started_ms = Some(shard_start);
                shard_ids.push(shard.id.clone());
                state.grants.push(shard);
            }
            // for 70s the shards sit near 1 core setting up and older work dips briefly.
            let mut shard_cpu_cs = [0u64; 5];
            for step in 0..=7 {
                measured.now_ms = shard_start + step * sample_ms;
                if step > 0 {
                    older_cpu_cs += 8 * (sample_ms / 10);
                    for cpu in &mut shard_cpu_cs {
                        *cpu += 1 * (sample_ms / 10);
                    }
                }
                let mut samples = std::collections::HashMap::new();
                samples.insert(
                    older.id.clone(),
                    crate::process_hygiene::WindowCpuSample {
                        live: [((1, 100), older_cpu_cs)].into(),
                        tree_cpu_cs: None,
                    },
                );
                for (i, id) in shard_ids.iter().enumerate() {
                    samples.insert(
                        id.clone(),
                        crate::process_hygiene::WindowCpuSample {
                            live: [((10 + i as u32, 100), shard_cpu_cs[i])].into(),
                            tree_cpu_cs: None,
                        },
                    );
                }
                state.record_idle_samples(&samples, measured.now_ms, 0.0, sample_ms);
            }
            for (name, cores) in [("producer-24", 24), ("shard-5", 16), ("shard-6", 16)] {
                let mut req = entry(name, WindowKind::Heavy);
                req.cores = cores;
                req.since_ms = measured.now_ms;
                state.pending = vec![req.clone()];
                assert!(
                    matches!(decide(&state, &req, &policy, &measured), Decision::Wait(_)),
                    "{name} ({cores} cores) must wait while first five shards are setting up"
                );
            }
        }

        // a compiler averaging 36% keeps its reservation on a saturated host.
        {
            let engine: crate::config_engine::EngineFile =
                serde_yaml::from_str("schema: 1\n").unwrap();
            let mut policy = crate::config_engine::machine_policy(
                &engine.placement,
                &engine.machines,
                "test",
                "test",
            );
            policy.heavy_windows = 16;
            let mut state = WindowState::default();
            let now_ms = 500_000;
            let measured = Measured {
                cores: 128,
                host: MeasuredHost::default(),
                governor_paused_jobs: 0,
                recovery_idle_percent: 10.0,
                cpu_idle_percent: Some(60.0),
                gpu_busy_percent: None,
                free_disk_gib: Some(200.0),
                home_free_disk_gib: Some(200.0),
                memory_pressure: Some(MemoryPressureLevel::Normal),
                memory_available_bytes: Some(256 * 1024 * 1024 * 1024),
                load_1m: None,
                io_stalled_processes: None,
                now_ms,
            };
            let mut active = entry("expo-16", WindowKind::Heavy);
            active.cores = 16;
            state.grants.push(active.clone());
            state.idle_samples.insert(
                active.id.clone(),
                IdleSample {
                    at_ms: now_ms,
                    average: Some(HeavyCpuAverage {
                        cores: 5.7,
                        observed_ms: HEAVY_CPU_AVERAGE_MS,
                        fresh_until_ms: now_ms + HEAVY_CPU_AVERAGE_MS,
                    }),
                    ..IdleSample::default()
                },
            );
            for i in 0..10 {
                let mut quiet = entry(&format!("quiet-{i}"), WindowKind::Heavy);
                quiet.cores = 16;
                state.idle_samples.insert(
                    quiet.id.clone(),
                    IdleSample {
                        at_ms: now_ms,
                        average: Some(HeavyCpuAverage {
                            cores: 2.0,
                            observed_ms: HEAVY_CPU_AVERAGE_MS,
                            fresh_until_ms: now_ms + HEAVY_CPU_AVERAGE_MS,
                        }),
                        ..IdleSample::default()
                    },
                );
                state.grants.push(quiet);
            }
            let reserved = |idle| reserved_heavy_cores(&state, now_ms, &engine.windows, idle);
            assert_eq!(reserved(measured.cpu_idle_percent), 46);
            assert_eq!(reserved(Some(19.9)), 56);
            // 176 nominal cores (46 charged at 60% idle): a 16-core request fits inside 150% (192),
            // while a 24-core request cannot overcommit to 200 nominal cores.
            let mut fits_16 = entry("req-16", WindowKind::Heavy);
            fits_16.cores = 16;
            fits_16.since_ms = now_ms;
            state.pending = vec![fits_16.clone()];
            assert_eq!(
                decide(&state, &fits_16, &policy, &measured),
                Decision::Grant
            );

            let mut over_24 = entry("req-24", WindowKind::Heavy);
            over_24.cores = 24;
            over_24.since_ms = now_ms;
            state.pending = vec![over_24.clone()];
            let Decision::Wait(reason) = decide(&state, &over_24, &policy, &measured) else {
                panic!("24-core request must not push 128-core host to 200 nominal cores");
            };
            assert!(
                reason.contains("176 cores reserved of 128 cores"),
                "{reason}"
            );
        }
    }

    // admission reads the real daemon-restart marker; a deploy restarting the daemon mid-run would close launches under every pure decision test.
    const SMALL_HEAVY_OVERDUE_MS: u64 = 20_000;

    fn backfill_patience_ms(policy: &MachinePolicy) -> u64 {
        policy.heavy_backfill_secs.saturating_mul(1000)
    }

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
            job_kind: String::new(),
            expected_memory_mib: None,
            argv: Some(Vec::new()),
            since_ms: 0,
            granted_ms: None,
            lease_ms: None,
            borrowed_quiet: false,
            command_started_ms: None,
            waiting_for: None,
            quiet_blocker: None,
            quiet_wait: None,
            noise_wait: false,
            alone_since_ms: None,
            unavailable: false,
            quiet_deferred: false,
            yielded: 0,
            min_cpu_idle_percent: None,
            max_gpu_busy_percent: None,
            max_load_1m: None,
            narrow: false,
            resource_sized: false,
            requires_console: false,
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

    #[test]
    fn deferred_quiet_does_not_block_heavy_or_sample_even_when_pending_empty() {
        let policy = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "air",
            "air",
        );
        let mut deferred = entry("q-1", WindowKind::Quiet);
        deferred.quiet_deferred = true;
        deferred.since_ms = 1_000;
        deferred.scopes.push("capture".into());
        let empty = WindowState::default();
        assert!(
            !super::quiet_needs_sample(&empty, &deferred, &policy, 2_000),
            "deferred quiet request must not sample even when pending is empty"
        );

        let mut heavy = entry("h-1", WindowKind::Heavy);
        heavy.cores = 2;
        heavy.since_ms = 2_000;
        heavy.scopes.clone_from(&deferred.scopes);
        let mut state = WindowState {
            pending: vec![deferred.clone(), heavy.clone()],
            ..Default::default()
        };
        let measured = Measured {
            host: MeasuredHost::default(),
            cores: 8,
            governor_paused_jobs: 0,
            recovery_idle_percent: 20.0,
            cpu_idle_percent: Some(90.0),
            gpu_busy_percent: None,
            free_disk_gib: Some(100.0),
            home_free_disk_gib: Some(100.0),
            memory_pressure: Some(MemoryPressureLevel::Normal),
            memory_available_bytes: Some(16 * 1024 * 1024 * 1024),
            load_1m: Some(1.0),
            io_stalled_processes: Some(0),
            now_ms: 2_000,
        };
        assert_eq!(
            decide(&state, &heavy, &policy, &measured),
            Decision::Grant,
            "a debouncing/cooling-down quiet request must not block heavy work"
        );
        let summary = super::summarize(
            &state,
            &policy,
            0,
            &Default::default(),
            0,
            measured.cpu_idle_percent,
        );
        assert_eq!(summary.quiet_blocks_heavy, Some(false));

        let mut waiting_measured = measured.clone();
        waiting_measured.host.admission = serde_json::from_value(serde_json::json!({
            "decision": "allow",
            "reason": "ok",
            "heavy_idle_percent": 0.0,
            "quiet": { "decision": "wait", "reason": "debouncing quiet window" }
        }))
        .unwrap();
        assert_eq!(
            decide(&state, &deferred, &policy, &waiting_measured),
            Decision::Wait("debouncing quiet window".into())
        );

        assert!(!state.has_quiet());
        deferred.quiet_deferred = false;
        state.pending[0].quiet_deferred = false;
        assert!(state.has_quiet() && super::scope_wait(&state, &heavy, &[]).is_some());
        assert!(super::quiet_needs_sample(&state, &deferred, &policy, 2_000));

        for i in 0..20u64 {
            state.record_quiet_run(i * 10_000, i * 10_000 + 5_000);
        }
        assert_eq!(state.recent_quiet_runs.len(), super::MAX_RECENT_QUIET_RUNS);
        assert_eq!(state.recent_quiet_runs.last().unwrap().ended_ms, 195_000);
    }

    #[test]
    fn quiet_requests_go_by_priority_then_age() {
        let policy = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "air",
            "air",
        );
        let measured = Measured {
            host: MeasuredHost::default(),
            cores: 8,
            governor_paused_jobs: 0,
            recovery_idle_percent: 20.0,
            cpu_idle_percent: Some(90.0),
            gpu_busy_percent: None,
            free_disk_gib: Some(100.0),
            home_free_disk_gib: Some(100.0),
            memory_pressure: Some(MemoryPressureLevel::Normal),
            memory_available_bytes: Some(16 * 1024 * 1024 * 1024),
            load_1m: Some(1.0),
            io_stalled_processes: Some(0),
            now_ms: 2_000,
        };
        // each request that may sample the host, and each the queue would admit.
        let next = |state: &WindowState| {
            let pick = |ready: &dyn Fn(&WindowEntry) -> bool| {
                let quiet = state.pending.iter().filter(|e| e.quiet_barrier());
                let ready = quiet.filter(|e| ready(e)).map(|e| e.id.clone());
                ready.collect::<Vec<_>>().join(" ")
            };
            (
                pick(&|e| super::quiet_needs_sample(state, e, &policy, 2_000)),
                pick(&|e| decide(state, e, &policy, &measured) == Decision::Grant),
            )
        };
        let both = |id: &str| (id.to_owned(), id.to_owned());
        let quiet = |id: &str, priority| {
            let mut quiet = entry(id, WindowKind::Quiet);
            quiet.priority = priority;
            quiet
        };
        let mut state = WindowState {
            pending: vec![quiet("old", 0), quiet("urgent", 5), quiet("new", 0)],
            ..Default::default()
        };
        assert_eq!(next(&state), both("urgent"));
        state.grants = vec![quiet("held", 0)];
        assert_eq!(next(&state), both(""));
        state.grants.clear();
        state.pending[1].quiet_deferred = true;
        assert_eq!(next(&state), both("old"));

        // queued heavy work waits on the older quiet request, so the urgent one cannot hold that back.
        let mut heavy = entry("heavy", WindowKind::Heavy);
        heavy.cores = 4;
        state.pending = vec![quiet("old", 0), heavy, quiet("urgent", 5)];
        assert_eq!(next(&state), both("old"));
        state.pending[1].narrow = true;
        for request in &mut state.pending {
            request.scopes.push("capture".into());
        }
        assert_eq!(next(&state), both("old"));
        state.pending.remove(1);
        assert_eq!(next(&state), both("urgent"));
    }

    #[test]
    fn scheduled_background_admits_during_heavy_drain_but_blocks_sampling_and_grant() {
        let policy = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "air",
            "air",
        );
        let me = entry("maintenance-1", WindowKind::Heavy);
        let mut heavy = entry("h-1", WindowKind::Heavy);
        heavy.cores = 4;
        heavy.granted_ms = Some(1_000);
        let mut quiet = entry("q-1", WindowKind::Quiet);
        quiet.since_ms = 2_000;

        // 1. Quiet waiter draining behind held heavy build: Scheduled admits, Light/InProcess deny
        let draining = WindowState {
            grants: vec![heavy.clone()],
            pending: vec![quiet.clone()],
            ..Default::default()
        };
        assert_eq!(
            super::background_denial(
                &draining,
                &policy,
                3_000,
                &me,
                super::BackgroundMode::Scheduled
            ),
            None
        );
        assert_eq!(
            super::background_denial(&draining, &policy, 3_000, &me, super::BackgroundMode::Light),
            Some(super::BackgroundDenial::Quiet)
        );

        // 2. Heavy finished; quiet waiter actively sampling (not draining): Scheduled denies
        let sampling = WindowState {
            pending: vec![quiet.clone()],
            ..Default::default()
        };
        assert_eq!(
            super::background_denial(
                &sampling,
                &policy,
                3_000,
                &me,
                super::BackgroundMode::Scheduled
            ),
            Some(super::BackgroundDenial::Quiet)
        );

        // 3. Quiet grant held: Scheduled denies
        let mut granted_quiet = quiet;
        granted_quiet.granted_ms = Some(3_000);
        let held = WindowState {
            grants: vec![granted_quiet],
            ..Default::default()
        };
        assert_eq!(
            super::background_denial(&held, &policy, 4_000, &me, super::BackgroundMode::Scheduled),
            Some(super::BackgroundDenial::Quiet)
        );

        // 4. a host that only measures runs its schedules through an ordinary quiet grant
        let mut measuring = policy;
        measuring.heavy_windows = 0;
        measuring.quiet_background_jobs = true;
        assert_eq!(
            super::background_denial(
                &held,
                &measuring,
                4_000,
                &me,
                super::BackgroundMode::Scheduled
            ),
            None
        );

        // 5. but not through a long one, held or next to start
        let scheduled = |state: &WindowState| {
            super::background_denial(
                state,
                &measuring,
                4_000,
                &me,
                super::BackgroundMode::Scheduled,
            )
        };
        let window = |id: &str, minutes: u64| {
            let mut window = entry(id, WindowKind::Quiet);
            window.lease_ms = Some(minutes * 60_000);
            window.since_ms = 2_000;
            window
        };
        let state = |grants: Vec<WindowEntry>, pending: Vec<WindowEntry>| WindowState {
            grants,
            pending,
            ..Default::default()
        };
        let quiet = Some(super::BackgroundDenial::Quiet);
        assert_eq!(scheduled(&state(vec![window("long", 45)], vec![])), quiet);
        assert_eq!(scheduled(&state(vec![], vec![window("long", 45)])), quiet);
        assert_eq!(scheduled(&state(vec![window("short", 7)], vec![])), None);
        assert_eq!(
            scheduled(&state(vec![], vec![window("short", 7), window("long", 45)])),
            None
        );
    }

    #[test]
    fn quiet_idle_in_process_defers_for_deferred_quiet_while_disk_cleanup_admits() {
        let mut measuring = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "mini-16",
            "mini-16",
        );
        measuring.heavy_windows = 0;
        measuring.quiet_lending = None;
        measuring.quiet_background_jobs = true;

        let me = entry("maintenance-notes", WindowKind::Heavy);
        let mut deferred_walk = entry("b136439", WindowKind::Quiet);
        deferred_walk.priority = 5;
        deferred_walk.since_ms = 2_000;
        deferred_walk.quiet_deferred = true;

        let during_break = WindowState {
            pending: vec![deferred_walk],
            ..Default::default()
        };
        assert_eq!(
            super::background_denial(
                &during_break,
                &measuring,
                64_000,
                &me,
                super::BackgroundMode::QuietIdleInProcess,
            ),
            Some(super::BackgroundDenial::Quiet)
        );
        assert_eq!(
            super::background_denial(
                &during_break,
                &measuring,
                64_000,
                &me,
                super::BackgroundMode::Child {
                    parallel: false,
                    disk_pressure: true,
                },
            ),
            None
        );
        assert_eq!(
            super::background_denial(
                &during_break,
                &measuring,
                64_000,
                &me,
                super::BackgroundMode::Child {
                    parallel: false,
                    disk_pressure: false,
                },
            ),
            None
        );
        assert_eq!(
            super::background_denial(
                &during_break,
                &measuring,
                64_000,
                &me,
                super::BackgroundMode::InProcess,
            ),
            None
        );

        // once the quiet queue drains, the deferred notes sync admits cleanly.
        let idle = WindowState::default();
        assert_eq!(
            super::background_denial(
                &idle,
                &measuring,
                160_000,
                &me,
                super::BackgroundMode::QuietIdleInProcess,
            ),
            None
        );
    }

    #[test]
    fn reaped_children_prevent_false_heavy_lending() {
        let mut holder = entry("swift-build", WindowKind::Heavy);
        holder.cores = 16;
        holder.command_started_ms = Some(1_000);
        let mut state = WindowState {
            grants: vec![holder.clone()],
            ..Default::default()
        };
        let sample_ms = 10_000;
        let lend_ms = 20_000;
        // parent's own live CPU moves by only 0.2 cores/interval while reaped short-lived
        // compiler children add 12.0 cores/interval to tree_cpu_cs.
        for step in 0..=4 {
            let now_ms = 1_000 + step * sample_ms;
            let sample = crate::process_hygiene::WindowCpuSample {
                live: [((10, 100), step * 200)].into(),
                tree_cpu_cs: Some(step * 12_000),
            };
            state.record_idle_samples(
                &[(holder.id.clone(), sample)].into(),
                now_ms,
                1.5,
                sample_ms,
            );
        }
        let recorded = state.idle_samples.get(&holder.id).expect("idle sample");
        assert_eq!(recorded.idle_since_ms, None);
        assert_eq!(recorded.light_since_ms, None);
        assert!(
            state
                .lent_to_heavy(41_000, lend_ms, sample_ms * 2)
                .is_empty()
        );
        assert!(
            recorded.average.expect("cpu average").cores > 8.0,
            "reaped children CPU must keep average cores high"
        );
    }

    #[test]
    fn short_quiet_walk_yields_eligible_heavy_grants_respects_120s_cap_and_preserves_protected() {
        let mut policy = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "studio-64",
            "studio-64",
        );
        policy.quiet_background_jobs = true;

        let mut walk = entry("q-walk", WindowKind::Quiet);
        walk.priority = 5;
        walk.lease_ms = Some(120_000);

        let mut managed = entry("h-managed", WindowKind::Heavy);
        managed.priority = 6;
        managed.session = Some("s372803".into());
        managed.granted_ms = Some(1_000);

        let state_managed = WindowState {
            grants: vec![managed.clone()],
            pending: vec![walk.clone()],
            ..Default::default()
        };

        // disabled by default until host policy opts in.
        assert!(!super::quiet_may_yield_heavy(&walk, &policy));
        assert!(super::quiet_is_draining_with(
            &state_managed,
            &walk,
            &policy,
            super::grant_eligible_to_yield_structurally
        ));

        // enabled on wired host, capped at 120s even if config passes more.
        policy.quiet_background_heavy = Some(crate::config_engine::QuietBackgroundHeavy {
            max_ms: std::num::NonZeroU64::new(300_000).unwrap(),
            min_priority: 5,
        });
        assert_eq!(super::quiet_background_heavy_cap_ms(&policy), Some(120_000));
        assert!(super::quiet_may_yield_heavy(&walk, &policy));
        assert!(!super::quiet_is_draining_with(
            &state_managed,
            &walk,
            &policy,
            super::grant_eligible_to_yield_structurally
        ));

        // lease > 120s, unbounded lease, or priority < min_priority still drains.
        let mut over_cap = walk.clone();
        over_cap.lease_ms = Some(120_001);
        assert!(!super::quiet_may_yield_heavy(&over_cap, &policy));
        let mut unbounded = walk.clone();
        unbounded.lease_ms = None;
        assert!(!super::quiet_may_yield_heavy(&unbounded, &policy));
        let mut low_prio = walk.clone();
        low_prio.priority = 0;
        assert!(!super::quiet_may_yield_heavy(&low_prio, &policy));

        // preserved heavy grant classes always drain.
        let mut release = managed.clone();
        release.id = "h-release".into();
        release.priority = 100;
        let mut clean_room = managed.clone();
        clean_room.id = "h-clean-room".into();
        clean_room.session = None;
        clean_room.scopes = vec!["clean-room-simulator".into()];
        clean_room.hold_cores = true;
        let mut scoped = managed.clone();
        scoped.id = "h-scoped".into();
        scoped.scopes = vec!["macos-gui".into()];
        let mut service = managed.clone();
        service.id = "h-svc".into();
        service.service = true;
        let mut borrowed = managed.clone();
        borrowed.id = "h-lend".into();
        borrowed.borrowed_quiet = true;
        let mut held_cores = managed.clone();
        held_cores.id = "h-hold".into();
        held_cores.hold_cores = true;

        for preserved in [release, clean_room, scoped, service, borrowed, held_cores] {
            let s = WindowState {
                grants: vec![managed.clone(), preserved],
                pending: vec![walk.clone()],
                ..Default::default()
            };
            assert!(super::quiet_is_draining_with(
                &s,
                &walk,
                &policy,
                super::grant_eligible_to_yield_structurally
            ));
        }

        // one short walk may pass a blocked non-release heavy waiter once, never a release waiter.
        let measured = Measured {
            host: Default::default(),
            cores: 18,
            governor_paused_jobs: 0,
            recovery_idle_percent: 20.0,
            cpu_idle_percent: Some(50.0),
            gpu_busy_percent: Some(0.0),
            free_disk_gib: Some(200.0),
            home_free_disk_gib: Some(200.0),
            memory_pressure: Some(MemoryPressureLevel::Normal),
            memory_available_bytes: Some(16 * 1024 * 1024 * 1024),
            load_1m: Some(1.0),
            io_stalled_processes: Some(0),
            now_ms: 2_000,
        };
        let mut waiting_managed = entry("p-heavy", WindowKind::Heavy);
        waiting_managed.priority = 6;
        waiting_managed.waiting_for = Some("16 cores reserved of 18 cores".into());
        let mut queue_state = WindowState {
            grants: vec![managed.clone()],
            pending: vec![waiting_managed.clone(), walk.clone()],
            ..Default::default()
        };
        assert_eq!(
            super::quiet_backfill_head_with(
                &queue_state,
                &walk,
                &policy,
                &measured,
                super::grant_eligible_to_yield_structurally
            ),
            Some("p-heavy")
        );
        // once used for that head, a second quiet walk cannot starve it.
        queue_state.quiet_backfilled_head = Some("p-heavy".into());
        assert_eq!(
            super::quiet_backfill_head_with(
                &queue_state,
                &walk,
                &policy,
                &measured,
                super::grant_eligible_to_yield_structurally
            ),
            None
        );
        // a queued release waiter is never bypassed.
        queue_state.quiet_backfilled_head = None;
        queue_state.pending[0].priority = 100;
        assert_eq!(
            super::quiet_backfill_head_with(
                &queue_state,
                &walk,
                &policy,
                &measured,
                super::grant_eligible_to_yield_structurally
            ),
            None
        );
    }

    #[test]
    fn heavy_admission_counts_ignore_narrow_and_resource_sized_grants() {
        let wide = entry("wide-build", WindowKind::Heavy);
        let mut narrow = entry("fleet-sampler", WindowKind::Heavy);
        narrow.narrow = true;
        let mut sized = entry("narrow-probe", WindowKind::Heavy);
        sized.resource_sized = true;
        let mut service = entry("dev-server", WindowKind::Heavy);
        service.service = true;
        let maint = entry("maintenance-sweep", WindowKind::Heavy);
        let state = WindowState {
            grants: vec![wide, narrow, sized, service, maint],
            ..Default::default()
        };
        let counts = super::heavy_admission_counts(&state, 4);
        assert_eq!(counts.held_jobs, 1);
        assert_eq!(counts.live_agents, 4);
    }
}
