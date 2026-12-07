use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::commands::network::MachineInfo;
use crate::config_engine::MachinePolicy;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FleetState {
    pub(crate) observed_at_ms: u64,
    pub(crate) machines: Vec<MachineInfo>,
    pub(crate) policies: BTreeMap<String, FleetMachinePolicy>,
    pub(crate) pools: BTreeSet<String>,
    pub(crate) execution_targets: BTreeMap<String, TargetObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) account_quotas: Option<AccountQuotas>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FleetMachinePolicy {
    #[serde(flatten)]
    pub(crate) machine: MachinePolicy,
    #[serde(default)]
    heavy_minimum_idle_percent: f64,
    #[serde(default)]
    quiet: bool,
    heavy_narrow_minimum_idle_percent: Option<f64>,
    maximum_io_stalled_processes: Option<u32>,
    maximum_load_per_core: Option<f64>,
    max_sessions: Option<u32>,
}

impl FleetMachinePolicy {
    pub(crate) fn new(
        machine: MachinePolicy,
        window: Option<&crate::window_policy::Decision>,
    ) -> Self {
        // older readers require an idle floor and a quiet eligibility flag.
        Self {
            machine,
            heavy_minimum_idle_percent: window.map_or(100.0, |window| window.heavy_idle_percent),
            quiet: window.is_some_and(|window| window.quiet_refusal().is_none()),
            heavy_narrow_minimum_idle_percent: window.and_then(|window| window.narrow_idle_percent),
            maximum_io_stalled_processes: window
                .and_then(|window| window.maximum_io_stalled_processes),
            maximum_load_per_core: window.and_then(|window| window.maximum_load_per_core),
            max_sessions: window.and_then(|window| window.max_sessions),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct TargetObservation {
    pub(crate) label: String,
    pub(crate) health: TargetHealth,
    pub(crate) hosts: Option<Vec<TargetHost>>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TargetHealth {
    Reachable,
    Unavailable,
    Unknown,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct TargetHost {
    pub(crate) host: String,
    pub(crate) capacity: Option<TargetCapacity>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct TargetCapacity {
    pub(crate) cores: u64,
    pub(crate) load_per_core: f64,
    pub(crate) free_gib: f64,
    pub(crate) idle_cores: Option<f64>,
    pub(crate) gpu: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct AccountQuotas {
    pub(crate) machine_id: String,
    pub(crate) accounts: Vec<AccountQuota>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct AccountQuota {
    provider: String,
    pub(crate) account: String,
    status: crate::accounts::AccountStatus,
    available_primary_percent: Option<f64>,
    available_secondary_percent: Option<f64>,
    available_model_week_percent: BTreeMap<String, f64>,
    primary_reset_at_ms: Option<u64>,
    secondary_reset_at_ms: Option<u64>,
    last_success_ms: Option<u64>,
}

impl From<crate::accounts::AccountStatusSnapshot> for AccountQuota {
    fn from(status: crate::accounts::AccountStatusSnapshot) -> Self {
        Self {
            provider: status.provider,
            account: status.account,
            status: status.status,
            available_primary_percent: status.available_primary_percent,
            available_secondary_percent: status.available_secondary_percent,
            available_model_week_percent: status.available_model_week_percent,
            primary_reset_at_ms: status.primary_reset_at_ms,
            secondary_reset_at_ms: status.secondary_reset_at_ms,
            last_success_ms: status.last_success_ms,
        }
    }
}

impl FleetState {
    pub(crate) fn restrict_to_pool(&mut self, pool: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.pools
                .iter()
                .any(|name| name.eq_ignore_ascii_case(pool)),
            "no configured machine pool `{pool}`"
        );
        self.machines.retain(|machine| {
            self.policies[&machine.machine_id]
                .machine
                .pool
                .as_ref()
                .is_some_and(|name| name.eq_ignore_ascii_case(pool))
        });
        anyhow::ensure!(
            !self.machines.is_empty(),
            "no known fleet machine belongs to machine pool `{pool}`"
        );
        Ok(())
    }
}

pub(crate) fn read_live_sessions<T: serde::de::DeserializeOwned>() -> Option<(Vec<T>, bool)> {
    let timeout = std::time::Duration::from_secs(3);
    if crate::cloud_outbox::reads_fleet_projection() {
        let mut snapshot = crate::commands::tasks::fleet_snapshot_within(timeout, 0)?;
        let complete = snapshot["fleet"]["complete"].as_bool() == Some(true)
            && snapshot["truncated"].as_bool() == Some(false);
        let sessions = serde_json::from_value(snapshot["sessions"].take()).ok()?;
        return Some((sessions, complete));
    }
    let result = crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(timeout))
        .and_then(|client| {
            client.get_json_once_with_timeout::<Vec<T>>(
                "/api/sessions?all=true&ended=false&kind=all",
                timeout,
            )
        });
    match result {
        Ok(sessions) => Some((sessions, true)),
        Err(error) => {
            tracing::debug!(%error, "read fleet live sessions");
            None
        }
    }
}
