use super::*;

// --- /api/sessions/<id> ----------------------------------------------------

#[utoipa::path(get, path = "/api/sessions/{id}", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    responses((status = 200, body = SessionView), (status = 404, description = "no such session")))]
pub(super) async fn session_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<SessionView>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        // The owner renders its own session view. This is the first hop of
        // every `--machine` observation command, so routing it by the same
        // transport choice as the reads that follow is what keeps a session
        // that has ended, and therefore left the peer mirror, observable over
        // the federation link its owner still holds.
        let payload = match select_remote_transport(
            peer_for_session(&state, &id).await.is_ok(),
            crate::commands::cloud_writer::command_transport_available(),
        ) {
            RemoteTransport::Federation => route_remote_data_request(
                &state,
                &actor,
                &id,
                DataRequestKind::SessionView,
                Json::Null,
            )
            .await
            .map_err(|err| {
                err.api(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "remote session view read failed",
                )
            })?,
            RemoteTransport::Cloud => cloud_session_command(
                &state,
                &id,
                crate::fleet::CommandKind::SessionView,
                serde_json::json!({}),
                None,
            )
            .await
            .map_err(fleet_error_to_api)?,
        };
        let mut body: SessionView =
            serde_json::from_value(payload).map_err(ApiError::from_serde)?;
        body.local = false;
        let mut projected = vec![body];
        project_session_views_for_actor(&actor, &mut projected);
        return Ok(axum::Json(redact_response(
            projected.pop().expect("single projected session"),
        )?));
    }
    let id_for_local = id.clone();
    let record = tokio::task::spawn_blocking(
        move || -> Result<(SessionRecord, Arc<Vec<Event>>, crate::events::SessionReceipts), anyhow::Error> {
            let r = session::load_record(&id_for_local)?;
            let events = events::read_all_shared(&r.events_path)?;
            let receipts = events::read_receipts(&r.events_path)?;
            Ok((r, events, receipts))
        },
    )
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| format!("{e:#}"));

    let (mut record, events, receipts, live, local_record, projected_liveness) = match record {
        Ok((record, events, receipts)) => {
            let live = session::is_record_live(&record);
            (record, events, Some(receipts), live, true, None)
        }
        Err(local_err) => {
            if let Some((record, live)) = remote_session_record(&state, &id).await {
                (record, Arc::default(), None, live, false, None)
            } else if crate::cloud_outbox::is_configured() {
                let projected = cloud_projected_session(&state, &id).await?;
                let record = projected_session_record(projected.row)?;
                (
                    record,
                    Arc::default(),
                    None,
                    false,
                    false,
                    Some(projected.liveness),
                )
            } else {
                return Err(ApiError::not_found(local_err));
            }
        }
    };
    if local_record {
        normalize_local_record_identity(&mut record, &state);
        session::enrich_session_detail(&mut record, &events);
    } else {
        session::enrich_pending_question_from_events(&mut record);
    }
    let last_state = events
        .iter()
        .rev()
        .find(|event| matches!(event, Event::State { .. }));

    let mut body = session_view(
        record,
        live,
        local_record,
        last_state
            .map(serde_json::to_value)
            .transpose()
            .map_err(ApiError::from_serde)?,
    );
    let last_state_change_ms = body.record.last_state_change_ms;
    if local_record {
        body.inbox_task = crate::tasks::board::inbox_task(&body.record)
            .map_err(|error| ApiError::internal(format!("task inbox lookup: {error:#}")))?;
    }
    if let Some(liveness) = projected_liveness {
        body.liveness = Some(liveness);
        body.live = false;
    }
    // Owner-side receipts: the same canonical reader as local `tm show
    // record`, so federated observers read the same words. Non-owned
    // projections keep None (the owner renders them on its own handler).
    if local_record && let Some(receipts) = receipts {
        body.last_interrupt = receipts.last_interrupt;
        body.termination = receipts.termination.or_else(|| {
            (!body.live).then(|| {
                crate::events::TerminationAttribution::unknown_origin(last_state_change_ms)
            })
        });
    }
    if local_record {
        body.paused = crate::pause::is_paused(&body.record).ok();
    }
    let mut projected = vec![body];
    project_session_views_for_actor(&actor, &mut projected);
    Ok(axum::Json(redact_response(
        projected.pop().expect("single projected session"),
    )?))
}

pub(super) async fn remote_session_record(
    state: &AppState,
    id: &str,
) -> Option<(SessionRecord, bool)> {
    if !state.coordinator {
        return None;
    }
    let peers = {
        let guard = state.peers.read().await;
        guard.values().cloned().collect::<Vec<_>>()
    };
    for peer in peers {
        let sessions = peer.sessions.read().await;
        if let Some(record) = sessions.get(id) {
            let live = peer.is_online() && !matches!(record.state, crate::state::State::Exited);
            let mut record = record.clone();
            record
                .machine_id
                .get_or_insert_with(|| peer.machine_id.clone());
            return Some((record, live));
        }
    }
    None
}

pub(super) async fn session_authorization_resource(
    state: &AppState,
    id: &str,
) -> crate::authorization::Resource {
    if let Ok(record) = session::load_record(id) {
        return crate::authorization::Resource::local_session_record(
            &record,
            Some(state.machine_id.to_string()),
        );
    }
    if let Some((record, _)) = remote_session_record(state, id).await {
        return crate::authorization::Resource::session_record(&record);
    }
    let context = state
        .fleet_session_authorization
        .read()
        .await
        .get(id)
        .cloned();
    let Some(context) = context else {
        return crate::authorization::Resource::session(id);
    };
    if context.project_id.is_some() || context.parent_id.is_some() || context.team_run_id.is_some()
    {
        return context.resource(id);
    }
    if let Ok(projected) = cloud_projected_session(state, id).await
        && let Ok(context) =
            cloud_session_authorization_context(id, &context.machine_id, projected.row)
    {
        let resource = context.resource(id);
        state
            .fleet_session_authorization
            .write()
            .await
            .insert(id.to_string(), context);
        return resource;
    }
    context.resource(id)
}

pub(super) fn cloud_session_authorization_context(
    session_id: &str,
    owner_machine_id: &str,
    row: Json,
) -> Result<FleetSessionAuthorizationContext, ApiError> {
    let record = projected_session_record(row)?;
    if record.id != session_id {
        return Err(ApiError::internal(format!(
            "cloud session projection id mismatch: expected {session_id}, got {}",
            record.id
        )));
    }
    Ok(FleetSessionAuthorizationContext::from_record(
        owner_machine_id,
        &record,
    ))
}

/// Resolve a reference for an operational command (send, wake, attach/control,
/// ordinary resume): like [`resolve_session_ref`], then follow the committed
/// successor chain so an old id or slug reaches the agent's current run.
///
/// Reads that need one exact physical run (logs, transcripts, attribution,
/// terminal history, exit cleanup, source custody) keep calling
/// [`resolve_session_ref`].
pub(super) async fn resolve_operational_ref(
    state: &AppState,
    raw: &str,
) -> Result<String, ApiError> {
    let id = resolve_session_ref(state, raw).await?;
    tokio::task::spawn_blocking(move || crate::succession::current(&id))
        .await
        .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))
}

pub(super) async fn resolve_session_ref(state: &AppState, raw: &str) -> Result<String, ApiError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ApiError::bad_request("session id must not be empty"));
    }
    if raw.contains('@') {
        let reference = raw.to_string();
        return tokio::task::spawn_blocking(move || {
            session::load_record(&reference).map(|record| record.id)
        })
        .await
        .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
        .map_err(|error| ApiError::not_found(format!("{error:#}")));
    }
    // durable local slug history must not hide a live holder on another machine.
    // keep canonical ids and other historical references bound to their identity.
    if !crate::session_id::is_canonical(raw)
        && crate::names::validate_explicit_slug(raw).is_ok()
        && let Some(live_id) = resolve_live_slug_ref(state, raw).await?
    {
        return Ok(live_id);
    }
    let local_ref = raw.to_string();
    let resolved = tokio::task::spawn_blocking(move || session::resolve_local_id(&local_ref))
        .await
        .map_err(|err| ApiError::internal(format!("blocking task join: {err}")))?
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    // a bare alias names the live agent, not its history: when the durable
    // record the alias points at has ended but the agent is still live under a
    // successor, the successor answers. explicit canonical ids keep their
    // identity (they never match an agent binding), ended history stays
    // addressable once no live successor exists, and ambiguity still errors.
    if !crate::session_id::is_canonical(raw) {
        let resolved_probe = resolved.clone();
        let holder_ended = tokio::task::spawn_blocking(move || {
            session::load_record(&resolved_probe)
                .is_ok_and(|record| !session::is_record_live(&record))
        })
        .await
        .unwrap_or(false);
        if holder_ended && let Some(agent_id) = resolve_agent_ref(state, raw, true).await? {
            return Ok(agent_id);
        }
    }
    if session_ref_exists(state, &resolved).await {
        return Ok(resolved);
    }
    if let Some(remote_id) = resolve_remote_session_ref(state, raw).await? {
        return Ok(remote_id);
    }
    if let Some(agent_id) = resolve_agent_ref(state, raw, true).await? {
        return Ok(agent_id);
    }
    if state.coordinator
        && (peer_owns_session_identity(state, &resolved).await
            || !local_session_exists(&resolved).await)
        && let Ok(peer) = owning_peer(state, &resolved).await
    {
        state.fleet_session_authorization.write().await.insert(
            resolved.clone(),
            FleetSessionAuthorizationContext::owner(peer.machine_id.clone()),
        );
        return Ok(resolved);
    }
    if crate::commands::cloud_writer::command_transport_available() {
        let response = crate::fleet::Client::new(state.fleet_registry.clone())
            .resolve(&crate::fleet::ResolveRequest {
                version: crate::fleet::VERSION,
                deadline_ms: crate::session::now_ms().saturating_add(3_000),
                reference: raw.to_string(),
                machine_id: None,
            })
            .await;
        match response {
            Ok(mut response) => {
                response
                    .matches
                    .retain(|matched| matched.machine_id != state.machine_id.as_ref());
                let complete = response.projection.complete;
                let matched = match response.require_one(raw) {
                    Ok(m) => Some(m),
                    Err(error)
                        if complete
                            && crate::session_id::is_canonical(raw)
                            && error.code == crate::fleet::FleetErrorCode::UnknownTarget =>
                    {
                        None
                    }
                    Err(e) => return Err(fleet_error_to_api(e)),
                };
                if let Some(matched) = matched {
                    state.fleet_session_authorization.write().await.insert(
                        matched.session_id.clone(),
                        FleetSessionAuthorizationContext::owner(matched.machine_id),
                    );
                    return Ok(matched.session_id);
                }
            }
            Err(e) => return Err(fleet_error_to_api(e)),
        }
    }
    Ok(resolved)
}

/// Resolve the parent a spawn request carries.
///
/// A spawn's parent is provenance, not a reference a human typed: `tm run`
/// records the launching session's own id, and `tm session resume`/`tm session respawn`/`tm
/// handoff` re-send whatever parent the record already holds. That parent is
/// routinely a session on *another* machine, and the machine receiving the
/// spawn has no business being able to see it. Going through
/// [`resolve_session_ref`] asked the fleet view instead, which is incomplete
/// whenever a peer is offline or its writer lags, so the launch was refused
/// with `session not found: <parent>` even though the id was already canonical
/// (real incident, 2026-09-15: `tm session resume m14793` on its own machine alpha-32
/// could not relaunch because its parent p44343 lives on primary-128; `tm session parent --root`
/// first was the workaround, and the federated `--machine alpha-32` form of the
/// same resume worked only because that route never resolves the parent at
/// all).
///
/// So: resolution is for *aliases*. A canonical id already names the machine
/// that owns it, and the parent link is a best-effort tree edge (cross-machine
/// ancestor walks stop at the first id the local record store cannot load), so
/// it is kept as-is. Anything else — a slug or friendly name — goes through
/// [`resolve_session_ref`] exactly as before, including for a session that
/// lives on a peer.
pub(super) async fn resolve_spawn_parent(state: &AppState, raw: &str) -> Result<String, ApiError> {
    let reference = raw.trim();
    if crate::session_id::is_canonical(reference) {
        // a late child launched under a retired parent belongs to the parent's
        // current run, through the same committed link every operational
        // reference follows. the id stays canonical, so no fleet lookup.
        let exact = reference.to_string();
        return tokio::task::spawn_blocking(move || crate::succession::current(&exact))
            .await
            .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
            .map_err(|error| ApiError::bad_request(format!("{error:#}")));
    }
    resolve_session_ref(state, reference).await
}

pub(super) fn fleet_error_to_api(error: crate::fleet::FleetError) -> ApiError {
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
        | crate::fleet::FleetErrorCode::ZeroDisconnected => StatusCode::SERVICE_UNAVAILABLE,
        crate::fleet::FleetErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        crate::fleet::FleetErrorCode::EnqueuedUnacknowledged => StatusCode::REQUEST_TIMEOUT,
        crate::fleet::FleetErrorCode::CommandFailed => StatusCode::UNPROCESSABLE_ENTITY,
        crate::fleet::FleetErrorCode::CommandExpired => StatusCode::GONE,
    };
    let encoded = serde_json::to_string(&crate::fleet::ErrorEnvelope {
        version: crate::fleet::VERSION,
        error: &error,
    })
    .unwrap_or_else(|_| serde_json::json!({"error": error.message}).to_string());
    ApiError {
        status,
        message: format!("{FLEET_ERROR_BODY_PREFIX}{encoded}"),
    }
}

pub(super) fn json_with_optional_string(mut payload: Json, key: &str, value: Option<&str>) -> Json {
    if let Some(value) = value {
        payload
            .as_object_mut()
            .expect("optional string payload must be a JSON object")
            .insert(key.to_string(), Json::String(value.to_string()));
    }
    payload
}

/// The share of a cloud command's budget set aside for the edge to confirm
/// its enqueue; the owner's wait gets the kind's own timeout on top.
const COMMAND_ENQUEUE_BUDGET_MS: u64 = 5_000;

pub(super) async fn cloud_command(
    state: &AppState,
    machine_id: String,
    session_id: Option<String>,
    kind: crate::fleet::CommandKind,
    payload: Json,
    requested_command_id: Option<&str>,
) -> Result<Json, crate::fleet::FleetError> {
    cloud_command_with_expiry(
        state,
        machine_id,
        session_id,
        kind,
        payload,
        requested_command_id,
        None,
    )
    .await
}

pub(super) async fn cloud_command_with_expiry(
    state: &AppState,
    machine_id: String,
    session_id: Option<String>,
    kind: crate::fleet::CommandKind,
    payload: Json,
    requested_command_id: Option<&str>,
    requested_expiry_ms: Option<u64>,
) -> Result<Json, crate::fleet::FleetError> {
    // a writer-off target publishes nothing, so a cloud command there could
    // never be acknowledged: refuse before the edge mutation. policy must
    // be readable to authorize enqueue; direct federation stays independent.
    let config = crate::config_engine::current_runtime_global_snapshot().map_err(|error| {
        crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::RouteUnavailable,
            format!("cloud command policy could not be read: {error:#}"),
        )
        .with_data(serde_json::json!({ "machine_id": machine_id }))
    })?;
    if let Some(engine) = config.engine.as_ref().map(|source| &source.value)
        && engine
            .machines
            .values()
            .chain(engine.machine_pools.values())
            .any(|entry| entry.cloud_writer == Some(false))
    {
        let label =
            crate::commands::federated::label_for_machine_id(&machine_id).unwrap_or_default();
        if let Some(refusal) = crate::fleet::writer_off_target_refusal(
            &engine.placement,
            &engine.machine_pools,
            &engine.machines,
            &machine_id,
            &label,
        ) {
            return Err(refusal);
        }
    }
    let now_ms = crate::session::now_ms();
    let command_id = requested_command_id
        .map(str::to_string)
        .unwrap_or_else(|| crate::fleet::new_command_id(now_ms));
    let expires_at_ms =
        requested_expiry_ms.unwrap_or_else(|| now_ms.saturating_add(kind.default_expiry_ms()));
    // enqueue and wait share one deadline. the sidecar finishes an edge
    // mutation after this side gives up, so a separate, shorter enqueue
    // deadline reported "not confirmed" for commands the owner then applied.
    let deadline_ms = now_ms
        .saturating_add(COMMAND_ENQUEUE_BUDGET_MS)
        .saturating_add(kind.wait_timeout_ms());
    let client = crate::fleet::Client::new(state.fleet_registry.clone());
    let enqueued = client
        .command_enqueue(&crate::fleet::CommandEnqueueRequest {
            version: crate::fleet::VERSION,
            deadline_ms,
            command_id: command_id.clone(),
            machine_id,
            session_id,
            kind,
            payload,
            expires_at_ms,
        })
        .await
        .map_err(|error| enqueue_attempt_error(&command_id, error))?;
    let response = if enqueued.state == crate::fleet::CommandState::Pending {
        client
            .command_wait(&crate::fleet::CommandWaitRequest {
                version: crate::fleet::VERSION,
                deadline_ms,
                command_id: command_id.clone(),
            })
            .await
            .map_err(|error| wait_after_enqueue_error(&command_id, error))?
    } else {
        enqueued
    };
    Ok(response.require_applied()?.unwrap_or(Json::Null))
}

/// a deadline that fired after the request reached the sidecar cannot say
/// whether the edge took the enqueue: the sidecar finishes its mutation after
/// this side gives up. name the command so the outcome stays traceable, and
/// say it is unknown instead of letting the error read as a refusal.
fn enqueue_attempt_error(
    command_id: &str,
    error: crate::fleet::FleetError,
) -> crate::fleet::FleetError {
    let dispatched = error.code == crate::fleet::FleetErrorCode::DeadlineExceeded
        && error
            .data
            .as_ref()
            .and_then(|data| data.get("phase"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|phase| matches!(phase, "response_headers" | "response_body"));
    if !dispatched {
        return error;
    }
    let mut data = error.data.clone().unwrap_or_default();
    data["command_id"] = serde_json::Value::String(command_id.to_string());
    data["outcome"] = serde_json::Value::String("enqueue-unconfirmed".to_string());
    crate::fleet::FleetError::new(
        error.code,
        format!(
            "{} (fleet command {command_id} may have been enqueued); {}",
            error.message,
            crate::fleet::command_recovery_guidance(command_id)
        ),
    )
    .with_data(data)
}

/// the enqueue already succeeded, so the owner may still apply the command. a
/// sidecar that vanished or ran past the deadline during the wait must not
/// read as a refusal that sent nothing.
fn wait_after_enqueue_error(
    command_id: &str,
    error: crate::fleet::FleetError,
) -> crate::fleet::FleetError {
    if !matches!(
        error.code,
        crate::fleet::FleetErrorCode::SidecarUnavailable
            | crate::fleet::FleetErrorCode::DeadlineExceeded
    ) {
        return error;
    }
    crate::fleet::FleetError::new(
        crate::fleet::FleetErrorCode::EnqueuedUnacknowledged,
        format!(
            "enqueued-unacknowledged cloud command {command_id}: {}; {}",
            error.message,
            crate::fleet::command_recovery_guidance(command_id)
        ),
    )
    .with_data(serde_json::json!({
        "command_id": command_id,
        "outcome": "enqueued-unacknowledged",
    }))
}

pub(super) async fn cloud_session_command(
    state: &AppState,
    session_id: &str,
    kind: crate::fleet::CommandKind,
    payload: Json,
    command_id: Option<&str>,
) -> Result<Json, crate::fleet::FleetError> {
    let machine_id = state
        .fleet_session_authorization
        .read()
        .await
        .get(session_id)
        .map(|context| context.machine_id.clone())
        .ok_or_else(|| {
            crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::UnknownTarget,
                format!("session not found: {session_id}"),
            )
        })?;
    cloud_command(
        state,
        machine_id,
        Some(session_id.to_string()),
        kind,
        payload,
        command_id,
    )
    .await
}

pub(super) async fn remote_capability_target(
    state: &AppState,
    session_id: &str,
) -> Result<crate::fleet::CapabilityTarget, ApiError> {
    let machine_id = state
        .fleet_session_authorization
        .read()
        .await
        .get(session_id)
        .map(|context| context.machine_id.clone())
        .filter(|machine_id| machine_id != state.machine_id.as_ref())
        .ok_or_else(|| {
            fleet_error_to_api(crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::RouteUnavailable,
                format!("no verified capability route for session {session_id}"),
            ))
        })?;
    Ok(crate::fleet::CapabilityTarget {
        machine_id,
        session_id: Some(session_id.to_string()),
    })
}

pub(super) async fn fetch_remote_session<T: DeserializeOwned>(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
    kind: crate::fleet::CapabilityFetchKind,
    args: Json,
    max_bytes: usize,
) -> Result<T, ApiError> {
    let target = remote_capability_target(state, session_id).await?;
    let response = fetch_remote_body(
        state,
        target,
        kind,
        args,
        max_bytes,
        crate::session::now_ms().saturating_add(30_000),
        Some(actor),
    )
    .await?;
    serde_json::from_slice(&response.body).map_err(ApiError::from_serde)
}

/// Read one body for a remote session over whichever lane reaches its owner.
///
/// A session mirrored from a connected peer is reachable over the federation
/// link this coordinator already holds. The cloud capability lane addresses a
/// machine there is no federation link to, and it needs an owner recorded by a
/// cloud `resolve`, so it cannot serve a federated peer at all. Both carriers
/// return the same body: the caller names the operation, never the route.
pub(super) async fn read_remote_session<T: DeserializeOwned>(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
    federation_kind: DataRequestKind,
    cloud_kind: crate::fleet::CapabilityFetchKind,
    args: Json,
    max_bytes: usize,
) -> Result<T, ApiError> {
    match select_remote_transport(
        peer_for_session(state, session_id).await.is_ok(),
        crate::commands::cloud_writer::command_transport_available(),
    ) {
        RemoteTransport::Federation => serde_json::from_value(
            route_remote_data_request(state, actor, session_id, federation_kind, args)
                .await
                .map_err(|err| {
                    err.api(
                        StatusCode::SERVICE_UNAVAILABLE,
                        &format!("remote {federation_kind:?} read failed"),
                    )
                })?,
        )
        .map_err(ApiError::from_serde),
        RemoteTransport::Cloud => {
            fetch_remote_session(state, actor, session_id, cloud_kind, args, max_bytes).await
        }
    }
}

pub(super) async fn fetch_remote_target<T: DeserializeOwned>(
    state: &AppState,
    target: crate::fleet::CapabilityTarget,
    kind: crate::fleet::CapabilityFetchKind,
    args: Json,
    max_bytes: usize,
) -> Result<T, ApiError> {
    fetch_remote_target_until(
        state,
        target,
        kind,
        args,
        max_bytes,
        crate::session::now_ms().saturating_add(30_000),
    )
    .await
}

/// a fan-out whose caller waits a fixed window passes its own deadline, so a
/// slow owner fails as that owner's error inside the window instead of
/// outlasting the caller and losing every other owner's answer.
pub(super) async fn fetch_remote_target_until<T: DeserializeOwned>(
    state: &AppState,
    target: crate::fleet::CapabilityTarget,
    kind: crate::fleet::CapabilityFetchKind,
    args: Json,
    max_bytes: usize,
    deadline_ms: u64,
) -> Result<T, ApiError> {
    let response =
        fetch_remote_body(state, target, kind, args, max_bytes, deadline_ms, None).await?;
    serde_json::from_slice(&response.body).map_err(ApiError::from_serde)
}

pub(super) async fn fetch_remote_body(
    state: &AppState,
    target: crate::fleet::CapabilityTarget,
    kind: crate::fleet::CapabilityFetchKind,
    args: Json,
    max_bytes: usize,
    deadline_ms: u64,
    reader: Option<&crate::authorization::Actor>,
) -> Result<crate::fleet::CapabilityFetchResponse, ApiError> {
    let response =
        fetch_remote_answer(state, target, kind, args, max_bytes, deadline_ms, reader).await?;
    require_success_status(response)
}

pub(super) fn require_success_status(
    response: crate::fleet::CapabilityFetchResponse,
) -> Result<crate::fleet::CapabilityFetchResponse, ApiError> {
    if !(200..300).contains(&response.status) {
        return Err(ApiError {
            status: StatusCode::from_u16(response.status).unwrap_or(StatusCode::BAD_GATEWAY),
            message: String::from_utf8_lossy(&response.body).into_owned(),
        });
    }
    Ok(response)
}

/// the owner's answer with its status unjudged, so a caller that relays
/// redirects can read `location` before a non-2xx becomes an error.
pub(super) async fn fetch_remote_answer(
    state: &AppState,
    target: crate::fleet::CapabilityTarget,
    kind: crate::fleet::CapabilityFetchKind,
    args: Json,
    max_bytes: usize,
    deadline_ms: u64,
    reader: Option<&crate::authorization::Actor>,
) -> Result<crate::fleet::CapabilityFetchResponse, ApiError> {
    let launch_operation = match kind {
        crate::fleet::CapabilityFetchKind::LaunchLookup => {
            Some(crate::cloud_launch_authority::LaunchOperation::Lookup)
        }
        crate::fleet::CapabilityFetchKind::LaunchSettle => {
            Some(crate::cloud_launch_authority::LaunchOperation::Settle)
        }
        _ => None,
    };
    let caller_authority = if let Some(operation) = launch_operation {
        let actor = reader
            .ok_or_else(|| ApiError::forbidden("launch operation requires caller authority"))?
            .clone();
        if target.session_id.is_some() {
            return Err(ApiError::bad_request(
                "launch authority requires a machine target",
            ));
        }
        let token = args
            .get("launch_token")
            .and_then(Json::as_str)
            .ok_or_else(|| ApiError::bad_request("missing launch token"))?
            .to_string();
        let machine = durable_machine(state).await?;
        let target = target.machine_id.clone();
        Some(
            tokio::task::spawn_blocking(move || {
                let current = refresh_long_lived_principal(&actor)?;
                require_actor(
                    &actor,
                    operation.action(),
                    &crate::authorization::Resource::machine(&target),
                )?;
                crate::cloud_launch_authority::CloudLaunchAuthority::mint(
                    &machine,
                    &target,
                    &token,
                    operation,
                    &current,
                    deadline_ms.min(actor.expires_at_ms),
                    session::now_ms(),
                )
                .map_err(|error| ApiError::forbidden(format!("launch authority: {error:#}")))
            })
            .await
            .map_err(|error| ApiError::internal(format!("launch authority join: {error}")))??,
        )
    } else if let Some(actor) = reader {
        let session_id = target
            .session_id
            .as_deref()
            .ok_or_else(|| ApiError::bad_request("content reader requires a session"))?;
        if let Some(source) = actor.machine_id.as_deref()
            && source != state.machine_id.as_ref()
        {
            return Err(fleet_error_to_api(crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::RouteUnavailable,
                format!("cloud read for session {session_id} requires the caller's machine"),
            )));
        }
        let resource = session_authorization_resource(state, session_id).await;
        let machine = durable_machine(state).await?;
        let actor = actor.clone();
        let target_machine = target.machine_id.clone();
        let session_id = session_id.to_string();
        Some(
            tokio::task::spawn_blocking(move || {
                crate::cloud_content_reader::CloudContentReader::mint(
                    &machine,
                    &target_machine,
                    &session_id,
                    &actor,
                    &resource,
                    deadline_ms,
                    crate::session::now_ms(),
                )
            })
            .await
            .map_err(|error| ApiError::internal(format!("content reader join: {error}")))?
            .map_err(|error| ApiError::forbidden(format!("content reader: {error:#}")))?,
        )
    } else {
        None
    };
    let response = crate::fleet::Client::new(state.fleet_registry.clone())
        .fetch(&crate::fleet::CapabilityFetchRequest {
            version: crate::fleet::VERSION,
            deadline_ms,
            target,
            kind,
            args,
            max_bytes,
            allow_truncated: false,
            caller_authority,
        })
        .await
        .map_err(fleet_error_to_api)?;
    if response.truncated || response.dropped_bytes != 0 {
        return Err(ApiError {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            message: "capability fetch unexpectedly returned a truncated body".to_string(),
        });
    }
    if response.remote.carrier.is_empty() || response.content_type.is_empty() {
        return Err(ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: "capability fetch returned incomplete route diagnostics".to_string(),
        });
    }
    Ok(response)
}

pub(super) async fn fetch_remote_launch_until(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    launch_token: &str,
    settle: bool,
    deadline_ms: u64,
) -> Result<LaunchLookupResp, ApiError> {
    let response = fetch_remote_body(
        state,
        crate::fleet::CapabilityTarget {
            machine_id: machine_id.into(),
            session_id: None,
        },
        if settle {
            crate::fleet::CapabilityFetchKind::LaunchSettle
        } else {
            crate::fleet::CapabilityFetchKind::LaunchLookup
        },
        serde_json::json!({ "launch_token": launch_token }),
        crate::fleet::MAX_FETCH_BODY_BYTES,
        deadline_ms,
        Some(actor),
    )
    .await?;
    serde_json::from_slice(&response.body).map_err(ApiError::from_serde)
}

pub(super) async fn projected_resource_owner(
    state: &AppState,
    collection: &str,
    id_field: &str,
    resource_id: &str,
) -> Result<Option<String>, ApiError> {
    if !crate::commands::cloud_writer::command_transport_available() {
        return Ok(None);
    }
    let snapshot = crate::fleet::Client::new(state.fleet_registry.clone())
        .snapshot(&crate::fleet::SnapshotRequest {
            version: crate::fleet::VERSION,
            deadline_ms: crate::session::now_ms().saturating_add(4_000),
            machines: None,
            sessions: crate::fleet::SessionBounds {
                limit_per_machine: 1,
                cursor: None,
                session_id: None,
            },
            include_self: false,
            allow_truncated: true,
            metadata: crate::fleet::MetadataBounds {
                accounts: false,
                messages_per_session: 0,
            },
        })
        .await
        .map_err(fleet_error_to_api)?;
    for machine in snapshot.machines {
        let rows = match collection {
            "projects" => machine.projects,
            "worktrees" => machine.worktrees,
            _ => return Err(ApiError::internal("unknown projected resource collection")),
        };
        if rows
            .iter()
            .any(|row| row.get(id_field).and_then(Json::as_str) == Some(resource_id))
        {
            return Ok(Some(machine.completeness.machine_id));
        }
    }
    Ok(None)
}

/// Locates one session in the cloud fleet projection. It asks for no per-session
/// bodies: a session's messages and turns come from the machine that owns them,
/// over `route_remote_data_request`, because the projection's fleet-wide windows
/// cannot answer a per-session question without silently truncating it.
/// A send to a session its owner reports dead is refused with the evidence,
/// instead of queued for a target nobody knows will return. An expired cloud
/// lease is temporary, not terminal: the send proceeds to the fleet command
/// queue, which holds it until the owner reconnects.
pub(super) fn lease_lost_offline(
    liveness: &crate::fleet::Liveness,
) -> Option<crate::delivery::SendDelivery> {
    if !matches!(liveness.state, crate::fleet::LivenessState::Dead) {
        return None;
    }
    let seen = lease_seen_suffix(liveness);
    Some(crate::delivery::SendDelivery::Offline {
        reason: format!(
            "its owner reports it dead{seen}; nothing was queued. find its replacement with tm list"
        ),
    })
}

/// How stale the last sighting of an expired lease is, for refusal and queued
/// acknowledgments alike.
fn lease_seen_suffix(liveness: &crate::fleet::Liveness) -> String {
    liveness
        .age_ms
        .map(|age| format!(", last seen {}m ago", age / 60_000))
        .unwrap_or_default()
}

/// Lease evidence for a queued offline send: an expired lease names what is
/// known, so the acknowledgment carries the staleness instead of dropping it.
pub(super) fn lease_expired_note(liveness: &crate::fleet::Liveness) -> Option<String> {
    if !matches!(liveness.state, crate::fleet::LivenessState::Expired) {
        return None;
    }
    Some(format!(
        "its machine stopped renewing its cloud lease{}",
        lease_seen_suffix(liveness)
    ))
}

/// The honest queued acknowledgment for a send the fleet accepted but its
/// owner has not applied yet. The command id (when the edge returned one) is
/// the durable handle: a retry with the same client message id reuses it, so
/// the owner applies the send once.
pub(super) fn cloud_send_queued_offline(
    lease_note: Option<String>,
    error: &crate::fleet::FleetError,
) -> crate::delivery::SendDelivery {
    let command_id = error
        .data
        .as_ref()
        .and_then(|data| data.get("command_id"))
        .and_then(serde_json::Value::as_str);
    let reason = match (lease_note, command_id) {
        (Some(note), Some(id)) => format!("{note} (fleet command {id} held for its owner)"),
        (Some(note), None) => note,
        (None, Some(id)) => format!(
            "its owner did not acknowledge within the wait (fleet command {id} held for it)"
        ),
        (None, None) => "its owner is temporarily unreachable".to_string(),
    };
    crate::delivery::SendDelivery::PendingOffline { reason }
}

async fn cloud_owner_session_snapshot(
    state: &AppState,
    owner: &str,
    session_id: &str,
) -> Result<crate::fleet::SnapshotResponse, ApiError> {
    let now_ms = crate::session::now_ms();
    crate::fleet::Client::new(state.fleet_registry.clone())
        .snapshot(&crate::fleet::SnapshotRequest {
            version: crate::fleet::VERSION,
            deadline_ms: now_ms.saturating_add(4_000),
            machines: Some(vec![owner.to_string()]),
            sessions: crate::fleet::SessionBounds {
                limit_per_machine: 1,
                cursor: None,
                session_id: Some(session_id.to_string()),
            },
            include_self: false,
            allow_truncated: false,
            metadata: crate::fleet::MetadataBounds {
                accounts: false,
                messages_per_session: 0,
            },
        })
        .await
        .map_err(fleet_error_to_api)
}

pub(super) async fn cloud_projected_session(
    state: &AppState,
    session_id: &str,
) -> Result<crate::fleet::ProjectedSession, ApiError> {
    let owner = state
        .fleet_session_authorization
        .read()
        .await
        .get(session_id)
        .map(|context| context.machine_id.clone())
        .ok_or_else(|| ApiError::not_found(format!("session not found: {session_id}")))?;
    let snapshot = cloud_owner_session_snapshot(state, &owner, session_id).await?;
    let missing = snapshot.missing_machine_ids();
    let projection_complete = snapshot.complete;
    snapshot
        .machines
        .into_iter()
        .filter(|machine| machine.completeness.machine_id == owner)
        .flat_map(|machine| machine.sessions)
        .find(|session| session.row.get("id").and_then(Json::as_str) == Some(session_id))
        .ok_or_else(|| {
            fleet_error_to_api(
                crate::fleet::FleetError::new(
                    crate::fleet::FleetErrorCode::UnknownTarget,
                    if missing.is_empty() {
                        format!("session not found: {session_id}")
                    } else {
                        format!(
                            "session not found: {session_id} (fleet view incomplete: {} have no projection rows)",
                            missing.join(", ")
                        )
                    },
                )
                .with_data(serde_json::json!({
                    "projection_complete": projection_complete,
                    "missing_machine_ids": missing,
                })),
            )
        })
}

/// What the cloud projection says about a remote handoff source's owner:
/// its id, its human label, and the session's lease liveness. Read once per
/// handoff so the refusal and the unacknowledged-after-wait error name the
/// same owner.
pub(super) struct HandoffCloudOwner {
    pub(super) machine_id: String,
    pub(super) label: String,
    pub(super) liveness: crate::fleet::Liveness,
}

pub(super) async fn handoff_cloud_owner(
    state: &AppState,
    session_id: &str,
) -> Result<HandoffCloudOwner, ApiError> {
    let machine_id = state
        .fleet_session_authorization
        .read()
        .await
        .get(session_id)
        .map(|context| context.machine_id.clone())
        .ok_or_else(|| ApiError::not_found(format!("session not found: {session_id}")))?;
    let snapshot = cloud_owner_session_snapshot(state, &machine_id, session_id).await?;
    let machine = snapshot
        .machines
        .into_iter()
        .find(|machine| machine.completeness.machine_id == machine_id)
        .ok_or_else(|| ApiError::not_found(format!("session not found: {session_id}")))?;
    let label = crate::fleet::machine_label(machine.machine.as_ref(), &machine_id);
    let liveness = machine
        .sessions
        .into_iter()
        .find(|session| session.row.get("id").and_then(Json::as_str) == Some(session_id))
        .map(|session| session.liveness)
        .ok_or_else(|| ApiError::not_found(format!("session not found: {session_id}")))?;
    Ok(HandoffCloudOwner {
        machine_id,
        label,
        liveness,
    })
}

/// A handoff renders its prompt from the owner's live PTY log and summary
/// chunks, so unlike a send it cannot queue behind an unreachable owner.
/// Refuse fast when the projection already shows the owner gone, instead of
/// a 15s wait ending in a bare command id.
pub(super) fn handoff_owner_refusal(
    session_id: &str,
    owner: &HandoffCloudOwner,
) -> Option<ApiError> {
    let seen = lease_seen_suffix(&owner.liveness);
    let message = match owner.liveness.state {
        crate::fleet::LivenessState::Dead => Some(format!(
            "session {session_id} is dead on its owner {}{seen}; handoff needs a live session to render the prompt",
            owner.label,
        )),
        crate::fleet::LivenessState::Expired => Some(format!(
            "session {session_id}'s owner {} is offline{seen}; handoff needs its owner to render the prompt",
            owner.label,
        )),
        _ => None,
    };
    message.map(|message| {
        fleet_error_to_api(
            crate::fleet::FleetError::new(crate::fleet::FleetErrorCode::RouteUnavailable, message)
                .with_data(serde_json::json!({
                    "session_id": session_id,
                    "machine_id": owner.machine_id,
                    "outcome": "owner-offline",
                })),
        )
    })
}

/// Name the session and its owner on a handoff the fleet held but nobody
/// applied, so the error reads as an owner problem instead of a bare
/// command id. Other failures pass through untouched.
pub(super) fn handoff_cloud_error(
    session_id: &str,
    owner: Option<&HandoffCloudOwner>,
    error: crate::fleet::FleetError,
) -> ApiError {
    if error.code != crate::fleet::FleetErrorCode::EnqueuedUnacknowledged {
        return fleet_error_to_api(error);
    }
    let Some(owner) = owner else {
        return fleet_error_to_api(error);
    };
    let command_id = error
        .data
        .as_ref()
        .and_then(|data| data.get("command_id"))
        .and_then(serde_json::Value::as_str);
    let message = match command_id {
        Some(id) => format!(
            "session {session_id}'s owner {} did not acknowledge within the wait (fleet command {id} held for it); the owner may be offline",
            owner.label,
        ),
        None => format!(
            "session {session_id}'s owner {} did not acknowledge within the wait; the owner may be offline",
            owner.label,
        ),
    };
    fleet_error_to_api(
        crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::EnqueuedUnacknowledged,
            message,
        )
        .with_data(serde_json::json!({
            "session_id": session_id,
            "machine_id": owner.machine_id,
            "command_id": command_id,
            "outcome": "enqueued-unacknowledged",
        })),
    )
}

async fn resolve_session_ref_lossy(state: &AppState, raw: String) -> String {
    match resolve_session_ref(state, &raw).await {
        Ok(id) => id,
        Err(_) => raw,
    }
}

// display metadata comes from owner records, never from a send body's caller fields.
// resolve once at acceptance; durable mail and live control carry it to rendering.
pub(super) async fn mail_sender_slug(state: &AppState, source: &str) -> Option<String> {
    if source.starts_with("cli@")
        || source.starts_with("service:")
        || source.starts_with("messenger:")
    {
        return None;
    }
    let (id, qualifier) = source
        .rsplit_once('@')
        .map_or((source, None), |(id, machine)| (id, Some(machine)));
    let owner = state
        .fleet_session_authorization
        .read()
        .await
        .get(id)
        .map(|context| context.machine_id.clone());
    let local_owner = qualifier.is_some()
        || owner
            .as_deref()
            .is_none_or(|owner| owner == state.machine_id.as_ref());
    let local_qualifier = qualifier.is_none_or(|machine| {
        machine == state.machine_id.as_ref() || machine == state.machine.label()
    });
    if local_owner && local_qualifier {
        let id = id.to_string();
        if let Ok(Ok(record)) =
            tokio::task::spawn_blocking(move || session::load_record_readonly(&id)).await
            && record
                .machine_id
                .as_deref()
                .is_none_or(|machine| machine == state.machine_id.as_ref())
        {
            return record.slug;
        }
    }
    let peers: Vec<_> = state.peers.read().await.values().cloned().collect();
    for peer in peers {
        let matches_owner = match qualifier {
            Some(machine) => machine == peer.machine_id || machine == peer.label(),
            None => owner.as_deref().map_or_else(
                || {
                    crate::session_id::parse(id)
                        .is_some_and(|id| id.machine_prefix == peer.session_prefix)
                },
                |owner| owner == peer.machine_id,
            ),
        };
        if !matches_owner {
            continue;
        }
        if let Some(record) = peer.sessions.read().await.get(id) {
            return record.slug.clone();
        }
    }
    let owner = qualifier.or(owner.as_deref());
    let response = crate::fleet::Client::new(state.fleet_registry.clone())
        .resolve(&crate::fleet::ResolveRequest {
            version: crate::fleet::VERSION,
            deadline_ms: session::now_ms().saturating_add(3_000),
            reference: id.to_string(),
            machine_id: owner.map(str::to_string),
        })
        .await
        .ok()?;
    let matched = response.require_one(id).ok()?;
    // the resolver also accepts prefixes and slugs. attribution requires the exact id.
    if matched.session_id != id || owner.is_some_and(|owner| matched.machine_id != owner) {
        return None;
    }
    matched.slug
}

pub(super) async fn resolve_source_session_ref(
    state: &AppState,
    raw: String,
    actor: &crate::authorization::Actor,
) -> Result<String, ApiError> {
    crate::service_sender::validate_source(&raw, actor)
        .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
    if raw.starts_with("messenger:")
        && !(actor.kind == crate::authorization::ActorKind::Service
            && actor.id.starts_with("messenger-bridge@"))
    {
        return Err(ApiError::forbidden(
            "messenger source attribution is reserved for ingress",
        ));
    }
    // qualified origins are attribution identities, not session references.
    // resolving them scans local and native harness history for a match, which
    // is both incorrect and potentially expensive on a large Codex history.
    Ok(if raw.contains('@') || raw.starts_with("messenger:") {
        raw
    } else {
        resolve_session_ref_lossy(state, raw).await
    })
}

async fn session_ref_exists(state: &AppState, id: &str) -> bool {
    if local_session_exists(id).await {
        return true;
    }
    // current local and connected-peer records take precedence over a
    // previously verified owner binding, including its relationship context.
    if state.coordinator
        && let Ok(peer) = peer_for_session(state, id).await
    {
        let context = peer
            .sessions
            .read()
            .await
            .get(id)
            .map(|record| {
                FleetSessionAuthorizationContext::from_record(peer.machine_id.clone(), record)
            })
            .unwrap_or_else(|| FleetSessionAuthorizationContext::owner(peer.machine_id.clone()));
        state
            .fleet_session_authorization
            .write()
            .await
            .insert(id.to_string(), context);
        return true;
    }
    // an acknowledged launch already names its owner before projection sync.
    // this is routing identity only; every operation still checks its caller.
    crate::session_id::is_canonical(id)
        && state
            .fleet_session_authorization
            .read()
            .await
            .contains_key(id)
}

/// the fleet check cannot be skipped: a slug may also name a live session on
/// another machine. shared by every operation that resolves a session ref, so
/// the message describes the lookup and leaves operation wording to callers.
/// the failure precedes any dispatch.
pub(crate) fn slug_unchecked_error(raw: &str, mut error: crate::fleet::FleetError) -> ApiError {
    error.message = format!(
        "slug `{raw}` was not checked for live holders on other machines: {}. The request was \
         rejected before it reached any session. A canonical session ID you already know \
         bypasses slug lookup, though an operation may still follow that session to its \
         successor. Never substitute a different slug or a guessed ID.",
        error.message
    );
    fleet_error_to_api(error.with_data(serde_json::json!({
        crate::fleet::NOT_DISPATCHED_KEY: true,
    })))
}

/// exact live slug holders precede all archived matches. connected peers carry
/// owner records; cloud matches use the same owner report and lease as the fleet view.
async fn resolve_live_slug_ref(state: &AppState, raw: &str) -> Result<Option<String>, ApiError> {
    let reference = raw.to_string();
    // the registry can still name an exited predecessor. filter durable live
    // records by slug before probing sockets, rather than trusting that pointer.
    let local_holders = tokio::task::spawn_blocking(move || {
        session::list_stored_live_records(session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })
        .map(|records| {
            records
                .into_iter()
                .filter(|record| {
                    record.slug.as_deref() == Some(reference.as_str())
                        && session::is_record_live(record)
                })
                .collect::<Vec<_>>()
        })
    })
    .await
    .map_err(|err| ApiError::internal(format!("blocking task join: {err}")))?
    .map_err(ApiError::from)?;
    let mut hits = local_holders
        .into_iter()
        .map(|record| (record.id, state.machine_id.to_string()))
        .collect::<Vec<_>>();
    let peers = state
        .peers
        .read()
        .await
        .values()
        .cloned()
        .collect::<Vec<_>>();
    for peer in peers {
        if !peer.is_online() {
            continue;
        }
        for record in peer.sessions.read().await.values() {
            if record.slug.as_deref() == Some(raw) && session::is_mirror_record_live(record) {
                hits.push((record.id.clone(), peer.machine_id.clone()));
            }
        }
    }
    if crate::commands::cloud_writer::command_transport_available() {
        let client = crate::fleet::Client::new(state.fleet_registry.clone());
        let response = client
            .resolve(&crate::fleet::ResolveRequest {
                version: crate::fleet::VERSION,
                deadline_ms: session::now_ms().saturating_add(3_000),
                reference: raw.to_string(),
                machine_id: None,
            })
            .await
            .map_err(|error| slug_unchecked_error(raw, error))?;
        let candidates = response
            .matches
            .into_iter()
            .filter(|matched| {
                matched.slug.as_deref() == Some(raw)
                    && matched.machine_id != state.machine_id.as_ref()
            })
            .collect::<Vec<_>>();
        if !candidates.is_empty() {
            let mut machines = candidates
                .iter()
                .map(|matched| matched.machine_id.clone())
                .collect::<Vec<_>>();
            machines.sort();
            machines.dedup();
            let snapshot = client
                .snapshot(&crate::fleet::SnapshotRequest {
                    version: crate::fleet::VERSION,
                    deadline_ms: session::now_ms().saturating_add(4_000),
                    machines: Some(machines),
                    sessions: crate::fleet::SessionBounds {
                        limit_per_machine: crate::fleet::MAX_SESSIONS_PER_MACHINE,
                        cursor: None,
                        session_id: None,
                    },
                    include_self: false,
                    allow_truncated: false,
                    metadata: crate::fleet::MetadataBounds {
                        accounts: false,
                        messages_per_session: 0,
                    },
                })
                .await
                .map_err(|error| slug_unchecked_error(raw, error))?;
            for machine in snapshot.machines {
                for projected in machine.sessions {
                    if projected_session_live(false, &projected)
                        && projected.row.get("slug").and_then(Json::as_str) == Some(raw)
                        && projected.row.get("state").and_then(Json::as_str) != Some("exited")
                        && projected.row.get("exited_at_ms").is_none_or(Json::is_null)
                        && let Some(id) = projected.row.get("id").and_then(Json::as_str)
                        && candidates.iter().any(|matched| {
                            matched.session_id == id
                                && matched.machine_id == machine.completeness.machine_id
                        })
                    {
                        hits.push((id.to_string(), machine.completeness.machine_id.clone()));
                    }
                }
            }
        }
    }
    hits.sort();
    hits.dedup();
    match hits.as_slice() {
        [] => Ok(None),
        [(id, machine)] => {
            if machine != state.machine_id.as_ref() {
                state.fleet_session_authorization.write().await.insert(
                    id.clone(),
                    FleetSessionAuthorizationContext::owner(machine.clone()),
                );
            }
            Ok(Some(id.clone()))
        }
        _ => Err(ApiError::bad_request(format!(
            "slug `{raw}` has multiple live holders: {}",
            hits.iter()
                .map(|(id, machine)| format!("{id}@{machine}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

async fn resolve_remote_session_ref(
    state: &AppState,
    raw: &str,
) -> Result<Option<String>, ApiError> {
    if !state.coordinator {
        return Ok(None);
    }
    let peers = {
        let guard = state.peers.read().await;
        guard.values().cloned().collect::<Vec<_>>()
    };
    let mut exact_hits: Vec<(String, String)> = Vec::new();
    let mut prefix_hits: Vec<(String, String)> = Vec::new();
    for peer in peers {
        let sessions = peer.sessions.read().await;
        for record in sessions.values() {
            let matched = record.id == raw
                || record.slug.as_deref() == Some(raw)
                || record.harness_session_id.as_deref().map(str::trim) == Some(raw);
            if matched {
                exact_hits.push((record.id.clone(), peer.machine_id.clone()));
            } else if raw.len() >= 2
                && record
                    .slug
                    .as_deref()
                    .is_some_and(|slug| slug.starts_with(raw))
            {
                prefix_hits.push((record.id.clone(), peer.machine_id.clone()));
            }
        }
    }
    let mut hits = if exact_hits.is_empty() {
        prefix_hits
    } else {
        exact_hits
    };
    hits.sort();
    hits.dedup();
    match hits.as_slice() {
        [] => Ok(None),
        [(id, machine)] => {
            // a mirrored record on a peer whose link is down still names its
            // owner; the cloud route needs that binding, as the slug path records.
            state.fleet_session_authorization.write().await.insert(
                id.clone(),
                FleetSessionAuthorizationContext::owner(machine.clone()),
            );
            Ok(Some(id.clone()))
        }
        many => {
            let detail = many
                .iter()
                .take(5)
                .map(|(id, machine)| format!("{id}@{machine}"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(ApiError::bad_request(format!(
                "session ref `{raw}` is ambiguous; matched {detail}"
            )))
        }
    }
}

/// Resolve a configured agent id to its newest live session. Local and remote
/// records use the same qualified identity captured at launch.
pub(super) async fn resolve_agent_ref(
    state: &AppState,
    raw: &str,
    include_peers: bool,
) -> Result<Option<String>, ApiError> {
    let reference = raw.to_string();
    let local_hit = tokio::task::spawn_blocking(move || {
        session::list_records_where(
            session::ScopeFilter {
                scope: None,
                all_scopes: true,
                include_exited: false,
            },
            |record| {
                agent_reference_matches(record.agent.as_deref(), &reference)
                    && !crate::agent_holder::is_helper(&record.id)
            },
        )
        .ok()
        .and_then(|records| records.into_iter().max_by_key(|r| r.last_state_change_ms))
    })
    .await
    .map_err(|err| ApiError::internal(format!("blocking task join: {err}")))?;
    if let Some(record) = local_hit {
        return Ok(Some(record.id));
    }
    if !include_peers {
        return Ok(None);
    }
    if state.coordinator {
        let peers = {
            let guard = state.peers.read().await;
            guard.values().cloned().collect::<Vec<_>>()
        };
        let mut hits: Vec<(String, String)> = Vec::new(); // (id, machine_id)
        for peer in peers {
            if !peer.is_online() {
                continue;
            }
            let sessions = peer.sessions.read().await;
            for record in sessions.values() {
                if agent_reference_matches(record.agent.as_deref(), raw)
                    && session::is_mirror_record_live(record)
                {
                    hits.push((record.id.clone(), peer.machine_id.clone()));
                }
            }
        }
        hits.sort();
        hits.dedup();
        match hits.as_slice() {
            [] => {}
            [(id, machine)] => {
                state.fleet_session_authorization.write().await.insert(
                    id.clone(),
                    FleetSessionAuthorizationContext::owner(machine.clone()),
                );
                return Ok(Some(id.clone()));
            }
            many => {
                let detail = many
                    .iter()
                    .take(5)
                    .map(|(id, machine)| format!("{id}@{machine}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(ApiError::bad_request(format!(
                    "session ref `{raw}` is ambiguous; matched {detail}"
                )));
            }
        }
    }
    if let Some(id) = resolve_live_agent_via_fleet(state, raw).await? {
        return Ok(Some(id));
    }
    Ok(None)
}

/// A participant owns no peer sockets, so the mirror scan above is always
/// empty for it and the exact-slug cloud path cannot see a successor that
/// runs under a suffixed slug. Its only live-successor signal is the
/// authoritative fleet projection. With no live successor the alias keeps
/// answering the ended holder. A failed projection still surfaces as an error.
pub(super) async fn resolve_live_agent_via_fleet(
    state: &AppState,
    raw: &str,
) -> Result<Option<String>, ApiError> {
    if crate::session_id::is_canonical(raw) || !state.reads_fleet_from_cloud() {
        return Ok(None);
    }
    let snapshot = crate::fleet::Client::new(state.fleet_registry.clone())
        .snapshot(&crate::fleet::SnapshotRequest {
            version: crate::fleet::VERSION,
            deadline_ms: session::now_ms().saturating_add(4_000),
            machines: None,
            sessions: crate::fleet::SessionBounds {
                limit_per_machine: crate::fleet::MAX_SESSIONS_PER_MACHINE,
                cursor: None,
                session_id: None,
            },
            include_self: false,
            allow_truncated: false,
            metadata: crate::fleet::MetadataBounds {
                accounts: false,
                messages_per_session: 0,
            },
        })
        .await
        .map_err(fleet_error_to_api)?;
    let missing_peer = snapshot
        .machines
        .iter()
        .any(|machine| machine.completeness.state == crate::fleet::ProjectionState::Missing);
    let lane = if missing_peer {
        let raw = raw.to_owned();
        tokio::task::spawn_blocking(move || crate::agents::network_lane_host(&raw))
            .await
            .map_err(|error| ApiError::internal(error.to_string()))?
            .map_err(|error| ApiError::internal(error.to_string()))?
    } else {
        None
    };
    match named_live_agent_in_snapshot(&snapshot, raw, lane.as_ref())? {
        Some((id, machine)) => {
            state
                .fleet_session_authorization
                .write()
                .await
                .insert(id.clone(), FleetSessionAuthorizationContext::owner(machine));
            Ok(Some(id))
        }
        None => Ok(None),
    }
}

/// Exact named-lane lookup over a fleet projection. A missing peer could hide
/// a second owner, so a single hit is authoritative beside one only for a
/// network-placement agent (`lane`: qualified id and signed network host):
/// those launch only on that host, so the hit must be the lane's agent on the
/// host. Every other agent needs a complete view. A truncated window and
/// ambiguity always refuse.
pub(super) fn named_live_agent_in_snapshot(
    snapshot: &crate::fleet::SnapshotResponse,
    raw: &str,
    lane: Option<&(String, String)>,
) -> Result<Option<(String, String)>, ApiError> {
    let mut hits = projected_agent_sessions(snapshot)
        .into_iter()
        .filter(|entry| {
            projected_session_live(false, entry.session)
                && entry
                    .session
                    .row
                    .get("state")
                    .and_then(Json::as_str)
                    .is_some_and(|state| state != "exited")
                && crate::session_id::is_canonical(entry.id)
                && agent_reference_matches(Some(entry.agent), raw)
        })
        .map(|entry| (entry.id.to_owned(), entry.machine.to_owned()))
        .collect::<Vec<_>>();
    hits.sort();
    hits.dedup();
    let missing_peer = snapshot
        .machines
        .iter()
        .any(|machine| machine.completeness.state == crate::fleet::ProjectionState::Missing);
    let hosted = |(id, machine): &(String, String)| {
        lane.is_some_and(|(qualified, host)| {
            machine == host
                && projected_agent_sessions(snapshot)
                    .iter()
                    .any(|entry| entry.id == id && entry.agent == qualified)
        })
    };
    if snapshot.truncated || (missing_peer && !(hits.len() == 1 && hosted(&hits[0]))) {
        return Err(agent_owner_projection_error(snapshot));
    }
    match hits.len() {
        0 => Ok(None),
        1 => Ok(hits.pop()),
        _ => {
            let detail = hits
                .iter()
                .take(5)
                .map(|(id, machine)| format!("{id}@{machine}"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(ApiError::bad_request(format!(
                "session ref `{raw}` is ambiguous; matched {detail}"
            )))
        }
    }
}

pub(super) struct ProjectedAgentSession<'a> {
    pub(super) agent: &'a str,
    pub(super) id: &'a str,
    pub(super) machine: &'a str,
    pub(super) session: &'a crate::fleet::ProjectedSession,
}

fn agent_owner_projection_error(snapshot: &crate::fleet::SnapshotResponse) -> ApiError {
    // stale rows still constrain ownership; only missing rows leave a peer unknown.
    let mut missing = snapshot
        .machines
        .iter()
        .filter(|machine| machine.completeness.state == crate::fleet::ProjectionState::Missing)
        .map(|machine| machine.completeness.machine_id.as_str())
        .collect::<Vec<_>>();
    missing.sort_unstable();
    missing.dedup();
    let mut reasons = Vec::new();
    if !missing.is_empty() {
        reasons.push(format!(
            "missing projection rows from machines: {}",
            missing.join(", ")
        ));
    }
    if snapshot.truncated {
        reasons.push("session projection is truncated".to_string());
    }
    ApiError::bad_request(format!(
        "cannot resolve agent owners: {}",
        reasons.join("; ")
    ))
}

/// A stale peer's last projected rows count as live, so they still name every
/// instance it held. Only a machine with no rows at all, or a truncated
/// window, leaves an owner unknown. This is exact for network agents, which
/// launch only on the network host, so a stale peer cannot have started one
/// since; activation and adoption rely on that. Name resolution accepts the
/// same view: requiring every peer fresh failed every agent-name lookup, and
/// every network-agent restart or adoption, for as long as any one writer
/// lagged.
pub(super) fn agent_owners_in_snapshot(
    snapshot: &crate::fleet::SnapshotResponse,
) -> Result<Vec<ProjectedAgentSession<'_>>, ApiError> {
    if snapshot.truncated
        || snapshot
            .machines
            .iter()
            .any(|machine| machine.completeness.state == crate::fleet::ProjectionState::Missing)
    {
        return Err(agent_owner_projection_error(snapshot));
    }
    Ok(projected_agent_sessions(snapshot))
}

fn projected_agent_sessions(
    snapshot: &crate::fleet::SnapshotResponse,
) -> Vec<ProjectedAgentSession<'_>> {
    let mut live = Vec::new();
    for machine in &snapshot.machines {
        for projected in &machine.sessions {
            // a stale lease cannot prove an owner ended. only an explicit
            // dead report, fresh negative socket report or terminal row can.
            let dead = projected.liveness.state == crate::fleet::LivenessState::Dead
                || (projected.liveness.state == crate::fleet::LivenessState::Fresh
                    && projected.row.get("live").and_then(Json::as_bool) == Some(false));
            if !dead
                && projected
                    .row
                    .get("state")
                    .and_then(Json::as_str)
                    .is_none_or(|state| state != "exited")
                && projected.row.get("exited_at_ms").is_none_or(Json::is_null)
                && let Some(agent) = projected.row.get("agent").and_then(Json::as_str)
                && let Some(id) = projected.row.get("id").and_then(Json::as_str)
            {
                live.push(ProjectedAgentSession {
                    agent,
                    id,
                    machine: machine.completeness.machine_id.as_str(),
                    session: projected,
                });
            }
        }
    }
    live
}

fn agent_reference_matches(agent: Option<&str>, reference: &str) -> bool {
    agent.is_some_and(|agent| {
        agent == reference
            || agent
                .split_once(':')
                .is_some_and(|(_, name)| name == reference)
    })
}
