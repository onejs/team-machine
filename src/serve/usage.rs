use super::{
    ApiError, AppState, cloud_machine_projection, fetch_remote_target_until,
    peer_data_request_with_timeout, require_actor,
};
use crate::authorization::{Action, Actor, Resource};
use crate::commands::usage::{
    FleetUsage, MachineUsageError, OWNER_BUDGET, machine_sessions, merge_machines, name_lanes,
};
use crate::federation::{DataRequestKind, PeerFanout, PeerRecord};
use crate::fleet::{self, CapabilityFetchKind, CapabilityTarget, ProjectionState};
use axum::extract::{Query, State};
use axum::{Extension, Json, http::header};
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UsageWindow {
    cutoff_ms: u64,
}

pub(super) fn owner_body(window: UsageWindow) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&machine_sessions(window.cutoff_ms)?)?)
}

pub(super) async fn owner_handler(
    Extension(actor): Extension<Actor>,
    Query(window): Query<UsageWindow>,
) -> Result<([(header::HeaderName, &'static str); 1], Vec<u8>), ApiError> {
    require_actor(&actor, Action::SessionContentRead, &Resource::Network)?;
    let body = tokio::time::timeout(
        OWNER_BUDGET,
        tokio::task::spawn_blocking(move || owner_body(window)),
    )
    .await
    .map_err(|_| ApiError::gateway_timeout("owner usage scan timed out"))?
    .map_err(|error| ApiError::internal(format!("owner usage scan failed: {error}")))?
    .map_err(ApiError::from)?;
    Ok(([(header::CONTENT_TYPE, "application/json")], body))
}

enum UsageOwner {
    Cloud(ProjectionState),
    Peer(Option<Arc<PeerFanout>>),
}

pub(super) async fn fleet_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(window): Query<UsageWindow>,
) -> Result<Json<FleetUsage>, ApiError> {
    require_actor(&actor, Action::SessionContentRead, &Resource::Network)?;
    // a scan reads every session log in the window on every machine, so callers take turns.
    static SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let _scan = SCAN
        .acquire()
        .await
        .map_err(|error| ApiError::internal(format!("fleet usage scan: {error}")))?;
    let local_id = state.machine_id.as_ref();
    let owners = if crate::cloud_outbox::reads_fleet_projection() {
        let projection = cloud_machine_projection(&state, false)
            .await
            .map_err(ApiError::from)?;
        projection
            .machines
            .into_iter()
            .filter_map(|machine| {
                let id = machine.completeness.machine_id;
                (id != local_id).then(|| {
                    let label = fleet::machine_label(machine.machine.as_ref(), &id);
                    (id, label, UsageOwner::Cloud(machine.completeness.state))
                })
            })
            .collect::<Vec<_>>()
    } else {
        if state.participant {
            return Err(ApiError::gateway_timeout(
                "fleet usage requires the paired coordinator",
            ));
        }
        let peers = state.peers.read().await.clone();
        let paired = tokio::task::spawn_blocking(PeerRecord::load_all)
            .await
            .map_err(|error| ApiError::internal(format!("read paired machines: {error}")))?
            .map_err(ApiError::from)?;
        let mut owners: Vec<_> = paired
            .into_iter()
            .filter(|record| {
                !peers.contains_key(&record.machine_id) && record.machine_id != local_id
            })
            .map(|record| (record.machine_id, record.label, UsageOwner::Peer(None)))
            .collect();
        owners.extend(peers.into_values().map(|peer| {
            (
                peer.machine_id.clone(),
                peer.label(),
                UsageOwner::Peer(Some(peer)),
            )
        }));
        owners
    };
    let deadline_ms = crate::session::now_ms().saturating_add(OWNER_BUDGET.as_millis() as u64);
    let remote = stream::iter(owners.into_iter().map(|(id, label, owner)| {
        let state = &state;
        let actor = &actor;
        async move {
            let result = match owner {
                UsageOwner::Cloud(ProjectionState::Complete) => fetch_remote_target_until(
                    state,
                    CapabilityTarget {
                        machine_id: id.clone(),
                        session_id: None,
                    },
                    CapabilityFetchKind::MachineUsage,
                    serde_json::json!(window),
                    fleet::MAX_FETCH_BODY_BYTES,
                    deadline_ms,
                )
                .await
                .map_err(|error| error.client_message()),
                UsageOwner::Cloud(state) => {
                    Err(format!("fleet projection is {state:?}").to_ascii_lowercase())
                }
                UsageOwner::Peer(Some(peer)) if peer.is_online() => peer_data_request_with_timeout(
                    &peer,
                    actor,
                    "__machine_usage__",
                    DataRequestKind::Usage,
                    serde_json::json!(window),
                    OWNER_BUDGET,
                )
                .await
                .map_err(|error| error.to_string())
                .and_then(|value| {
                    serde_json::from_value(value).map_err(|error| format!("decode usage: {error}"))
                }),
                UsageOwner::Peer(_) => Err("machine is offline".into()),
            };
            (id, label, result)
        }
    }))
    .buffer_unordered(fleet::MAX_MACHINES);
    let local = async {
        let result = match tokio::time::timeout(
            OWNER_BUDGET,
            tokio::task::spawn_blocking(move || machine_sessions(window.cutoff_ms)),
        )
        .await
        {
            Ok(Ok(result)) => result.map_err(|error| format!("{error:#}")),
            Ok(Err(error)) => Err(format!("owner usage scan failed: {error}")),
            Err(_) => Err("owner usage scan timed out".into()),
        };
        (local_id.to_string(), state.machine.current_label(), result)
    };
    let (local, remote) = tokio::join!(local, remote.collect::<Vec<_>>());
    let mut sessions = Vec::new();
    let mut machines = Vec::new();
    let mut errors = Vec::new();
    for (machine_id, label, result) in std::iter::once(local).chain(remote) {
        match result {
            Ok(machine_sessions) => {
                machines.push(label);
                sessions.extend(machine_sessions);
            }
            Err(error) => errors.push(MachineUsageError {
                machine_id,
                label,
                error,
            }),
        }
    }
    machines.sort();
    errors.sort_by(|a, b| (&a.label, &a.machine_id).cmp(&(&b.label, &b.machine_id)));
    let sessions = tokio::task::spawn_blocking(move || name_lanes(merge_machines(sessions)))
        .await
        .map_err(|error| ApiError::internal(format!("name usage lanes: {error}")))??;
    Ok(Json(FleetUsage {
        machines,
        errors,
        sessions,
    }))
}
