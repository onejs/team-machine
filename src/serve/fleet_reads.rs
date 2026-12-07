use super::*;

// --- GET /api/machines -----------------------------------------------------

#[derive(Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct MachineInfo {
    pub(crate) machine_id: String,
    pub(crate) label: String,
    #[serde(rename = "team_machine_version")]
    pub(crate) team_machine_version: Option<String>,
    pub(crate) online: bool,
    pub(crate) restarting: bool,
    pub(crate) last_seen_ms: u64,
    pub(crate) load: Option<crate::machine::MachineLoad>,
    /// Loud PTY retention health. `None` means an older peer has not reported
    /// it, never that retention is healthy.
    pub(crate) retention: Option<crate::retention::RetentionReport>,
    /// "self" for this daemon, "peer" for a federated machine.
    pub(crate) role: &'static str,
    /// resolved agent-placement class from this daemon's engine config. none
    /// when the engine cannot be read or the row is cloud-projected; readers
    /// must treat none as eligible (checked, never skipped).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) placement: Option<crate::config_engine::MachinePlacement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) projection_state: Option<crate::fleet::ProjectionState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) context_status: Option<crate::global_context::ContextStatus>,
    #[serde(skip)]
    pub(crate) launch_admission: Option<crate::sync::machine_resources::LaunchAdmission>,
}

#[derive(Deserialize)]
pub(super) struct FleetSnapshotQuery {
    pub(super) machine: Option<String>,
    #[serde(default)]
    pub(super) ended: bool,
    #[serde(default)]
    pub(super) recent_exited: usize,
    /// See `SessionsQuery::recent_exited_since_ms`.
    #[serde(default)]
    pub(super) recent_exited_since_ms: Option<u64>,
    #[serde(default)]
    pub(super) kind: SessionKindFilter,
    pub(super) scope: Option<String>,
}

#[derive(Serialize)]
pub(super) struct FleetReadHealth {
    pub(super) complete: bool,
    membership_source: String,
    pub(super) machines: Vec<crate::fleet::MachineCompleteness>,
    writer: Json,
}

#[derive(Serialize)]
pub(super) struct FleetDaemonSnapshot {
    pub(super) fleet: FleetReadHealth,
    pub(super) truncated: bool,
    pub(super) machines: Vec<MachineInfo>,
    pub(super) sessions: Vec<SessionView>,
    pub(super) projects: Vec<Json>,
    pub(super) worktrees: Vec<Json>,
}

pub(super) enum FleetHandlerError {
    Api(ApiError),
    Fleet(crate::fleet::FleetError),
}

impl From<ApiError> for FleetHandlerError {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl From<crate::fleet::FleetError> for FleetHandlerError {
    fn from(error: crate::fleet::FleetError) -> Self {
        Self::Fleet(error)
    }
}

impl From<FleetHandlerError> for ApiError {
    fn from(error: FleetHandlerError) -> Self {
        match error {
            FleetHandlerError::Api(error) => error,
            FleetHandlerError::Fleet(error) => fleet_error_to_api(error),
        }
    }
}

impl IntoResponse for FleetHandlerError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::Api(error) => error.into_response(),
            Self::Fleet(error) => {
                let status = match error.code {
                    crate::fleet::FleetErrorCode::UnknownTarget => StatusCode::NOT_FOUND,
                    crate::fleet::FleetErrorCode::AmbiguousTarget => StatusCode::CONFLICT,
                    crate::fleet::FleetErrorCode::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
                    crate::fleet::FleetErrorCode::BoundsExceeded => StatusCode::PAYLOAD_TOO_LARGE,
                    crate::fleet::FleetErrorCode::BadRequest => StatusCode::BAD_REQUEST,
                    crate::fleet::FleetErrorCode::RouteUnavailable => StatusCode::BAD_GATEWAY,
                    crate::fleet::FleetErrorCode::CloudUnconfigured
                    | crate::fleet::FleetErrorCode::SidecarUnavailable
                    | crate::fleet::FleetErrorCode::EnrollmentUnavailable
                    | crate::fleet::FleetErrorCode::WriterUnavailable
                    | crate::fleet::FleetErrorCode::ZeroDisconnected => {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                    crate::fleet::FleetErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
                    crate::fleet::FleetErrorCode::EnqueuedUnacknowledged => {
                        StatusCode::REQUEST_TIMEOUT
                    }
                    crate::fleet::FleetErrorCode::CommandFailed => StatusCode::UNPROCESSABLE_ENTITY,
                    crate::fleet::FleetErrorCode::CommandExpired => StatusCode::GONE,
                };
                (
                    status,
                    axum::Json(crate::fleet::ErrorEnvelope {
                        version: crate::fleet::VERSION,
                        error: &error,
                    }),
                )
                    .into_response()
            }
        }
    }
}

pub(super) fn projected_session_record(mut row: Json) -> Result<SessionRecord, ApiError> {
    let object = row
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("projected session row is not an object"))?;
    for path in ["socket_path", "pty_log_path", "events_path", "summary_path"] {
        object.insert(path.to_string(), Json::String(String::new()));
    }
    // a cloud row its owner published before roster_hidden existed holds
    // null (or lacks the column): the flag is unknown, not visible
    if object.get("roster_hidden").is_none_or(Json::is_null) {
        object.insert("roster_hidden".to_string(), Json::Null);
    }
    if object
        .get("started_at_ms")
        .is_none_or(|value| value.is_null())
    {
        object.insert("started_at_ms".to_string(), Json::from(0_u64));
    }
    if object
        .get("last_state_change_ms")
        .is_none_or(|value| value.is_null())
    {
        let started = object
            .get("started_at_ms")
            .cloned()
            .unwrap_or_else(|| Json::from(0_u64));
        object.insert("last_state_change_ms".to_string(), started);
    }
    if let Some(headline) = object
        .get("latest_summary_headline")
        .and_then(Json::as_str)
        .map(str::to_string)
    {
        object.insert(
            "latest_summary".to_string(),
            serde_json::json!({
                "seq": object.get("latest_summary_seq").and_then(Json::as_u64).unwrap_or(0),
                "ts_ms": object.get("latest_summary_ts_ms").and_then(Json::as_u64).unwrap_or(0),
                "headline": headline,
                "slug": object.get("latest_summary_slug").and_then(Json::as_str).unwrap_or(""),
                "body": object.get("latest_summary_body").and_then(Json::as_str).unwrap_or(""),
                "delta_title": object.get("latest_summary_delta_title").and_then(Json::as_str).unwrap_or(""),
                "suggested_replies": object.get("latest_summary_suggested_replies").cloned().unwrap_or_else(|| serde_json::json!([])),
                "status": object.get("latest_summary_status").and_then(Json::as_str).unwrap_or(""),
                "status_confidence": object.get("latest_summary_status_confidence").and_then(Json::as_f64).unwrap_or(0.0),
                "waiting_on": object.get("latest_summary_waiting_on").and_then(Json::as_str).unwrap_or(""),
            }),
        );
    }
    serde_json::from_value(row)
        .map_err(|error| ApiError::internal(format!("decode projected session row: {error}")))
}

fn projected_machine_load(row: Option<&Json>) -> Option<crate::machine::MachineLoad> {
    let row = row?.as_object()?;
    // a row without the load and core count has no sample to project.
    let load_1m = row.get("load_1m").and_then(Json::as_f64)?;
    let cores = row
        .get("cores")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)))?;
    let battery_percent = row
        .get("battery_percent")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)))
        .map(|value| value.min(100) as u8);
    let memory_pressure = row
        .get("memory_pressure")
        .and_then(Json::as_str)
        .and_then(|value| match value {
            "normal" => Some(crate::machine::MemoryPressureLevel::Normal),
            "warning" => Some(crate::machine::MemoryPressureLevel::Warning),
            "critical" => Some(crate::machine::MemoryPressureLevel::Critical),
            _ => None,
        });
    let cpu_idle_percent = row.get("cpu_idle_percent").and_then(Json::as_f64);
    let gpu_busy_percent = row.get("gpu_busy_percent").and_then(Json::as_f64);
    let memory_available_bytes = row
        .get("memory_available_bytes")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)));
    let disk_free_bytes = row
        .get("disk_free_bytes")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)));
    let home_disk_free_bytes = row
        .get("home_disk_free_bytes")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)));
    let windows = row
        .get("windows")
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    let live_sessions = row
        .get("live_sessions")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)))
        .map(|value| value as u32);
    let sampled_at_ms = row
        .get("sampled_at_ms")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)));

    // the row carries only the quantized 1m load, so the 5m and 15m averages
    // repeat it rather than invent a trend.
    Some(crate::machine::MachineLoad {
        operating_system: None,
        os_version: None,
        load_1m,
        load_5m: load_1m,
        load_15m: load_1m,
        cores,
        battery_percent,
        memory_pressure,
        cpu_idle_percent,
        cpu_idle_5m_percent: None,
        gpu_busy_percent,
        memory_available_bytes,
        disk_free_bytes,
        home_disk_free_bytes,
        console_aqua: None,
        agent_screen_recording: None,
        work_disk_is_home: None,
        storage_volumes: row
            .get("storage")
            .and_then(|storage| storage.get("volumes"))
            .filter(|value| !value.is_null())
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
        // placement reads peers over federation; the row carries no count.
        stalled_volumes: Vec::new(),
        io_stalled_processes: None,
        live_sessions,
        live_remote_sessions: None,
        simulator_claims: None,
        // the zero machine row carries no activity count; placement reads
        // peers over federation, never from this projection.
        active_sessions: None,
        active_remote_sessions: None,
        remote_sessions_by_host: None,
        sampled_at_ms,
        heavy_command_refusals: None,
        windows,
        // the zero row carries no route report; a cloud-projected machine's
        // routes are unknown, never lost.
        routes: None,
    })
}

pub(super) fn projected_machine_info(
    row: Option<&Json>,
    completeness: &crate::fleet::MachineCompleteness,
    self_machine_id: &str,
) -> MachineInfo {
    let machine_id = completeness.machine_id.clone();
    let label = crate::fleet::machine_label(row, &machine_id);
    let online = completeness.state == crate::fleet::ProjectionState::Complete;
    MachineInfo {
        machine_id: machine_id.clone(),
        label,
        team_machine_version: None,
        restarting: row
            .and_then(|row| row.get("daemon_restarting"))
            .and_then(Json::as_bool)
            .unwrap_or(false),
        online,
        last_seen_ms: row
            .and_then(|row| row.get("last_seen_ms"))
            .and_then(Json::as_u64)
            .unwrap_or(0),
        load: projected_machine_load(row),
        retention: None,
        role: if machine_id == self_machine_id {
            "self"
        } else {
            "peer"
        },
        // cloud rows predate placement reporting; none keeps them covered.
        placement: None,
        projection_state: Some(completeness.state),
        context_status: row
            .and_then(|row| row.get("context_status"))
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok()),
        launch_admission: row
            .and_then(|row| row.get("launch_admission"))
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
    }
}

pub(super) async fn cloud_fleet_snapshot(
    state: &AppState,
    actor: &crate::authorization::Actor,
    query: &FleetSnapshotQuery,
) -> Result<FleetDaemonSnapshot, FleetHandlerError> {
    let client = crate::fleet::Client::new(state.fleet_registry.clone());
    let now_ms = crate::session::now_ms();
    let status = client.status(now_ms.saturating_add(2_000)).await?;
    let mut snapshot = client
        .snapshot(&crate::fleet::SnapshotRequest {
            version: crate::fleet::VERSION,
            deadline_ms: now_ms.saturating_add(4_000),
            machines: None,
            sessions: crate::fleet::SessionBounds {
                limit_per_machine: crate::fleet::MAX_SESSIONS_PER_MACHINE,
                cursor: None,
                session_id: None,
            },
            include_self: true,
            allow_truncated: true,
            metadata: crate::fleet::MetadataBounds {
                accounts: false,
                messages_per_session: 0,
            },
        })
        .await?;

    // this machine's rows get the same per-machine bound the peers' rows above
    // get: every live session plus the newest ended ones. an unbounded ended
    // read enriched every archive on the machine (65k on the hub, 55 CPU
    // seconds per snapshot); one machine's full history is
    // `machine_sessions_handler`, which still reads it all.
    let (recent_exited, recent_exited_since_ms) = if query.ended {
        (crate::fleet::MAX_SESSIONS_PER_MACHINE, None)
    } else {
        (query.recent_exited, query.recent_exited_since_ms)
    };
    let local_query = FederatedSessionListRequest {
        scope: query.scope.clone(),
        all: true,
        ended: false,
        recent_exited,
        recent_exited_since_ms,
        kind: query.kind,
        since_ms: None,
        limit: None,
        model: None,
        session: None,
        closed_only: false,
        complete: false,
        lineage: false,
        history_page: None,
    };
    let local_views = local_session_views(state, local_query).await?;
    let local_sessions = local_views
        .into_iter()
        .map(|view| {
            Ok(crate::fleet::ProjectedSession {
                row: serde_json::to_value(&view.record).map_err(ApiError::from_serde)?,
                liveness: view
                    .liveness
                    .unwrap_or_else(|| crate::fleet::Liveness::local(view.live, now_ms)),
                messages: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let local_machine = serde_json::json!({
        "machine_id": state.machine_id.as_ref(),
        "label": state.machine.current_label(),
        "online": true,
        "last_seen_ms": now_ms,
        "role": "self",
    });
    snapshot.overlay_self(state.machine_id.as_ref(), local_machine, local_sessions);

    let selected_machine_id = if let Some(reference) = query.machine.as_deref() {
        let lower = reference.to_ascii_lowercase();
        snapshot
            .machines
            .iter()
            .filter(|machine| {
                machine.completeness.machine_id == reference
                    || crate::fleet::machine_label(
                        machine.machine.as_ref(),
                        &machine.completeness.machine_id,
                    )
                    .to_ascii_lowercase()
                        == lower
            })
            .map(|machine| machine.completeness.machine_id.clone())
            .next()
            .ok_or_else(|| {
                crate::fleet::FleetError::new(
                    crate::fleet::FleetErrorCode::UnknownTarget,
                    format!(
                        "machine not found: {reference}{}",
                        snapshot.unresolved_machines_note()
                    ),
                )
                .with_data(serde_json::json!({
                    "projection_complete": snapshot.complete,
                    "missing_machine_ids": snapshot.missing_machine_ids(),
                }))
            })?
            .into()
    } else {
        None
    };

    if let Some(selected) = selected_machine_id {
        // health describes the requested scope, just like the rows below.
        // self was read from the authoritative local store above, so its
        // cloud writer lease cannot make this local listing incomplete.
        snapshot
            .machines
            .retain(|machine| machine.completeness.machine_id == selected);
        for machine in &mut snapshot.machines {
            if machine.completeness.machine_id == state.machine_id.as_ref() {
                machine.completeness.state = crate::fleet::ProjectionState::Complete;
            }
        }
        snapshot.complete = snapshot
            .machines
            .iter()
            .all(|machine| machine.completeness.state == crate::fleet::ProjectionState::Complete);
    }

    let mut machines = Vec::new();
    let mut sessions = Vec::new();
    let mut projects = Vec::new();
    let mut worktrees = Vec::new();
    for machine in &snapshot.machines {
        machines.push(projected_machine_info(
            machine.machine.as_ref(),
            &machine.completeness,
            state.machine_id.as_ref(),
        ));
        let local = machine.completeness.machine_id == state.machine_id.as_ref();
        if !local {
            projects.extend(machine.projects.clone());
            worktrees.extend(machine.worktrees.clone());
        }
        for projected in &machine.sessions {
            // a single undecodable row (unknown enum variant, schema drift)
            // must never take the whole fleet list away from every reader.
            let record = match projected_session_record(projected.row.clone()) {
                Ok(record) => record,
                Err(error) => {
                    tracing::warn!(
                        machine_id = %machine.completeness.machine_id,
                        error = %error.client_message(),
                        "fleet snapshot: skipping undecodable projected session row",
                    );
                    continue;
                }
            };
            if query
                .scope
                .as_ref()
                .is_some_and(|scope| &record.scope != scope)
                || !query.kind.matches(record.kind)
                || (!query.ended
                    && query.recent_exited == 0
                    && matches!(record.state, crate::state::State::Exited))
            {
                continue;
            }
            let live = projected_session_live(local, projected);
            let mut view = session_view(record, live, local, None);
            view.liveness = Some(projected.liveness.clone());
            if !local {
                view.controls = session_controls(&view.record, false, false);
            }
            sessions.push(view);
        }
    }
    sessions.sort_by_key(|view| view.record.started_at_ms);
    project_session_views_for_actor(actor, &mut sessions);
    Ok(FleetDaemonSnapshot {
        fleet: FleetReadHealth {
            complete: snapshot.complete,
            membership_source: snapshot.membership_source,
            machines: snapshot
                .machines
                .into_iter()
                .map(|machine| machine.completeness)
                .collect(),
            writer: serde_json::to_value(status).map_err(ApiError::from_serde)?,
        },
        truncated: snapshot.truncated,
        machines,
        sessions: redact_response(sessions)?,
        projects: redact_response(projects)?,
        worktrees: redact_response(worktrees)?,
    })
}

pub(super) fn projected_session_live(
    local: bool,
    projected: &crate::fleet::ProjectedSession,
) -> bool {
    if local {
        projected.liveness.state == crate::fleet::LivenessState::Live
    } else {
        projected.liveness.state == crate::fleet::LivenessState::Fresh
            && projected.row.get("live").and_then(Json::as_bool) == Some(true)
    }
}

fn fleet_read_should_degrade(code: crate::fleet::FleetErrorCode) -> bool {
    matches!(
        code,
        crate::fleet::FleetErrorCode::WriterUnavailable
            | crate::fleet::FleetErrorCode::SidecarUnavailable
            | crate::fleet::FleetErrorCode::EnrollmentUnavailable
            | crate::fleet::FleetErrorCode::DeadlineExceeded
    )
}

pub(super) async fn fleet_snapshot_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<FleetSnapshotQuery>,
) -> Result<axum::Json<FleetDaemonSnapshot>, FleetHandlerError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    match cloud_fleet_snapshot(&state, &actor, &query).await {
        Ok(snapshot) => Ok(axum::Json(snapshot)),
        Err(FleetHandlerError::Fleet(error)) if fleet_read_should_degrade(error.code) => Ok(
            axum::Json(degraded_local_fleet_snapshot(&state, &actor, &query, error).await?),
        ),
        Err(error) => Err(error),
    }
}

async fn degraded_local_fleet_snapshot(
    state: &AppState,
    actor: &crate::authorization::Actor,
    query: &FleetSnapshotQuery,
    writer_error: crate::fleet::FleetError,
) -> Result<FleetDaemonSnapshot, FleetHandlerError> {
    let completeness = degraded_machine_completeness(state).await?;
    let expected = completeness
        .iter()
        .map(|machine| machine.machine_id.clone())
        .collect::<Vec<_>>();
    let selected = query.machine.as_deref();
    let local_selected = selected.is_none_or(|reference| {
        reference == state.machine_id.as_ref()
            || reference.eq_ignore_ascii_case(&state.machine.current_label())
    });
    let selected_id = selected.and_then(|reference| {
        if local_selected {
            return Some(state.machine_id.as_ref().to_string());
        }
        expected
            .iter()
            .find(|machine_id| {
                *machine_id == reference
                    || crate::fleet::machine_label(None, machine_id).eq_ignore_ascii_case(reference)
            })
            .cloned()
    });
    if let Some(reference) = selected
        && selected_id.is_none()
    {
        return Err(crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::UnknownTarget,
            format!(
                "machine not found: {reference} (fleet view incomplete: {} have no projection rows)",
                expected.join(", ")
            ),
        )
        .with_data(serde_json::json!({
            "projection_complete": false,
            "missing_machine_ids": expected,
        }))
        .into());
    }
    let mut sessions = if local_selected {
        local_session_views(
            state,
            FederatedSessionListRequest {
                scope: query.scope.clone(),
                all: true,
                ended: query.ended,
                recent_exited: query.recent_exited,
                recent_exited_since_ms: query.recent_exited_since_ms,
                kind: query.kind,
                since_ms: None,
                limit: None,
                model: None,
                session: None,
                closed_only: false,
                complete: false,
                lineage: false,
                history_page: None,
            },
        )
        .await?
    } else {
        Vec::new()
    };
    project_session_views_for_actor(actor, &mut sessions);
    let machines = completeness
        .iter()
        .filter(|machine| {
            selected_id
                .as_deref()
                .is_none_or(|machine_id| machine.machine_id == machine_id)
        })
        .map(|machine| {
            let local_row = (machine.machine_id == state.machine_id.as_ref()).then(|| {
                serde_json::json!({
                    "label": state.machine.current_label(),
                    "last_seen_ms": crate::session::now_ms(),
                })
            });
            projected_machine_info(local_row.as_ref(), machine, state.machine_id.as_ref())
        })
        .collect();
    Ok(FleetDaemonSnapshot {
        fleet: FleetReadHealth {
            complete: false,
            membership_source: "signed_fleet_membership".to_string(),
            machines: completeness,
            writer: serde_json::json!({
                "ready": false,
                "error": writer_error,
            }),
        },
        truncated: false,
        machines,
        sessions: redact_response(sessions)?,
        projects: Vec::new(),
        worktrees: Vec::new(),
    })
}

async fn degraded_machine_completeness(
    state: &AppState,
) -> Result<Vec<crate::fleet::MachineCompleteness>, ApiError> {
    let signed = tokio::task::spawn_blocking(crate::cloud_fleet::local_verified_membership)
        .await
        .map_err(|error| ApiError::internal(format!("fleet membership join: {error}")))?
        .map_err(ApiError::from)?;
    let mut expected = signed
        .map(|signed| {
            signed
                .snapshot
                .machines
                .into_iter()
                .filter(|machine| machine.state == crate::cloud_fleet::FleetMembershipState::Active)
                .map(|machine| machine.encryption_key.machine_id)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !expected
        .iter()
        .any(|machine| machine == state.machine_id.as_ref())
    {
        expected.push(state.machine_id.to_string());
    }
    expected.sort();
    expected.dedup();
    Ok(expected
        .iter()
        .map(|machine_id| crate::fleet::MachineCompleteness {
            machine_id: machine_id.clone(),
            expected: true,
            state: crate::fleet::ProjectionState::Missing,
            cursor: crate::fleet::ProjectionCursor {
                present: false,
                acked_seq: None,
                observed_at_ms: None,
            },
            route: crate::fleet::ProjectionRoute {
                present: false,
                observed_at_ms: None,
                age_ms: None,
                interval_ms: None,
            },
        })
        .collect())
}

async fn cloud_projected_machines(state: &AppState) -> Result<Vec<MachineInfo>, FleetHandlerError> {
    let snapshot = cloud_machine_projection(state, false).await?;
    let context_status = tokio::task::spawn_blocking(crate::global_context::projected_status)
        .await
        .map_err(|error| ApiError::internal(format!("context status join: {error}")))?
        .map_err(ApiError::from)?;
    // This daemon's own state — itself, plus (on a coordinator) every peer
    // holding a live authenticated federation connection right now. That is
    // strictly better evidence of liveness than the cloud projection, which
    // describes REPLICATION completeness, not whether a machine is up. Keeping
    // it is what stops a stopped cloud writer from reporting a fully connected
    // fleet as `online=false last_seen=0`: `projection_state=missing` means
    // "the projection has no row", and rendering that as "the machine is down"
    // turned "I could not ask the cloud" into "they are all down", which also
    // made `tm machine network update` refuse with "no online peers connected".
    let mut direct = build_machines(state).await;
    let local_index = direct
        .iter()
        .position(|machine| machine.role == "self")
        .ok_or_else(|| ApiError::internal("local machine is missing from its daemon state"))?;
    direct[local_index].context_status = Some(context_status);
    Ok(merge_projected_machines(
        snapshot.machines,
        direct,
        state.machine_id.as_ref(),
    ))
}

/// Fold the cloud projection over what this daemon already knows first-hand.
///
/// `direct` carries the machines this daemon can speak for without asking
/// anyone: itself, plus (on a coordinator) every peer holding a live
/// authenticated federation connection. Its liveness wins over the
/// projection's, which reports REPLICATION completeness rather than whether a
/// machine is up. `projection_state` still reports the projection's own view,
/// so a degraded read stays visible without being mistaken for a dead fleet.
pub(super) fn merge_projected_machines(
    projected: Vec<crate::fleet::ProjectedMachine>,
    mut direct: Vec<MachineInfo>,
    self_machine_id: &str,
) -> Vec<MachineInfo> {
    let mut machines = Vec::with_capacity(projected.len() + direct.len());
    for projected in projected {
        let mut info = match direct
            .iter()
            .position(|machine| machine.machine_id == projected.completeness.machine_id)
        {
            Some(index) => direct.remove(index),
            None => projected_machine_info(
                projected.machine.as_ref(),
                &projected.completeness,
                self_machine_id,
            ),
        };
        // Context health for a PEER only ever travels in its projection row —
        // the peer table carries liveness, not context. Keep the row's copy so
        // preferring direct liveness does not blank `[CTX:...]` for a peer that
        // is both connected and projected.
        if info.context_status.is_none() {
            info.context_status = projected
                .machine
                .as_ref()
                .and_then(|row| row.get("context_status"))
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok());
        }
        if info.load.is_none() {
            info.load = projected_machine_load(projected.machine.as_ref());
        }
        info.projection_state = Some(projected.completeness.state);
        machines.push(info);
    }
    // Directly-known machines the projection never listed still belong in the
    // fleet view, carrying their real liveness rather than being dropped.
    for mut known in direct {
        known.projection_state = Some(crate::fleet::ProjectionState::Missing);
        machines.push(known);
    }
    machines.sort_by_key(|machine| (machine.role != "self", machine.label.to_ascii_lowercase()));
    machines
}

pub(super) async fn cloud_machine_projection(
    state: &AppState,
    accounts: bool,
) -> Result<crate::fleet::SnapshotResponse, FleetHandlerError> {
    let now_ms = crate::session::now_ms();
    match crate::fleet::Client::new(state.fleet_registry.clone())
        .snapshot(&crate::fleet::SnapshotRequest {
            version: crate::fleet::VERSION,
            deadline_ms: now_ms.saturating_add(4_000),
            machines: None,
            sessions: crate::fleet::SessionBounds {
                limit_per_machine: 0,
                cursor: None,
                session_id: None,
            },
            include_self: true,
            allow_truncated: true,
            metadata: crate::fleet::MetadataBounds {
                accounts,
                messages_per_session: 0,
            },
        })
        .await
    {
        Ok(snapshot) => Ok(snapshot),
        Err(error) if fleet_read_should_degrade(error.code) => {
            let completeness = degraded_machine_completeness(state).await?;
            Ok(crate::fleet::SnapshotResponse {
                version: crate::fleet::VERSION,
                instance_id: "degraded-local-membership".to_string(),
                complete: false,
                membership_source: "signed_fleet_membership".to_string(),
                truncated: false,
                next_cursor: None,
                machines: completeness
                    .into_iter()
                    .map(|completeness| crate::fleet::ProjectedMachine {
                        completeness,
                        machine: None,
                        sessions: Vec::new(),
                        projects: Vec::new(),
                        worktrees: Vec::new(),
                    })
                    .collect(),
            })
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn build_machines(state: &AppState) -> Vec<MachineInfo> {
    // resolve every record's placement class from the same engine snapshot so
    // readers (notably the phone probe, which skips excluded machines that
    // host nothing) agree with the scheduler on what "excluded" means. an
    // unreadable engine resolves nothing and every record stays covered.
    let engine = crate::config_engine::runtime_global_engine().ok();
    let placement_for = |machine_id: &str, label: &str| {
        engine
            .as_ref()
            .map(|engine| engine.machine_policy(machine_id, label).placement)
    };
    let self_id = state.machine.id().to_string();
    let self_label = state.machine.current_label();
    let now_ms = events::now_ms();
    let local_load = current_machine_load(state).await;
    let mut out = vec![MachineInfo {
        machine_id: self_id.clone(),
        label: self_label.clone(),
        team_machine_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        restarting: false,
        online: true,
        last_seen_ms: events::now_ms(),
        load: local_load,
        retention: Some(crate::retention::report_snapshot()),
        role: "self",
        placement: placement_for(&self_id, &self_label),
        projection_state: None,
        context_status: None,
        launch_admission: None,
    }];
    if state.coordinator {
        let peers = state.peers.read().await;
        for peer in peers.values() {
            let machine_id = peer.machine_id.clone();
            let label = peer.label();
            let mut load = peer.load_snapshot();
            if let Some(load) = load.as_mut() {
                crate::placement::account_for_session_activity(
                    load,
                    peer.sessions.read().await.values(),
                    now_ms,
                );
            }
            out.push(MachineInfo {
                machine_id: machine_id.clone(),
                label: label.clone(),
                team_machine_version: peer.team_machine_version.clone(),
                restarting: false,
                online: peer.is_online(),
                last_seen_ms: peer.last_seen_ms.load(std::sync::atomic::Ordering::SeqCst),
                load,
                retention: peer.retention_report(),
                role: "peer",
                placement: placement_for(&machine_id, &label),
                projection_state: None,
                context_status: None,
                launch_admission: None,
            });
        }
        // A dropped link deregisters the peer, but its rows must stay: Zero
        // prunes every machine outside this set (and their sessions with it),
        // so omitting a flap-down peer erased whole lanes from the phone.
        // Paired-but-unconnected peers report offline from the pairing record
        // until they reconnect or are unpaired (which prunes them for real).
        let connected: std::collections::HashSet<String> = peers.keys().cloned().collect();
        drop(peers);
        let paired = tokio::task::spawn_blocking(crate::federation::PeerRecord::load_all)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        for record in paired {
            if connected.contains(&record.machine_id)
                || out.iter().any(|m| m.machine_id == record.machine_id)
            {
                continue;
            }
            let placement = placement_for(&record.machine_id, &record.label);
            // the link's drop is when this daemon last saw the peer.
            let last_seen_ms = state
                .peer_drops
                .lock()
                .ok()
                .and_then(|drops| drops.get(&record.machine_id).map(|(_, at_ms)| *at_ms))
                .unwrap_or(0);
            out.push(MachineInfo {
                machine_id: record.machine_id,
                label: record.label,
                team_machine_version: None,
                restarting: false,
                online: false,
                last_seen_ms,
                load: None,
                retention: None,
                role: "peer",
                placement,
                projection_state: None,
                context_status: None,
                launch_admission: None,
            });
        }
    }
    out
}

pub(crate) async fn current_machine_load(state: &AppState) -> Option<crate::machine::MachineLoad> {
    #[cfg(debug_assertions)]
    let mock_idle = state.load_governor.mock_cpu_idle();
    #[cfg(not(debug_assertions))]
    let mock_idle = None;
    let machine = state.machine.clone();
    let (sampled_stamp, mut load) = state
        .local_machine_samples
        .get(mock_idle, || {
            let read = tokio::task::spawn_blocking(move || {
                let stamp = crate::windows::current_state_stamp();
                sample_machine_load_for(&machine, mock_idle).map(|load| (stamp, load))
            });
            async move { read.await.ok().flatten() }
        })
        .await?;
    // window transitions rewrite windows/state.json atomically; refresh only
    // the cheap window summary so pooled placement sees a release at once
    // without re-sampling CPU/disk/sessions on every poll.
    let stamp = crate::windows::current_state_stamp();
    if stamp != sampled_stamp {
        let fresh = current_local_windows(state, stamp).await;
        if fresh != load.windows {
            load.windows = fresh;
            load.sampled_at_ms = Some(events::now_ms());
        }
    }
    Some(load)
}

fn alert_missing_console_aqua(host: &str, aqua: Option<bool>) {
    let Ok(dir) = crate::paths::state_dir() else {
        return;
    };
    let marker = dir.join("console-aqua-missing");
    match aqua {
        Some(false) => {
            if marker.exists() {
                return;
            }
            let request = crate::commands::alert::AlertRequest {
                require_coordinator: false,
                title: format!("{host}: console has no live Aqua session"),
                message: format!(
                    "{host}'s console is at the login window, so GUI and simulator jobs cannot draw. Restoring it needs a console login."
                ),
                tier: crate::commands::alert::AlertTier::Strong,
                severity: Some(crate::commands::alert::AlertSeverity::Warn),
                session_id: None,
                session_label: None,
                machine: Some(host.to_string()),
                project: None,
                reference: None,
            };
            if crate::commands::alert::mail_machine_agent_keyed(
                &request,
                "console-aqua",
                Some(&format!("console-aqua:{host}")),
            )
            .is_ok()
            {
                let _ = std::fs::write(marker, b"");
            }
        }
        Some(true) => {
            let _ = std::fs::remove_file(marker);
        }
        None => {}
    }
}

fn sample_local_windows(
    windows: crate::windows::WindowState,
    policy: &crate::config_engine::MachinePolicy,
    windows_config: &crate::config_engine::WindowsSettings,
) -> Option<crate::machine::WindowSummary> {
    let heavy_live_agents = policy
        .heavy_limits
        .and_then(|_| session::count_live_agents().ok());
    let paused_jobs = crate::governor::paused_jobs().ok()?;
    let mut summary = crate::windows::summarize(
        &windows,
        policy,
        crate::emulators::heavy_occupants(policy),
        windows_config.narrow_grants_per_slot,
        paused_jobs,
    );
    // placement and the gate both lend reservations with recent idle evidence.
    let now_ms = events::now_ms();
    let lent = windows.lent_to_heavy(
        now_ms,
        windows_config.idle_heavy_lend_ms,
        windows_config.idle_heavy_sample_ms.saturating_mul(2),
    );
    summary.heavy_reserved_cores =
        crate::windows::reserved_heavy_cores_beside(&windows, &lent, now_ms);
    summary.heavy_admission_counts =
        heavy_live_agents.map(|agents| crate::windows::heavy_admission_counts(&windows, agents));
    summary.heavy_memory_full = crate::windows::heavy_memory_full(&windows, policy);
    Some(summary)
}

pub(super) async fn current_local_windows(
    state: &AppState,
    stamp: Option<crate::windows::StateStamp>,
) -> Option<crate::machine::WindowSummary> {
    let machine = state.machine.clone();
    state
        .local_window_samples
        .get(stamp, || {
            let read = tokio::task::spawn_blocking(move || {
                let engine = crate::config_engine::runtime_global_engine().ok()?;
                let policy = engine.machine_policy(machine.id(), &machine.current_label());
                let windows = crate::windows::snapshot().ok()?;
                sample_local_windows(windows, &policy, &engine.windows)
            });
            async move { read.await.ok().flatten() }
        })
        .await
}

pub(super) fn sample_machine_load_for(
    machine: &crate::machine::Machine,
    _mock_cpu_idle: Option<f64>,
) -> Option<crate::machine::MachineLoad> {
    let refusals = paths::read_heavy_refusals();
    let refusal_count = (refusals > 0).then_some(refusals);
    // placement tests steer ranking with a fixed load; debug builds only, and
    // only under a disposable state home.
    #[cfg(debug_assertions)]
    if let (Some(home), Ok(raw)) = (
        std::env::var_os("TM_HOME"),
        std::env::var("TM_TEST_MACHINE_LOAD_JSON"),
    ) && require_disposable_state_home(std::path::Path::new(&home), "load fixture").is_ok()
        && let Ok(mut fixture) = serde_json::from_str::<crate::machine::MachineLoad>(&raw)
    {
        fixture.operating_system = Some(std::env::consts::OS.into());
        fixture.sampled_at_ms = Some(events::now_ms());
        if fixture.heavy_command_refusals.is_none() {
            fixture.heavy_command_refusals = refusal_count;
        }
        return Some(fixture);
    }
    let mut load = crate::machine::current_load()?;
    load.agent_screen_recording = crate::commands::permissions::sample_agent_screen_recording();
    alert_missing_console_aqua(&machine.current_label(), load.console_aqua);
    let engine = crate::config_engine::runtime_global_engine().ok()?;
    let mut policy = engine.machine_policy(machine.id(), &machine.current_label());
    load.stalled_volumes = crate::storage_admission::read(&policy);
    crate::storage_admission::apply_fallback(&mut policy, &load.stalled_volumes).ok()?;
    if load.stalled_volumes.is_empty() || policy.storage_fallback_root.is_some() {
        // a missing configured volume cannot admit work using home's capacity.
        let work_volume = crate::windows::job_volume(&policy).ok()?;
        load.disk_free_bytes = Some(crate::machine::disk_free_bytes_at(&work_volume)?);
        load.work_disk_is_home = std::env::var_os("HOME")
            .and_then(|home| tm_machine::storage::filesystem_id_at(std::path::Path::new(&home)))
            .zip(tm_machine::storage::filesystem_id_at(&work_volume))
            .map(|(home, work)| home == work);
    } else {
        load.disk_free_bytes = None;
        load.work_disk_is_home = None;
    }
    // every load reader uses current owner records, including starts hydrating
    // their checkout and exits that precede the next fanout reconciliation.
    let active_window_ms = engine.placement.active_window_ms;
    // an unreadable owner directory (a record mid-rewrite on a busy host)
    // leaves the session counts unknown; it never drops the whole sample, since
    // a machine with no sample is refused as capacity.
    let counts = session::list_stored_live_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .ok()
    .map(|records| {
        let now_ms = events::now_ms();
        let mut live = 0u32;
        let mut live_remote = 0u32;
        let mut active = 0u32;
        let mut remote = 0u32;
        let mut remote_by_host = std::collections::BTreeMap::<String, u32>::new();
        for record in &records {
            if session::is_mirror_record_live(record) && session::is_record_live(record) {
                live = live.saturating_add(1);
                live_remote =
                    live_remote.saturating_add(u32::from(record.execution_target.is_some()));
                let weighs =
                    crate::placement::weighs_on_placement(record, now_ms, active_window_ms);
                active = active.saturating_add(u32::from(weighs));
                if weighs && let Some(target) = &record.execution_target {
                    remote = remote.saturating_add(1);
                    if let Some(host) = target.state.get("host").and_then(Json::as_str) {
                        let host = host.rsplit('@').next().unwrap_or(host);
                        *remote_by_host.entry(host.into()).or_default() += 1;
                    }
                }
            }
        }
        (live, live_remote, active, remote, remote_by_host)
    });
    if let Some((live, live_remote, active, remote, remote_by_host)) = counts {
        load.live_sessions = Some(live);
        load.live_remote_sessions = Some(live_remote);
        load.active_sessions = Some(active);
        load.active_remote_sessions = Some(remote);
        load.remote_sessions_by_host = Some(remote_by_host);
    }
    load.simulator_claims = crate::session_resources::read_sim_claims()
        .ok()
        .and_then(|claims| u32::try_from(claims.len()).ok());
    load.sampled_at_ms = Some(events::now_ms());
    load.heavy_command_refusals = refusal_count;
    load.routes = Some(crate::routes::sample());
    load.windows = crate::windows::load_snapshot(&policy, &engine.windows)
        .ok()
        .and_then(|windows| sample_local_windows(windows, &policy, &engine.windows));
    // Fake-load hook: debug builds only, so no production code path can fake
    // load samples. The endpoint writer additionally requires an isolated daemon.
    #[cfg(debug_assertions)]
    if let Some(mock_idle) = _mock_cpu_idle {
        load.cpu_idle_percent = Some(mock_idle);
        load.cpu_idle_5m_percent = Some(mock_idle);
    }
    crate::hooks::observe_pressure(machine.id(), &load, &policy);
    Some(load)
}

pub(super) async fn observed_machines(state: &AppState) -> Result<Vec<MachineInfo>, ApiError> {
    if state.reads_fleet_from_cloud() {
        return cloud_projected_machines(state)
            .await
            .map_err(ApiError::from);
    }
    Ok(build_machines(state).await)
}

pub(crate) async fn current_fleet_state(
    state: &AppState,
) -> Result<crate::fleet_state::FleetState, ApiError> {
    state
        .fleet_samples
        .get(crate::windows::current_state_stamp(), || {
            let read = tokio::spawn(machine_sample::fleet_state(state.clone()));
            async move {
                read.await
                    .map_err(|error| ApiError::internal(error.to_string()))?
            }
        })
        .await
}

#[derive(Deserialize)]
pub(super) struct MachinesQuery {
    #[serde(default)]
    pub(super) state: bool,
}

/// `GET /api/machines` — a coordinator's direct federation view, or the
/// signed cloud fleet on a participant that cannot own peer sockets.
#[utoipa::path(get, path = "/api/machines", tag = "federation",
    params(("state" = Option<bool>, Query, description = "return the sampled fleet state")),
    responses((status = 200, description = "Machine list, or fleet state when state=true", body = Vec<MachineInfo>)))]
pub(super) async fn machines_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<MachinesQuery>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    if query.state {
        let mut snapshot = current_fleet_state(&state).await?;
        if !crate::authorization::authorize(
            &actor,
            crate::authorization::Action::AccountRead,
            &crate::authorization::Resource::machine(state.machine_id.as_ref()),
            events::now_ms(),
        )
        .allowed
        {
            snapshot.account_quotas = None;
        }
        return Ok(axum::Json(snapshot).into_response());
    }
    Ok(axum::Json(observed_machines(&state).await?).into_response())
}

/// The machine list placement ranks. A launch that names its machine is a
/// requirement, and a peer whose link closed in the last minute is
/// reconnecting (its own daemon restarting for a deploy, a stalled write torn
/// down), not gone: t-mvgnqr3o-1zvp0 refused `--machine primary-64` as offline in
/// the 2s between its deploy restart and its second reconnect, and an
/// immediate retry launched. So an explicit machine inside that window gets
/// [`PEER_RECONNECT_GRACE`] to register before it is called offline, the same
/// grace commands to a session on a reconnecting peer already take. A
/// machine gone longer, or never connected, is refused at once.
async fn build_machines_awaiting_reconnect(
    state: &AppState,
    explicit: Option<&str>,
) -> Vec<MachineInfo> {
    let deadline = tokio::time::Instant::now() + PEER_RECONNECT_GRACE;
    loop {
        let registered = state.peer_registered.notified();
        tokio::pin!(registered);
        registered.as_mut().enable();
        let machines = build_machines(state).await;
        let Some(explicit) = explicit else {
            return machines;
        };
        match explicit_peer_verdict(state, &machines, explicit).await {
            ExplicitPeerVerdict::Settled => return machines,
            // a registration landed after the snapshot read this peer: the
            // snapshot is the stale side, so read it again.
            ExplicitPeerVerdict::Rebuild => {}
            ExplicitPeerVerdict::Reconnecting => {
                if tokio::time::Instant::now() >= deadline {
                    return machines;
                }
                let _ = tokio::time::timeout_at(deadline, registered).await;
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExplicitPeerVerdict {
    /// the snapshot's row for the named machine stands.
    Settled,
    /// the named peer is live now although the snapshot shows it offline.
    Rebuild,
    /// the named peer's link closed recently and has not registered again.
    Reconnecting,
}

/// Judge the named machine's offline row against the registry as it is now,
/// never against the snapshot alone: `build_machines` releases the peer lock
/// before it awaits the paired records, so a peer can register while the
/// snapshot is still being built. A connected peer that went silent is not
/// reconnecting; only a deregistered link, closed recently, is.
pub(super) async fn explicit_peer_verdict(
    state: &AppState,
    machines: &[MachineInfo],
    explicit: &str,
) -> ExplicitPeerVerdict {
    let Some(named) = machines.iter().find(|machine| {
        machine.role == "peer"
            && !machine.online
            && (machine.machine_id == explicit || machine.label.eq_ignore_ascii_case(explicit))
    }) else {
        return ExplicitPeerVerdict::Settled;
    };
    match state.peers.read().await.get(&named.machine_id) {
        Some(peer) if peer.is_online() => ExplicitPeerVerdict::Rebuild,
        Some(_) => ExplicitPeerVerdict::Settled,
        None if peer_link_dropped_recently(state, &named.machine_id) => {
            ExplicitPeerVerdict::Reconnecting
        }
        None => ExplicitPeerVerdict::Settled,
    }
}

pub(super) fn peer_link_dropped_recently(state: &AppState, machine_id: &str) -> bool {
    if booted_recently(state) {
        return true;
    }
    let now = crate::session::now_ms();
    state.peer_drops.lock().is_ok_and(|drops| {
        drops
            .get(machine_id)
            .is_some_and(|(_, at_ms)| now.saturating_sub(*at_ms) < PEER_RECENT_DROP_MS)
    })
}

/// Return checkout and runner eligibility from the cached inventory, ranked
/// with the current engine placement policy. The target remains
/// the authority at launch time; this is a measured, explainable decision.
pub(super) async fn placement_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(mut request): axum::Json<crate::placement::PlacementRequest>,
) -> Result<axum::Json<crate::placement::PlacementDecision>, ApiError> {
    if state.participant {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "fleet placement requires the coordinator's live machine and checkout inventory; a participant cannot rank local pairing records".into(),
        });
    }
    // Project inventory stores canonical Git paths. Normalize an existing
    // caller path for comparison (macOS /tmp -> /private/tmp) while the spawn
    // request keeps the caller's original cwd for the target to validate.
    if let Ok(canonical) = std::fs::canonicalize(&request.cwd) {
        request.cwd = canonical.to_string_lossy().into_owned();
    }
    let engine = crate::config_engine::runtime_global_engine()
        .map_err(|error| ApiError::internal(format!("load placement policy: {error:#}")))?;
    let machines =
        build_machines_awaiting_reconnect(&state, request.explicit_machine.as_deref()).await;
    let launch_state = {
        let mut observation = current_fleet_state(&state).await?;
        observation.machines = machines.iter().cloned().map(Into::into).collect();
        for machine in &observation.machines {
            observation
                .policies
                .entry(machine.machine_id.clone())
                .or_insert_with(|| {
                    crate::fleet_state::FleetMachinePolicy::new(
                        engine.machine_policy(&machine.machine_id, &machine.label),
                        None,
                    )
                });
        }
        observation
    };
    let local_machine_id = state.machine.id().to_string();
    // the local rows come from the same background-built snapshot peers
    // answer from. rebuilding them here ran a git process per project and a
    // config resolution per checkout on every launch, which stalled `tm run`
    // for seconds to minutes on a loaded host.
    let (local_projects, local_worktrees, local_catalogs, local_catalog_error) =
        tokio::task::spawn_blocking({
            let machine_id = local_machine_id.clone();
            let cwd = request.cwd.clone();
            move || {
                let (mut projects, mut worktrees, catalogs, catalog_error) =
                    match local_inventory_snapshot() {
                        Ok(inventory) => (
                            inventory.projects,
                            inventory.worktrees,
                            inventory.agent_catalogs,
                            inventory.agent_catalogs_error,
                        ),
                        Err(error) => (
                            Vec::new(),
                            Vec::new(),
                            None,
                            Some(format!("local inventory: {error:#}")),
                        ),
                    };
                // an unreadable checkout is not a placement target; the plain
                // request cwd pushed below keeps its own contract.
                worktrees.retain(|worktree| {
                    !projects.iter().any(|project| {
                        project.is_unreadable_checkout()
                            && project.project_id == worktree.project_id
                    })
                });
                projects.retain(|project| !project.is_unreadable_checkout());
                if std::path::Path::new(&cwd).is_dir()
                    && !projects
                        .iter()
                        .any(|project| std::path::Path::new(&cwd).starts_with(&project.cwd))
                {
                    projects.push(crate::projects::ProjectRecord::derive(
                        std::path::Path::new(&cwd),
                        Some(&machine_id),
                    ));
                }
                (projects, worktrees, catalogs, catalog_error)
            }
        })
        .await
        .map_err(|error| ApiError::internal(format!("read local placement inventory: {error}")))?;
    let inventories = state.peer_inventories.read().await;
    let candidates = machines
        .into_iter()
        .map(|machine| {
            let (peer_projects, peer_worktrees);
            let (projects, worktrees, catalogs, catalog_error) =
                if machine.machine_id == local_machine_id {
                    (
                        &local_projects,
                        &local_worktrees,
                        local_catalogs.as_ref(),
                        local_catalog_error.clone(),
                    )
                } else if let Some(inventory) = inventories.get(&machine.machine_id) {
                    let (catalogs, catalog_error) = if inventory.agent_catalogs.is_none() {
                        tracing::warn!(
                            "placement candidate {}: peer inventory holds no agent/runner catalogs",
                            machine.label
                        );
                        (
                            None,
                            Some("peer reported no agent/runner catalog".to_string()),
                        )
                    } else {
                        (inventory.agent_catalogs.as_ref(), None)
                    };
                    peer_projects = inventory
                        .projects
                        .iter()
                        .filter(|project| !project.is_unreadable_checkout())
                        .cloned()
                        .collect::<Vec<_>>();
                    // drop only the trees of the unreadable rows; trees of other
                    // projects, including ones this inventory has no row for, stay.
                    peer_worktrees = inventory
                        .worktrees
                        .iter()
                        .filter(|worktree| {
                            !inventory.projects.iter().any(|project| {
                                project.is_unreadable_checkout()
                                    && project.project_id == worktree.project_id
                            })
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    (&peer_projects, &peer_worktrees, catalogs, catalog_error)
                } else {
                    return crate::placement::CandidateInput {
                        machine_id: machine.machine_id,
                        label: machine.label,
                        online: machine.online,
                        last_seen_ms: machine.last_seen_ms,
                        load: machine.load.clone(),
                        inventory_error: Some("peer inventory has not been read".into()),
                        project_paths: Vec::new(),
                        worktree_paths: Vec::new(),
                        git_paths: Vec::new(),
                        cwd_confirmed: false,
                        mapped_cwd: None,
                        mapped_has_git: false,
                        catalog: None,
                        catalog_error: Some("no peer inventory".to_string()),
                    };
                };
            let requested_cwd = std::path::Path::new(&request.cwd);
            // The caller cwd lives on another machine's disk, so with a
            // project identity the same-project checkout is found by root
            // commit (never by path prefix); without one, keep the legacy
            // literal-path match for older callers and non-repo cwds.
            let mapped = request
                .project
                .as_ref()
                .and_then(|identity| identity.map_checkout(projects));
            let project_id = request
                .project
                .as_ref()
                .and_then(|identity| {
                    projects
                        .iter()
                        .find(|project| {
                            project.root_commit.as_deref() == Some(identity.root_commit.as_str())
                        })
                        .map(|project| project.project_id.as_str())
                })
                .or_else(|| {
                    projects
                        .iter()
                        .find(|project| {
                            requested_cwd.starts_with(&project.cwd)
                                || project
                                    .git_root
                                    .as_deref()
                                    .is_some_and(|root| requested_cwd.starts_with(root))
                        })
                        .map(|project| project.project_id.as_str())
                })
                .or_else(|| {
                    worktrees
                        .iter()
                        .find(|worktree| requested_cwd.starts_with(&worktree.path))
                        .map(|worktree| worktree.project_id.as_str())
                });
            let catalog = catalogs.and_then(|catalogs| {
                catalogs
                    .iter()
                    .find(|entry| entry.project_id.as_deref() == project_id)
                    .or_else(|| catalogs.iter().find(|entry| entry.project_id.is_none()))
                    .map(|entry| entry.catalog.clone())
            });
            let is_local = machine.machine_id == local_machine_id;
            let inventory_error = (!is_local)
                .then(|| {
                    inventories
                        .get(&machine.machine_id)
                        .and_then(PeerInventory::placement_error)
                })
                .flatten();
            crate::placement::CandidateInput {
                machine_id: machine.machine_id,
                label: machine.label,
                online: machine.online,
                last_seen_ms: machine.last_seen_ms,
                load: machine.load.clone(),
                inventory_error,
                project_paths: projects
                    .iter()
                    .flat_map(|project| {
                        std::iter::once(project.cwd.clone()).chain(project.git_root.clone())
                    })
                    .filter(|_| !is_local || requested_cwd.is_dir())
                    .collect(),
                worktree_paths: worktrees
                    .iter()
                    .filter(|worktree| {
                        !worktree.worktree_deleted && (!is_local || requested_cwd.is_dir())
                    })
                    .map(|worktree| worktree.path.clone())
                    .collect(),
                git_paths: projects
                    .iter()
                    .filter_map(|project| project.git_root.clone())
                    .chain(
                        worktrees
                            .iter()
                            .filter_map(|worktree| worktree.git_root.clone()),
                    )
                    .collect(),
                cwd_confirmed: is_local && requested_cwd.is_dir(),
                mapped_cwd: mapped
                    .as_ref()
                    .map(|mapped| mapped.cwd.to_string_lossy().into_owned()),
                mapped_has_git: mapped.as_ref().is_some_and(|mapped| mapped.has_git),
                catalog,
                catalog_error,
            }
        })
        .collect();
    let person =
        crate::events::ActionActor::from(&actor).speaks_for_a_person() && !request.staffing;
    let decision = tokio::task::spawn_blocking(move || {
        let role = crate::placement::LaunchRole::for_actor(&actor, person);
        if person {
            return Ok(crate::placement::rank_for_person(
                &request,
                &engine,
                candidates,
                crate::events::now_ms(),
            ));
        }
        crate::placement::rank_decided(&request, &engine, &launch_state, candidates, role)
            .map_err(|error| format!("{error:#}"))
    })
    .await
    .map_err(|error| ApiError::internal(format!("rank placement: {error}")))?
    .map_err(ApiError::internal)?;
    Ok(axum::Json(decision))
}

/// `GET /api/placement/ranking` — this daemon's cached placement ranking,
/// which participants merge so their heavy-command hook sees the fleet.
#[utoipa::path(get, path = "/api/placement/ranking", tag = "placement",
    responses((status = 200, description = "cached placement ranking")))]
pub(super) async fn placement_ranking_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<tm_machine::machine::CachedPlacementRanking>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    tm_machine::machine::read_fresh_placement_cache(events::now_ms())
        .map(axum::Json)
        .map_err(ApiError::not_found)
}

/// Start a background fetch of the coordinator's ranking once the last attempt
/// is older than [`COORDINATOR_PLACEMENT_TTL`]; the tick never waits on it.
async fn refresh_coordinator_placement(state: &AppState) {
    if !state.participant {
        return;
    }
    {
        let mut cache = state.coordinator_placement.write().await;
        if cache
            .as_ref()
            .is_some_and(|entry| entry.attempted_at.elapsed() <= COORDINATOR_PLACEMENT_TTL)
        {
            return;
        }
        let previous = cache.take().and_then(|entry| entry.ranking);
        *cache = Some(CoordinatorPlacementCache {
            attempted_at: Instant::now(),
            ranking: previous,
        });
    }
    let slot = Arc::clone(&state.coordinator_placement);
    tokio::spawn(async move {
        let fetched = tokio::task::spawn_blocking(|| {
            let network = crate::federation::Network::load().ok().flatten()?;
            crate::commands::federated::DaemonClient::from_network(&network)
                .ok()?
                .get_json_with_timeout::<tm_machine::machine::CachedPlacementRanking>(
                    "/api/placement/ranking",
                    Duration::from_secs(5),
                )
                .inspect_err(|error| {
                    tracing::warn!("coordinator placement ranking fetch failed: {error:#}")
                })
                .ok()
        })
        .await
        .ok()
        .flatten();
        if let Some(entry) = slot.write().await.as_mut() {
            entry.ranking = fetched;
        }
    });
}

pub(super) async fn update_cached_placement_ranking(state: &AppState) {
    refresh_coordinator_placement(state).await;
    let (policy, machine_pools, machine_policies) = crate::config_engine::runtime_global_engine()
        .map(|engine| (engine.placement, engine.machine_pools, engine.machines))
        .unwrap_or_default();
    let machines: Vec<crate::commands::network::MachineInfo> = build_machines(state)
        .await
        .into_iter()
        .map(Into::into)
        .collect();
    let local_machine_id = state.machine.id().to_string();
    let local_machine_label = state.machine.current_label().to_string();
    let local_load = current_machine_load(state).await;
    let now_ms = crate::events::now_ms();
    let evaluated = tokio::task::spawn_blocking(move || {
        let decisions = crate::window_policy::evaluate(
            now_ms,
            &crate::window_policy::observations(&machines),
            Default::default(),
        );
        decisions.map(|decisions| (machines, decisions))
    })
    .await;
    let (machines, decisions) = match evaluated {
        Ok(Ok(rows)) => rows,
        Ok(Err(error)) => {
            tracing::warn!(%error, "window policy could not refresh placement ranking");
            return;
        }
        Err(error) => {
            tracing::warn!(%error, "window policy ranking evaluation did not finish");
            return;
        }
    };
    let local_decision = decisions.get(&local_machine_id);
    if let Some(decision) = local_decision {
        crate::hooks::observe_load_pressure(
            &local_machine_id,
            local_load.as_ref().and_then(|load| load.sampled_at_ms),
            decision.load_per_core_pressure,
        );
    }

    let local_projects = {
        let machine_id = local_machine_id.clone();
        tokio::task::spawn_blocking(move || {
            let mut projects = crate::projects::configured_projects(Some(&machine_id));
            projects.retain(|project| !project.is_unreadable_checkout());
            projects
        })
        .await
        .unwrap_or_default()
    };

    let inventories = state.peer_inventories.read().await;
    let mut cached_candidates = Vec::new();

    let empty_projects: Vec<crate::projects::ProjectRecord> = Vec::new();
    for machine in machines {
        let peer_projects;
        let projects = if machine.machine_id == local_machine_id {
            &local_projects
        } else if let Some(inventory) = inventories.get(&machine.machine_id).filter(|inventory| {
            inventory.refreshed_at.elapsed() <= std::time::Duration::from_secs(90)
        }) {
            peer_projects = inventory
                .projects
                .iter()
                .filter(|project| !project.is_unreadable_checkout())
                .cloned()
                .collect::<Vec<_>>();
            &peer_projects
        } else {
            &empty_projects
        };

        let candidate_projects: Vec<tm_machine::machine::CachedProject> = projects
            .iter()
            .map(|p| tm_machine::machine::CachedProject {
                name: p.name.clone(),
                cwd: p.cwd.clone(),
                git_root: p.git_root.clone(),
                root_commit: p.root_commit.clone(),
            })
            .collect();

        let project_paths: Vec<String> = projects
            .iter()
            .flat_map(|p| std::iter::once(p.cwd.clone()).chain(p.git_root.clone()))
            .collect();

        let capacity = crate::placement::capacity_score_with_pools(
            &crate::placement::CandidateInput {
                machine_id: machine.machine_id.clone(),
                label: machine.label.clone(),
                online: machine.online,
                last_seen_ms: machine.last_seen_ms,
                load: machine.load.clone(),
                inventory_error: None,
                project_paths: Vec::new(),
                worktree_paths: Vec::new(),
                git_paths: Vec::new(),
                cwd_confirmed: false,
                mapped_cwd: None,
                mapped_has_git: false,
                catalog: None,
                catalog_error: None,
            },
            &policy,
            &machine_pools,
            &machine_policies,
            now_ms,
            &local_machine_id,
            None,
            false,
        )
        .and_then(|capacity| {
            match decisions
                .get(&machine.machine_id)
                .and_then(|decision| decision.wait())
            {
                Some(reason) => Err(reason.to_owned()),
                None => Ok(capacity),
            }
        });
        let (score, eligible, reason) = match capacity {
            Ok((score, reason)) => (Some(score), true, reason),
            Err(reason) => (None, false, reason),
        };

        let last_resort = crate::placement::is_last_resort_with_pools(
            &policy,
            &machine_pools,
            &machine_policies,
            &machine.machine_id,
            &machine.label,
        );
        cached_candidates.push(tm_machine::machine::CachedCandidate {
            last_resort,
            heavy_blocker: machine
                .load
                .as_ref()
                .and_then(|l| l.windows)
                .and_then(|w| w.heavy_blocker_at(now_ms)),
            machine_id: machine.machine_id,
            label: machine.label,
            online: machine.online,
            cpu_idle_percent: machine.load.as_ref().and_then(|l| l.cpu_idle_percent),
            cores: machine.load.as_ref().map(|l| l.cores).unwrap_or(0),
            live_sessions: machine
                .load
                .as_ref()
                .and_then(|l| l.live_sessions)
                .unwrap_or(0),
            eligible,
            score,
            reason,
            project_paths,
            projects: candidate_projects,
        });
    }
    // a participant knows only itself; peers come from the coordinator's view,
    // while the fresh rows above replace the coordinator's copies of them.
    if let Some(ranking) = state
        .coordinator_placement
        .read()
        .await
        .as_ref()
        .and_then(|entry| entry.ranking.as_ref())
        .filter(|ranking| {
            now_ms.saturating_sub(ranking.updated_at_ms)
                <= tm_machine::machine::PLACEMENT_CACHE_FRESH_MS
        })
    {
        let known: HashSet<String> = cached_candidates
            .iter()
            .map(|candidate| candidate.machine_id.clone())
            .collect();
        cached_candidates.extend(
            ranking
                .candidates
                .iter()
                .filter(|candidate| !known.contains(&candidate.machine_id))
                .cloned(),
        );
    }

    cached_candidates.sort_by(|left, right| {
        right
            .eligible
            .cmp(&left.eligible)
            .then_with(|| left.last_resort.cmp(&right.last_resort))
            .then_with(|| {
                right
                    .score
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&left.score.unwrap_or(f64::NEG_INFINITY))
            })
            .then_with(|| left.machine_id.cmp(&right.machine_id))
    });

    let ranking = tm_machine::machine::CachedPlacementRanking {
        updated_at_ms: now_ms,
        local_machine_id,
        local_machine_label,
        local_cpu_idle_percent: local_load.and_then(|l| l.cpu_idle_percent),
        local_heavy_minimum_idle_percent: local_decision
            .map(|decision| decision.heavy_idle_percent),
        candidates: cached_candidates,
    };

    if let Ok(path) = paths::placement_cache_path() {
        let tmp = path.with_extension("tmp");
        if let Ok(raw) = serde_json::to_vec_pretty(&ranking)
            && std::fs::write(&tmp, &raw).is_ok()
        {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// `GET /api/load` — host load and governor status, reniced processes, and recent actions.
#[utoipa::path(get, path = "/api/load", tag = "governor",
    responses((status = 200, body = crate::governor::LoadGovernorStatus)))]
pub(super) async fn load_status_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<crate::governor::LoadGovernorStatus>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    Ok(axum::Json(state.load_governor.status(&state).await))
}

// Fake-load hook for isolated governor integration tests. Compiled out of
// release builds entirely; the handler additionally refuses non-isolated
// daemons, so a debug binary can never fake load on live state either.
#[cfg(debug_assertions)]
#[derive(Debug, serde::Deserialize)]
pub(super) struct MockLoadBody {
    idle_percent: Option<f64>,
}

#[cfg(debug_assertions)]
pub(super) async fn test_mock_load_handler(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<MockLoadBody>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    if !state.isolated {
        return Err(ApiError::forbidden(
            "test hook only available on isolated daemons",
        ));
    }
    state.load_governor.set_mock_cpu_idle(body.idle_percent);
    Ok(axum::Json(serde_json::json!({
        "status": "ok",
        "mock_cpu_idle_percent": body.idle_percent,
    })))
}

pub(super) async fn load_governor_loop(state: AppState) {
    let tick_interval = || {
        crate::governor::load_governor_settings()
            .tick_ms
            .map(|ms| Duration::from_millis(u64::from(ms.get())))
            .unwrap_or(crate::governor::DEFAULT_TICK_INTERVAL)
    };
    let mut current_tick = tick_interval();
    let mut interval = tokio::time::interval(current_tick);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut shutdown = state.shutdown_rx.clone();
    loop {
        tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            _ = async {
                interval.tick().await;
                let tick_start = Instant::now();
                state.load_governor.tick(&state).await;
                let updated_tick = tick_interval();
                if updated_tick != current_tick {
                    current_tick = updated_tick;
                    interval = tokio::time::interval_at(time::Instant::now() + current_tick, current_tick);
                    interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
                }
                tracing::debug!("[load-governor] tick took {:?}", tick_start.elapsed());
            } => {}
        }
    }
    state.load_governor.release_pauses().await;
}

pub(crate) async fn safe_send_governor_notice(state: &AppState, session_id: &str, text: &str) {
    let now_ms = crate::session::now_ms();
    let actor = crate::authorization::Actor {
        reply_source_session: None,
        claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
        permission_profile: None,
        large_model: false,
        kind: crate::authorization::ActorKind::Service,
        id: "load-governor".to_string(),
        grants: crate::authorization::Action::ALL
            .into_iter()
            .map(|action| crate::authorization::ActorGrant {
                action: action.as_str().to_string(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            })
            .collect(),
        issued_at_ms: now_ms,
        expires_at_ms: now_ms + 24 * 60 * 60 * 1_000,
        machine_id: Some(state.machine.id().to_string()),
        project_id: None,
        parent_id: None,
        team_run_id: None,
    };
    let req = SafeSendRequest {
        id: session_id,
        text,
        enter: true,
        source_session: None,
        client_message_id: Some(format!(
            "gov:notice:{session_id}:{}",
            crate::events::now_ms()
        )),
        bypass_attached_human: false,
        priority: SendPriority::Regular,
        wake_cold: false,
        hold: None,
        actor,
    };
    if let Err(e) = safe_send(state, req).await {
        tracing::warn!("[load-governor] failed to send notice to session {session_id}: {e:?}");
    }
}

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
pub(super) struct FleetWaitsOpenQuery {
    pub(super) session: String,
}

/// Fleet-wide open-wait check for the finish backstop: this machine's own
/// jobs plus one live question to every online peer. A wait runs where its
/// command runs, addressed at whatever session sleeps through it, so the
/// session owner's local jobs dir is the wrong place to look — this is how
/// an idle session waiting on slow work on another machine stays unmarked.
/// Peers that cannot be reached are reported, not vetoed: an unreachable
/// peer cannot report, and pinning every finish mark on a peer outage would
/// trade one wrong mark for a fleet-wide wedged backstop. The answer also
/// names the session's owner and whether its store was consulted, so CLI
/// probes (`tm wait --open`, the reply watcher's idle check) can tell a
/// proven none from an uncovered owner; the backstop keeps its documented
/// unvetoed behavior and reads only `open`.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct FleetWaitsOpenResponse {
    pub(super) open: bool,
    pub(super) checked: Vec<String>,
    pub(super) unreachable: Vec<String>,
    pub(super) owner: Option<String>,
    owner_covered: bool,
    /// the open wait jobs behind `open`, each with the `machine` that runs it
    /// and its `machine_label`;
    /// free text is redacted as `tm wait --list` prints it.
    #[schema(value_type = Vec<Object>)]
    pub(super) jobs: Vec<serde_json::Value>,
}

#[utoipa::path(get, path = "/api/fleet/waits-open", tag = "wait",
    params(FleetWaitsOpenQuery),
    responses((status = 200, body = FleetWaitsOpenResponse)))]
pub(super) async fn fleet_waits_open_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<FleetWaitsOpenQuery>,
) -> Result<axum::Json<FleetWaitsOpenResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    Ok(axum::Json(
        fleet_waits_open(&state, &actor, &query.session).await,
    ))
}

pub(super) async fn fleet_waits_open(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
) -> FleetWaitsOpenResponse {
    let (local_open, local_jobs) = tokio::task::spawn_blocking({
        let session_id = session_id.to_string();
        move || {
            let now = crate::session::now_ms();
            (
                crate::commands::wait::waiting_on_purpose(&session_id, now),
                crate::commands::wait::open_waits_shown(&session_id, now),
            )
        }
    })
    .await
    .unwrap_or((true, Vec::new()));
    let with_machine = |machine: &str, label: &str, job: serde_json::Value| {
        let mut job = job;
        if let Some(fields) = job.as_object_mut() {
            fields.insert("machine".into(), serde_json::json!(machine));
            fields.insert("machine_label".into(), serde_json::json!(label));
        }
        job
    };
    let local_label = state.machine.current_label();
    let mut jobs: Vec<serde_json::Value> = local_jobs
        .into_iter()
        .filter_map(|job| serde_json::to_value(job).ok())
        .map(|job| with_machine(&state.machine_id, &local_label, job))
        .collect();
    let peers: Vec<std::sync::Arc<federation::PeerFanout>> = {
        let peers = state.peers.read().await;
        peers
            .values()
            .filter(|peer| peer.is_online())
            .map(std::sync::Arc::clone)
            .collect()
    };
    let probes = peers.iter().map(|peer| {
        let peer = std::sync::Arc::clone(peer);
        let actor = actor.clone();
        let session_id = session_id.to_string();
        async move {
            let machine_id = peer.machine_id.clone();
            let label = peer.label();
            let answer = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                peer_data_request(
                    &peer,
                    &actor,
                    &session_id,
                    DataRequestKind::WaitsOpen,
                    serde_json::Value::Null,
                ),
            )
            .await
            .ok()
            .and_then(|result| result.ok())
            .and_then(|payload| {
                let open = payload.get("open")?.as_bool()?;
                let jobs = payload
                    .get("jobs")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                Some((open, jobs))
            });
            (machine_id, label, answer)
        }
    });
    let mut checked = Vec::new();
    let mut unreachable = Vec::new();
    let mut open = local_open;
    for (machine_id, label, answer) in futures::future::join_all(probes).await {
        match answer {
            Some((peer_open, peer_jobs)) => {
                jobs.extend(
                    peer_jobs
                        .into_iter()
                        .map(|job| with_machine(&machine_id, &label, job)),
                );
                checked.push(machine_id);
                open = open || peer_open;
            }
            None => unreachable.push(machine_id),
        }
    }
    let (owner, owner_covered) = waits_open_owner_coverage(state, &checked, session_id).await;
    FleetWaitsOpenResponse {
        open,
        checked,
        unreachable,
        owner,
        owner_covered,
        jobs,
    }
}

/// Which machine owns `session_id` for wait-store coverage, and whether this
/// answer consulted its store. A wait is armed where its command runs, which
/// is the owner's machine in every flow except an explicit cross-machine
/// `--session` arm, so `open: false` proves nothing when the owner's store
/// went unconsulted — an offline or unknown owner must read as unanswered,
/// never as proven none (t-mv0gbuf5-1vq30: reply watchers woke managers for
/// children whose waits lived on an unreachable owner).
///
/// Coverage first consults live evidence (a move record, this daemon's own
/// registry, a peer mirror — a retained mirror from a dropped link still
/// names the owner) and falls back to the id prefix compact ids mint from.
/// `owner` is the owning machine id, or null when nothing names one;
/// `owner_covered` is true only when that store answered.
async fn waits_open_owner_coverage(
    state: &AppState,
    checked: &[String],
    session_id: &str,
) -> (Option<String>, bool) {
    let self_id = state.machine.id().to_string();
    // A `tm session respawn --resume --machine` import keeps its original id; the move record is
    // the proof of who owns it now, ahead of every naming signal.
    if let Some(owner) = crate::session_move::moved_owner(session_id) {
        let covered = owner == self_id || checked.iter().any(|machine| machine == &owner);
        return (Some(owner), covered);
    }
    // This daemon holds the record: its own jobs dir was just probed (a
    // failed read pins open, never reports none), so the owner is covered.
    let owned_locally = {
        let session_id = session_id.to_string();
        tokio::task::spawn_blocking(move || crate::session::load_record(&session_id).is_ok())
            .await
            .unwrap_or(false)
    };
    if owned_locally {
        return (Some(self_id), true);
    }
    // A mirrored row names its reporting peer as owner. A flap-down peer's
    // rows stay mirrored after its link deregisters, so this still names an
    // offline owner — which then correctly reads as uncovered.
    let peers = state.peers.read().await;
    for peer in peers.values() {
        if peer.sessions.read().await.contains_key(session_id) {
            let owner = peer.machine_id.clone();
            let covered = checked.iter().any(|machine| machine == &owner);
            return (Some(owner), covered);
        }
    }
    // Id-prefix fallback for compact ids, which mint from the owner's
    // machine prefix. A prefix this daemon minted but holds no record for
    // was still covered: its own (empty) store was consulted.
    if let Some(prefix) =
        crate::session_id::parse(session_id).map(|compact| compact.machine_prefix.to_string())
    {
        if prefix == state.machine.session_prefix() {
            return (Some(self_id), true);
        }
        for peer in peers.values() {
            if peer.session_prefix == prefix {
                let owner = peer.machine_id.clone();
                let covered = checked.iter().any(|machine| machine == &owner);
                return (Some(owner), covered);
            }
        }
    }
    // Nothing names an owner: no store can vouch for this session, so a
    // `false` open answer carries no proof of none.
    (None, false)
}

// ===========================================================================
// projects + local servers (remote.md §4b)
// ===========================================================================

/// Gather every live session this daemon knows: local (all scopes, not
/// exited) plus, on a coordinator, each peer's mirrored sessions. The
/// project inventory and server→project mapping derive from this set.
pub(super) async fn gather_live_session_records(
    state: &AppState,
) -> (Vec<SessionRecord>, Vec<SessionRecord>) {
    let records = tokio::task::spawn_blocking(|| {
        session::list_records(ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })
        .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    let mut peer_records = Vec::new();
    if state.coordinator {
        let peers = state.peers.read().await;
        for peer in peers.values() {
            let mirror = peer.sessions.read().await;
            for rec in mirror.values() {
                let live = peer.is_online() && !matches!(rec.state, crate::state::State::Exited);
                if live {
                    peer_records.push(rec.clone());
                }
            }
        }
    }
    (records, peer_records)
}

pub(super) async fn gather_live_sessions(
    state: &AppState,
    kind_filter: SessionKindFilter,
) -> Vec<SessionRecord> {
    let (mut records, mut peer_records) = gather_live_session_records(state).await;
    records.retain(|record| kind_filter.matches(record.kind));
    for record in &mut records {
        normalize_local_record_identity(record, state);
        session::enrich_latest_summary(record);
        session::enrich_session_list_from_events(record);
    }
    peer_records.retain(|record| kind_filter.matches(record.kind));
    records.extend(peer_records);
    records
}
