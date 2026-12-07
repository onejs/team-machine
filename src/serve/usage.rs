use super::{
    ApiError, AppState, cloud_machine_projection, fetch_remote_target_until,
    peer_data_request_with_timeout, require_actor,
};
use crate::authorization::{Action, Actor, Resource};
use crate::commands::usage::{
    FleetUsage, MachineUsageError, OWNER_BUDGET, SessionRows, collect, meter,
};
use crate::federation::{DataRequestKind, PeerFanout, PeerRecord};
use crate::fleet::{self, CapabilityFetchKind, CapabilityTarget, ProjectionState};
use axum::extract::{Query, State};
use axum::{Extension, Json, http::header};
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::Arc;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UsageWindow {
    cutoff_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    before_ms: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum OwnerUsage {
    Rows(Vec<SessionRows>),
    Split { at_ms: u64 },
}

pub(super) fn owner_body(window: UsageWindow) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        window.before_ms.is_none_or(|end| end > window.cutoff_ms),
        "usage before_ms must be after cutoff_ms"
    );
    let rows = collect(window.cutoff_ms, window.before_ms)?;
    encode_owner_rows(&rows, fleet::MAX_FETCH_BODY_BYTES)
}

fn encode_owner_rows(rows: &[SessionRows], max_bytes: usize) -> anyhow::Result<Vec<u8>> {
    let body = serde_json::to_vec(rows)?;
    if body.len() <= max_bytes {
        return Ok(body);
    }
    drop(body);
    let (first, last) = rows
        .iter()
        .flat_map(SessionRows::timestamps)
        .fold((u64::MAX, 0), |(first, last), at| {
            (first.min(at), last.max(at))
        });
    anyhow::ensure!(
        first < last,
        "usage at a single timestamp exceeds the fleet body limit"
    );
    Ok(serde_json::to_vec(&OwnerUsage::Split {
        at_ms: first.midpoint(last) + 1,
    })?)
}

async fn read_usage_pages<F, Fut>(
    window: UsageWindow,
    mut fetch: F,
) -> Result<Vec<SessionRows>, String>
where
    F: FnMut(UsageWindow) -> Fut,
    Fut: Future<Output = Result<OwnerUsage, String>>,
{
    let mut pages = vec![window];
    let mut rows = Vec::new();
    while let Some(page) = pages.pop() {
        match fetch(page).await? {
            OwnerUsage::Rows(page_rows) => rows.extend(page_rows),
            OwnerUsage::Split { at_ms }
                if at_ms > page.cutoff_ms && page.before_ms.is_none_or(|end| at_ms < end) =>
            {
                pages.push(UsageWindow {
                    cutoff_ms: at_ms,
                    ..page
                });
                pages.push(UsageWindow {
                    before_ms: Some(at_ms),
                    ..page
                });
            }
            OwnerUsage::Split { .. } => return Err("owner returned an invalid usage split".into()),
        }
    }
    Ok(rows)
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
    let deadline = tokio::time::Instant::now() + OWNER_BUDGET;
    let remote = stream::iter(owners.into_iter().map(|(id, label, owner)| {
        let state = &state;
        let actor = &actor;
        async move {
            let result = match owner {
                UsageOwner::Cloud(ProjectionState::Complete) => {
                    read_usage_pages(window, |page| {
                        let machine_id = id.clone();
                        async move {
                            fetch_remote_target_until(
                                state,
                                CapabilityTarget {
                                    machine_id,
                                    session_id: None,
                                },
                                CapabilityFetchKind::MachineUsage,
                                serde_json::json!(page),
                                fleet::MAX_FETCH_BODY_BYTES,
                                deadline_ms,
                            )
                            .await
                            .map_err(|error| error.client_message())
                        }
                    })
                    .await
                }
                UsageOwner::Cloud(state) => {
                    Err(format!("fleet projection is {state:?}").to_ascii_lowercase())
                }
                UsageOwner::Peer(Some(peer)) if peer.is_online() => {
                    read_usage_pages(window, |page| {
                        let peer = &peer;
                        async move {
                            let remaining =
                                deadline.saturating_duration_since(tokio::time::Instant::now());
                            if remaining.is_zero() {
                                return Err("owner usage scan timed out".into());
                            }
                            let value = peer_data_request_with_timeout(
                                peer,
                                actor,
                                "__machine_usage__",
                                DataRequestKind::Usage,
                                serde_json::json!(page),
                                remaining,
                            )
                            .await
                            .map_err(|error| error.to_string())?;
                            serde_json::from_value(value)
                                .map_err(|error| format!("decode usage: {error}"))
                        }
                    })
                    .await
                }
                UsageOwner::Peer(_) => Err("machine is offline".into()),
            };
            (id, label, result)
        }
    }))
    .buffer_unordered(fleet::MAX_MACHINES);
    let local = async {
        let result = match tokio::time::timeout(
            OWNER_BUDGET,
            tokio::task::spawn_blocking(move || collect(window.cutoff_ms, window.before_ms)),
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
    let mut rows = Vec::new();
    let mut machines = Vec::new();
    let mut errors = Vec::new();
    for (machine_id, label, result) in std::iter::once(local).chain(remote) {
        match result {
            Ok(machine_rows) => {
                machines.push(label);
                rows.extend(machine_rows);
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
    let sessions = tokio::task::spawn_blocking(move || meter(&rows, window.cutoff_ms))
        .await
        .map_err(|error| ApiError::internal(format!("meter fleet usage: {error}")))?;
    Ok(Json(FleetUsage {
        machines,
        errors,
        sessions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oversized_owner_usage_keeps_cross_page_deduplication() {
        let invocations = [("first", 100, 10), ("replay", 200, 15), ("extra", 200, 25)];
        let read = |window: UsageWindow| -> Vec<SessionRows> {
            invocations
                .iter()
                .filter(|(_, at, _)| {
                    *at >= window.cutoff_ms && window.before_ms.is_none_or(|end| *at < end)
                })
                .map(|(id, at, output)| {
                    serde_json::from_value(serde_json::json!({
                        "id": id,
                        "started_at_ms": at,
                        "label": id,
                        "account": "codex:work",
                        "lane": "lane",
                        "thread": "thread",
                        "agent": "worker",
                        "rows": [{
                            "ts_ms": at,
                            "provider_message_id": if *id == "extra" { "another" } else { "shared" },
                            "input_tokens": 100,
                            "cached_input_tokens": 90,
                            "output_tokens": output,
                            "reasoning_output_tokens": 0,
                        }],
                    }))
                    .unwrap()
                })
                .collect()
        };
        let limit = serde_json::to_vec(&read(UsageWindow {
            cutoff_ms: 200,
            before_ms: None,
        }))
        .unwrap()
        .len();
        let mut windows = Vec::new();
        let rows = read_usage_pages(
            UsageWindow {
                cutoff_ms: 100,
                before_ms: None,
            },
            |page| {
                windows.push((page.cutoff_ms, page.before_ms));
                let body = encode_owner_rows(&read(page), limit).unwrap();
                assert!(body.len() <= limit);
                std::future::ready(Ok(serde_json::from_slice(&body).unwrap()))
            },
        )
        .await
        .unwrap();
        assert_eq!(windows, [(100, None), (100, Some(151)), (151, None)]);
        let sessions = serde_json::to_value(meter(&rows, 100)).unwrap();
        assert_eq!(sessions.as_array().unwrap().len(), 2);
        assert_eq!(sessions[0]["session"], "first");
        assert_eq!(sessions[0]["output_tokens"], 15);
        assert_eq!(sessions[1]["session"], "extra");
        assert_eq!(sessions[1]["output_tokens"], 25);
    }
}
