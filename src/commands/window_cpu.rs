//! macOS heavy-window CPU accounting. this runs outside the command's group.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::process_env::rusage;

// the budget only accounts: debt left at release is reserved against later
// admission, so it samples at the supervision loop's cadence; kernel
// reaped-child counters still carry children that exit between samples.
pub(super) const INTERVAL: Duration = Duration::from_millis(100);

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
}

pub(super) struct Budget {
    root: u32,
    cores: f64,
    anchored: Arc<Mutex<HashMap<u32, u64>>>,
    // retained counters keep exited descendants from refunding their CPU.
    used: HashMap<(u32, u64), Usage>,
    retired: HashSet<(u32, u64)>,
    previous: Instant,
    charged: u64,
    debt_ticks: f64,
    ticks_per_ns: Option<f64>,
}

impl Budget {
    pub(super) fn new(root: u32, cores: u32, anchored: Arc<Mutex<HashMap<u32, u64>>>) -> Self {
        let mut timebase = Timebase { numer: 0, denom: 0 };
        // safety: the kernel writes the platform's clock conversion ratio.
        let status = unsafe { mach_timebase_info(&mut timebase) };
        let ticks_per_ns = (status == 0 && timebase.numer != 0 && timebase.denom != 0)
            .then_some(f64::from(timebase.denom) / f64::from(timebase.numer));
        let now = Instant::now();
        Self {
            root,
            cores: cores.max(1) as f64,
            anchored,
            used: HashMap::new(),
            retired: HashSet::new(),
            previous: now,
            charged: 0,
            debt_ticks: 0.0,
            ticks_per_ns,
        }
    }

    pub(super) fn debt_seconds(&self) -> f64 {
        let debt = self.ticks_per_ns.map_or(0.0, |ticks_per_ns| {
            self.debt_ticks / (ticks_per_ns * 1_000_000_000.0)
        });
        (debt - self.previous.elapsed().as_secs_f64() * self.cores).max(0.0)
    }

    pub(super) fn tick(&mut self, fork_watch_running: bool) -> Result<()> {
        if !fork_watch_running {
            bail!("window CPU budget lost its descendant watcher");
        }
        let identities = self
            .anchored
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // reaped counters are read for every member before any member is seen
        // alive: a child sampled alive and then reaped before its parent's
        // read would otherwise be charged both live and inside the parent.
        // own usage from this first read is kept for a member that is gone by
        // the second read. the kernel start stamp ties each read to one process,
        // since a pid can be reused between the reads.
        let first_read: HashMap<u32, (u64, u64, u64)> = identities
            .iter()
            .filter(|&(&pid, &start)| !self.retired.contains(&(pid, start)))
            .filter_map(|(&pid, _)| {
                rusage(pid).ok().map(|info| {
                    let own = info.ri_user_time.saturating_add(info.ri_system_time);
                    let reaped = info
                        .ri_child_user_time
                        .saturating_add(info.ri_child_system_time);
                    (pid, (own, reaped, info.ri_proc_start_abstime))
                })
            })
            .collect();
        let mut present = HashSet::new();
        for (&pid, &start) in &identities {
            if self.retired.contains(&(pid, start)) {
                continue;
            }
            let info = match rusage(pid) {
                Ok(info) => info,
                Err(error) => match error.raw_os_error() {
                    Some(libc::ESRCH) => {
                        // a known member whose parent is outside the window
                        // reaches no tracked reaped counter, so its last
                        // usage is the first read of this tick.
                        if let (Some(&(own, _, stamp)), Some(usage)) =
                            (first_read.get(&pid), self.used.get(&(pid, start)))
                            && stamp == usage.stamp
                            && usage
                                .parent
                                .is_none_or(|parent| !self.used.contains_key(&parent))
                        {
                            let detached = self.used.get_mut(&(pid, start)).expect("known member");
                            detached.own = detached.own.max(own);
                        }
                        self.retired.insert((pid, start));
                        continue;
                    }
                    // a setuid descendant (ps, top, sudo) hides its counters
                    // its CPU reaches the budget
                    // through its parent's reaped counters once it exits.
                    Some(libc::EPERM) => continue,
                    _ => return Err(error).context("read window CPU usage"),
                },
            };
            let bsd = match crate::session::read_proc_bsdinfo(pid) {
                Ok(Some(bsd)) => bsd,
                Ok(None) => {
                    self.retired.insert((pid, start));
                    continue;
                }
                // it exec'd a setuid image after its counters were read.
                Err(error) if error.raw_os_error() == Some(libc::EPERM) => continue,
                Err(error) => return Err(error).context("read window process identity"),
            };
            let found_start = bsd.pbi_start_tvsec * 1_000 + bsd.pbi_start_tvusec / 1_000;
            if found_start != start {
                self.retired.insert((pid, start));
                continue;
            }
            let own = info.ri_user_time.saturating_add(info.ri_system_time);
            let parent = identities
                .get(&bsd.pbi_ppid)
                .map(|&start| (bsd.pbi_ppid, start));
            let usage = self.used.entry((pid, start)).or_insert(Usage {
                own: 0,
                reaped: 0,
                parent,
                stamp: info.ri_proc_start_abstime,
            });
            usage.own = usage.own.max(own);
            if let Some(&(_, reaped, stamp)) = first_read.get(&pid)
                && stamp == usage.stamp
            {
                usage.reaped = usage.reaped.max(reaped);
            }
            present.insert((pid, start));
        }
        if !identities.contains_key(&self.root) {
            bail!("window CPU budget has no fork-watch identity");
        }
        // reaped usage accounts for forks that finish between samples. retained
        // child totals account for children that leave their parent's group.
        // only live children are added to kernel reaped counters, avoiding a
        // second charge when waitpid rolls a known child's CPU into its parent.
        let mut children: HashMap<(u32, u64), Vec<(u32, u64)>> = HashMap::new();
        for (&key, usage) in &self.used {
            if let Some(parent) = usage.parent {
                children.entry(parent).or_default().push(key);
            }
        }
        let total = self
            .used
            .iter()
            .filter(|(_, usage)| {
                usage
                    .parent
                    .is_none_or(|parent| !self.used.contains_key(&parent))
            })
            .map(|(&key, _)| tree_usage(key, &self.used, &present, &children))
            .sum::<u64>()
            .max(self.charged);
        let now = Instant::now();
        // libproc CPU counters use Mach ticks, not nanoseconds, on Apple silicon.
        let ticks_per_ns = self
            .ticks_per_ns
            .context("read window CPU clock timebase")?;
        let allowance =
            now.duration_since(self.previous).as_nanos() as f64 * ticks_per_ns * self.cores;
        // counters lag a running member's last slice and catch up on the next
        // sample, so measured CPU swings around true use. bank one interval
        // of unused capacity to avoid charging debt for accounting jitter.
        let credit = INTERVAL.as_nanos() as f64 * ticks_per_ns * self.cores;
        self.debt_ticks =
            (self.debt_ticks + (total - self.charged) as f64 - allowance).max(-credit);
        self.previous = now;
        self.charged = total;
        Ok(())
    }
}

struct Usage {
    own: u64,
    reaped: u64,
    parent: Option<(u32, u64)>,
    /// kernel start stamp from the read that validated this identity.
    stamp: u64,
}

fn tree_usage(
    key: (u32, u64),
    used: &HashMap<(u32, u64), Usage>,
    present: &HashSet<(u32, u64)>,
    descendants: &HashMap<(u32, u64), Vec<(u32, u64)>>,
) -> u64 {
    let usage = &used[&key];
    let mut children = 0u64;
    let mut live_children = 0u64;
    for &child in descendants.get(&key).into_iter().flatten() {
        let total = tree_usage(child, used, present, descendants);
        children = children.saturating_add(total);
        if present.contains(&child) {
            live_children = live_children.saturating_add(total);
        }
    }
    usage
        .own
        .saturating_add(children.max(usage.reaped.saturating_add(live_children)))
}
