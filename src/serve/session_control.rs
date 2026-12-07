use super::*;
use aws_lc_rs::digest::{Context as HashContext, SHA256};
use std::io::{Read, Seek};
use tokio::io::AsyncReadExt;

// --- /api/sessions/<id>/stop -----------------------------------------------

#[derive(Default, Deserialize)]
pub(super) struct StopQuery {
    #[serde(default)]
    pub(super) reason: Option<String>,
    #[serde(default)]
    pub(super) preserve_children: bool,
    /// Explicit intent for the orphaning guard (control_verbs): stop even
    /// though the session owns open tasks or live children.
    #[serde(default)]
    pub(super) orphan_ok: bool,
    /// Explicit intent for the orphaning guard: move the session's open
    /// tasks and live children to this live session before stopping.
    #[serde(default)]
    pub(super) successor: Option<String>,
}

/// Hang up the session's live PTY leader (`remote.md` §3 — 204 on
/// success). Idempotent: a session whose owned process is already gone
/// returns 204 too. Remote (peer-mirrored) sessions route the stop to the
/// owning peer via the federation `Lifecycle::Stop` action (roles.md §7).
fn remote_stop_error(error: PeerRequestError) -> ApiError {
    let status = match &error {
        PeerRequestError::Answered { status, .. } => {
            StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
        }
        _ => StatusCode::BAD_GATEWAY,
    };
    ApiError {
        status,
        message: error.to_string(),
    }
}

#[utoipa::path(post, path = "/api/sessions/{id}/stop", tag = "control",
    params(("id" = String, Path, description = "session id")),
    responses((status = 204, description = "session terminated"), (status = 409, description = "stopping would orphan open tasks or live children"), (status = 502, description = "remote peer unreachable")))]
pub(super) async fn stop_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(query): Query<StopQuery>,
) -> Result<StatusCode, FleetHandlerError> {
    // exact run: a stop is process cleanup, and internal callers (a
    // predecessor retiring itself after its successor took over) name the
    // physical run. the successor holds the slug, so a human stops the live
    // agent by its slug or current id.
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionStop,
        &session_authorization_resource(&state, &id).await,
    )?;
    // a peer-owned session stops over its federation link below; only a
    // session with no link needs the cloud command lane.
    if query.preserve_children
        && !local_session_exists(&id).await
        && peer_for_session(&state, &id).await.is_err()
    {
        cloud_session_command(
            &state,
            &id,
            crate::fleet::CommandKind::Stop,
            serde_json::json!({"preserve_children": true}),
            None,
        )
        .await
        .map_err(fleet_error_to_api)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    if is_remote_session(&state, &id).await {
        let stop = if query.preserve_children {
            federation::LifecycleAction::StopPreservingChildren
        } else if query.successor.is_some() || query.orphan_ok || query.reason.is_some() {
            federation::LifecycleAction::StopWithIntent {
                reason: query.reason.clone(),
                successor: query.successor.clone(),
                orphan_ok: query.orphan_ok,
            }
        } else {
            federation::LifecycleAction::Stop
        };
        if let Ok(peer) = peer_for_session(&state, &id).await {
            match route_remote_lifecycle(&state, &id, &actor, stop).await {
                Ok(()) => {
                    mark_remote_session_exited(&state, &peer, &id, None).await;
                    dismiss_session_in_background(&state, id);
                    return Ok(StatusCode::NO_CONTENT);
                }
                Err(error) => {
                    // an owner refusal is authoritative. preservation also
                    // needs the owner's receipt: an exited mirror says nothing
                    // about whether its children were detached.
                    if !query.preserve_children
                        && error.is_retryable()
                        && remote_session_already_stopped(&peer, &id).await
                    {
                        mark_remote_session_exited(&state, &peer, &id, None).await;
                        dismiss_session_in_background(&state, id);
                        return Ok(StatusCode::NO_CONTENT);
                    }
                    return Err(remote_stop_error(error).into());
                }
            }
        } else if crate::commands::cloud_writer::command_transport_available() {
            cloud_session_command(
                &state,
                &id,
                crate::fleet::CommandKind::Stop,
                serde_json::json!({"reason": query.reason, "successor": query.successor, "orphan_ok": query.orphan_ok}),
                None,
            )
            .await
            .map_err(fleet_error_to_api)?;
            dismiss_session_in_background(&state, id);
            return Ok(StatusCode::NO_CONTENT);
        } else {
            route_remote_lifecycle(&state, &id, &actor, stop)
                .await
                .map_err(remote_stop_error)?;
            dismiss_session_in_background(&state, id);
            return Ok(StatusCode::NO_CONTENT);
        }
    }

    let action_actor = crate::events::ActionActor::from(&actor);
    let target_id = id.clone();
    let intent = crate::commands::control_verbs::OrdinaryStopIntent {
        successor: query.successor.clone(),
        orphan_ok: query.orphan_ok,
    };
    let authority = stop_successor_authority(state.clone());
    let stop_result = tokio::task::spawn_blocking(move || {
        // the ordinary-stop guard runs here so a CLI fallthrough to a remote
        // owner cannot bypass it: the owner refuses orphaning stops without
        // explicit intent the same way the CLI does for local targets.
        let cascade = if query.preserve_children {
            crate::commands::control_verbs::Cascade::PreserveChildren
        } else {
            crate::commands::control_verbs::Cascade::Descendants
        };
        let reason = if query.preserve_children {
            crate::events::ActionCause::ORIGIN_INTERNAL_STOP
        } else {
            crate::events::ActionCause::ORIGIN_API_STOP
        };
        crate::commands::control_verbs::stop_session_ordinary(
            &target_id,
            cascade,
            &action_actor,
            Some(query.reason.as_deref().unwrap_or(reason)),
            &intent,
            false,
            Some(&authority),
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?;

    match stop_result {
        Err(err) => {
            let status = if err.is::<crate::commands::control_verbs::StopRefusal>() {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            return Err(ApiError {
                status,
                message: format!("{err:#}"),
            }
            .into());
        }
        Ok(Some(transfer)) => {
            tracing::info!(
                session_id = %id,
                successor = %transfer.successor,
                tasks_moved = transfer.tasks_moved.len(),
                children_moved = transfer.children_moved.len(),
                "stop moved orphaned work to its successor before stopping"
            );
        }
        Ok(None) => {}
    }

    if id.starts_with("wr-") {
        let wr_id = id.clone();
        if let Ok(records) = tokio::task::spawn_blocking(move || {
            session::list_records(session::ScopeFilter {
                scope: None,
                all_scopes: true,
                include_exited: true,
            })
        })
        .await
        .unwrap_or(Ok(Vec::new()))
        {
            for record in records {
                if record.workflow.as_ref().is_some_and(|w| w.run_id == wr_id)
                    && let Err(error) = state.sync_writer.write_session_dismiss(&record.id).await
                {
                    tracing::error!("sync writer: {error:#}");
                }
            }
        }
    } else {
        if let Err(error) = state.sync_writer.write_session_dismiss(&id).await {
            tracing::error!("sync writer: {error:#}");
        }
    }

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct FinishBody {
    #[serde(default)]
    pub(super) message: Option<String>,
    #[serde(default)]
    pub(super) handoff: Option<String>,
    #[serde(default)]
    pub(super) grace: Option<String>,
    #[serde(default)]
    pub(super) force: bool,
    /// The invoking session, when the caller authenticates as a machine rather
    /// than carrying its own session actor (a CLI reaching the paired
    /// coordinator). A verified session actor always wins over this claim.
    #[serde(default)]
    pub(super) caller: Option<String>,
}

/// Run `tm finish` against one session. A local session runs the CLI's own
/// finish logic here; a session a peer owns is routed to that peer over the
/// federation lifecycle lane, carrying the result and the caller so the owner
/// notifies and records exactly as the caller's local finish would.
#[utoipa::path(post, path = "/api/sessions/{id}/finish", tag = "control",
    params(("id" = String, Path, description = "session id")),
    request_body = FinishBody,
    responses((status = 200, description = "session finished")))]
pub(super) async fn finish_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<FinishBody>,
) -> Result<axum::Json<Json>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    // the local finish gates on `session.control`; the same action and check
    // apply here, and again on the owner for a routed finish.
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    let caller = crate::commands::finish::caller_actor(&actor, body.caller.as_deref());
    if is_remote_session(&state, &id).await {
        // no cloud-side finish: the cloud lane has no command for it, and a
        // finish that never reaches its owner must say so rather than report
        // success. A paired federation link is the only carrier.
        if let Err(message) = peer_for_session(&state, &id).await {
            return Err(ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: format!(
                    "finish needs a federation link to the session's owner: {message}"
                ),
            });
        }
        route_remote_lifecycle(
            &state,
            &id,
            &actor,
            federation::LifecycleAction::Finish {
                message: body.message,
                handoff: body.handoff,
                grace: body.grace,
                force: body.force,
                caller: body.caller,
            },
        )
        .await
        .map_err(|message| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: format!("remote finish failed: {message}"),
        })?;
        return Ok(axum::Json(
            serde_json::json!({ "ok": true, "session_id": id }),
        ));
    }
    let request = crate::commands::finish::FinishRequest {
        session: Some(id.clone()),
        message: body.message,
        handoff: body.handoff,
        grace: body.grace,
        force: body.force,
        caller,
    };
    tokio::task::spawn_blocking(move || crate::commands::finish::run_finish(request))
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    Ok(axum::Json(
        serde_json::json!({ "ok": true, "session_id": id }),
    ))
}

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub(super) struct OrganizeBody {
    pub(super) parent: String,
}

pub(super) async fn session_record_for_placement(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
) -> Result<Option<SessionRecord>, ApiError> {
    if let Ok(record) = session::load_record(session_id) {
        return Ok(Some(record));
    }
    if let Some((record, _)) = remote_session_record(state, session_id).await {
        return Ok(Some(record));
    }
    let Ok(peer) = peer_for_session(state, session_id).await else {
        return Ok(None);
    };
    let payload = peer_data_request(
        &peer,
        actor,
        session_id,
        DataRequestKind::SessionView,
        Json::Null,
    )
    .await
    .map_err(|error| error.api(StatusCode::SERVICE_UNAVAILABLE, "read session ancestry"))?;
    let view: SessionView = serde_json::from_value(payload)
        .map_err(|error| ApiError::internal(format!("decode session ancestry: {error}")))?;
    Ok(Some(view.record))
}

pub(super) async fn validate_reparent(
    state: &AppState,
    actor: &crate::authorization::Actor,
    child_id: &str,
    parent: &SessionRecord,
) -> Result<(), ApiError> {
    let mut current = parent.clone();
    let mut seen = HashSet::new();
    loop {
        if current.id == child_id {
            return Err(ApiError::bad_request(format!(
                "cannot reparent {child_id} under {}: {} is already a descendant of {child_id} (would create a cycle)",
                parent.id, parent.id
            )));
        }
        if !seen.insert(current.id.clone()) {
            return Err(ApiError::bad_request(format!(
                "cannot reparent {child_id} under {}: its existing parent chain already contains a cycle at {}",
                parent.id, current.id
            )));
        }
        if seen.len() > 1024 {
            return Err(ApiError::bad_request(format!(
                "cannot reparent {child_id} under {}: parent chain exceeds the safety bound",
                parent.id
            )));
        }
        let Some(next_id) = current.parent_id.clone() else {
            return Ok(());
        };
        if next_id == child_id {
            return Err(ApiError::bad_request(format!(
                "cannot reparent {child_id} under {}: {} is already a descendant of {child_id} (would create a cycle)",
                parent.id, parent.id
            )));
        }
        let Some(next) = session_record_for_placement(state, actor, &next_id).await? else {
            // a session launched by a global agent records the agent's name as
            // its parent, and an agent has no parent, so the chain ends there.
            if crate::config_engine::runtime_global_snapshot()
                .is_ok_and(|snapshot| snapshot.resolve_agent(&next_id).is_some())
            {
                return Ok(());
            }
            return Err(ApiError::bad_request(format!(
                "cannot reparent {child_id} under {}: cannot verify parent chain at {next_id}",
                parent.id
            )));
        };
        current = next;
    }
}

/// move one session under another. every CLI routes this mutation through the
/// fleet coordinator, whose lock covers both the cross-machine ancestry check
/// and the durable write on the child's owning daemon.
#[utoipa::path(post, path = "/api/sessions/{id}/organize", tag = "control",
    params(("id" = String, Path, description = "session id")),
    request_body = OrganizeBody,
    responses((status = 200, body = crate::commands::control_verbs::OrganizeResult), (status = 400, description = "invalid parent or cycle")))]
pub(super) async fn organize_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(child_ref): Path<String>,
    axum::Json(body): axum::Json<OrganizeBody>,
) -> Result<axum::Json<crate::commands::control_verbs::OrganizeResult>, ApiError> {
    if state.participant {
        return relay_session_placement(actor, child_ref, SessionPlacement::Organize(body)).await;
    }
    organize_session(state, actor, child_ref, body).await
}

pub(super) async fn organize_session(
    state: AppState,
    actor: crate::authorization::Actor,
    child_ref: String,
    body: OrganizeBody,
) -> Result<axum::Json<crate::commands::control_verbs::OrganizeResult>, ApiError> {
    let _move_guard = state.session_organization_lock.lock().await;
    let child_id = resolve_operational_ref(&state, &child_ref).await?;
    let parent_id = resolve_operational_ref(&state, &body.parent).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &child_id).await,
    )?;
    let child = session_record_for_placement(&state, &actor, &child_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("session `{child_ref}` was not found")))?;
    let parent = session_record_for_placement(&state, &actor, &parent_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("session `{}` was not found", body.parent)))?;
    validate_reparent(&state, &actor, &child_id, &parent).await?;

    let result = if local_session_exists(&child_id).await {
        let child_for_move = child_id.clone();
        let parent_for_move = parent_id.clone();
        let action_actor = crate::events::ActionActor::from(&actor);
        let result = tokio::task::spawn_blocking(move || {
            crate::commands::control_verbs::reparent_local_with_actor(
                &child_for_move,
                &parent_for_move,
                &action_actor,
            )
        })
        .await
        .map_err(|error| ApiError::internal(format!("reparent task join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        let record = session::load_record(&child_id)
            .map_err(|error| ApiError::internal(format!("reload reparented session: {error:#}")))?;
        if let Some(fanout) = state.fanouts.read().await.get(&child_id).cloned() {
            *fanout.record.lock().expect("fanout record lock poisoned") = record.clone();
        }
        publish_session_identity(&state, &record, None).await;
        state.participant_identity_notify.notify_waiters();
        result
    } else {
        let previous_parent = child.parent_id.clone();
        let payload = match route_remote_data_request(
            &state,
            &actor,
            &child_id,
            DataRequestKind::Reparent,
            serde_json::json!({ "parent_id": parent_id }),
        )
        .await
        {
            Ok(payload) => payload,
            Err(error) => {
                if mirrored_parent_is(&state, &child_id, &parent_id).await {
                    serde_json::to_value(crate::commands::control_verbs::OrganizeResult {
                        session: child_id.clone(),
                        parent: parent_id.clone(),
                        previous_parent,
                    })
                    .map_err(|encode_error| {
                        ApiError::internal(format!("encode recovered move: {encode_error}"))
                    })?
                } else {
                    return Err(error.api(StatusCode::SERVICE_UNAVAILABLE, "move remote session"));
                }
            }
        };
        let result = serde_json::from_value(payload)
            .map_err(|error| ApiError::internal(format!("decode move response: {error}")))?;
        let peer = peer_for_session(&state, &child_id)
            .await
            .map_err(|error| ApiError::internal(format!("moved peer session vanished: {error}")))?;
        let record = {
            let mut sessions = peer.sessions.write().await;
            let Some(record) = sessions.get_mut(&child_id) else {
                return Ok(axum::Json(result));
            };
            record.parent_id = Some(parent_id.clone());
            record.clone()
        };
        publish_session_identity(&state, &record, Some(peer.machine_id.clone())).await;
        result
    };
    Ok(axum::Json(result))
}

#[utoipa::path(post, path = "/api/sessions/{id}/detach", tag = "control",
    params(("id" = String, Path, description = "session id or existing slug")),
    responses(
        (status = 200, body = crate::session::SessionRecord),
        (status = 404, description = "no such session")
    ))]
pub(super) async fn detach_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<SessionRecord>, ApiError> {
    if state.participant {
        return relay_session_placement(actor, id, SessionPlacement::Detach).await;
    }
    detach_session(state, actor, id).await
}

pub(super) async fn detach_session(
    state: AppState,
    actor: crate::authorization::Actor,
    id: String,
) -> Result<axum::Json<SessionRecord>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    let remote = is_remote_session(&state, &id).await;
    if !remote && !local_session_exists(&id).await {
        return Err(ApiError::not_found(format!("session `{id}` was not found")));
    }
    let mut record = if remote {
        let payload = route_remote_command(&state, &id, &actor, FedCommand::Detach)
            .await
            .map_err(|message| ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: format!("remote session detach failed: {message}"),
            })?
            .ok_or_else(|| {
                ApiError::internal("remote session detach returned no session record")
            })?;
        let record: SessionRecord = serde_json::from_value(payload).map_err(|error| {
            ApiError::internal(format!("invalid remote detach response: {error}"))
        })?;
        let (record, origin_machine_id) = update_remote_session_identity(&state, record).await?;
        publish_session_identity(&state, &record, origin_machine_id).await;
        record
    } else {
        detach_local_session(&state, &id, &actor).await?
    };
    session::clear_authorization_fields_for_output(&mut record);
    Ok(axum::Json(redact_response(record)?))
}

pub(super) async fn withdraw_local(
    session_id: &str,
    client_message_id: String,
) -> Result<bool, ApiError> {
    let id = session_id.to_string();
    let withdrawal = tokio::task::spawn_blocking(move || {
        let record = session::load_record(&id)?;
        crate::mailbox::withdraw(&record.scope, &record.id, &client_message_id)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::internal(format!("withdraw waiting send: {e:#}")))?;
    Ok(withdrawal == crate::mailbox::Withdrawal::Withdrawn)
}

/// Holding or taking back a send needs a federation link to a peer that
/// speaks it: an older peer drops a hold and delivers at once, and the cloud
/// command path cannot tell which kind of peer it reaches.
pub(super) async fn require_held_send_peer(
    state: &AppState,
    session_id: &str,
) -> Result<(), ApiError> {
    match peer_for_session(state, session_id).await {
        Ok(peer) if peer.supports_held_send() => Ok(()),
        _ => Err(ApiError::bad_request(
            "the agent's machine cannot hold or take back a send until its daemon updates",
        )),
    }
}

pub(super) async fn detach_local_session(
    state: &AppState,
    session_id: &str,
    actor: &crate::authorization::Actor,
) -> Result<SessionRecord, ApiError> {
    let id = session_id.to_string();
    let action_actor = crate::events::ActionActor::from(actor);
    tokio::task::spawn_blocking(move || {
        crate::commands::control_verbs::detach_local_with_actor(&id, &action_actor)
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let record = session::load_record(session_id)
        .map_err(|error| ApiError::internal(format!("reload detached session: {error:#}")))?;

    if let Some(fanout) = state.fanouts.read().await.get(&record.id).cloned() {
        *fanout.record.lock().expect("fanout record lock poisoned") = record.clone();
    }
    publish_session_identity(state, &record, None).await;
    state.participant_identity_notify.notify_waiters();
    Ok(record)
}

// --- POST /api/sessions/<id>/{send,answer} ---------------------------------

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct ControlBody {
    pub(super) text: String,
    #[serde(default = "default_enter")]
    pub(super) enter: bool,
    #[serde(default)]
    pub(super) source_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) client_message_id: Option<String>,
    /// Explicit GUI chat sends are already a human action in the attached
    /// terminal view, so they may inject even when that same GUI is attached.
    /// Default false keeps CLI/WS/federated send on the conservative path.
    #[serde(default)]
    pub(super) bypass_attached_human: bool,
    /// Mail delivery priority. Ignored for command and answer.
    #[serde(default)]
    pub(super) priority: SendPriority,
    /// Deliver an agent's send to a session idle past the prompt-cache
    /// window (`tm send --wake-cold`). Without it such a send is refused as
    /// `cold_target`. Ignored for command/answer.
    #[serde(default)]
    pub(super) wake_cold: bool,
    /// A person's choice to hold the send in the mailbox (`SendHold`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hold: Option<crate::delivery::SendHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cloud_service_sender: Option<crate::service_sender::CloudServiceSender>,
}

impl ControlBody {
    pub(super) fn service_digest(&self) -> Result<String, ApiError> {
        // the owner sidecar supplies client_message_id from the authenticated
        // envelope. bind it too so a proof cannot authorize another command.
        let fields = (
            &self.text,
            self.enter,
            &self.source_session,
            &self.client_message_id,
            self.bypass_attached_human,
            self.priority,
            self.wake_cold,
        );
        let bytes = match self.hold {
            None => serde_json::to_vec(&fields),
            Some(hold) => serde_json::to_vec(&(fields, hold)),
        }
        .map_err(|error| ApiError::internal(format!("encode service send: {error}")))?;
        Ok(federation::sha256_hex(&bytes))
    }

    pub(super) fn cloud_service_actor(
        &self,
        state: &AppState,
        actor: &crate::authorization::Actor,
        headers: &HeaderMap,
        session_id: &str,
    ) -> Result<Option<crate::authorization::Actor>, ApiError> {
        let Some(proof) = &self.cloud_service_sender else {
            return Ok(None);
        };
        require_cloud_sidecar(headers)?;
        let source = actor_header(headers, "x-team-machine-cloud-device")?
            .ok_or_else(|| ApiError::unauthorized("missing cloud service principal"))?;
        if actor.kind != crate::authorization::ActorKind::Service || actor.id != source {
            return Err(ApiError::unauthorized("invalid cloud service carrier"));
        }
        let service = proof
            .verify(
                &state.machine,
                source,
                session_id,
                &self.service_digest()?,
                session::now_ms(),
            )
            .map_err(|_| ApiError::unauthorized("invalid cloud service sender proof"))?;
        if self.source_session.as_deref() != Some(service.id.as_str()) {
            return Err(ApiError::forbidden(
                "cloud service source does not match its actor",
            ));
        }
        Ok(Some(service))
    }
}

#[derive(Deserialize)]
pub(super) struct ThrottleBody {
    pub(super) interval_ms: Option<u64>,
    #[serde(default)]
    pub(super) off: bool,
    #[serde(default)]
    pub(super) flush: bool,
}

#[derive(Deserialize)]
pub(super) struct CompactAtBody {
    pub(super) tokens: u64,
}

pub(super) async fn compact_at_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<CompactAtBody>,
) -> Result<axum::Json<crate::commands::compact_at::CompactAtStatus>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if !local_session_exists(&id).await {
        let payload = if peer_for_session(&state, &id).await.is_ok() {
            route_remote_command(
                &state,
                &id,
                &actor,
                FedCommand::CompactAt {
                    tokens: body.tokens,
                },
            )
            .await
            .map_err(|message| ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: format!("remote compact-at failed: {message}"),
            })?
            .ok_or_else(|| ApiError::internal("remote compact-at returned no status"))?
        } else {
            cloud_session_command(
                &state,
                &id,
                crate::fleet::CommandKind::CompactAt,
                serde_json::json!({"tokens": body.tokens}),
                None,
            )
            .await
            .map_err(fleet_error_to_api)?
        };
        return serde_json::from_value(payload)
            .map(axum::Json)
            .map_err(|e| ApiError::internal(format!("invalid compact-at response: {e}")));
    }
    tokio::task::spawn_blocking(move || crate::commands::compact_at::apply(&id, body.tokens))
        .await
        .map_err(|e| ApiError::internal(format!("join: {e}")))?
        .map(axum::Json)
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct PauseBody {
    pub(super) op: crate::pause::PauseOp,
}

#[utoipa::path(post, path = "/api/sessions/{id}/pause", tag = "control",
    params(("id" = String, Path, description = "session id or existing slug")),
    request_body = PauseBody,
    responses(
        (status = 200, body = crate::pause::PauseResult),
        (status = 404, description = "no such session")
    ))]
pub(super) async fn pause_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<PauseBody>,
) -> Result<axum::Json<crate::pause::PauseResult>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if local_session_exists(&id).await {
        return apply_pause_local(&state, &id, body.op, &actor)
            .await
            .map(axum::Json);
    }
    let payload = if peer_for_session(&state, &id).await.is_ok() {
        route_remote_command(&state, &id, &actor, FedCommand::Pause { op: body.op })
            .await
            .map_err(|message| ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: format!("remote pause failed: {message}"),
            })?
            .ok_or_else(|| ApiError::internal("remote pause returned no status"))?
    } else {
        cloud_session_command(
            &state,
            &id,
            crate::fleet::CommandKind::Pause,
            serde_json::json!({ "op": body.op }),
            None,
        )
        .await
        .map_err(fleet_error_to_api)?
    };
    serde_json::from_value(payload)
        .map(axum::Json)
        .map_err(|error| ApiError::internal(format!("invalid remote pause response: {error}")))
}

pub(super) async fn apply_pause_local(
    state: &AppState,
    id: &str,
    op: crate::pause::PauseOp,
    actor: &crate::authorization::Actor,
) -> Result<crate::pause::PauseResult, ApiError> {
    let owned = id.to_string();
    let actor = actor.clone();
    let result = tokio::task::spawn_blocking(move || crate::pause::apply(&owned, op, &actor))
        .await
        .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    reproject_session(state, id).await;
    Ok(result)
}

pub(super) async fn reproject_session(state: &AppState, id: &str) {
    let owned = id.to_string();
    let record = tokio::task::spawn_blocking(move || session::load_record(&owned).ok())
        .await
        .ok()
        .flatten();
    let Some(record) = record else {
        return;
    };
    publish_session_identity(state, &record, None).await;
}

/// a remote owner acknowledged a chat controls change. the mirror rewrites the
/// row from the cached peer record every tick, so that record takes the change
/// too, or the row snaps back until the owner next republishes.
pub(super) async fn apply_remote_chat_controls(
    state: &AppState,
    patch: &crate::sync::mutation::SessionChatControls,
) {
    if let Ok(peer) = owning_peer(state, &patch.id).await {
        let mut sessions = peer.sessions.write().await;
        if let Some(record) = sessions.get_mut(&patch.id) {
            patch.apply_to(&mut record.chat_controls);
        }
    }
    state
        .sync_writer
        .write_session_chat_controls_patch(patch)
        .await;
}

pub(super) async fn throttle_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<ThrottleBody>,
) -> Result<axum::Json<crate::commands::throttle::ThrottleStatus>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if !local_session_exists(&id).await {
        let payload = if peer_for_session(&state, &id).await.is_ok() {
            route_remote_command(
                &state,
                &id,
                &actor,
                FedCommand::Throttle {
                    interval_ms: body.interval_ms,
                    off: body.off,
                    flush: body.flush,
                },
            )
            .await
            .map_err(|message| ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: format!("remote throttle failed: {message}"),
            })?
            .ok_or_else(|| ApiError::internal("remote throttle returned no status"))?
        } else {
            cloud_session_command(
                &state,
                &id,
                crate::fleet::CommandKind::Throttle,
                serde_json::json!({
                    "interval_ms": body.interval_ms,
                    "off": body.off,
                    "flush": body.flush,
                }),
                None,
            )
            .await
            .map_err(fleet_error_to_api)?
        };
        let status: crate::commands::throttle::ThrottleStatus = serde_json::from_value(payload)
            .map_err(|error| {
                ApiError::internal(format!("invalid remote throttle response: {error}"))
            })?;
        if let Some(ms) = body.interval_ms.or(body.off.then_some(0)) {
            apply_remote_chat_controls(
                &state,
                &crate::sync::mutation::SessionChatControls {
                    id: id.clone(),
                    throttle_ms: Some(ms),
                    ..Default::default()
                },
            )
            .await;
        }
        return Ok(axum::Json(status));
    }
    let self_flush =
        body.flush && actor.kind == crate::authorization::ActorKind::AgentSession && actor.id == id;
    apply_throttle_local(&state, &id, body, self_flush)
        .await
        .map(axum::Json)
}

pub(super) async fn apply_throttle_local(
    state: &AppState,
    id: &str,
    body: ThrottleBody,
    self_flush: bool,
) -> Result<crate::commands::throttle::ThrottleStatus, ApiError> {
    let owned = id.to_string();
    let update = body.interval_ms.is_some() || body.off;
    let status = tokio::task::spawn_blocking(move || {
        crate::commands::throttle::apply(&owned, body.interval_ms, body.off, body.flush, self_flush)
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    if update {
        reproject_session(state, id).await;
    }
    Ok(status)
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct SlugBody {
    pub(super) name: String,
}

#[utoipa::path(post, path = "/api/sessions/{id}/slug", tag = "control",
    params(("id" = String, Path, description = "session id or existing slug")),
    request_body = SlugBody,
    responses(
        (status = 200, body = crate::session::SessionRecord),
        (status = 400, description = "invalid or reserved slug"),
        (status = 404, description = "no such session")
    ))]
pub(super) async fn slug_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<SlugBody>,
) -> Result<axum::Json<SessionRecord>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    let remote = is_remote_session(&state, &id).await;
    if !remote && !local_session_exists(&id).await {
        return Err(ApiError::not_found(format!("session `{id}` was not found")));
    }
    let mut record = if remote {
        let payload =
            route_remote_command(&state, &id, &actor, FedCommand::Slug { name: body.name })
                .await
                .map_err(|message| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("remote slug rename failed: {message}"),
                })?
                .ok_or_else(|| {
                    ApiError::internal("remote slug rename returned no session record")
                })?;
        let record: SessionRecord = serde_json::from_value(payload).map_err(|error| {
            ApiError::internal(format!("invalid remote slug response: {error}"))
        })?;
        let (record, origin_machine_id) = update_remote_session_identity(&state, record).await?;
        publish_session_identity(&state, &record, origin_machine_id).await;
        record
    } else {
        rename_local_session(&state, &id, &body.name).await?
    };
    session::clear_authorization_fields_for_output(&mut record);
    Ok(axum::Json(redact_response(record)?))
}

pub(super) async fn rename_local_session(
    state: &AppState,
    session_id: &str,
    name: &str,
) -> Result<SessionRecord, ApiError> {
    let id = session_id.to_string();
    let name = name.to_string();
    let (old_slug, record) = tokio::task::spawn_blocking(move || {
        let old_slug = session::load_record(&id).ok().and_then(|r| r.slug);
        let record = session::rename_slug(&id, &name)?;
        if let Some(new_slug) = record.slug.as_deref()
            && let Err(error) =
                crate::task_slots::rebind_renamed_lead(&record, old_slug.as_deref(), new_slug)
        {
            tracing::warn!(session = %record.id, "rebind slot rules after rename: {error:#}");
        }
        Ok::<_, anyhow::Error>((old_slug, record))
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let _ = old_slug;

    if let Some(fanout) = state.fanouts.read().await.get(&record.id).cloned() {
        *fanout.record.lock().expect("fanout record lock poisoned") = record.clone();
    }
    publish_session_identity(state, &record, None).await;
    state.participant_identity_notify.notify_waiters();
    Ok(record)
}

async fn update_remote_session_identity(
    state: &AppState,
    renamed: SessionRecord,
) -> Result<(SessionRecord, Option<String>), ApiError> {
    let peer = peer_for_session(state, &renamed.id)
        .await
        .map_err(|message| {
            ApiError::internal(format!("renamed peer session vanished: {message}"))
        })?;
    let mut sessions = peer.sessions.write().await;
    // the owner applied the rename and returned its own record, so that record
    // is the authority. the mirror carries a peer's live sessions only, so an
    // ended session has no entry to refresh, and a missing one must not fail a
    // rename the owner already committed.
    if let Some(mirrored) = sessions.get_mut(&renamed.id) {
        mirrored.slug.clone_from(&renamed.slug);
        mirrored.title.clone_from(&renamed.title);
        mirrored.slug_pinned = renamed.slug_pinned;
    }
    let record = renamed;
    let origin_machine_id = Some(
        record
            .machine_id
            .clone()
            .unwrap_or_else(|| peer.machine_id.clone()),
    );
    Ok((record, origin_machine_id))
}

pub(super) async fn publish_session_identity(
    state: &AppState,
    record: &SessionRecord,
    origin_machine_id: Option<String>,
) {
    let mut projected = record.clone();
    if origin_machine_id.is_none() {
        enrich_session_for_zero_mirror(&mut projected, state);
    }
    state.sync_writer.write_session_upsert(&projected).await;
    let title = projected.title.clone().unwrap_or_else(|| {
        projected
            .slug
            .clone()
            .unwrap_or_else(|| projected.id.clone())
    });
    let slug = projected
        .slug
        .clone()
        .unwrap_or_else(|| projected.id.clone());
    let _ = state.global_tx.send(Arc::new(WsEvent::SessionIdentity {
        seq: next_global_seq(state),
        session_id: projected.id,
        origin_machine_id,
        title,
        slug,
        slug_pinned: projected.slug_pinned,
    }));
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CommandBody {
    #[schema(pattern = r"^/\S.*$", example = "/status")]
    pub(super) text: String,
    #[serde(default = "default_enter")]
    pub(super) enter: bool,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct AnswerBody {
    pub(super) request_id: Option<String>,
    /// Free-form answer text. Exactly one of `text`, `option_index`, or
    /// `option_label` must be present.
    #[schema(example = "blue")]
    pub(super) text: Option<String>,
    /// Zero-based index into the current `pending_question.options` array.
    #[schema(example = 0)]
    pub(super) option_index: Option<usize>,
    /// Exact option label from the current `pending_question.options` array.
    #[schema(example = "blue")]
    pub(super) option_label: Option<String>,
    #[serde(default = "default_enter")]
    pub(super) enter: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct InputBody {
    pub(super) bytes_b64: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct ContinueBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) text: Option<String>,
}

pub(super) fn default_enter() -> bool {
    true
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ControlResponse {
    pub(super) ok: bool,
    pub(super) session_id: String,
    pub(super) kind: String,
    pub(super) text: String,
    pub(super) enter: bool,
}

fn control_response(
    session_id: String,
    kind: &'static str,
    text: String,
    enter: bool,
) -> ControlResponse {
    ControlResponse {
        ok: true,
        session_id,
        kind: kind.to_string(),
        text,
        enter,
    }
}

#[utoipa::path(post, path = "/api/sessions/{id}/send", tag = "control",
    params(("id" = String, Path, description = "session id")), request_body = ControlBody,
    responses((status = 200, body = crate::delivery::SendDelivery)))]
pub(super) async fn send_handler(
    State(state): State<AppState>,
    Extension(mut actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    headers: HeaderMap,
    credential: Option<Extension<crate::service_credentials::Credential>>,
    axum::Json(mut body): axum::Json<ControlBody>,
) -> Result<axum::Json<crate::delivery::SendDelivery>, ApiError> {
    let id = if let Some(Extension(credential)) = credential {
        let expected_source = actor.id.split_once('@').map(|(source, _)| source);
        if (id != credential.recipient && id != credential.recipient_id)
            || !body
                .source_session
                .as_deref()
                .is_some_and(|source| Some(source) == expected_source || source == actor.id)
            || !body.enter
            || body.priority.bypasses_throttle()
            || body.bypass_attached_human
            || body.wake_cold
            || body.cloud_service_sender.is_some()
        {
            return Err(ApiError::forbidden(
                "send is outside the service credential grant",
            ));
        }
        body.source_session = Some(actor.id.clone());
        credential.recipient_id
    } else {
        id
    };
    if let Some(service) = body.cloud_service_actor(&state, &actor, &headers, &id)? {
        actor = service;
    }
    let registered_here = body
        .source_session
        .as_deref()
        .and_then(crate::service_sender::registration_name)
        .is_some();
    if let Some(name) = body
        .source_session
        .as_deref()
        .and_then(crate::service_sender::registration_name)
    {
        actor = crate::service_sender::register(
            &crate::paths::state_dir()?,
            &state.machine_id,
            name,
            &actor,
            session::now_ms(),
        )
        .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
        body.source_session = Some(actor.id.clone());
    }
    // registration belongs to this host. a joined daemon without a cloud
    // writer has no remote session catalog, so its coordinator owns delivery.
    if registered_here
        && state.participant
        && !state.reads_fleet_from_cloud()
        && !body.text.is_empty()
        && !live_local_session_exists(&id).await
    {
        return tokio::task::spawn_blocking(move || {
            crate::commands::federated::DaemonClient::load_coordinator()?.post_json(
                "/api/services/send",
                &ServiceSend {
                    recipient: id,
                    actor,
                    body,
                },
            )
        })
        .await
        .map_err(|error| ApiError::internal(format!("service relay join: {error}")))?
        .map(axum::Json)
        .map_err(|error| ApiError::internal(format!("service relay failed: {error:#}")));
    }
    let delivery = safe_send(
        &state,
        SafeSendRequest {
            id: &id,
            text: &body.text,
            enter: body.enter,
            source_session: body.source_session,
            client_message_id: body.client_message_id,
            bypass_attached_human: body.bypass_attached_human,
            priority: body.priority,
            wake_cold: body.wake_cold,
            hold: body.hold,
            actor,
        },
    )
    .await?;
    Ok(axum::Json(delivery))
}

#[derive(Serialize, Deserialize)]
pub(super) struct ServiceSend {
    pub(super) recipient: String,
    pub(super) actor: crate::authorization::Actor,
    pub(super) body: ControlBody,
}

fn require_send_carrier(
    carrier: &crate::authorization::Actor,
    resource: &crate::authorization::Resource,
    priority: SendPriority,
    bypass_attached_human: bool,
) -> Result<(), ApiError> {
    require_actor(carrier, priority.required_action(), resource)?;
    if bypass_attached_human {
        require_actor(
            carrier,
            crate::authorization::Action::SessionHumanInputBypass,
            resource,
        )?;
    }
    Ok(())
}

pub(super) async fn service_send_handler(
    State(state): State<AppState>,
    Extension(carrier): Extension<crate::authorization::Actor>,
    axum::Json(request): axum::Json<ServiceSend>,
) -> Result<axum::Json<crate::delivery::SendDelivery>, ApiError> {
    // the authenticated paired machine may name only its own service. both
    // actors must authorize the send; a supplied grant never expands the
    // machine's authority or turns a service into a human caller.
    let source = carrier.machine_id.as_deref();
    if !state.coordinator
        || state.participant
        || carrier.kind != crate::authorization::ActorKind::Service
        || source != Some(carrier.id.as_str())
        || request.actor.kind != crate::authorization::ActorKind::Service
        || request.actor.machine_id.as_deref() != source
        || crate::service_sender::qualified_name(&request.actor.id).map(|(_, host)| host) != source
        || request.body.source_session.as_deref() != Some(request.actor.id.as_str())
        || request.body.cloud_service_sender.is_some()
    {
        return Err(ApiError::forbidden("invalid registered service relay"));
    }
    let id = resolve_operational_ref(&state, &request.recipient).await?;
    let resource = session_authorization_resource(&state, &id).await;
    require_send_carrier(
        &carrier,
        &resource,
        request.body.priority,
        request.body.bypass_attached_human,
    )?;
    let body = request.body;
    let delivery = safe_send_with_carrier(
        &state,
        SafeSendRequest {
            id: &request.recipient,
            text: &body.text,
            enter: body.enter,
            source_session: body.source_session,
            client_message_id: body.client_message_id,
            bypass_attached_human: body.bypass_attached_human,
            priority: body.priority,
            wake_cold: body.wake_cold,
            hold: body.hold,
            actor: request.actor,
        },
        Some(carrier),
    )
    .await?;
    Ok(axum::Json(delivery))
}

#[utoipa::path(post, path = "/api/sessions/{id}/command", tag = "control",
    params(("id" = String, Path, description = "session id")), request_body = CommandBody,
    responses((status = 200, body = ControlResponse)))]
pub(super) async fn command_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<CommandBody>,
) -> Result<axum::Json<ControlResponse>, ApiError> {
    proxy_control_text(state, id, body.text, body.enter, "command", actor, None).await
}

#[utoipa::path(post, path = "/api/sessions/{id}/answer", tag = "control",
    params(("id" = String, Path, description = "session id")), request_body = AnswerBody,
    responses((status = 200, body = ControlResponse)))]
pub(super) async fn answer_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<AnswerBody>,
) -> Result<axum::Json<ControlResponse>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    let enter = body.enter;
    let request_id = body.request_id;
    if request_id
        .as_ref()
        .is_some_and(|id| id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(ApiError::bad_request("invalid question request ID"));
    }
    let selection = answer_selection_from_parts(body.text, body.option_index, body.option_label)?;
    if is_remote_session(&state, &id).await
        && peer_for_session(&state, &id).await.is_err()
        && crate::commands::cloud_writer::command_transport_available()
    {
        let (payload, shown) = match selection {
            AnswerSelection::Text(text) => {
                (serde_json::json!({ "text": text, "enter": enter }), text)
            }
            AnswerSelection::OptionIndex(option_index) => (
                serde_json::json!({ "option_index": option_index, "enter": enter }),
                format!("option #{option_index}"),
            ),
            AnswerSelection::OptionLabel(option_label) => (
                serde_json::json!({ "option_label": option_label, "enter": enter }),
                option_label,
            ),
        };
        cloud_session_command(
            &state,
            &id,
            crate::fleet::CommandKind::Answer,
            json_with_optional_string(payload, "request_id", request_id.as_deref()),
            None,
        )
        .await
        .map_err(fleet_error_to_api)?;
        return Ok(axum::Json(control_response(id, "answer", shown, enter)));
    }
    let text = resolve_answer_text(&state, &id, selection).await?;
    proxy_control_text(state, id, text, enter, "answer", actor, request_id).await
}

#[utoipa::path(post, path = "/api/sessions/{id}/input", tag = "control",
    params(("id" = String, Path, description = "session id")), request_body = InputBody,
    responses((status = 200, description = "input delivered")))]
pub(super) async fn input_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<InputBody>,
) -> Result<axum::Json<Json>, ApiError> {
    if body.bytes_b64.trim().is_empty() {
        return Err(ApiError::bad_request("`bytes_b64` must not be empty"));
    }
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        match select_remote_transport(
            peer_for_session(&state, &id).await.is_ok(),
            crate::commands::cloud_writer::command_transport_available(),
        ) {
            // the peer runs this against the live control socket it owns, the
            // same way a local `input` reaches the PTY.
            RemoteTransport::Federation => {
                route_remote_command(
                    &state,
                    &id,
                    &actor,
                    FedCommand::TermInput {
                        bytes_b64: body.bytes_b64,
                    },
                )
                .await
                .map_err(|message| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("remote input failed: {message}"),
                })?;
            }
            RemoteTransport::Cloud => {
                let target = remote_capability_target(&state, &id).await?;
                let bridge = crate::fleet::Client::new(state.fleet_registry.clone())
                    .open(&crate::fleet::CapabilityOpenRequest {
                        version: crate::fleet::VERSION,
                        deadline_ms: crate::session::now_ms().saturating_add(15_000),
                        target,
                        kind: crate::fleet::CapabilityOpenKind::Terminal,
                    })
                    .await
                    .map_err(fleet_error_to_api)?;
                send_terminal_input_over_bridge(
                    &bridge.bridge.url,
                    bridge.terminal_session_id().map_err(fleet_error_to_api)?,
                    &body.bytes_b64,
                )
                .await?;
            }
        }
        return Ok(axum::Json(
            serde_json::json!({ "ok": true, "session_id": id }),
        ));
    }

    let sid = id.clone();
    tokio::task::spawn_blocking(move || -> Result<(), anyhow::Error> {
        let socket = session::live_socket_path(&sid)?;
        crate::control::term_input(&socket, body.bytes_b64)?;
        Ok(())
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(
        serde_json::json!({ "ok": true, "session_id": id }),
    ))
}

async fn send_terminal_input_over_bridge(
    bridge_url: &str,
    session_id: &str,
    bytes_b64: &str,
) -> Result<(), ApiError> {
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(bridge_url),
    )
    .await
    .map_err(|_| {
        fleet_error_to_api(crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::RouteUnavailable,
            "capability bridge connection timed out",
        ))
    })?
    .map_err(|error| {
        fleet_error_to_api(crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::RouteUnavailable,
            format!("capability bridge unavailable: {error}"),
        ))
    })?;
    let stream_id = format!("input:{}", federation::random_hex(12));
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::json!({
                "op": "term.input",
                "session": session_id,
                "stream_id": stream_id,
                "input_seq": 1,
                "bytes_b64": bytes_b64,
            })
            .to_string()
            .into(),
        ))
        .await
        .map_err(|error| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: format!("write capability terminal input: {error}"),
        })?;
    let acknowledged = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(message) = socket.next().await {
            let message = message.map_err(|error| error.to_string())?;
            let tokio_tungstenite::tungstenite::Message::Text(text) = message else {
                continue;
            };
            let frame: Json = serde_json::from_str(&text).map_err(|error| error.to_string())?;
            if frame.get("type").and_then(Json::as_str) == Some("term.input.ack")
                && frame.get("session_id").and_then(Json::as_str) == Some(session_id)
                && frame.get("stream_id").and_then(Json::as_str) == Some(stream_id.as_str())
                && frame.get("input_seq").and_then(Json::as_u64) == Some(1)
            {
                return Ok::<bool, String>(true);
            }
            if frame.get("type").and_then(Json::as_str) == Some("notice")
                && frame.get("level").and_then(Json::as_str) == Some("error")
            {
                return Err(frame
                    .get("message")
                    .and_then(Json::as_str)
                    .unwrap_or("remote terminal rejected input")
                    .to_string());
            }
        }
        Ok(false)
    })
    .await
    .map_err(|_| ApiError {
        status: StatusCode::GATEWAY_TIMEOUT,
        message: "capability terminal input acknowledgement timed out".to_string(),
    })?
    .map_err(|message| ApiError {
        status: StatusCode::BAD_GATEWAY,
        message,
    })?;
    if !acknowledged {
        return Err(ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: "capability bridge closed before input acknowledgement".to_string(),
        });
    }
    socket.close(None).await.ok();
    Ok(())
}

#[cfg(test)]
mod capability_input_tests {
    use super::*;

    #[tokio::test]
    async fn raw_input_uses_only_the_live_ordered_bridge() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let observed = tokio::spawn(async move {
            let mut socket = crate::test_loopback::accept_fixture_websocket(&listener).await;
            let message = socket.next().await.unwrap().unwrap();
            let tokio_tungstenite::tungstenite::Message::Text(text) = message else {
                panic!("terminal input must be one ordered text frame");
            };
            let frame: Json = serde_json::from_str(&text).unwrap();
            assert_eq!(frame["op"], "term.input");
            assert_eq!(frame["session"], "remote-session");
            assert_eq!(frame["input_seq"], 1);
            assert_eq!(frame["bytes_b64"], "aGk=");
            socket
                .send(tokio_tungstenite::tungstenite::Message::Text(
                    serde_json::json!({
                        "type": "term.input.ack",
                        "session_id": "remote-session",
                        "stream_id": frame["stream_id"],
                        "input_seq": 1,
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            match socket.next().await {
                None | Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => {}
                other => panic!("raw input bridge sent an unexpected second frame: {other:?}"),
            }
        });
        send_terminal_input_over_bridge(
            &format!("ws://{address}/bridge/0123456789abcdefghijklmnopqrstuv"),
            "remote-session",
            "aGk=",
        )
        .await
        .unwrap();
        observed.await.unwrap();
    }
}

#[utoipa::path(post, path = "/api/sessions/{id}/interrupt", tag = "control",
    params(("id" = String, Path, description = "session id")),
    responses((status = 200, description = "session interrupted")))]
pub(super) async fn interrupt_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<Json>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionInterrupt,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        if peer_for_session(&state, &id).await.is_ok() {
            route_remote_lifecycle(&state, &id, &actor, federation::LifecycleAction::Interrupt)
                .await
                .map_err(|message| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("remote interrupt failed: {message}"),
                })?;
        } else if crate::commands::cloud_writer::command_transport_available() {
            cloud_session_command(
                &state,
                &id,
                crate::fleet::CommandKind::Interrupt,
                serde_json::json!({}),
                None,
            )
            .await
            .map_err(fleet_error_to_api)?;
        } else {
            route_remote_lifecycle(&state, &id, &actor, federation::LifecycleAction::Interrupt)
                .await
                .map_err(|message| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("remote interrupt failed: {message}"),
                })?;
        }
        return Ok(axum::Json(
            serde_json::json!({ "ok": true, "session_id": id }),
        ));
    }
    let sid = id.clone();
    let interrupt_actor = crate::events::ActionActor::from(&actor);
    tokio::task::spawn_blocking(move || {
        crate::commands::control_verbs::interrupt_with_actor(
            &crate::commands::control_verbs::Target::Session(sid),
            &interrupt_actor,
            crate::events::ActionCause::ORIGIN_API_INTERRUPT,
        )
        .map(|_| ())
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(
        serde_json::json!({ "ok": true, "session_id": id }),
    ))
}

#[utoipa::path(post, path = "/api/sessions/{id}/continue", tag = "control",
    params(("id" = String, Path, description = "session id")), request_body = ContinueBody,
    responses((status = 200, description = "session resumed")))]
pub(super) async fn continue_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<ContinueBody>,
) -> Result<axum::Json<Json>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionInterrupt,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        // the federation ack carries the owner's own receipt; only a
        // confirmed submission answers continued. the envelope keeps
        // ok/session_id so older readers still parse it.
        if peer_for_session(&state, &id).await.is_ok() {
            let payload = route_remote_lifecycle_continue(&state, &id, &actor, body.text.clone())
                .await
                .map_err(|message| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("remote continue failed: {message}"),
                })?;
            return Ok(axum::Json(continue_response_from_owner(&id, payload)?));
        } else if crate::commands::cloud_writer::command_transport_available() {
            // the cloud lane carries the same owner receipt: the owner's
            // daemon answers its own /continue and the sidecar returns that
            // body as the command result, so re-emit it exactly like the
            // federation branch instead of answering a resume no one
            // confirmed.
            let payload = cloud_session_command(
                &state,
                &id,
                crate::fleet::CommandKind::Continue,
                json_with_optional_string(serde_json::json!({}), "text", body.text.as_deref()),
                None,
            )
            .await
            .map_err(fleet_error_to_api)?;
            return Ok(axum::Json(continue_response_from_owner(&id, payload)?));
        } else {
            let payload = route_remote_lifecycle_continue(&state, &id, &actor, body.text.clone())
                .await
                .map_err(|message| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("remote continue failed: {message}"),
                })?;
            return Ok(axum::Json(continue_response_from_owner(&id, payload)?));
        }
    }
    // local resume reports the owner's own receipt: only a confirmed
    // submission is continued, parked composer text carries the owner's
    // reason, and a refusal errors instead of answering success.
    let sid = id.clone();
    let text = body.text.clone();
    let receipt = tokio::task::spawn_blocking(move || {
        crate::commands::control_verbs::resume_single_receipt(&sid, text.as_deref())
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(
        crate::commands::control_verbs::continue_response_json(&id, &receipt),
    ))
}

/// Re-emit an owner's continuation receipt inside this daemon's HTTP
/// envelope. The payload is validated, not passed through: a missing or
/// unknown receipt is a 502, never a silent continued.
fn continue_response_from_owner(id: &str, payload: Json) -> Result<Json, ApiError> {
    let receipt =
        crate::commands::control_verbs::parse_continue_receipt(id, payload).map_err(|error| {
            ApiError {
                status: StatusCode::BAD_GATEWAY,
                message: format!("remote continue failed: {error:#}"),
            }
        })?;
    Ok(crate::commands::control_verbs::continue_response_json(
        id, &receipt,
    ))
}

pub(super) fn answer_selection_from_parts(
    text: Option<String>,
    option_index: Option<usize>,
    option_label: Option<String>,
) -> Result<AnswerSelection, ApiError> {
    match (text, option_index, option_label) {
        (Some(text), None, None) => Ok(AnswerSelection::Text(text)),
        (None, Some(index), None) => Ok(AnswerSelection::OptionIndex(index)),
        (None, None, Some(label)) => Ok(AnswerSelection::OptionLabel(label)),
        (None, None, None) => Err(ApiError::bad_request(
            "answer requires exactly one of `text`, `option_index`, or `option_label`",
        )),
        _ => Err(ApiError::bad_request(
            "answer accepts only one of `text`, `option_index`, or `option_label`",
        )),
    }
}

pub(super) async fn resolve_answer_text(
    state: &AppState,
    id: &str,
    selection: AnswerSelection,
) -> Result<String, ApiError> {
    if matches!(selection, AnswerSelection::Text(_)) {
        return crate::answer::resolve(&selection, None)
            .map_err(|err| ApiError::bad_request(format!("{err:#}")));
    }

    if is_remote_session(state, id).await {
        let Some((record, _live)) = remote_session_record(state, id).await else {
            return Err(ApiError::bad_request(format!(
                "remote session `{id}` has no mirrored session record"
            )));
        };
        return crate::answer::resolve_for_record(&record, &selection)
            .map_err(|err| ApiError::bad_request(format!("{err:#}")));
    }

    let id = id.to_string();
    tokio::task::spawn_blocking(move || crate::answer::resolve_for_session(&id, &selection))
        .await
        .map_err(|err| ApiError::internal(format!("blocking task join: {err}")))?
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct VoiceTranscribeQuery {
    pub(super) model: Option<String>,
    pub(super) language: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct VoiceTranscribeResponse {
    pub(super) text: String,
    pub(super) model: String,
    downloaded_model: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AttachmentType {
    pub(super) mime: &'static str,
    pub(super) ext: std::borrow::Cow<'static, str>,
}

// any other file is stored as opaque bytes under its own extension, so the agent
// reading the path sees what it is, and is only ever served as a download.
pub(super) const OPAQUE_ATTACHMENT_MIME: &str = "application/octet-stream";

fn opaque_attachment_type(name: Option<&str>) -> AttachmentType {
    let ext = name
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            (1..=10).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                && typed_attachment_type_from_ext(ext).is_none()
        })
        .unwrap_or_else(|| "bin".to_string());
    AttachmentType {
        mime: OPAQUE_ATTACHMENT_MIME,
        ext: ext.into(),
    }
}

pub(super) fn classify_attachment(
    bytes: &[u8],
    mime: Option<&str>,
    name: Option<&str>,
) -> AttachmentType {
    detect_attachment_type(bytes, mime).unwrap_or_else(|| opaque_attachment_type(name))
}

fn attachment_bytes_match(bytes: &[u8], kind: &AttachmentType) -> bool {
    kind.mime == OPAQUE_ATTACHMENT_MIME
        || detect_attachment_type(bytes, Some(kind.mime)).as_ref() == Some(kind)
}

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub(super) struct AttachmentUploadResponse {
    pub(super) id: String,
    pub(super) share_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    pub(super) mime_type: String,
    pub(super) size_bytes: u64,
    pub(super) path: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct AttachmentMetadata {
    pub(super) schema: u16,
    pub(super) session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) created_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sha256: Option<String>,
}

const MAX_ATTACHMENT_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ATTACHMENT_CHUNK_BYTES: usize = 2 * 1024 * 1024;
const ATTACHMENT_UPLOAD_IDLE: Duration = Duration::from_secs(15 * 60);

#[derive(Deserialize)]
pub(super) struct AttachmentUploadQuery {
    chunk: Option<String>,
}

pub(super) struct AttachmentChunk<'a> {
    id: &'a str,
    offset: u64,
    total: u64,
}

impl<'a> AttachmentChunk<'a> {
    pub(super) fn parse(value: &'a str) -> Result<Self> {
        let (id, numbers) = value.split_once(':').context("invalid attachment chunk")?;
        let (offset, total) = numbers
            .split_once(':')
            .context("invalid attachment chunk")?;
        let offset = offset.parse::<u64>().context("invalid attachment offset")?;
        let total = total.parse::<u64>().context("invalid attachment size")?;
        if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) || offset >= total {
            bail!("invalid attachment chunk");
        }
        if total > MAX_ATTACHMENT_BYTES {
            bail!("Attachments must be 1 GiB or smaller.");
        }
        Ok(Self { id, offset, total })
    }
}

#[utoipa::path(post, path = "/api/attachments", tag = "attachments",
    responses(
        (status = 201, body = AttachmentUploadResponse),
        (status = 202, description = "attachment chunk accepted"),
        (status = 400, description = "invalid upload")
    ))]
pub(super) async fn upload_attachment_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<AttachmentUploadQuery>,
    mut multipart: Multipart,
) -> Result<(StatusCode, axum::Json<Option<AttachmentUploadResponse>>), ApiError> {
    let chunk = query
        .chunk
        .as_deref()
        .map(AttachmentChunk::parse)
        .transpose()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let mut session_id: Option<String> = None;
    let mut uploaded: Option<(Option<String>, Option<String>, Bytes)> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|err| ApiError::bad_request(format!("invalid multipart upload: {err}")))?
    {
        match field.name() {
            Some("session_id") => {
                session_id = Some(
                    field
                        .text()
                        .await
                        .map_err(|err| {
                            ApiError::bad_request(format!("failed to read session id: {err}"))
                        })?
                        .trim()
                        .to_string(),
                );
            }
            Some(field_name) if field_name == if chunk.is_some() { "chunk" } else { "file" } => {
                let name = field.file_name().map(str::to_string);
                let mime = field.content_type().map(str::to_string);
                let bytes = field.bytes().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read upload: {err}"))
                })?;
                uploaded = Some((name, mime, bytes));
            }
            _ => {}
        }
    }
    let session_id =
        session_id.ok_or_else(|| ApiError::bad_request("missing `session_id` field"))?;
    let (name, mime, bytes) =
        uploaded.ok_or_else(|| ApiError::bad_request("missing `file` field"))?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("uploaded attachment is empty"));
    }
    let part_limit = if chunk.is_some() {
        MAX_ATTACHMENT_CHUNK_BYTES
    } else {
        MAX_IMAGE_ATTACHMENT_BYTES
    };
    if bytes.len() > part_limit {
        return Err(ApiError::bad_request(
            "attachment part exceeds the request limit",
        ));
    }

    let body =
        stage_attachment(&state, &actor, &session_id, name, bytes, mime, query.chunk).await?;
    let status = if body.is_some() {
        StatusCode::CREATED
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, axum::Json(body)))
}

async fn stage_attachment(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_ref: &str,
    name: Option<String>,
    bytes: Bytes,
    mime: Option<String>,
    chunk: Option<String>,
) -> Result<Option<AttachmentUploadResponse>, ApiError> {
    let session_id = resolve_operational_ref(state, session_ref).await?;
    require_actor(
        actor,
        crate::authorization::Action::SessionSend,
        &session_authorization_resource(state, &session_id).await,
    )?;

    let remote = is_remote_session(state, &session_id).await;
    let staged = if remote {
        let bytes_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let mime = mime.as_deref().unwrap_or(OPAQUE_ATTACHMENT_MIME);
        let mut payload =
            serde_json::json!({"name": name, "mime_type": mime, "bytes_b64": bytes_b64});
        if let Some(chunk) = chunk {
            payload["chunk"] = Json::String(chunk);
        }
        // a participant holds no federation link to another participant, so
        // it reaches that owner over the cloud capability lane.
        match select_remote_transport(
            peer_for_session(state, &session_id).await.is_ok(),
            crate::commands::cloud_writer::command_transport_available(),
        ) {
            RemoteTransport::Federation => {
                if payload.get("chunk").is_some() {
                    payload["chunk_bytes_b64"] = payload
                        .as_object_mut()
                        .expect("attachment payload")
                        .remove("bytes_b64")
                        .expect("attachment bytes");
                }
                let payload = route_remote_data_request(
                    state,
                    actor,
                    &session_id,
                    DataRequestKind::AttachmentUpload,
                    payload,
                )
                .await
                .map_err(|err| {
                    err.api(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "remote attachment staging failed",
                    )
                })?;
                serde_json::from_value(payload).map_err(|error| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!(
                        "remote attachment staging returned an invalid response: {error}"
                    ),
                })?
            }
            RemoteTransport::Cloud => {
                // the owner's upload grant is machine-scoped; the session rides in the body
                let mut target = remote_capability_target(state, &session_id).await?;
                target.session_id = None;
                payload["session_id"] = Json::String(session_id.clone());
                fetch_remote_target(
                    state,
                    target,
                    crate::fleet::CapabilityFetchKind::AttachmentUpload,
                    payload,
                    64 * 1024,
                )
                .await?
            }
        }
    } else {
        let owned_session_id = session_id.clone();
        let actor = actor.clone();
        tokio::task::spawn_blocking(move || {
            store_attachment_part(
                &actor,
                &owned_session_id,
                name,
                mime.as_deref(),
                &bytes,
                chunk.as_deref(),
            )
        })
        .await
        .map_err(|error| ApiError::internal(format!("attachment staging task failed: {error}")))?
        .map_err(ApiError::from)?
    };
    // Which machine an attachment landed on was previously unknowable after the
    // fact: a successful upload wrote no record anywhere, and every machine
    // stores under the same `/Users/<user>/.team-machine/attachments/` prefix, so the
    // returned path cannot identify its host. "attachments go to the wrong
    // machine" was therefore unfalsifiable and cost a day of argument. INFO, not
    // DEBUG: uploads are user-initiated and rare, and the routine-success DEBUG
    // tier is exactly what hid this.
    if let Some(staged) = &staged {
        tracing::info!(
            session = %session_id,
            owner = if remote { "remote-peer" } else { "this-machine" },
            bytes = staged.size_bytes,
            path = %staged.path,
            "attachment staged"
        );
    }
    Ok(staged)
}

struct PartialAttachment {
    file: tempfile::NamedTempFile,
    hash: HashContext,
    offset: u64,
    total: u64,
    name: Option<String>,
    image_type: AttachmentType,
    touched: Instant,
}

type UploadKey = (&'static str, Option<String>, String, String, String);
static PARTIAL_ATTACHMENTS: std::sync::LazyLock<StdMutex<HashMap<UploadKey, PartialAttachment>>> =
    std::sync::LazyLock::new(|| StdMutex::new(HashMap::new()));

pub(super) fn expire_partial_attachments() {
    PARTIAL_ATTACHMENTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|_, upload| upload.touched.elapsed() < ATTACHMENT_UPLOAD_IDLE);
}

pub(super) fn store_attachment_part(
    actor: &crate::authorization::Actor,
    session_id: &str,
    name: Option<String>,
    mime: Option<&str>,
    bytes: &[u8],
    chunk: Option<&str>,
) -> Result<Option<AttachmentUploadResponse>> {
    let Some(chunk) = chunk else {
        let image_type = classify_attachment(bytes, mime, name.as_deref());
        return store_attachment(session_id, name, bytes, image_type).map(Some);
    };
    let chunk = AttachmentChunk::parse(chunk)?;
    let end = chunk.offset.saturating_add(bytes.len() as u64);
    if bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_CHUNK_BYTES || end > chunk.total {
        bail!("attachment chunk is outside the accepted size range");
    }
    let key = (
        actor.kind.as_str(),
        actor.machine_id.clone(),
        actor.id.clone(),
        session_id.to_string(),
        chunk.id.to_string(),
    );
    let mut uploads = PARTIAL_ATTACHMENTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    uploads.retain(|_, upload| upload.touched.elapsed() < ATTACHMENT_UPLOAD_IDLE);
    if chunk.offset == 0 && !uploads.contains_key(&key) {
        if uploads.len() >= 16 {
            bail!("Too many attachments are uploading. Try again when one finishes.");
        }
        session::load_record(session_id)
            .with_context(|| format!("attachment target session `{session_id}` is not local"))?;
        let image_type = if mime == Some("text/plain") && end < chunk.total {
            opaque_attachment_type(name.as_deref())
        } else {
            classify_attachment(bytes, mime, name.as_deref())
        };
        uploads.insert(
            key.clone(),
            PartialAttachment {
                file: tempfile::NamedTempFile::new_in(crate::paths::attachments_dir()?)?,
                hash: HashContext::new(&SHA256),
                offset: 0,
                total: chunk.total,
                name,
                image_type,
                touched: Instant::now(),
            },
        );
    }
    let upload = uploads
        .get_mut(&key)
        .context("Upload expired. Add the attachment again.")?;
    if upload.total != chunk.total || upload.offset != chunk.offset {
        bail!("Attachment upload is out of order. Add the attachment again.");
    }
    if let Err(error) = upload.file.write_all(bytes) {
        uploads.remove(&key);
        return Err(error).context("write attachment chunk");
    }
    upload.hash.update(bytes);
    upload.offset = end;
    upload.touched = Instant::now();
    if end < upload.total {
        return Ok(None);
    }
    let upload = uploads
        .remove(&key)
        .expect("completed attachment is still staged");
    drop(uploads);
    finish_attachment(
        session_id,
        upload.name,
        upload.file,
        upload.image_type,
        end,
        crate::crypto::hex(upload.hash.finish().as_ref()),
    )
    .map(Some)
}

pub(super) fn store_attachment(
    session_id: &str,
    name: Option<String>,
    bytes: &[u8],
    image_type: AttachmentType,
) -> Result<AttachmentUploadResponse> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_ATTACHMENT_BYTES {
        bail!("attachment bytes are outside the accepted size range");
    }
    if !attachment_bytes_match(bytes, &image_type) {
        bail!("attachment image type does not match its bytes");
    }
    let mut file = tempfile::NamedTempFile::new_in(crate::paths::attachments_dir()?)?;
    file.write_all(bytes).context("write attachment")?;
    finish_attachment(
        session_id,
        name,
        file,
        image_type,
        bytes.len() as u64,
        crate::federation::sha256_hex(bytes),
    )
}

fn finish_attachment(
    session_id: &str,
    name: Option<String>,
    file: tempfile::NamedTempFile,
    image_type: AttachmentType,
    size_bytes: u64,
    sha256: String,
) -> Result<AttachmentUploadResponse> {
    let session = session::load_record(session_id)
        .with_context(|| format!("attachment target session `{session_id}` is not local"))?;
    let name = normalize_attachment_name(name);

    let attachments_dir = crate::paths::attachments_dir()?;
    let id = format!("att-{}.{}", random_attachment_token(), image_type.ext);
    let path = attachments_dir.join(&id);
    let metadata_path = attachment_metadata_path(&attachments_dir, &id);
    let metadata = serde_json::to_vec_pretty(&AttachmentMetadata {
        schema: 2,
        session_id: session_id.to_string(),
        name: name.clone(),
        mime_type: Some(image_type.mime.to_string()),
        size_bytes: Some(size_bytes),
        created_at_ms: Some(crate::session::now_ms()),
        sha256: Some(sha256),
    })?;
    let mut metadata_file = tempfile::NamedTempFile::new_in(&attachments_dir)?;
    metadata_file.write_all(&metadata)?;
    metadata_file
        .persist_noclobber(&metadata_path)
        .with_context(|| format!("store attachment metadata {}", metadata_path.display()))?;
    if let Err(error) = file.persist_noclobber(&path) {
        let _ = fs::remove_file(&metadata_path);
        return Err(error).with_context(|| format!("store attachment {}", path.display()));
    }

    let share =
        match crate::share::stage_attachment_share(&session, &path, name.as_deref(), id.clone()) {
            Ok(share) => share,
            Err(error) => {
                let _ = fs::remove_file(&path);
                let _ = fs::remove_file(&metadata_path);
                return Err(error).context("register staged attachment metadata");
            }
        };

    Ok(AttachmentUploadResponse {
        id,
        share_id: share.share_id,
        name,
        mime_type: image_type.mime.to_string(),
        size_bytes,
        path: path.to_string_lossy().to_string(),
    })
}

pub(crate) fn discard_staged_attachment(id: &str) {
    if safe_attachment_id(id)
        && let Ok(dir) = crate::paths::attachments_dir()
    {
        for path in [dir.join(id), attachment_metadata_path(&dir, id)] {
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %path.display(), %error, "staged attachment cleanup failed");
            }
        }
    }
}

pub(super) fn normalize_attachment_name(name: Option<String>) -> Option<String> {
    let name = name?;
    let basename = name.trim().rsplit(['/', '\\']).next()?.trim();
    let mut sanitized = String::new();
    for character in basename.chars().filter(|character| !character.is_control()) {
        if sanitized.len() + character.len_utf8() > 255 {
            break;
        }
        sanitized.push(character);
    }
    let sanitized = sanitized.trim();
    (!sanitized.is_empty()).then(|| sanitized.to_string())
}

pub(super) fn attachment_metadata_path(attachments_dir: &FsPath, attachment_id: &str) -> PathBuf {
    attachments_dir.join(format!("{attachment_id}.metadata.json"))
}

fn read_attachment_metadata(
    attachments_dir: &FsPath,
    attachment_id: &str,
) -> Result<AttachmentMetadata> {
    let path = attachment_metadata_path(attachments_dir, attachment_id);
    if fs::symlink_metadata(&path)
        .with_context(|| format!("stat attachment metadata {}", path.display()))?
        .file_type()
        .is_symlink()
    {
        bail!("attachment metadata cannot be a symbolic link");
    }
    let metadata: AttachmentMetadata = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("read attachment metadata {}", path.display()))?,
    )
    .with_context(|| format!("decode attachment metadata {}", path.display()))?;
    if !matches!(metadata.schema, 1 | 2) || metadata.session_id.trim().is_empty() {
        bail!("attachment metadata is invalid");
    }
    Ok(metadata)
}

pub(crate) fn attachment_belongs_to_session(dir: &FsPath, id: &str, session_id: &str) -> bool {
    dir.join(id).is_file()
        && read_attachment_metadata(dir, id).is_ok_and(|metadata| metadata.session_id == session_id)
}

#[derive(Deserialize)]
pub(super) struct AttachmentQuery {
    pub(super) machine_id: Option<String>,
}

#[utoipa::path(get, path = "/api/attachments/{id}", tag = "attachments",
    params(("id" = String, Path, description = "attachment id returned from upload")),
    responses(
        (status = 200, description = "image bytes"),
        (status = 404, description = "attachment was not found")
    ))]
pub(super) async fn attachment_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(query): Query<AttachmentQuery>,
) -> Result<axum::response::Response, ApiError> {
    let target_machine_id = query
        .machine_id
        .as_deref()
        .unwrap_or(state.machine_id.as_ref())
        .to_string();
    let image_type = attachment_type_from_id(&id)
        .filter(|_| safe_attachment_id(&id))
        .ok_or_else(|| ApiError::not_found("attachment was not found"))?;
    if target_machine_id != state.machine_id.as_ref() {
        let payload = route_remote_machine_request(
            &state,
            &actor,
            &target_machine_id,
            federation::MachineAction::AttachmentRead {
                attachment_id: id.clone(),
            },
        )
        .await
        .map_err(|message| ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: format!("remote attachment read failed: {message}"),
        })?;
        let response: FederatedAttachmentRead = serde_json::from_value(payload)
            .map_err(|error| ApiError::internal(format!("decode remote attachment: {error}")))?;
        let body = base64::engine::general_purpose::STANDARD
            .decode(&response.bytes_b64)
            .map_err(|error| {
                ApiError::internal(format!("decode remote attachment bytes: {error}"))
            })?;
        if body.len() > MAX_IMAGE_ATTACHMENT_BYTES || response.content_type != image_type.mime {
            return Err(ApiError::internal("remote attachment response is invalid"));
        }
        return Ok((attachment_headers(image_type.mime, body.len()), body).into_response());
    }
    tokio::task::spawn_blocking(move || {
        let (path, image_type, metadata) = authorize_attachment(&actor, &id)?;
        let file = fs::File::open(path).context("open attachment")?;
        let size = file.metadata().context("stat attachment")?.len();
        if size <= MAX_IMAGE_ATTACHMENT_BYTES as u64 {
            let attachment = read_attachment(file, image_type, metadata)?;
            let headers = attachment_headers(attachment.image_type.mime, attachment.bytes.len());
            return Ok((headers, attachment.bytes).into_response());
        }
        stream_attachment(file, image_type, metadata, size)
    })
    .await
    .map_err(|error| ApiError::internal(format!("attachment read task failed: {error}")))?
}

fn stream_attachment(
    mut file: fs::File,
    kind: AttachmentType,
    metadata: AttachmentMetadata,
    size: u64,
) -> Result<axum::response::Response, ApiError> {
    if size > MAX_ATTACHMENT_BYTES
        || metadata.size_bytes != Some(size)
        || metadata.mime_type.as_deref() != Some(kind.mime)
    {
        return Err(ApiError::internal(
            "attachment bytes do not match their durable metadata",
        ));
    }
    let mut buffer = vec![0; MAX_ATTACHMENT_CHUNK_BYTES];
    let mut hash = crate::crypto::HashWriter(HashContext::new(&SHA256));
    let first = file.read(&mut buffer).context("read attachment prefix")?;
    if !attachment_bytes_match(&buffer[..first], &kind) {
        return Err(ApiError::internal(
            "attachment bytes do not match their durable metadata",
        ));
    }
    hash.0.update(&buffer[..first]);
    std::io::copy(&mut file, &mut hash).context("hash attachment")?;
    if metadata.sha256.as_deref() != Some(&crate::crypto::hex(hash.0.finish().as_ref())) {
        return Err(ApiError::internal(
            "attachment bytes do not match their durable metadata",
        ));
    }
    file.rewind().context("rewind attachment")?;
    let stream = futures::stream::try_unfold(
        tokio::fs::File::from_std(file).take(size),
        |mut file| async move {
            let mut bytes = Vec::with_capacity(64 * 1024);
            let count = file.read_buf(&mut bytes).await?;
            Ok::<_, std::io::Error>((count != 0).then_some((bytes, file)))
        },
    );
    Ok((
        attachment_headers(kind.mime, size as usize),
        Body::from_stream(stream),
    )
        .into_response())
}

fn attachment_headers(mime: &'static str, len: usize) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if mime == OPAQUE_ATTACHMENT_MIME {
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    headers
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct FederatedAttachmentRead {
    pub(super) content_type: String,
    pub(super) bytes_b64: String,
}

pub(super) struct AuthorizedAttachment {
    pub(super) image_type: AttachmentType,
    pub(super) bytes: Vec<u8>,
}

pub(super) fn read_authorized_attachment(
    actor: &crate::authorization::Actor,
    attachment_id: &str,
) -> Result<AuthorizedAttachment, ApiError> {
    let (path, image_type, metadata) = authorize_attachment(actor, attachment_id)?;
    let file = fs::File::open(path).context("open attachment")?;
    read_attachment(file, image_type, metadata)
}

fn authorize_attachment(
    actor: &crate::authorization::Actor,
    attachment_id: &str,
) -> Result<(PathBuf, AttachmentType, AttachmentMetadata), ApiError> {
    let image_type = attachment_type_from_id(attachment_id)
        .filter(|_| safe_attachment_id(attachment_id))
        .ok_or_else(|| ApiError::not_found("attachment was not found"))?;
    let attachments_dir = crate::paths::attachments_dir().map_err(ApiError::from)?;
    let metadata = read_attachment_metadata(&attachments_dir, attachment_id).map_err(|error| {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            ApiError::not_found("attachment was not found")
        } else {
            ApiError::internal(format!("read attachment ownership: {error:#}"))
        }
    })?;
    let record = session::load_record(&metadata.session_id)
        .map_err(|_| ApiError::not_found("attachment was not found"))?;
    require_actor(
        actor,
        crate::authorization::Action::SessionContentRead,
        &crate::authorization::Resource::session_record(&record),
    )?;
    let path = attachments_dir.join(attachment_id);
    let path_metadata = fs::symlink_metadata(&path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => ApiError::not_found("attachment was not found"),
        _ => ApiError::internal(format!("stat attachment: {error}")),
    })?;
    if path_metadata.file_type().is_symlink() || !path_metadata.is_file() {
        return Err(ApiError::internal("attachment path is not a regular file"));
    }
    Ok((path, image_type, metadata))
}

fn read_attachment(
    file: fs::File,
    image_type: AttachmentType,
    metadata: AttachmentMetadata,
) -> Result<AuthorizedAttachment, ApiError> {
    let mut bytes = Vec::new();
    Read::take(file, (MAX_IMAGE_ATTACHMENT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .context("read attachment")?;
    // Schema 2 is the only schema the write path emits, and it always writes
    // mime type, size, and checksum. So on read those fields are REQUIRED, not
    // advisory: an absent field used to skip its check entirely, which meant
    // deleting `sha256` from the metadata file bought the same pass as a
    // matching one. Schema 1 predates the fields and can only be checked for
    // what it carries.
    let integrity_required = metadata.schema >= 2;
    let matches_or_absent = |present: Option<bool>| match present {
        Some(matched) => matched,
        None => !integrity_required,
    };
    if bytes.len() > MAX_IMAGE_ATTACHMENT_BYTES
        || !attachment_bytes_match(&bytes, &image_type)
        || !matches_or_absent(
            metadata
                .mime_type
                .as_deref()
                .map(|mime_type| mime_type == image_type.mime),
        )
        || !matches_or_absent(
            metadata
                .size_bytes
                .map(|size_bytes| size_bytes == bytes.len() as u64),
        )
        || !matches_or_absent(
            metadata
                .sha256
                .as_deref()
                .map(|sha256| sha256 == crate::federation::sha256_hex(&bytes)),
        )
    {
        return Err(ApiError::internal(
            "attachment bytes do not match their durable metadata",
        ));
    }
    Ok(AuthorizedAttachment { image_type, bytes })
}

fn random_attachment_token() -> String {
    let mut bytes = [0u8; 16];
    let mut rng = rand::rngs::OsRng;
    rand::TryRngCore::try_fill_bytes(&mut rng, &mut bytes).expect("operating-system CSPRNG failed");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn safe_attachment_id(id: &str) -> bool {
    id.starts_with("att-")
        && id.len() <= 80
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn attachment_type_from_id(id: &str) -> Option<AttachmentType> {
    let (_, ext) = id.rsplit_once('.')?;
    typed_attachment_type_from_ext(&ext.to_ascii_lowercase())
        .or_else(|| Some(opaque_attachment_type(Some(id))).filter(|kind| kind.ext == ext))
}

fn typed_attachment_type_from_ext(ext: &str) -> Option<AttachmentType> {
    match ext {
        "txt" => Some(AttachmentType {
            mime: "text/plain",
            ext: std::borrow::Cow::Borrowed("txt"),
        }),
        "jpg" | "jpeg" => Some(AttachmentType {
            mime: "image/jpeg",
            ext: std::borrow::Cow::Borrowed("jpg"),
        }),
        "png" => Some(AttachmentType {
            mime: "image/png",
            ext: std::borrow::Cow::Borrowed("png"),
        }),
        "gif" => Some(AttachmentType {
            mime: "image/gif",
            ext: std::borrow::Cow::Borrowed("gif"),
        }),
        "webp" => Some(AttachmentType {
            mime: "image/webp",
            ext: std::borrow::Cow::Borrowed("webp"),
        }),
        "heic" => Some(AttachmentType {
            mime: "image/heic",
            ext: std::borrow::Cow::Borrowed("heic"),
        }),
        "heif" => Some(AttachmentType {
            mime: "image/heif",
            ext: std::borrow::Cow::Borrowed("heif"),
        }),
        "avif" => Some(AttachmentType {
            mime: "image/avif",
            ext: std::borrow::Cow::Borrowed("avif"),
        }),
        _ => None,
    }
}

pub(super) fn detect_attachment_type(bytes: &[u8], mime: Option<&str>) -> Option<AttachmentType> {
    if mime == Some("text/plain") {
        let text = std::str::from_utf8(bytes).ok()?;
        return (!text.contains('\0')).then_some(AttachmentType {
            mime: "text/plain",
            ext: std::borrow::Cow::Borrowed("txt"),
        });
    }
    detect_image_attachment_type(bytes)
}

pub(super) fn detect_image_attachment_type(bytes: &[u8]) -> Option<AttachmentType> {
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some(AttachmentType {
            mime: "image/jpeg",
            ext: std::borrow::Cow::Borrowed("jpg"),
        });
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(AttachmentType {
            mime: "image/png",
            ext: std::borrow::Cow::Borrowed("png"),
        });
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(AttachmentType {
            mime: "image/gif",
            ext: std::borrow::Cow::Borrowed("gif"),
        });
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some(AttachmentType {
            mime: "image/webp",
            ext: std::borrow::Cow::Borrowed("webp"),
        });
    }
    detect_isobmff_image_type(bytes)
}

fn detect_isobmff_image_type(bytes: &[u8]) -> Option<AttachmentType> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let brand = std::str::from_utf8(&bytes[8..12]).ok()?;
    let major = match brand {
        "heic" | "heix" | "hevc" | "hevx" => Some(AttachmentType {
            mime: "image/heic",
            ext: std::borrow::Cow::Borrowed("heic"),
        }),
        "mif1" | "msf1" => Some(AttachmentType {
            mime: "image/heif",
            ext: std::borrow::Cow::Borrowed("heif"),
        }),
        "avif" | "avis" => Some(AttachmentType {
            mime: "image/avif",
            ext: std::borrow::Cow::Borrowed("avif"),
        }),
        _ => None,
    };
    if major.is_some() {
        return major;
    }
    let declared_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let box_end = if declared_size >= 16 {
        declared_size.min(bytes.len())
    } else {
        bytes.len()
    };
    if box_end < 16 {
        return None;
    }
    for chunk in bytes[16..box_end].as_chunks::<4>().0 {
        if let Ok(brand) = std::str::from_utf8(chunk)
            && let Some(kind) = match brand {
                "heic" | "heix" | "hevc" | "hevx" => Some(AttachmentType {
                    mime: "image/heic",
                    ext: std::borrow::Cow::Borrowed("heic"),
                }),
                "mif1" | "msf1" => Some(AttachmentType {
                    mime: "image/heif",
                    ext: std::borrow::Cow::Borrowed("heif"),
                }),
                "avif" | "avis" => Some(AttachmentType {
                    mime: "image/avif",
                    ext: std::borrow::Cow::Borrowed("avif"),
                }),
                _ => None,
            }
        {
            return Some(kind);
        }
    }
    None
}

// --- /api/sessions/<id>/handoff ---------------------------------------------
//
// Renders the handoff prompt for a session without delivering it anywhere. The
// caller (the app's "Handoff to a new chat" flow) spawns the recipient itself
// and passes this back as the new session's prompt override. The prompt text
// lives in `commands::handoff` only — clients must never rebuild it.

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct HandoffPromptBody {
    /// `summary` (default) carries the rolling summary + a tail of recent
    /// activity. `full` additionally exports the source's complete denoised
    /// transcript to a file and points the recipient at it.
    #[serde(default)]
    fidelity: HandoffFidelity,
    /// Recent denoised PTY lines to inline. Ignored beyond the inline tail in
    /// full mode, where the whole transcript goes to the exported file.
    #[serde(default = "default_handoff_lines")]
    pub(super) lines: usize,
    /// Operator note appended to the prompt.
    #[serde(default)]
    pub(super) message: Option<String>,
}

#[derive(Deserialize, Default, PartialEq, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
enum HandoffFidelity {
    #[default]
    Summary,
    Full,
}

pub(super) fn default_handoff_lines() -> usize {
    50
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct HandoffPromptResponse {
    /// The rendered prompt to hand the recipient as its first turn.
    pub(super) prompt: String,
    summary_headline: Option<String>,
    /// Full mode only: where the complete transcript was written.
    transcript_path: Option<String>,
    transcript_rows: Option<usize>,
    /// The source's uncommitted-work snapshot ref, when one exists.
    recovery_ref: Option<String>,
}

#[utoipa::path(post, path = "/api/sessions/{id}/handoff", tag = "sessions",
    params(("id" = String, Path, description = "source session id")),
    request_body = HandoffPromptBody,
    responses(
        (status = 200, body = HandoffPromptResponse),
        (status = 400, description = "source session cannot be read")
    ))]
pub(super) async fn handoff_prompt_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    body: Option<axum::Json<HandoffPromptBody>>,
) -> Result<axum::Json<HandoffPromptResponse>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    let body = body.map(|axum::Json(body)| body);
    let full = body
        .as_ref()
        .is_some_and(|body| body.fidelity == HandoffFidelity::Full);
    let lines = body
        .as_ref()
        .map(|body| body.lines)
        .unwrap_or_else(default_handoff_lines);
    let message = body.and_then(|body| body.message);
    if is_remote_session(&state, &id).await {
        let params = json_with_optional_string(
            serde_json::json!({
                "fidelity": if full { "full" } else { "summary" },
                "lines": lines,
            }),
            "message",
            message.as_deref(),
        );
        let payload = match select_remote_transport(
            peer_for_session(&state, &id).await.is_ok(),
            crate::commands::cloud_writer::command_transport_available(),
        ) {
            RemoteTransport::Federation => {
                route_remote_data_request(&state, &actor, &id, DataRequestKind::Handoff, params)
                    .await
                    .map_err(|err| {
                        err.api(StatusCode::SERVICE_UNAVAILABLE, "remote handoff failed")
                    })?
            }
            RemoteTransport::Cloud => {
                let owner = handoff_cloud_owner(&state, &id).await.ok();
                if let Some(refused) = owner
                    .as_ref()
                    .and_then(|owner| handoff_owner_refusal(&id, owner))
                {
                    return Err(refused);
                }
                cloud_session_command(
                    &state,
                    &id,
                    crate::fleet::CommandKind::Handoff,
                    params,
                    None,
                )
                .await
                .map_err(|error| handoff_cloud_error(&id, owner.as_ref(), error))?
            }
        };
        return serde_json::from_value(payload)
            .map(axum::Json)
            .map_err(ApiError::from_serde);
    }
    // build_payload reads the PTY log and (in full mode) writes the transcript
    // export, so it runs on the blocking pool.
    let rendered = tokio::task::spawn_blocking(move || {
        build_handoff_prompt_response(&id, lines, full, message)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|err| ApiError::bad_request(format!("handoff prompt failed: {err:#}")))?;
    Ok(axum::Json(rendered))
}

pub(super) fn build_handoff_prompt_response(
    id: &str,
    lines: usize,
    full: bool,
    message: Option<String>,
) -> anyhow::Result<HandoffPromptResponse> {
    let started = Instant::now();
    let source_id = session::resolve_local_id(id)?;
    let payload = crate::commands::handoff::build_payload(&source_id, lines, full)?;
    let prompt = payload.render(message.as_deref());
    tracing::info!(
        session = source_id.as_str(),
        full,
        elapsed_ms = started.elapsed().as_millis(),
        "handoff prompt built",
    );
    Ok(HandoffPromptResponse {
        prompt,
        summary_headline: payload.summary_headline.clone(),
        transcript_path: payload
            .transcript
            .as_ref()
            .map(|transcript| transcript.path.clone()),
        transcript_rows: payload
            .transcript
            .as_ref()
            .map(|transcript| transcript.rows),
        recovery_ref: payload.recovery_ref.clone(),
    })
}

#[utoipa::path(post, path = "/api/voice/transcribe", tag = "control",
    params(VoiceTranscribeQuery),
    request_body(content = String, content_type = "application/octet-stream"),
    responses((status = 200, body = VoiceTranscribeResponse)))]
pub(super) async fn voice_transcribe_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<VoiceTranscribeQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<axum::Json<VoiceTranscribeResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SpeechTranscribe,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let speech = crate::config::load_speech_config()
        .map_err(|err| ApiError::bad_request(format!("speech configuration: {err:#}")))?;
    let model = query.model.or(speech.transcription_model).ok_or_else(|| {
        ApiError::bad_request("set speech.transcription_model or specify a model")
    })?;
    let language = query
        .language
        .or(speech.language)
        .ok_or_else(|| ApiError::bad_request("set speech.language or specify a language"))?;
    let result = crate::voice::transcribe_audio(
        body.to_vec(),
        crate::voice::TranscribeOptions {
            model,
            model_base_url: speech.whisper_model_base_url,
            language,
            content_type,
        },
    )
    .await
    .map_err(|err| ApiError::bad_request(format!("voice transcription failed: {err:#}")))?;

    Ok(axum::Json(VoiceTranscribeResponse {
        text: result.text,
        model: result.model,
        downloaded_model: result.downloaded_model,
    }))
}

async fn proxy_control_text(
    state: AppState,
    id: String,
    text: String,
    enter: bool,
    kind: &'static str,
    actor: crate::authorization::Actor,
    request_id: Option<String>,
) -> Result<axum::Json<ControlResponse>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if text.is_empty() {
        return Err(ApiError::bad_request("`text` must not be empty"));
    }
    if kind == "command"
        && let Err(err) = crate::control::ensure_slash_command(&text)
    {
        return Err(ApiError::bad_request(format!("{err:#}")));
    }
    if kind == "command" {
        let record = match session::load_record(&id) {
            Ok(record) => Some(record),
            Err(_) => remote_session_record(&state, &id)
                .await
                .map(|(record, _live)| record),
        };
        if !record
            .as_ref()
            .is_some_and(session::runner_accepts_commands)
        {
            return Err(ApiError::bad_request(format!(
                "session `{id}` runner does not accept command input"
            )));
        }
    }
    if is_remote_session(&state, &id).await {
        let answer = kind == "answer";
        let command = if answer {
            FedCommand::Answer {
                text: text.clone(),
                enter,
                request_id: request_id.clone(),
            }
        } else {
            FedCommand::Send {
                text: text.clone(),
                enter,
                source_session: None,
                client_message_id: None,
                control_kind: FedSendKind::Command,
                priority: SendPriority::Regular,
                bypass_attached_human: false,
                wake_cold: false,
                hold: None,
            }
        };
        if peer_for_session(&state, &id).await.is_err()
            && crate::commands::cloud_writer::command_transport_available()
        {
            cloud_session_command(
                &state,
                &id,
                if answer {
                    crate::fleet::CommandKind::Answer
                } else {
                    crate::fleet::CommandKind::Command
                },
                if answer {
                    json_with_optional_string(
                        serde_json::json!({ "text": text, "enter": enter }),
                        "request_id",
                        request_id.as_deref(),
                    )
                } else {
                    serde_json::json!({ "text": text })
                },
                None,
            )
            .await
            .map_err(fleet_error_to_api)?;
            return Ok(axum::Json(control_response(id, kind, text, enter)));
        }
        return match route_remote_command(&state, &id, &actor, command).await {
            Ok(_) => Ok(axum::Json(control_response(id, kind, text, enter))),
            // a 503-shaped error rather than dropping silently.
            Err(e) => Err(ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: format!("remote command failed: {e}"),
            }),
        };
    }

    let socket_id = id.clone();
    let injected_text = text.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<(), anyhow::Error> {
        if enter {
            crate::share::validate_attachment_send(&socket_id, &injected_text)?;
        }
        let socket = session::live_socket_path(&socket_id)?;
        let mut stream = UnixStream::connect(&socket)
            .with_context(|| format!("connect {}", socket.display()))?;
        let message = serde_json::json!({
            "kind": kind,
            "text": injected_text,
            "enter": enter,
            "request_id": request_id,
        });
        serde_json::to_writer(&mut stream, &message)?;
        stream.write_all(b"\n")?;
        stream.flush()?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply)?;
        if reply.trim() != "ok" {
            bail!("control reply: {}", reply.trim());
        }
        Ok(())
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?;
    result.map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    Ok(axum::Json(control_response(id, kind, text, enter)))
}

pub(super) fn effective_human_input_hold(pending: bool, bypass_attached_human: bool) -> bool {
    pending && !bypass_attached_human
}

#[derive(Clone)]
pub(super) struct SafeSendRequest<'a> {
    pub(super) id: &'a str,
    pub(super) text: &'a str,
    pub(super) enter: bool,
    pub(super) source_session: Option<String>,
    pub(super) client_message_id: Option<String>,
    pub(super) bypass_attached_human: bool,
    pub(super) priority: SendPriority,
    pub(super) wake_cold: bool,
    pub(super) hold: Option<crate::delivery::SendHold>,
    pub(super) actor: crate::authorization::Actor,
}

/// The single safe-send decision + execution point. CLI `send`, REST `/send`,
/// WS `Send`, and federated send all route here. It decides the delivery
/// status and injects **only** when it is safe: never into a target that is
/// asking a question (a send could answer it), never behind non-empty human
/// input unless the caller is an explicit GUI chat send, and never into a
/// session that is not live. A passive terminal attachment is safe.
pub(super) async fn safe_send(
    state: &AppState,
    request: SafeSendRequest<'_>,
) -> Result<crate::delivery::SendDelivery, ApiError> {
    safe_send_with_carrier(state, request, None).await
}

async fn safe_send_with_carrier(
    state: &AppState,
    request: SafeSendRequest<'_>,
    carrier: Option<crate::authorization::Actor>,
) -> Result<crate::delivery::SendDelivery, ApiError> {
    let addressed_row = request
        .client_message_id
        .clone()
        .map(|client_message_id| (request.id.to_string(), client_message_id));
    let mut local_events_path = None;
    let mut claimed_send = None;
    let mut delivery = safe_send_inner(
        state,
        request.clone(),
        &mut local_events_path,
        &mut claimed_send,
        carrier.as_ref(),
    )
    .await;
    if (matches!(&delivery, Ok(crate::delivery::SendDelivery::Offline { .. }))
        || matches!(&delivery, Err(error) if error.status == StatusCode::NOT_FOUND))
        && let Some(queued) = queue_standing_send(state, &request, carrier).await?
    {
        delivery = Ok(queued);
    }

    // The content claim is held for exactly as long as the system owns the
    // message. An outcome the sender has to act on themselves — the target is
    // gone, they addressed their own session, the transport refused the write —
    // must leave them free to send the same words again right now.
    if let Some(claim) = claimed_send
        && !matches!(delivery.as_ref(), Ok(outcome) if outcome.exit_code() == 0)
    {
        claim.release();
    }

    // Tell the client what happened to the row it drew. A delivered send is
    // already acknowledged by the wrapper's own injection row, which is durable
    // and also covers a message the idle nudge submits long after this returns;
    // emitting here too would be a second authority for the same fact. Every
    // other local outcome never reaches a PTY, so this is the only place that
    // knows.
    // The owning daemon records remote outcomes itself. Attempt the local write
    // before returning so the ordinary event tail can broadcast it and a
    // reconnect can replay it from the caller's last event cursor. Failure to
    // write this advisory row must not turn an already accepted send into a 500.
    if let Some((_requested_session_id, client_message_id)) = addressed_row
        && let Some(events_path) = local_events_path
        && let Ok(outcome) = delivery.as_ref()
        && !matches!(
            outcome,
            crate::delivery::SendDelivery::Delivered
                | crate::delivery::SendDelivery::Inserted { .. }
        )
    {
        let outcome = outcome.clone();
        let write = tokio::task::spawn_blocking(move || {
            crate::events::append(
                &events_path,
                &crate::events::Event::SendOutcome {
                    ts_ms: crate::events::now_ms(),
                    message_id: client_message_id,
                    delivery: outcome,
                },
            )
        })
        .await;
        match write {
            Ok(Ok(())) => {}
            Ok(Err(error)) => crate::note!("failed to record send outcome: {error:#}"),
            Err(error) => crate::note!("send outcome writer failed to join: {error}"),
        }
    }
    delivery
}

pub(super) const STANDING_SEND_SCOPE: &str = "standing-agents";

#[derive(Serialize, Deserialize)]
struct StandingSend {
    body: ControlBody,
    actor: crate::authorization::Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    carrier: Option<crate::authorization::Actor>,
}

async fn queue_standing_send(
    state: &AppState,
    request: &SafeSendRequest<'_>,
    carrier: Option<crate::authorization::Actor>,
) -> Result<Option<crate::delivery::SendDelivery>, ApiError> {
    // explicit session ids always address that session, including its end.
    if crate::session_id::is_canonical(request.id) {
        return Ok(None);
    }
    let reference = request.id.to_string();
    let agent = tokio::task::spawn_blocking(move || {
        let config = crate::config_engine::runtime_global_snapshot()?;
        Ok::<_, anyhow::Error>(
            config
                .resolve_agent(&reference)
                .map(|agent| agent.qualified_id.clone()),
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("standing recipient lookup: {error}")))?
    .map_err(ApiError::from)?;
    let Some(agent) = agent else {
        return Ok(None);
    };
    require_actor(
        &request.actor,
        request.priority.required_action(),
        &session_authorization_resource(state, request.id).await,
    )?;
    let pending = StandingSend {
        body: ControlBody {
            text: request.text.to_string(),
            enter: request.enter,
            source_session: request.source_session.clone(),
            client_message_id: Some(
                request
                    .client_message_id
                    .clone()
                    .unwrap_or_else(|| crate::fleet::new_command_id(session::now_ms())),
            ),
            bypass_attached_human: request.bypass_attached_human,
            priority: request.priority,
            wake_cold: request.wake_cold,
            hold: request.hold,
            cloud_service_sender: None,
        },
        actor: request.actor.clone(),
        carrier,
    };
    let reason =
        format!("standing agent {agent} has no live recipient; waiting for its next session");
    tokio::task::spawn_blocking(move || {
        crate::mailbox::deliver(
            STANDING_SEND_SCOPE,
            &pending.actor.id,
            &agent,
            &serde_json::to_string(&pending)?,
            pending.body.client_message_id.as_deref(),
            None,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("standing send queue: {error}")))?
    .map_err(ApiError::from)?;
    Ok(Some(crate::delivery::SendDelivery::PendingOffline {
        reason,
    }))
}

/// A standing agent whose queued sends found no live session this pass.
pub(super) struct StandingWait {
    pub(super) agent: String,
    oldest_seq: u64,
    oldest_ts_ms: u64,
    pub(super) queued: usize,
}

/// One coordinator alert per stalled queue head: a role that has had mail
/// waiting past the configured threshold with no live session (stopped, out of quota, or failing
/// to launch) is otherwise silent. The oldest seq identifies the stall, so the
/// alert repeats only after the queue drains and stalls again.
pub(super) async fn alert_stale_standing_mail(state: &AppState, waits: &[StandingWait]) {
    if waits.is_empty() {
        return;
    }
    let Some(alert_after_ms) = tokio::task::spawn_blocking(|| {
        crate::config::Config::load()
            .ok()?
            .inbox
            .standing_mail_alert_after_ms
    })
    .await
    .ok()
    .flatten() else {
        return;
    };
    let now_ms = session::now_ms();
    let mut alerted = state.standing_mail_alerted.lock().await;
    for wait in waits {
        if now_ms.saturating_sub(wait.oldest_ts_ms) < alert_after_ms
            || alerted.get(&wait.agent) == Some(&wait.oldest_seq)
        {
            continue;
        }
        alerted.insert(wait.agent.clone(), wait.oldest_seq);
        let mut request = crate::commands::alert::AlertRequest {
            require_coordinator: true,
            title: format!("Mail waiting for {} with no live session", wait.agent),
            message: format!(
                "{} message(s) to {} have been unread for over {} minutes and there is no live session for it in the fleet. Check `tm profile status` and start it with `tm profile start`.",
                wait.queued,
                wait.agent,
                alert_after_ms / 60_000
            ),
            tier: crate::commands::alert::AlertTier::Strong,
            severity: Some(crate::commands::alert::AlertSeverity::Warn),
            machine: None,
            session_id: None,
            session_label: None,
            project: None,
            reference: None,
        };
        tokio::task::spawn_blocking(move || {
            let outcome = crate::commands::alert::deliver(&mut request, false);
            if let Some(error) = outcome.error {
                tracing::warn!(%error, "standing mail alert delivery failed");
            }
        });
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StandingReplay {
    Accepted,
    Deferred,
    NoLiveSession,
}

#[derive(Serialize, Deserialize)]
pub(super) struct StandingReplayRequest {
    pub(super) agent: String,
    pending: StandingSend,
}

pub(super) async fn standing_replay_handler(
    State(state): State<AppState>,
    Extension(relay): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<StandingReplayRequest>,
) -> Result<axum::Json<StandingReplay>, ApiError> {
    let source = relay.machine_id.as_deref();
    // the paired source vouches for its original actor. both machines' grants
    // still constrain delivery to the resolved session.
    if !state.coordinator
        || state.participant
        || !headers.contains_key(federation::MACHINE_ID_HEADER)
        || !request.agent.starts_with("global:")
        || relay.kind != crate::authorization::ActorKind::Service
        || source != Some(relay.id.as_str())
        || request.pending.actor.machine_id.as_deref() != source
        || request
            .pending
            .body
            .client_message_id
            .as_deref()
            .is_none_or(str::is_empty)
        || request.pending.body.cloud_service_sender.is_some()
    {
        return Err(ApiError::forbidden("invalid standing mail relay"));
    }
    let resource = session_authorization_resource(&state, &request.agent).await;
    require_send_carrier(
        &relay,
        &resource,
        request.pending.body.priority,
        request.pending.body.bypass_attached_human,
    )?;
    let Some(id) = resolve_agent_ref(&state, &request.agent, true).await? else {
        return Ok(axum::Json(standing_absence(&state).await));
    };
    send_standing_to_session(&state, &id, request.pending, Some(&relay))
        .await
        .map(axum::Json)
}

async fn standing_absence(state: &AppState) -> StandingReplay {
    if state.participant
        || !paired_machine_ids_without_fresh_rows(state)
            .await
            .is_empty()
    {
        StandingReplay::Deferred
    } else {
        StandingReplay::NoLiveSession
    }
}

async fn send_standing_to_session(
    state: &AppState,
    id: &str,
    pending: StandingSend,
    relay: Option<&crate::authorization::Actor>,
) -> Result<StandingReplay, ApiError> {
    if !crate::session_id::is_canonical(id) {
        return Err(ApiError::internal(
            "standing mail resolved to a noncanonical session id",
        ));
    }
    let StandingSend {
        body,
        mut actor,
        mut carrier,
    } = pending;
    if let Some(relay) = relay {
        require_send_carrier(
            relay,
            &session_authorization_resource(state, id).await,
            body.priority,
            body.bypass_attached_human,
        )?;
    }
    // the accepted send outlives its original envelope, but the grants still
    // need to authorize delivery to the successor.
    let now_ms = session::now_ms();
    for principal in std::iter::once(&mut actor).chain(carrier.iter_mut()) {
        let ttl = principal
            .expires_at_ms
            .saturating_sub(principal.issued_at_ms);
        principal.issued_at_ms = now_ms;
        principal.expires_at_ms = now_ms.saturating_add(ttl);
    }
    let delivery = safe_send_with_carrier(
        state,
        SafeSendRequest {
            id,
            text: &body.text,
            enter: body.enter,
            source_session: body.source_session,
            client_message_id: body.client_message_id,
            bypass_attached_human: body.bypass_attached_human,
            priority: body.priority,
            wake_cold: body.wake_cold,
            hold: body.hold,
            actor,
        },
        carrier,
    )
    .await?;
    Ok(if delivery.exit_code() == 0 {
        StandingReplay::Accepted
    } else {
        StandingReplay::Deferred
    })
}

async fn replay_standing_send(
    state: &AppState,
    request: StandingReplayRequest,
    coordinator: &tokio::sync::OnceCell<Result<crate::commands::federated::DaemonClient, ApiError>>,
) -> Result<StandingReplay, ApiError> {
    let agent = &request.agent;
    if let Some(id) = resolve_agent_ref(state, agent, !state.participant).await? {
        return send_standing_to_session(state, &id, request.pending, None).await;
    }
    if !state.participant {
        return Ok(standing_absence(state).await);
    }
    let client = coordinator
        .get_or_init(|| async {
            tokio::task::spawn_blocking(|| {
                crate::commands::federated::DaemonClient::load_paired_coordinator(
                    Duration::from_secs(3),
                )
            })
            .await
            .map_err(|error| ApiError::internal(format!("standing relay join: {error}")))?
            .map_err(ApiError::from)
        })
        .await;
    match client {
        Ok(client) => {
            let client = client.clone();
            tokio::task::spawn_blocking(move || {
                client.post_json_with_timeout(
                    "/api/standing-mail/replay",
                    &request,
                    Duration::from_secs(40),
                )
            })
            .await
            .map_err(|error| ApiError::internal(format!("standing relay join: {error}")))?
            .map_err(ApiError::from)
        }
        Err(_) if state.reads_fleet_from_cloud() => {
            match resolve_live_agent_via_fleet(state, agent).await? {
                Some(id) => send_standing_to_session(state, &id, request.pending, None).await,
                None => Ok(StandingReplay::Deferred),
            }
        }
        Err(error) => Err(error.clone()),
    }
}

pub(super) async fn deliver_standing_sends(
    state: &AppState,
) -> (Vec<StandingWait>, anyhow::Result<()>) {
    let scanned = tokio::task::spawn_blocking(|| {
        let mailboxes = crate::mailbox::recipient_dirs(STANDING_SEND_SCOPE)?;
        let mut queued = Vec::new();
        let mut failures = Vec::new();
        if mailboxes.is_empty() {
            return Ok((queued, failures));
        }
        let config = crate::config_engine::runtime_global_snapshot()?;
        let now_ms = session::now_ms();
        let max_age = crate::fleet::CommandKind::Send.default_expiry_ms();
        for mailbox in mailboxes {
            let unread = match crate::mailbox::read_unread(STANDING_SEND_SCOPE, &mailbox) {
                Ok(unread) => unread,
                Err(error) => {
                    failures.push(format!("{mailbox}: read queue: {error:#}"));
                    continue;
                }
            };
            let mut archive = Vec::new();
            for message in unread {
                let agent = message.to;
                let configured = config.resolve_agent(&agent).is_some();
                if now_ms.saturating_sub(message.ts_ms) >= max_age
                    || (!configured && config.invalid_agent_errors(&agent).is_none())
                {
                    archive.push(message.seq);
                    continue;
                }
                if !configured {
                    continue;
                }
                match serde_json::from_str::<StandingSend>(&message.body) {
                    Ok(pending) => queued.push((
                        mailbox.clone(), message.seq, message.ts_ms, StandingReplayRequest { agent, pending },
                    )),
                    Err(_) => failures.push(format!("{agent} #{}: malformed queued send", message.seq)),
                }
            }
            if !archive.is_empty() {
                match crate::mailbox::consume_seqs(STANDING_SEND_SCOPE, &mailbox, &archive) {
                    Ok(archived) => tracing::info!(%mailbox, archived = archived.len(), "archived expired or retired standing mail"),
                    Err(error) => failures.push(format!("{mailbox}: archive standing mail: {error:#}")),
                }
            }
        }
        Ok::<_, anyhow::Error>((queued, failures))
    })
    .await;
    let (queued, mut failures) = match scanned {
        Ok(Ok(scanned)) => scanned,
        Ok(Err(error)) => return (Vec::new(), Err(error)),
        Err(error) => return (Vec::new(), Err(error.into())),
    };
    let coordinator = tokio::sync::OnceCell::new();
    let mut waiting: Vec<StandingWait> = Vec::new();
    for (mailbox, seq, ts_ms, request) in queued {
        let agent = request.agent.clone();
        match replay_standing_send(state, request, &coordinator).await {
            Ok(StandingReplay::Accepted) => {
                let consumed = tokio::task::spawn_blocking(move || {
                    crate::mailbox::consume_seqs(STANDING_SEND_SCOPE, &mailbox, &[seq])
                })
                .await;
                match consumed {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => failures.push(format!("{agent} #{seq}: consume: {error:#}")),
                    Err(error) => failures.push(format!("{agent} #{seq}: consume: {error}")),
                }
            }
            Ok(StandingReplay::NoLiveSession) => {
                match waiting.iter_mut().find(|wait| wait.agent == agent) {
                    Some(wait) => wait.queued += 1,
                    None => waiting.push(StandingWait {
                        agent,
                        oldest_seq: seq,
                        oldest_ts_ms: ts_ms,
                        queued: 1,
                    }),
                }
            }
            Ok(StandingReplay::Deferred) => {}
            Err(error) => failures.push(format!("{agent} #{seq}: replay: {}", error.message)),
        }
    }
    if !failures.is_empty() {
        return (
            waiting,
            Err(anyhow::anyhow!(
                "{} standing mail error(s): {}",
                failures.len(),
                failures.join("; ")
            )),
        );
    }
    (waiting, Ok(()))
}

type SendResumeReply = tokio::sync::watch::Receiver<Option<Result<(), ApiError>>>;
pub(super) type SendResumes = Arc<StdMutex<HashMap<Vec<u8>, SendResumeReply>>>;

async fn resume_for_send(
    state: &AppState,
    record: &session::SessionRecord,
    body: crate::commands::respawn::RespawnDaemonRequest,
    actor: crate::authorization::Actor,
) -> Result<(), ApiError> {
    let mut principal = actor.clone();
    principal.issued_at_ms = 0;
    principal.expires_at_ms = 0;
    let key = serde_json::to_vec(&(&record.id, record.started_at_ms, principal))
        .map_err(|error| ApiError::internal(format!("encode resume authority: {error}")))?;
    let mut reply = {
        let mut pending = state.send_resumes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reply) = pending
            .get(&key)
            .filter(|reply| reply.has_changed().is_ok())
        {
            reply.clone()
        } else {
            let (result, reply) = tokio::sync::watch::channel(None);
            pending.insert(key.clone(), reply.clone());
            let state = state.clone();
            let id = record.id.clone();
            // the executor and its other senders outlive the request that started it.
            tokio::spawn(async move {
                let outcome = execute_local_respawn(&state, id, body, actor)
                    .await
                    .map(|_| ());
                let mut pending = state.send_resumes.lock().unwrap_or_else(|e| e.into_inner());
                result.send_replace(Some(outcome));
                pending.remove(&key);
            });
            reply
        }
    };
    let outcome = reply
        .wait_for(Option::is_some)
        .await
        .map_err(|_| ApiError::internal("resume executor closed without a result"))?;
    outcome.as_ref().expect("resume outcome published").clone()
}

async fn safe_send_inner(
    state: &AppState,
    request: SafeSendRequest<'_>,
    local_events_path: &mut Option<PathBuf>,
    claimed_send: &mut Option<crate::recent_sends::Claim>,
    carrier: Option<&crate::authorization::Actor>,
) -> Result<crate::delivery::SendDelivery, ApiError> {
    use crate::delivery::{SendDelivery, SendPlan};
    let SafeSendRequest {
        id,
        text,
        enter,
        source_session,
        client_message_id,
        bypass_attached_human,
        priority,
        wake_cold,
        hold,
        actor,
    } = request;

    if text.is_empty() {
        return Err(ApiError::bad_request("`text` must not be empty"));
    }
    // the verified caller and original source identify agent mail through relays.
    let origin = crate::delivery::SendOrigin::from_actor_kind(actor.kind);

    let mut source_session = match source_session {
        Some(source) => Some(resolve_source_session_ref(state, source, &actor).await?),
        // No source means the words came directly from the human-facing app.
        // Keep those words raw. The `tm send` CLI always supplies either
        // its current agent session or an explicit `cli@<machine>` source.
        None => None,
    };
    if actor.kind == crate::authorization::ActorKind::AgentSession {
        if let Some(source) = source_session.as_deref()
            && source.split('@').next() != Some(actor.id.as_str())
            // the origin verified this exec reply source from its own record.
            // carry that evidence with the actor through authorized peer relays.
            && actor.reply_source_session.as_deref() != Some(source)
        {
            return Err(ApiError::forbidden(
                "agent source attribution does not match the verified actor",
            ));
        }
        source_session.get_or_insert_with(|| actor.id.clone());
    }
    // a relay is a service actor, but the attributed agent still owns this send.
    let origin = if crate::delivery::is_agent_send(origin, source_session.as_deref()) {
        crate::delivery::SendOrigin::Agent
    } else {
        origin
    };
    let requested_id = if matches!(id, "root" | "/root") {
        let source = source_session
            .as_deref()
            .filter(|source| !source.contains('@'))
            .ok_or_else(|| {
                ApiError::bad_request(
                    "`root` routing requires a Team Machine-managed source session",
                )
            })?;
        let (mut live_records, peer_records) = gather_live_session_records(state).await;
        live_records.extend(peer_records);
        session::resolve_root_id(source, &live_records)
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?
    } else {
        id.to_string()
    };
    // Resolve aliases / slugs / `latest` to a canonical id. The daemon owns
    // this one send path for CLI, REST, WS, and federation callers.
    let resolved = resolve_operational_ref(state, &requested_id).await?;
    let id = resolved.as_str();
    let authorization_resource = session_authorization_resource(state, id).await;
    require_actor(&actor, priority.required_action(), &authorization_resource)?;
    // use the final resolved recipient for both principals, including replay.
    if let Some(carrier) = carrier {
        require_send_carrier(
            carrier,
            &authorization_resource,
            priority,
            bypass_attached_human,
        )?;
    }
    let bypass_attached_human = bypass_attached_human
        && crate::authorization::enforce(
            &actor,
            crate::authorization::Action::SessionHumanInputBypass,
            &authorization_resource,
            crate::session::now_ms(),
        )
        .is_ok();

    if source_session.as_deref() == Some(id) {
        return Ok(SendDelivery::self_rejection(id));
    }

    // remote session: hand to the owning peer's daemon, which runs its own
    // safe_send against the live socket it owns, including its throttle window.
    if is_remote_session(state, id).await {
        if hold.is_some() {
            require_held_send_peer(state, id).await?;
        }
        let command = FedCommand::Send {
            text: text.to_string(),
            enter,
            source_session: source_session.clone(),
            client_message_id: client_message_id.clone(),
            control_kind: FedSendKind::Send,
            priority,
            bypass_attached_human,
            wake_cold,
            hold,
        };
        return match select_remote_transport(
            peer_for_session(state, id).await.is_ok(),
            crate::commands::cloud_writer::command_transport_available(),
        ) {
            RemoteTransport::Federation => {
                match route_remote_command(state, id, &actor, command).await {
                    Ok(Some(payload)) => {
                        serde_json::from_value(payload).map_err(|error| ApiError {
                            status: StatusCode::SERVICE_UNAVAILABLE,
                            message: format!(
                                "remote send returned an invalid delivery status: {error}"
                            ),
                        })
                    }
                    Ok(None) => Err(ApiError {
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        message: "remote send did not return a delivery status".to_string(),
                    }),
                    Err(e) => Err(ApiError {
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        message: format!("remote send failed: {e}"),
                    }),
                }
            }
            RemoteTransport::Cloud => {
                // a cloud command waits up to a day for its owner to come back,
                // which is the durable queue for a temporarily unreachable
                // owner. only a projection that positively reads dead refuses;
                // an expired lease (or one we cannot read) leaves the send to
                // the command path, and an unacknowledged enqueue below
                // reports queued rather than failing the sender.
                let lease_note = match cloud_projected_session(state, id).await {
                    Ok(projected) => {
                        if let Some(offline) = lease_lost_offline(&projected.liveness) {
                            return Ok(offline);
                        }
                        lease_expired_note(&projected.liveness)
                    }
                    Err(_) => None,
                };
                let mut cloud_payload = serde_json::json!({
                    "text": text,
                    "enter": enter,
                    "bypass_attached_human": bypass_attached_human,
                });
                cloud_payload = json_with_optional_string(
                    cloud_payload,
                    "source_session",
                    source_session.as_deref(),
                );
                if priority.bypasses_throttle() {
                    cloud_payload["priority"] = serde_json::json!(priority);
                }
                if wake_cold {
                    cloud_payload["wake_cold"] = serde_json::Value::Bool(true);
                }
                if let Some(hold) = hold {
                    cloud_payload["hold"] = serde_json::to_value(hold).map_err(|error| {
                        ApiError::internal(format!("encode send hold: {error}"))
                    })?;
                }
                let cloud_command_id = client_message_id
                    .clone()
                    .unwrap_or_else(|| crate::fleet::new_command_id(session::now_ms()));
                if crate::service_sender::qualified_name(&actor.id).is_some() {
                    let mut body: ControlBody = serde_json::from_value(cloud_payload.clone())
                        .map_err(|error| {
                            ApiError::internal(format!("encode cloud service send: {error}"))
                        })?;
                    body.client_message_id = Some(cloud_command_id.clone());
                    let target = remote_capability_target(state, id).await?;
                    let proof = crate::service_sender::CloudServiceSender::mint(
                        &state.machine,
                        &target.machine_id,
                        id,
                        &actor,
                        body.service_digest()?,
                    )
                    .map_err(|error| {
                        ApiError::forbidden(format!("attest cloud service sender: {error:#}"))
                    })?;
                    cloud_payload["cloud_service_sender"] =
                        serde_json::to_value(proof).map_err(|error| {
                            ApiError::internal(format!("encode cloud service sender: {error}"))
                        })?;
                }
                let payload = match cloud_session_command(
                    state,
                    id,
                    crate::fleet::CommandKind::Send,
                    cloud_payload,
                    Some(&cloud_command_id),
                )
                .await
                {
                    Ok(payload) => payload,
                    Err(error)
                        if error.code == crate::fleet::FleetErrorCode::EnqueuedUnacknowledged =>
                    {
                        return Ok(cloud_send_queued_offline(lease_note, &error));
                    }
                    Err(error) => return Err(fleet_error_to_api(error)),
                };
                serde_json::from_value(payload).map_err(|error| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("cloud send returned an invalid delivery status: {error}"),
                })
            }
        };
    }

    // local: load the record + enrich its pending-question state off-thread.
    let load_id = id.to_string();
    let record = match tokio::task::spawn_blocking(move || {
        let mut r = session::load_record(&load_id)?;
        session::enrich_delivery_state_from_events(&mut r);
        Ok::<_, anyhow::Error>(r)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    {
        Ok(r) => r,
        Err(error) if error.downcast_ref::<session::SessionNotFound>().is_some() => {
            return Ok(SendDelivery::Offline {
                reason: "session not found".to_string(),
            });
        }
        Err(error) => {
            return Err(ApiError::internal(format!(
                "read send target {id}: {error:#}"
            )));
        }
    };
    *local_events_path = Some(record.events_path.clone());

    let human_send = crate::pause::is_human_send(
        &actor,
        source_session.as_deref(),
        client_message_id.as_deref(),
    );
    let mail_from =
        source_session
            .as_deref()
            .unwrap_or(if human_send { "user" } else { "team-machine" });
    let deferred_urgent = priority == SendPriority::Urgent && !human_send;
    let priority = if deferred_urgent {
        SendPriority::Regular
    } else {
        priority
    };
    let inbox_origin = if deferred_urgent {
        crate::delivery::SendOrigin::Agent
    } else {
        origin
    };
    let original_text = text;
    let urgent_text = deferred_urgent.then(|| format!("[team-machine] Urgent message\n\n{text}"));
    let text = urgent_text.as_deref().unwrap_or(text);
    let urgent = priority == SendPriority::Urgent;
    let wrapper_urgent = urgent && session::wrapper_honors_urgent(&record);

    // Retry dedupe stays HERE for now, even though the wrapper
    // (`control::handle_stream`) now also answers retries from an O(1) receipt
    // index. Removing this scan is a separate, later change, and it cannot land
    // until the whole fleet runs a wrapper that carries the receipt index.
    //
    // Why the sequencing matters: a wrapper is an already-running process, so a
    // new daemon routinely talks to wrappers started from an older binary
    // (`tm _session` keeps its in-memory binary for the life of the session).
    // If this scan were removed while such a wrapper is live, NEITHER side would
    // dedupe and a retried send would be delivered twice. Double delivery is
    // worse than the O(n) read it costs to prevent it.
    //
    // Deleting this is gated on `WRAPPER_PROTOCOL_MIN_SUPPORTED >= 3`, i.e. once
    // no protocol-2 wrapper can still be live. Running both checks until then is
    // safe because the dedupe is idempotent: whichever side sees the receipt
    // first, the message is delivered exactly once.
    if let Some(message_id) = client_message_id.as_deref() {
        match session_event_send_receipt(&record, message_id).await {
            Ok(Some(delivery)) => return Ok(delivery),
            Ok(None) => {}
            Err(error) => {
                crate::tm_eprintln!("safe_send client_message_id dedupe check failed: {error:?}");
            }
        }
    }

    // an immediate message from a person can resume an ended session. held
    // messages must wait for a wake initiated elsewhere.
    let record = if hold.is_none()
        && record.state == crate::state::State::Exited
        && record.kind == session::SessionKind::Worker
        && (human_send
            || (source_session.is_none()
                && actor.kind == crate::authorization::ActorKind::Service
                && actor.id.starts_with("daemon-client@")
                && client_message_id
                    .as_deref()
                    .is_some_and(|message_id| message_id.starts_with("local:"))))
        && !session::is_record_live_fresh(&record)
    {
        // fresh per attempt: a failed resume records its error under its
        // request id forever, so deriving the id from the message alone
        // wedged every retry of that bubble on the first failure. message
        // delivery itself stays deduped by client_message_id above.
        let attempt = format!("{}-{:016x}", session::now_ms(), rand::random::<u64>());
        let request_id = match client_message_id.as_deref() {
            Some(message_id) => format!("send-resume-{message_id}-{attempt}"),
            None => format!("send-resume-{id}-{attempt}"),
        };
        let resume = crate::commands::respawn::RespawnDaemonRequest {
            launch: crate::commands::spawn::LaunchSpec {
                options: std::collections::BTreeMap::new(),
                ..Default::default()
            },
            resume_mode: None,
            reboot_boot_ms: None,
            account_authority: None,
            confirm_model_change: false,
            confirm_resume: false,
            request_id: Some(request_id),
            resume: true,
            handoff: None,
            keep_original: false,
            idle: false,
            reroute: false,
            cwd: None,
            stop_first: false,
            target_machine: None,
        };
        // the respawn path enforces SessionStop and the managed-agent stop rules.
        if let Err(error) = resume_for_send(state, &record, resume, actor.clone()).await {
            return Ok(SendDelivery::Offline {
                reason: format!("could not resume the finished session: {}", error.message),
            });
        }
        let reload_id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let mut r = session::load_record(&reload_id)?;
            session::enrich_delivery_state_from_events(&mut r);
            Ok::<_, anyhow::Error>(r)
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|error| ApiError::internal(format!("read resumed send target {id}: {error:#}")))?
    } else {
        record
    };

    if enter && text.contains("/attachments/att-") {
        let to = record.id.clone();
        let body = text.to_string();
        tokio::task::spawn_blocking(move || crate::share::validate_attachment_send(&to, &body))
            .await
            .map_err(|e| ApiError::internal(format!("attachment validation task: {e}")))?
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
    }

    // the same app row sent again without a hold ("Send Now" on a waiting
    // bubble) takes the waiting copy back first, so it goes in exactly once.
    if hold.is_none()
        && crate::delivery::is_app_composer_row(client_message_id.as_deref())
        && let Some(message_id) = client_message_id.clone()
    {
        let scope = record.scope.clone();
        let to = record.id.clone();
        let withdrawal =
            tokio::task::spawn_blocking(move || crate::mailbox::withdraw(&scope, &to, &message_id))
                .await
                .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
                .map_err(|e| ApiError::internal(format!("withdraw waiting send: {e:#}")))?;
        if withdrawal == crate::mailbox::Withdrawal::InFlight {
            return Ok(SendDelivery::Throttled {
                reason: "already on its way to the agent".to_string(),
                deliver_at_ms: None,
                window_size: 1,
            });
        }
    }

    // a person held this send: it waits in the mailbox for the session's next
    // wake (or its deadline) instead of going in now. a retry of the same row
    // finds it already there.
    if let Some(hold) = hold {
        if origin == crate::delivery::SendOrigin::Agent {
            return Err(ApiError::bad_request("`hold` is for a person's send"));
        }
        let scope = record.scope.clone();
        let to = record.id.clone();
        let from = mail_from.to_string();
        let body = crate::mail_nudge::preserve_held_attachment_references(text)
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        let client_id = client_message_id.clone();
        let queued = tokio::task::spawn_blocking(move || {
            crate::mailbox::deliver_held(
                &scope,
                &from,
                &to,
                &body,
                client_id.as_deref(),
                hold.deliver_after_ms(),
            )
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::internal(format!("hold send: {e:#}")))?;
        return Ok(hold.delivery(queued));
    }

    // That id is a fresh nonce per invocation, so the check above only ever
    // catches a retry of one in-flight request. The duplicate that actually
    // reaches a recipient is the whole command run again, carrying a new id
    // each time, and every copy costs the recipient a full turn. Claim the
    // message's own identity — sender, recipient, body — so the re-run is told
    // the words already landed.
    //
    // Two kinds of send are deliberately never claimed. The human app's own
    // words carry no source session and are never suppressed. And an urgent
    // send is asking for an interrupt, not for the words: the first copy can be
    // sitting unread in a composer for the rest of a long turn, so swallowing
    // the escalation because the text matches would drop the only part of it
    // that mattered.
    let marked_blocker =
        crate::tasks::board::is_blocker(original_text, client_message_id.as_deref());
    let bypass_cold_hold = urgent || marked_blocker;
    let explicit_wake = client_message_id
        .as_deref()
        .is_some_and(|id| id.starts_with(crate::pause::WAKE_MESSAGE_ID_PREFIX));
    let bypass_window = priority.bypasses_throttle() || marked_blocker || explicit_wake;
    if let Some(from) = source_session
        .as_deref()
        .filter(|_| !urgent && !marked_blocker)
    {
        let events_path = record.events_path.clone();
        let from = from.to_string();
        let body = text.to_string();
        let outcome = tokio::task::spawn_blocking(move || {
            crate::recent_sends::claim(&events_path, &from, &body, crate::events::now_ms())
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::internal(format!("claim send identity: {e:#}")))?;
        match outcome {
            crate::recent_sends::ClaimOutcome::Duplicate { age_ms, exact } => {
                return Ok(SendDelivery::AlreadyDelivered {
                    reason: format!(
                        "you sent {} {} ago",
                        if exact {
                            "this exact message"
                        } else {
                            "a message that already said all of this"
                        },
                        crate::commands::format_age(age_ms)
                    ),
                });
            }
            crate::recent_sends::ClaimOutcome::Claimed(claim) => *claimed_send = Some(claim),
        }
    }

    if enter
        && !bypass_window
        && !record.chat_controls.throttle_ms.is_some_and(|ms| ms > 0)
        && actor.kind == crate::authorization::ActorKind::Service
        && crate::service_sender::qualified_name(&actor.id).is_some()
    {
        let target = record.clone();
        let from = actor.id.clone();
        let body = text.to_string();
        let key = client_message_id.clone();
        let held = tokio::task::spawn_blocking(move || {
            crate::mailbox::hold_notice(
                &target,
                &from,
                &body,
                key.as_deref(),
                crate::mailbox::NoticeDelivery::Routine,
            )
        })
        .await
        .map_err(|error| ApiError::internal(format!("notice delivery join: {error}")))?
        .map_err(|error| ApiError::internal(format!("queue service notice: {error:#}")))?;
        if let Some(message) = held {
            if message.deliver_after_ms.is_none() {
                reproject_session(state, &record.id).await;
                return Ok(SendDelivery::Paused {
                    reason: "the session is paused".to_string(),
                });
            }
            return Ok(crate::delivery::SendHold::NextWake.delivery(1));
        }
    }

    if enter
        && !priority.bypasses_throttle()
        && crate::tasks::board::is_finish_notice(client_message_id.as_deref())
        && let Some(from) = source_session.as_deref()
    {
        let target = record.clone();
        let from_slug = mail_sender_slug(state, from).await;
        let from = from.to_string();
        let body = text.to_string();
        let key = client_message_id.clone();
        let task = tokio::task::spawn_blocking(move || {
            crate::tasks::board::route_finish_notice(
                &target,
                &from,
                from_slug.as_deref(),
                &body,
                key.as_deref(),
            )
        })
        .await
        .context("task inbox writer")
        .and_then(|result| result);
        match task {
            Ok(Some(task)) => return Ok(SendDelivery::TaskNote { task }),
            Ok(None) => {}
            Err(error) => tracing::warn!(session = %record.id, %error, "task inbox write failed"),
        }
    }

    let automated = deferred_urgent
        || origin == crate::delivery::SendOrigin::Agent
        || source_session
            .as_deref()
            .is_some_and(|source| source.starts_with("cli@"))
        || client_message_id
            .as_deref()
            .is_some_and(|id| id.starts_with("wait-wake:"))
        || (actor.kind == crate::authorization::ActorKind::Service
            && !source_session
                .as_deref()
                .is_some_and(crate::delivery::is_messenger_source)
            && !(source_session.is_none()
                && actor.id.starts_with("daemon-client@")
                && crate::delivery::is_app_composer_row(client_message_id.as_deref())));
    let policy_decision = if enter && automated {
        let policy_record = record.clone();
        let policy_source = source_session.clone();
        let policy_body = original_text.to_string();
        tokio::task::spawn_blocking(move || {
            crate::delivery_policy::evaluate(
                &policy_record,
                inbox_origin,
                policy_source.as_deref(),
                priority,
                automated,
                &policy_body,
            )
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::internal(format!("evaluate mail delivery policy: {e:#}")))?
    } else {
        None
    };

    // a blocker, an explicit wake or a priority send is never collected,
    // whatever the rule decides
    let chat_throttle_interval = if enter && automated && !bypass_window {
        match policy_decision.as_ref() {
            Some(decision) => match decision.action {
                crate::delivery_policy::MailDeliveryAction::Immediate => None,
                crate::delivery_policy::MailDeliveryAction::Throttle
                    if record.chat_controls.throttle_ms.is_some_and(|ms| ms > 0) =>
                {
                    decision
                        .interval_ms
                        .or(record.chat_controls.throttle_ms)
                        .filter(|ms| *ms > 0)
                }
                _ => None,
            },
            None => record.chat_controls.throttle_ms.filter(|ms| *ms > 0),
        }
    } else {
        None
    };

    if let Some(chat_interval) = chat_throttle_interval {
        if origin == crate::delivery::SendOrigin::Agent
            && crate::delivery::is_ack_only(original_text)
        {
            return Ok(SendDelivery::AckRefused);
        }
        let target = record.id.clone();
        let sender_slug = match source_session.as_deref() {
            Some(from) => mail_sender_slug(state, from).await,
            None => None,
        };
        let sender = source_session.clone().unwrap_or_else(|| actor.id.clone());
        let body = text.to_string();
        let key = client_message_id.clone();
        let queued = tokio::task::spawn_blocking(move || {
            crate::mailbox::queue_chat_automation(
                &target,
                &sender,
                sender_slug.as_deref(),
                &body,
                key.as_deref(),
                Some(chat_interval),
            )
        })
        .await
        .map_err(|error| ApiError::internal(format!("automation queue join: {error}")))?
        .map_err(|error| ApiError::internal(format!("queue automated message: {error:#}")))?;
        if let Some(delivery) = queued {
            if matches!(delivery, SendDelivery::Paused { .. }) {
                reproject_session(state, &record.id).await;
            }
            return Ok(delivery);
        }
    }

    let window_record = record.clone();
    let window_source = source_session.clone();
    let window_policy = policy_decision.clone();
    let throttle_window = tokio::task::spawn_blocking(move || {
        if priority.bypasses_throttle() {
            return Ok(None);
        }
        if let Some(decision) = window_policy.as_ref() {
            return crate::delivery::throttle_window_for_decision(&window_record, decision);
        }
        if bypass_window {
            return Ok(None);
        }
        crate::delivery::throttle_window(&window_record, inbox_origin, window_source.as_deref())
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::internal(format!("resolve throttle window: {e:#}")))?;

    let effective_text = text;

    let source_slug = match source_session.as_deref() {
        Some(source) => mail_sender_slug(state, source).await,
        None => None,
    };

    let term = state
        .fanouts
        .read()
        .await
        .get(id)
        .map(|fanout| Arc::clone(&fanout.term));
    let live = session::is_record_live(&record);
    if !human_send {
        let paused_record = record.clone();
        let paused_blocking =
            tokio::task::spawn_blocking(move || crate::pause::is_paused(&paused_record))
                .await
                .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
                .map_err(|e| ApiError::internal(format!("read pause state: {e:#}")))?;
        if paused_blocking
            && hold_for_pause(
                state,
                &record,
                mail_from,
                source_slug.as_deref(),
                effective_text,
                client_message_id.as_deref(),
            )
            .await?
        {
            return Ok(SendDelivery::Paused {
                reason: "the session is paused".to_string(),
            });
        }
    }
    let human_input_pending = record.harness != crate::harness::Harness::Codex
        && effective_human_input_hold(
            term.as_ref()
                .is_some_and(|term| term.has_pending_human_input()),
            bypass_attached_human,
        );
    if live && session::startup_prompt_pending(&record.id).unwrap_or(true) {
        // a recorded failure keeps the gate while its stop is unconfirmed: the
        // first prompt will not start, so "not started" alone reads as a wait
        // that ends. name the failure instead and keep the do-not-relaunch.
        let failed_startup = record.failed_to_start().then(|| {
            let reason = record.exit_reason.as_deref().unwrap_or("startup failed");
            reason.lines().next().unwrap_or(reason).to_string()
        });
        let delivery = SendDelivery::PendingStartup {
            reason: match &failed_startup {
                Some(failure) => format!(
                    "the target's spawn-owned first prompt failed to start ({failure}); its startup cleanup is unconfirmed, so do not relaunch it; the message is stored durably and is submitted only if the session does start"
                ),
                None => "the target's spawn-owned first prompt has not started; stored durably and submitted once it does".to_string(),
            },
        };
        record_pending_delivery(
            state,
            &record,
            mail_from,
            source_slug.as_deref(),
            effective_text,
            client_message_id.as_deref(),
            Some(if failed_startup.is_some() {
                "pending delivery held back: the spawn-owned first prompt failed to start and its startup cleanup is unconfirmed; queued, not delivered"
            } else {
                "pending delivery held back: the spawn-owned first prompt has not started; queued until it does"
            }),
            None,
            bypass_window,
        )
        .await?;
        return Ok(delivery);
    }
    // a staged respawn successor refuses input until its link commits; hold
    // the message for the idle nudge instead of failing the sender.
    if live && crate::commands::respawn::staged_candidate_pending(&record).unwrap_or(false) {
        let delivery = SendDelivery::PendingStartup {
            reason: "the target is a respawn successor whose custody is still settling; stored durably and submitted once it settles".to_string(),
        };
        record_pending_delivery(
            state,
            &record,
            mail_from,
            source_slug.as_deref(),
            effective_text,
            client_message_id.as_deref(),
            Some("pending delivery held back: respawn custody is still settling; queued until it settles"),
            None,
            bypass_window,
        )
        .await?;
        return Ok(delivery);
    }

    // acknowledgement, confirmation and progress mail is forbidden by the
    // global contract and costs the recipient a turn; refuse it mechanically.
    // answers and blocker reports carry content the classifier lets through.
    if !bypass_cold_hold
        && !explicit_wake
        && crate::delivery::is_agent_send(origin, source_session.as_deref())
        && crate::delivery::is_ack_only(original_text)
    {
        return Ok(SendDelivery::AckRefused);
    }

    // an agent's message to a session idle past the prompt-cache window
    // re-reads its whole context at full price, so it needs `--wake-cold`.
    // only agent traffic is checked: a person's own send and a service wake
    // are the reason the session should run.
    let wake_now = session::now_ms();
    let wake_idle_ms = crate::delivery::cold_idle_ms(&record, wake_now, wake_now);
    let cold_idle_ms = if crate::delivery::is_agent_send(origin, source_session.as_deref())
        && !wake_cold
        && !bypass_cold_hold
    {
        let now = crate::events::now_ms();
        crate::delivery::cold_idle_ms(&record, now, now)
    } else {
        None
    };
    match crate::delivery::plan_send(
        &record,
        live,
        human_input_pending,
        source_session.as_deref(),
        inbox_origin,
        throttle_window,
        cold_idle_ms,
    ) {
        SendPlan::Held(SendDelivery::PendingHumanAttached { .. }) => {
            hold_for_human_input(
                state,
                &record,
                mail_from,
                source_slug.as_deref(),
                effective_text,
                client_message_id.as_deref(),
                bypass_window,
            )
            .await
        }
        SendPlan::Held(delivery @ SendDelivery::PendingQuestion { .. }) => {
            // queued, not dropped: the idle mail nudge delivers it once the
            // question/dialog clears (the nudge is suppressed while
            // awaiting_answer is set, so it can never answer the dialog).
            record_pending_delivery(
                state,
                &record,
                mail_from,
                source_slug.as_deref(),
                effective_text,
                client_message_id.as_deref(),
                Some("pending delivery held back — the session is asking a question; queued until it clears"),
                None,
                bypass_window,
            )
            .await?;
            Ok(delivery)
        }
        SendPlan::Held(delivery @ SendDelivery::PendingStartup { .. }) => {
            // The control socket exists before a spawned TUI can accept input.
            // Queue durably; the headless worker's idle nudge submits this
            // after the first input-ready state and consumes it only when the
            // PTY write succeeds.
            record_pending_delivery(
                state,
                &record,
                mail_from,
                source_slug.as_deref(),
                effective_text,
                client_message_id.as_deref(),
                Some("pending delivery held back: the target harness is still starting; queued until ready"),
                None,
                bypass_window,
            )
            .await?;
            Ok(delivery)
        }
        SendPlan::Held(delivery @ SendDelivery::PendingProviderLimit { .. }) => {
            record_pending_delivery(
                state,
                &record,
                mail_from,
                source_slug.as_deref(),
                effective_text,
                client_message_id.as_deref(),
                Some("pending delivery held back: the provider account is limit-wedged; queued until service resumes"),
                None,
                bypass_window,
            )
            .await?;
            Ok(delivery)
        }
        SendPlan::Held(
            delivery @ SendDelivery::Throttled {
                deliver_at_ms: deadline,
                ..
            },
        ) => {
            record_pending_delivery(
                state,
                &record,
                mail_from,
                source_slug.as_deref(),
                text,
                client_message_id.as_deref(),
                Some("pending delivery held back: this session coalesces inbound agent messages; queued until its window closes"),
                Some(deadline.unwrap_or(crate::mailbox::NEXT_WAKE)),
                bypass_window,
            )
            .await?;
            Ok(delivery)
        }
        SendPlan::Held(delivery @ SendDelivery::ColdTarget { .. }) => {
            let cause_record = record.clone();
            let cause_actor = crate::events::ActionActor::from(&actor);
            tokio::task::spawn_blocking(move || {
                crate::events::record_action(
                    &cause_record.id,
                    &cause_record.scope,
                    &cause_record.events_path,
                    crate::events::SessionActionKind::WakeRefused,
                    cause_actor,
                    crate::events::ActionCause::Direct {
                        reason: Some("cold session; explicit wake required".into()),
                    },
                    None,
                )
            })
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(|e| ApiError::internal(e.to_string()))?;
            Ok(delivery)
        }
        SendPlan::Held(delivery) => Ok(delivery),
        SendPlan::Inject
            if deferred_urgent && enter && record.harness != crate::harness::Harness::Shell =>
        {
            record_pending_delivery(
                state,
                &record,
                mail_from,
                source_slug.as_deref(),
                effective_text,
                client_message_id.as_deref(),
                None,
                None,
                true,
            )
            .await?;
            Ok(SendDelivery::PendingBusy {
                reason: "urgent notice queued for the next inbox delivery".to_string(),
            })
        }
        SendPlan::Inject => {
            // The urgent interrupt is NOT issued here. It happens in the
            // wrapper, under the same PTY writer lock as the paste and Enter
            // and downstream of the wrapper's human-input check, so a turn can
            // never be interrupted for a send that is then held.

            // terminal input and send share one per-session lane. re-check after
            // acquiring it so a keystroke accepted after the advisory plan but
            // before the control write cannot be reordered behind this send.
            let _input_guard = match term.as_ref() {
                Some(term) => Some(term.input_order.lock().await),
                None => None,
            };
            if record.harness != crate::harness::Harness::Codex
                && !bypass_attached_human
                && term.as_ref().is_some_and(|term| term.human_input.pending())
            {
                drop(_input_guard);
                return hold_for_human_input(
                    state,
                    &record,
                    mail_from,
                    source_slug.as_deref(),
                    effective_text,
                    client_message_id.as_deref(),
                    bypass_window,
                )
                .await;
            }
            // Queued agent mail rides along: this session is about to take a
            // turn regardless, so its throttled queue goes in the same prompt
            // instead of waking it again when the window closes. The rows are
            // claimed (consumed) before the write, so no concurrent send,
            // release or nudge can deliver them twice, and restored if the
            // write does not land. Only a send that submits carries them; the
            // app composer's own row stays its own prompt so the row resolves
            // against exactly the words it drew. Every other send (a `tm wait`
            // wake, a CLI send, parent mail) carries them, or the window close
            // delivers mail the session already read a second time.
            let ride_along =
                if enter && !crate::delivery::is_app_composer_row(client_message_id.as_deref()) {
                    let scope = record.scope.clone();
                    let to = record.id.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::mailbox::claim_ride_along(
                            &scope,
                            &to,
                            crate::events::now_ms(),
                            crate::mailbox::RIDE_ALONG_MARGIN_MS,
                        )
                    })
                    .await
                    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
            let inject_id = id.to_string();
            let inject_text = if ride_along.is_empty() {
                effective_text.to_string()
            } else {
                format!(
                    "{effective_text}\n\n{}",
                    crate::mail_nudge::mail_nudge_text(
                        &ride_along,
                        crate::events::now_ms(),
                        crate::control::team_machine_source_ref,
                    )
                )
            };
            let src = source_session.clone();
            let inject_client_message_id = client_message_id.clone();
            let inject_harness = record.harness;
            let inject_actor = crate::events::ActionActor::from(&actor);
            let inject_source_slug = source_slug.clone();
            let reply = tokio::task::spawn_blocking(move || {
                crate::control::inject_send_with_sender_slug(
                    &inject_id,
                    &inject_text,
                    enter,
                    src.as_deref(),
                    inject_source_slug.as_deref(),
                    inject_client_message_id.as_deref(),
                    crate::control::InjectSendOptions {
                        bypass_human_input: bypass_attached_human,
                        urgent: wrapper_urgent,
                        actor: Some(inject_actor),
                    },
                    inject_harness,
                )
            })
            .await;
            let landed = matches!(
                reply,
                Ok(Ok(crate::control::SendReply::Delivered
                    | crate::control::SendReply::QueuedMidTurn(_)
                    | crate::control::SendReply::ParkedUnsubmitted(_)))
            );
            if !landed && !ride_along.is_empty() {
                restore_ride_along(&record, ride_along).await;
            }
            let reply = reply
                .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
                .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
            drop(_input_guard);
            match reply {
                // the wrapper proves submission under the same PTY writer
                // lock that wrote the paste, for urgent and ordinary sends
                // alike, and reports `not_submitted:` when it cannot. a
                // Delivered reply here is already confirmed.
                crate::control::SendReply::Delivered => {
                    if let Some(idle_ms) = wake_idle_ms {
                        let metric_record = record.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(error) = crate::delivery::record_cold_wake(&metric_record, idle_ms) {
                                tracing::warn!(%error, "record cold-wake metric");
                            }
                        }).await;
                    }
                    record_consumed_delivery(
                        &record,
                        mail_from,
                        source_slug.as_deref(),
                        effective_text,
                        client_message_id.as_deref(),
                    )
                    .await?;
                    Ok(SendDelivery::Delivered)
                }
                crate::control::SendReply::LegacyInserted => {
                    Ok(SendDelivery::Inserted {
                        reason: "the live wrapper predates the current submit contract; the text is already in its composer and must be submitted manually"
                            .to_string(),
                    })
                }
                crate::control::SendReply::QueuedMidTurn(reason) => {
                    record_consumed_delivery(
                        &record,
                        mail_from,
                        source_slug.as_deref(),
                        effective_text,
                        client_message_id.as_deref(),
                    )
                    .await?;
                    Ok(SendDelivery::QueuedMidTurn { reason })
                }
                // the composer holds the text and no turn started. it is
                // accepted mail whose submission is unproven: consumed so the
                // idle nudge cannot paste it again, answered 200 so the CLI's
                // re-run advice never fires, and named for what it is.
                crate::control::SendReply::ParkedUnsubmitted(reason) => {
                    record_consumed_delivery(
                        &record,
                        mail_from,
                        source_slug.as_deref(),
                        effective_text,
                        client_message_id.as_deref(),
                    )
                    .await?;
                    Ok(SendDelivery::Inserted {
                        reason: format!(
                            "{reason}; the text is still in the composer and may submit late, so do not resend it. if no turn starts, press Enter there with `tm session input key {} enter`",
                            record.id
                        ),
                    })
                }
                crate::control::SendReply::HumanInputPending => {
                    hold_for_human_input(
                        state,
                        &record,
                        mail_from,
                        source_slug.as_deref(),
                        effective_text,
                        client_message_id.as_deref(),
                        bypass_window,
                    )
                    .await
                }
                // race: a question appeared between our check and the write.
                // queue it exactly like the planned hold above.
                crate::control::SendReply::QuestionRejected(delivery) => {
                    record_pending_delivery(
                        state,
                        &record,
                        mail_from,
                        source_slug.as_deref(),
                        effective_text,
                        client_message_id.as_deref(),
                        Some("pending delivery held back — the session is asking a question; queued until it clears"),
                        None,
                        bypass_window,
                    )
                    .await?;
                    Ok(delivery)
                }
                crate::control::SendReply::PendingStartup => {
                    let delivery = SendDelivery::PendingStartup {
                        reason: "the target Codex app-server relay is still starting; stored durably and submitted once it is ready".to_string(),
                    };
                    record_pending_delivery(
                        state,
                        &record,
                        mail_from,
                        source_slug.as_deref(),
                        effective_text,
                        client_message_id.as_deref(),
                        Some("pending delivery held back: the target Codex app-server relay is still starting; queued until ready"),
                        None,
                        bypass_window,
                    )
                    .await?;
                    Ok(delivery)
                }
                crate::control::SendReply::SubmissionBusy(reason) => {
                    record_pending_delivery(
                        state,
                        &record,
                        mail_from,
                        source_slug.as_deref(),
                        effective_text,
                        client_message_id.as_deref(),
                        Some("pending delivery held back: another submission was in flight; queued until its turn ends"),
                        None,
                        bypass_window,
                    )
                    .await?;
                    Ok(SendDelivery::PendingBusy { reason })
                }
                crate::control::SendReply::TransportRejected(reason) => Err(ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: reason,
                }),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn hold_for_human_input(
    state: &AppState,
    record: &SessionRecord,
    from: &str,
    source_slug: Option<&str>,
    text: &str,
    client_message_id: Option<&str>,
    bypass_window: bool,
) -> Result<crate::delivery::SendDelivery, ApiError> {
    record_pending_delivery(
        state,
        record,
        from,
        source_slug,
        text,
        client_message_id,
        None,
        None,
        bypass_window,
    )
    .await?;
    Ok(crate::delivery::SendDelivery::human_input_hold())
}

/// Find a delivery already accepted under this client message id.
async fn session_event_send_receipt(
    record: &session::SessionRecord,
    message_id: &str,
) -> Result<Option<crate::delivery::SendDelivery>, ApiError> {
    use crate::delivery::SendDelivery;
    if message_id.is_empty() {
        return Ok(None);
    }
    let events_path = record.events_path.clone();
    let message_id = message_id.to_string();
    tokio::task::spawn_blocking(move || {
        let events = crate::events::read_all_shared(&events_path)?;
        Ok::<_, anyhow::Error>(events.iter().rev().find_map(|event| match event {
            crate::events::Event::Activity {
                activity:
                    crate::activity::Activity::UserMessage {
                        message_id: Some(existing),
                        ..
                    },
                ..
            }
            | crate::events::Event::Send {
                message_id: Some(existing),
                ..
            } if existing == &message_id => Some(SendDelivery::Delivered),
            crate::events::Event::SendOutcome {
                message_id: existing,
                delivery: delivery @ SendDelivery::TaskNote { .. },
                ..
            } if existing == &message_id => Some(delivery.clone()),
            _ => None,
        }))
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::internal(format!("read session events: {e}")))
}

/// record a held send as a durable,
/// visible pending delivery: persisted so it survives detach/reconnect and
/// is never lost, plus an immediate WS notice so attached clients see it now.
/// This is the out-of-band surface — deliberately *not* "mail to read".
/// Record a held send as durable pending mail. Fallible on purpose: a
/// caller that reports "queued" (PendingQuestion / PendingHumanAttached,
/// both exit 0) must only do so after the message actually reached disk —
/// swallowing an I/O failure here would silently drop the message while
/// telling the sender the system took responsibility for it.
/// Write a held send into the recipient's durable mailbox.
///
/// `deliver_after_ms` is set only for a throttled message. Anything else is due
/// immediately, and queuing one RELEASES the recipient's whole pending queue:
/// the session is about to be woken for this message regardless, so holding
/// throttled mail back would delay it for no saving, and a human's message must
/// never wait behind an agent's coalescing window. That release also preserves
/// the invariant the nudge depends on — due messages are always a prefix of the
/// queue — so this is the one place both facts are enforced.
/// Write a live-injected send directly into the recipient's consumed mailbox.
///
/// Because the message reached the recipient's input directly (mid-turn or idle
/// injection), it lands directly in `consumed/` as durable evidence without
/// ever appearing in `pending/`.
async fn record_consumed_delivery(
    record: &SessionRecord,
    from: &str,
    from_slug: Option<&str>,
    body: &str,
    client_message_id: Option<&str>,
) -> Result<(), ApiError> {
    let human_composer = from == "user" && crate::delivery::is_app_composer_row(client_message_id);
    let source_slug = from_slug.map(str::to_string);
    let from = from.to_string();
    let scope = record.scope.clone();
    let to = record.id.clone();
    let body_owned = body.to_string();
    let client_id_owned = client_message_id.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        crate::mailbox::deliver_consumed_with_sender_slug(
            &scope,
            &from,
            &to,
            &body_owned,
            client_id_owned.as_deref(),
            source_slug.as_deref(),
        )?;
        // the human's app row keeps its own prompt for optimistic matching.
        // after it lands, release a next-wake backlog or a person's timed hold
        // to the existing nudge; ordinary interval mail alone keeps its timer.
        if human_composer
            && crate::mailbox::read_unread(&scope, &to)?
                .iter()
                .any(crate::mailbox::wakes_with_the_person)
        {
            crate::mailbox::release_pending(&scope, &to)?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::internal(format!("record consumed delivery: {e:#}")))?;
    Ok(())
}

/// Put claimed ride-along mail back in the queue after the send it was to
/// ride did not land, so the window close or the next wake still delivers it.
async fn restore_ride_along(record: &SessionRecord, claimed: Vec<crate::mailbox::Message>) {
    let scope = record.scope.clone();
    let to = record.id.clone();
    let restored =
        tokio::task::spawn_blocking(move || crate::mailbox::restore_claimed(&scope, &to, &claimed))
            .await;
    if !matches!(restored, Ok(Ok(()))) {
        crate::note!(
            "ride-along mail for {} could not be restored after a failed send; it is in consumed/",
            record.id
        );
    }
}

async fn hold_for_pause(
    state: &AppState,
    record: &SessionRecord,
    from: &str,
    from_slug: Option<&str>,
    body: &str,
    client_message_id: Option<&str>,
) -> Result<bool, ApiError> {
    let scope = record.scope.clone();
    let to = record.id.clone();
    let from = from.to_string();
    let from_slug = from_slug.map(str::to_string);
    let body = body.to_string();
    let client_id = client_message_id.map(str::to_string);
    // resume flips the state and drains the held rows under this same lock, so
    // a send that raced it sees the session running and delivers normally.
    let held = tokio::task::spawn_blocking(move || {
        crate::session::with_record_lock(&to, || {
            if !crate::pause::is_paused(&crate::session::load_record_readonly(&to)?)? {
                return Ok(false);
            }
            let body = crate::mail_nudge::preserve_held_attachment_references(&body)?;
            crate::mailbox::hold_paused(
                &scope,
                &from,
                &to,
                &body,
                client_id.as_deref(),
                from_slug.as_deref(),
            )?;
            Ok(true)
        })?
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e: anyhow::Error| ApiError::internal(format!("hold paused mail: {e:#}")))?;
    if held {
        reproject_session(state, &record.id).await;
    }
    Ok(held)
}

#[allow(clippy::too_many_arguments)]
async fn record_pending_delivery(
    state: &AppState,
    record: &SessionRecord,
    from: &str,
    from_slug: Option<&str>,
    body: &str,
    client_message_id: Option<&str>,
    notice: Option<&'static str>,
    deliver_after_ms: Option<u64>,
    bypass_window: bool,
) -> Result<(), ApiError> {
    let origin = if crate::delivery::is_agent_mail_sender(from) {
        crate::delivery::SendOrigin::Agent
    } else {
        crate::delivery::SendOrigin::Direct
    };
    let queued_record = record.clone();
    let source_slug = from_slug.map(str::to_string);
    let from = from.to_string();
    let scope = record.scope.clone();
    let to = record.id.clone();
    let body_owned = crate::mail_nudge::preserve_held_attachment_references(body)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    // the client identity rides the durable mail so the idle nudge can
    // acknowledge this exact row when it finally submits the message. without
    // it a held send is delivered for real and the sender is never told.
    let client_id_owned = client_message_id.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        let deliver_after_ms = match deliver_after_ms {
            Some(deadline) => Some(deadline),
            None if bypass_window => None,
            None => {
                let policy = if origin == crate::delivery::SendOrigin::Agent {
                    crate::delivery_policy::evaluate(
                        &queued_record,
                        origin,
                        Some(from.as_str()),
                        SendPriority::Regular,
                        true,
                        &body_owned,
                    )?
                } else {
                    None
                };
                if let Some(decision) = policy.as_ref() {
                    crate::delivery::throttle_window_for_decision(&queued_record, decision)?
                        .map(|window| window.deliver_at_ms)
                } else {
                    crate::delivery::throttle_window(&queued_record, origin, Some(from.as_str()))?
                        .map(|window| window.deliver_at_ms)
                }
            }
        };
        if deliver_after_ms.is_none() {
            crate::mailbox::release_pending(&scope, &to)?;
        }
        crate::mailbox::deliver_with_sender_slug(
            &scope,
            &from,
            &to,
            &body_owned,
            client_id_owned.as_deref(),
            deliver_after_ms,
            source_slug.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::internal(format!("record pending delivery: {e:#}")))?;

    if let Some(notice) = notice
        && let Some(fanout) = state.fanouts.read().await.get(&record.id)
    {
        let _ = fanout.tx.send(WsEvent::session_notice(
            record.id.as_str(),
            "pending",
            notice,
        ));
    }
    Ok(())
}
