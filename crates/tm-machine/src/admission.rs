//! The one load admission. Session placement, heavy placement (`tm window
//! place`, which `tm window run heavy` routing and CI ask) and the local
//! window grant all ask it whether a machine's load keeps new work off. Each
//! passes the idle floor its work uses from machine policy; memory pressure
//! (darwin's kernel level, or the one derived from linux PSI) and free disk
//! are judged the same way everywhere. Demand is the sampled busy CPU and the
//! cores held by running windows. The load average counts uninterruptible
//! waits and thread states, so on macOS it reads far above real CPU demand
//! and never refuses work here; the configured decision command can gate it
//! separately in placement and in the local window grant.

use std::path::Path;

use crate::machine::{MachineLoad, MemoryPressureLevel};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// what one machine's load looks like to admission.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reading<'a> {
    pub cpu_idle_percent: Option<f64>,
    pub free_disk_gib: Option<f64>,
    /// the volume `free_disk_gib` was measured on, named in a refusal so a
    /// machine with a separate job volume does not read as its HOME shortfall.
    pub free_disk_volume: Option<&'a Path>,
    pub home_free_disk_gib: Option<f64>,
    /// the volume `home_free_disk_gib` was measured on.
    pub home_free_disk_volume: Option<&'a Path>,
    pub memory_pressure: Option<MemoryPressureLevel>,
    pub memory_available_bytes: Option<u64>,
}

impl Reading<'_> {
    pub fn of(load: &MachineLoad) -> Self {
        Self {
            cpu_idle_percent: load.cpu_idle_percent,
            free_disk_gib: load.disk_free_bytes.map(|bytes| bytes as f64 / GIB),
            free_disk_volume: None,
            home_free_disk_gib: load.home_disk_free_bytes.map(|bytes| bytes as f64 / GIB),
            home_free_disk_volume: None,
            memory_pressure: load.memory_pressure,
            memory_available_bytes: load.memory_available_bytes,
        }
    }
}

/// the floors one kind of work holds a machine to.
#[derive(Debug, Clone, Copy)]
pub struct Floors {
    /// names the idle floor in a refusal, such as "heavy-work".
    pub kind: &'static str,
    pub idle_percent: f64,
    pub free_disk_gib: f64,
    pub home_free_disk_gib: f64,
    pub available_memory_mib: u64,
}

/// Why the load keeps this work off the machine, or `None` when it admits
/// it. A reading that is missing is unknown and does not refuse; a caller
/// that needs a sample checks for one first. An enabled HOME floor requires
/// its own sample so an older peer cannot bypass it.
pub fn blocker(reading: Reading<'_>, floors: Floors) -> Option<String> {
    blocker_with_pressure(reading, floors, MemoryPressureLevel::Warning)
}

pub fn blocker_with_pressure(
    reading: Reading<'_>,
    floors: Floors,
    max_memory_pressure: MemoryPressureLevel,
) -> Option<String> {
    match reading
        .memory_pressure
        .filter(|pressure| *pressure > max_memory_pressure)
    {
        Some(MemoryPressureLevel::Critical) => return Some("memory pressure is critical".into()),
        Some(MemoryPressureLevel::Warning) => return Some("memory pressure is elevated".into()),
        _ => {}
    }
    if floors.available_memory_mib > 0 {
        let Some(available) = reading.memory_available_bytes else {
            return Some("available memory sample is missing".into());
        };
        if available < floors.available_memory_mib.saturating_mul(1024 * 1024) {
            return Some(format!(
                "available memory {} MiB is under the {} MiB {} requirement",
                available / (1024 * 1024),
                floors.available_memory_mib,
                floors.kind
            ));
        }
    }
    if let Some(reason) = disk_blocker(reading, floors) {
        return Some(reason);
    }
    if floors.home_free_disk_gib > 0.0 && reading.home_free_disk_gib.is_none() {
        return Some("HOME free disk sample is missing".into());
    }
    if let Some(idle) = reading.cpu_idle_percent
        && idle < floors.idle_percent
    {
        return Some(format!(
            "CPU idle {idle:.0}% is under the {:.0}% {} floor",
            floors.idle_percent, floors.kind
        ));
    }
    None
}

/// known disk shortfalls make a host ineligible for this admission attempt.
/// missing samples remain for the caller's normal admission checks.
pub fn disk_blocker(reading: Reading<'_>, floors: Floors) -> Option<String> {
    if let Some(free) = reading.free_disk_gib
        && free < floors.free_disk_gib
    {
        let on = reading
            .free_disk_volume
            .map(|volume| format!(" on {}", volume.display()))
            .unwrap_or_default();
        let (shown, floor) = gib_pair(free, floors.free_disk_gib);
        return Some(format!(
            "free disk {shown} GiB{on} is under the {floor} GiB floor"
        ));
    }
    if floors.home_free_disk_gib > 0.0
        && let Some(free) = reading.home_free_disk_gib
        && free < floors.home_free_disk_gib
    {
        let on = reading
            .home_free_disk_volume
            .map(|volume| format!(" on {}", volume.display()))
            .unwrap_or_default();
        let (shown, floor) = gib_pair(free, floors.home_free_disk_gib);
        return Some(format!(
            "HOME free disk {shown} GiB{on} is under the {floor} GiB floor"
        ));
    }
    None
}

/// a free-disk sample and its floor as GiB text, with the fewest decimals
/// (up to three) that keep the two apart, so a sample just under a floor never
/// prints as equal to it. a gap finer than that prints both in full, the
/// shortest text that reads back as the same number. whole numbers stay whole.
pub fn gib_pair(sample: f64, floor: f64) -> (String, String) {
    let Some(places) =
        (0..=3).find(|places| format!("{sample:.places$}") != format!("{floor:.places$}"))
    else {
        return (sample.to_string(), floor.to_string());
    };
    let trimmed = |value: f64| {
        let text = format!("{value:.places$}");
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text
        }
    };
    (trimmed(sample), trimmed(floor))
}

/// share of the schedulable core budget that ambient load may occupy while a
/// request for the whole budget still admits.
const WHOLE_BUDGET_NOISE: f64 = 0.1;

/// cores a new session could use: the machine's cores minus the larger of the
/// sampled busy CPU and the cores held by heavy windows. reservations and
/// observed usage overlap, so charge the maximum, as heavy admission does; a
/// machine whose windows hold most of its cores reads busy to a launch even
/// while their jobs have not yet used them.
pub fn free_cores(load: &MachineLoad, idle_percent: f64) -> f64 {
    let total = load.cores as f64;
    let held = load.windows.map_or(0, |windows| {
        windows
            .heavy_reserved_cores
            .saturating_add(windows.heavy_waiting_cores)
    }) as f64;
    let used = ((100.0 - idle_percent) / 100.0 * total).max(held);
    (total - used).max(0.0)
}

/// the largest core request that can ever fit: the schedulable budget (cores
/// above the idle floor) rounded up, matching what `heavy_blocker` admits. a
/// larger request waits forever however idle the host is.
pub fn max_request_cores(total_cores: u64, idle_percent: f64) -> u64 {
    (total_cores as f64 * (1.0 - idle_percent / 100.0)).ceil() as u64
}

/// capacity promised to running windows and needed by the next command.
#[derive(Debug, Clone, Copy, Default)]
pub struct Capacity {
    pub total_cores: u64,
    pub held_cores: u32,
    pub requested_cores: u32,
}

/// cores a heavy request can still take: the schedulable budget less the larger
/// of observed use and held reservations.
pub fn available_cores(idle_percent: f64, floors: Floors, capacity: Capacity) -> f64 {
    let total = capacity.total_cores as f64;
    let used = ((100.0 - idle_percent) / 100.0 * total).max(capacity.held_cores as f64);
    (total * (1.0 - floors.idle_percent / 100.0) - used).max(0.0)
}

/// one heavy decision, including consumers outside resource windows in the
/// host CPU sample. reservations and observed usage overlap, so charge their
/// maximum rather than charging running commands twice.
pub fn heavy_blocker(reading: Reading<'_>, floors: Floors, capacity: Capacity) -> Option<String> {
    if let Some(reason) = blocker(reading, floors) {
        return Some(reason);
    }
    if reading.memory_pressure.is_none() {
        return Some("memory pressure sample is missing".into());
    }
    let Some(idle) = reading.cpu_idle_percent.filter(|idle| idle.is_finite()) else {
        return Some("CPU idle sample is missing".into());
    };
    if reading.free_disk_gib.is_none() {
        return Some("free disk sample is missing".into());
    }
    let total = capacity.total_cores as f64;
    let used = ((100.0 - idle) / 100.0 * total).max(capacity.held_cores as f64);
    let available = available_cores(idle, floors, capacity);
    // placement without a size still needs headroom to start work.
    if used >= total && capacity.requested_cores == 0 {
        return Some(format!(
            "CPU {:.0}% busy on {} cores leaves none free for work without a size",
            100.0 - idle,
            capacity.total_cores
        ));
    }
    // a request for the whole schedulable budget can never see all of it free,
    // since some background CPU is always busy. it admits once the budget is
    // quiet to within that noise, instead of waiting forever.
    let budget = total * (1.0 - floors.idle_percent / 100.0);
    // a request larger than the budget never fits, so it keeps its full size.
    // window admission refuses such a request outright (`max_request_cores`).
    let requested = capacity.requested_cores as f64;
    let needed = if requested <= budget.ceil() {
        requested.min(budget * (1.0 - WHOLE_BUDGET_NOISE))
    } else {
        requested
    };
    if available < needed {
        return Some(format!(
            "{available:.1} cores free (CPU {:.0}% busy, {} reserved, of {} cores, {:.0}% idle floor), under the {} requested",
            100.0 - idle,
            capacity.held_cores,
            capacity.total_cores,
            floors.idle_percent,
            capacity.requested_cores
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn floors() -> Floors {
        Floors {
            kind: "heavy-work",
            idle_percent: 0.0,
            free_disk_gib: 15.0,
            home_free_disk_gib: 15.0,
            available_memory_mib: 0,
        }
    }

    #[test]
    fn disk_pressure_names_the_volume_below_its_floor() {
        {
            let job = Path::new("/Volumes/Air-2TB");
            let home = Path::new("/System/Volumes/Data");
            let reason = disk_blocker(
                Reading {
                    free_disk_gib: Some(13.0),
                    free_disk_volume: Some(job),
                    home_free_disk_gib: Some(13.0),
                    home_free_disk_volume: Some(home),
                    ..Default::default()
                },
                floors(),
            )
            .expect("shortfall");
            assert_eq!(
                reason,
                "free disk 13 GiB on /Volumes/Air-2TB is under the 15 GiB floor"
            );
        }

        {
            let job = Path::new("/Volumes/Air-2TB");
            let home = Path::new("/System/Volumes/Data");
            let reason = disk_blocker(
                Reading {
                    free_disk_gib: Some(1_667.0),
                    free_disk_volume: Some(job),
                    home_free_disk_gib: Some(13.0),
                    home_free_disk_volume: Some(home),
                    ..Default::default()
                },
                floors(),
            )
            .expect("home shortfall");
            assert_eq!(
                reason,
                "HOME free disk 13 GiB on /System/Volumes/Data is under the 15 GiB floor"
            );
        }
    }
}
