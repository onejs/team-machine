use std::sync::Mutex;
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use tokio::time::Instant;

use crate::fleet_state::{AccountQuotas, FleetMachinePolicy, FleetState};
use crate::machine::MachineLoad;

pub(super) const INTERVAL: Duration = Duration::from_secs(15);
pub(super) const WINDOW_POLL_INTERVAL: Duration = Duration::from_millis(500);

pub(super) type LocalMachineSamples =
    Samples<Option<f64>, Option<(Option<crate::windows::StateStamp>, MachineLoad)>>;
pub(super) type LocalWindowSamples =
    Samples<Option<crate::windows::StateStamp>, Option<crate::machine::WindowSummary>>;
pub(super) type FleetSamples =
    Samples<Option<crate::windows::StateStamp>, Result<FleetState, super::ApiError>>;

pub(super) struct Samples<K, T> {
    latest: Mutex<Option<Sample<K, T>>>,
}

impl<K, T> Default for Samples<K, T> {
    fn default() -> Self {
        Self {
            latest: Mutex::new(None),
        }
    }
}

struct Sample<K, T> {
    started_at: Instant,
    key: K,
    read: Shared<BoxFuture<'static, T>>,
}

impl<K: PartialEq, T: Clone + Send + Sync + 'static> Samples<K, T> {
    pub(super) async fn get<F>(&self, key: K, start: impl FnOnce() -> F) -> T
    where
        F: Future<Output = T> + Send + 'static,
    {
        let read = {
            let mut latest = self
                .latest
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(sample) = latest.as_ref()
                && sample.key == key
                && (sample.read.peek().is_none() || sample.started_at.elapsed() < INTERVAL)
            {
                sample.read.clone()
            } else {
                let read = start().boxed().shared();
                *latest = Some(Sample {
                    started_at: Instant::now(),
                    key,
                    read: read.clone(),
                });
                read
            }
        };
        read.await
    }

    pub(super) fn invalidate(&self) {
        let mut latest = self
            .latest
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *latest = None;
    }
}

pub(super) async fn fleet_state(state: super::AppState) -> Result<FleetState, super::ApiError> {
    let machines: Vec<crate::commands::network::MachineInfo> = super::observed_machines(&state)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    let observed_at_ms = crate::events::now_ms();
    let config = crate::config_engine::runtime_global_snapshot()?;
    let engine = config.engine.as_ref().map(|engine| &engine.value);
    let empty = crate::config_engine::EngineFile::default();
    let engine = engine.unwrap_or(&empty);
    let window_machines = machines.clone();
    let window = tokio::task::spawn_blocking(move || {
        crate::window_policy::evaluate(
            observed_at_ms,
            &crate::window_policy::observations(&window_machines),
            crate::window_policy::Terms::policy_projection(),
        )
    });
    let policies = machines
        .iter()
        .map(|machine| engine.machine_policy(&machine.machine_id, &machine.label))
        .collect::<Vec<_>>();
    let pools = engine
        .machine_pools
        .keys()
        .cloned()
        .chain(
            engine
                .machines
                .values()
                .filter_map(|entry| entry.pool.clone()),
        )
        .collect();
    let targets = engine.execution_targets.clone();
    let execution_targets = futures::future::join_all(targets.into_iter().map(|(id, target)| {
        tokio::task::spawn_blocking(move || {
            let observation = crate::execution_target::sample_capacity(id.clone(), target);
            (id, observation)
        })
    }));
    let accounts = tokio::task::spawn_blocking(move || {
        crate::accounts::cached_statuses_for_providers(config.as_ref())
            .into_values()
            .flatten()
            .map(Into::into)
            .collect()
    });
    let (targets, accounts, window) = tokio::join!(execution_targets, accounts, window);
    let window = window
        .map_err(anyhow::Error::from)
        .and_then(std::convert::identity)
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "fleet window policy projection failed");
            Default::default()
        });
    let policies = machines
        .iter()
        .zip(policies)
        .map(|(machine, policy)| {
            let id = &machine.machine_id;
            (id.clone(), FleetMachinePolicy::new(policy, window.get(id)))
        })
        .collect();
    Ok(FleetState {
        observed_at_ms: crate::events::now_ms(),
        machines,
        policies,
        pools,
        execution_targets: targets.into_iter().filter_map(Result::ok).collect(),
        account_quotas: accounts.ok().map(|accounts| AccountQuotas {
            machine_id: state.machine_id.to_string(),
            accounts,
        }),
    })
}
