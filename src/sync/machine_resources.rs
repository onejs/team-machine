use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::machine::MachineLoad;
use crate::serve::MachineInfo;

use super::writer::SyncWriter;

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
pub(crate) enum LaunchAdmission {
    Allow,
    Warn(String),
    Deny(String),
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct MachineAdmission {
    #[serde(flatten)]
    pub(crate) verdict: LaunchAdmission,
    // what the app's automatic machine choice may use; absent on rows from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) placement: Option<crate::config_engine::MachinePlacement>,
}

pub(crate) fn launch_admission(
    machine: &MachineInfo,
    engine: Option<&crate::config_engine::EngineFile>,
    now_ms: u64,
) -> Option<MachineAdmission> {
    Some(MachineAdmission {
        verdict: launch_verdict(machine, engine, now_ms)?,
        placement: engine
            .map(|engine| {
                engine
                    .machine_policy(&machine.machine_id, &machine.label)
                    .placement
            })
            .or_else(|| machine.launch_admission.as_ref()?.placement),
    })
}

fn launch_verdict(
    machine: &MachineInfo,
    engine: Option<&crate::config_engine::EngineFile>,
    now_ms: u64,
) -> Option<LaunchAdmission> {
    let policy = engine.map(|engine| engine.machine_policy(&machine.machine_id, &machine.label));
    if let Some(reason) = policy
        .as_ref()
        .and_then(|policy| crate::config_engine::excluded_machine_refusal(&machine.label, policy))
    {
        return Some(LaunchAdmission::Deny(reason));
    }
    if machine.online
        && let Some(admission) = &machine.launch_admission
    {
        return Some(admission.verdict.clone());
    }
    let policy = policy?;
    // the clear machine row carries resource reasons without checkout or volume paths.
    Some(
        match crate::placement::verify_launch_safety_for(
            machine.online,
            machine.load.as_ref(),
            machine.last_seen_ms,
            &policy,
            crate::placement::LaunchNeeds::default(),
            now_ms,
            false,
            crate::placement::LaunchRole::Human,
        ) {
            Ok(None) => LaunchAdmission::Allow,
            Ok(Some(reason)) => LaunchAdmission::Warn(reason),
            Err(reason) => LaunchAdmission::Deny(reason),
        },
    )
}

const WINDOW_MS: u64 = 15 * 60_000;
const SAMPLE_INTERVAL_MS: u64 = 30_000;
const CLOUD_INTERVAL_MS: u64 = 2 * 60_000;
const STALE_SAMPLE_MS: u64 = 3 * SAMPLE_INTERVAL_MS;

#[derive(Deserialize, Serialize)]
pub(super) struct ResourceSample {
    at_ms: u64,
    cpu_busy_percent: Option<f64>,
    memory_available_bytes: Option<u64>,
    disk_free_bytes: Option<u64>,
    home_disk_free_bytes: Option<u64>,
    work_disk_is_home: Option<bool>,
}

impl ResourceSample {
    fn new(at_ms: u64, load: Option<&MachineLoad>) -> Self {
        let work_disk_is_home = load.and_then(|sample| sample.work_disk_is_home);
        Self {
            at_ms,
            cpu_busy_percent: load
                .and_then(|sample| sample.cpu_idle_percent)
                .filter(|idle| (0.0..=100.0).contains(idle))
                .map(|idle| (100.0 - idle).round()),
            memory_available_bytes: load.and_then(|sample| sample.memory_available_bytes),
            disk_free_bytes: load.and_then(|sample| sample.disk_free_bytes),
            home_disk_free_bytes: load
                .filter(|_| work_disk_is_home == Some(false))
                .and_then(|sample| sample.home_disk_free_bytes),
            work_disk_is_home,
        }
    }

    fn has_values(&self) -> bool {
        self.cpu_busy_percent.is_some()
            || self.memory_available_bytes.is_some()
            || self.disk_free_bytes.is_some()
            || self.home_disk_free_bytes.is_some()
    }
}

#[derive(Default)]
struct MachineResourceHistory {
    samples: VecDeque<ResourceSample>,
    last_cloud_write: Option<(u64, u64)>,
}

#[derive(Default)]
pub(crate) struct FleetResourceHistory(HashMap<String, MachineResourceHistory>);

impl FleetResourceHistory {
    pub(super) fn restore(&mut self, machine_id: String, samples: VecDeque<ResourceSample>) {
        self.0.entry(machine_id).or_default().samples = samples;
    }

    pub(crate) async fn reconcile(
        &mut self,
        writer: &SyncWriter,
        machines: &[MachineInfo],
        now_ms: u64,
    ) {
        self.0
            .retain(|id, _| machines.iter().any(|machine| &machine.machine_id == id));
        for machine in machines {
            let history = self.0.entry(machine.machine_id.clone()).or_default();
            let cutoff = now_ms.saturating_sub(WINDOW_MS);
            let expired = history
                .samples
                .front()
                .is_some_and(|sample| sample.at_ms < cutoff);
            history.samples.retain(|sample| sample.at_ms >= cutoff);
            let fresh = machine
                .load
                .as_ref()
                .filter(|_| machine.online)
                .and_then(|load| load.sampled_at_ms.map(|time| (time, load)))
                .filter(|(time, _)| *time <= now_ms && now_ms - time <= STALE_SAMPLE_MS);
            let new_point = match fresh {
                Some((time, load))
                    if history.samples.back().is_none_or(|last| {
                        time / SAMPLE_INTERVAL_MS > last.at_ms / SAMPLE_INTERVAL_MS
                    }) =>
                {
                    Some(ResourceSample::new(time, Some(load)))
                }
                None if history
                    .samples
                    .back()
                    .is_some_and(ResourceSample::has_values) =>
                {
                    Some(ResourceSample::new(now_ms, None))
                }
                _ => None,
            };
            let changed = expired || new_point.is_some();
            if let Some(point) = new_point {
                history.samples.push_back(point);
            }
            let latest = history.samples.back().map_or(0, |sample| sample.at_ms);
            let publish = machine.role == "self"
                && history.last_cloud_write.is_none_or(|(published, sample)| {
                    now_ms.saturating_sub(published) >= CLOUD_INTERVAL_MS && latest != sample
                })
                && (changed || latest > 0);
            if changed || publish {
                let cloud_landed = writer
                    .write_machine_resources(&machine.machine_id, &history.samples, publish)
                    .await;
                if publish && cloud_landed {
                    history.last_cloud_write = Some((now_ms, latest));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_engine::MachinePlacement;

    #[test]
    fn admission_row_carries_placement_and_reads_older_rows() {
        let row =
            serde_json::json!({"status": "warn", "reason": "low disk", "placement": "last_resort"});
        let admission: MachineAdmission = serde_json::from_value(row.clone()).unwrap();
        assert_eq!(admission.placement, Some(MachinePlacement::LastResort));
        assert_eq!(serde_json::to_value(&admission).unwrap(), row);
        let older: MachineAdmission =
            serde_json::from_value(serde_json::json!({"status": "allow"})).unwrap();
        assert!(matches!(older.verdict, LaunchAdmission::Allow) && older.placement.is_none());
    }
}
