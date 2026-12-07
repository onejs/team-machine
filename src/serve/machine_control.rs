use super::*;

// --- POST /api/machines/<id>/spawn (coordinator) ---------------------------

#[derive(Default, Deserialize, utoipa::ToSchema)]
pub(super) struct MachineSpawnBody {
    #[serde(flatten)]
    pub(super) launch: crate::commands::spawn::LaunchSpec,
    #[serde(default)]
    pub(super) actor: Option<crate::authorization::Actor>,
    #[serde(default)]
    pub(super) early_receipt: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) carried_files: Vec<crate::commands::spawn_files::CarriedFile>,
    /// Working directory for the spawn. The target maps it onto its own
    /// checkout of the caller's project (see `project`), so this may be a
    /// caller path that exists nowhere on the target.
    #[serde(default)]
    pub(super) cwd: Option<String>,
    /// Caller-derived cross-machine project identity (root commit + path
    /// inside the repo). Absent from older callers, which keep the
    /// home-relative mapping only.
    #[serde(default)]
    pub(super) project: Option<crate::projects::ProjectIdentity>,
    /// Home directory of the caller, for the home-relative fallback mapping.
    #[serde(default)]
    pub(super) source_home: Option<String>,
    /// The caller sent its own implicit cwd (no `--cwd`): fall back to the
    /// target home when the mapped path is missing and no project identity
    /// resolves. Absent from older callers, which keep strict validation.
    #[serde(default)]
    pub(super) cwd_implicit: bool,
    /// The cwd came from `exec --cwd` and names a path on this machine: it
    /// is validated literally, with no home-relative or project mapping.
    /// Absent from older callers, which keep the previous mapping behavior.
    #[serde(default)]
    pub(super) exec_explicit_cwd: bool,
    /// Session whose worker tree owns this launch.
    #[serde(default)]
    pub(super) parent_id: Option<String>,
    #[serde(default)]
    pub(super) spawner_id: Option<String>,
    /// Re-adopt an ended Team Machine session id for a native harness resume.
    #[serde(default)]
    pub(super) adopt_session_id: Option<String>,
    /// Harness invocation (everything after `--`), e.g. `["claude"]`.
    pub(super) command: Vec<String>,
    #[serde(default)]
    pub(super) inline_mode: Option<crate::config_engine::RunnerMode>,
    #[serde(default)]
    pub(super) inline_capture_provider_raw: Option<bool>,
    #[serde(
        default,
        alias = "summarizer_disabled",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub(super) sidecars_off: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) finish_notice_muted: bool,
    #[serde(default)]
    pub(super) env: std::collections::BTreeMap<String, String>,
    /// Piped caller stdin for an explicit exec command, base64-encoded and
    /// capped at 1 MiB. Absent from older callers, which keep EOF behavior.
    #[serde(default)]
    pub(super) stdin_b64: Option<String>,
    /// The pty captures output bytes verbatim (no ONLCR translation) for a
    /// waited inline command. Absent from older callers, which keep cooked
    /// captures.
    #[serde(default)]
    pub(super) pty_raw_output: bool,
    /// The spawner's copy of the task record, materialized on the target when
    /// its checkout has not fetched the task's ref yet.
    #[serde(default)]
    pub(super) task_record: Option<String>,
    /// Unique launch token minted by the caller to identify this spawn if the
    /// reply is lost.
    #[serde(default)]
    pub(super) launch_token: Option<String>,
}

impl std::ops::Deref for MachineSpawnBody {
    type Target = crate::commands::spawn::LaunchSpec;

    fn deref(&self) -> &Self::Target {
        &self.launch
    }
}

impl std::ops::DerefMut for MachineSpawnBody {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.launch
    }
}

impl MachineSpawnBody {
    pub(super) fn into_spec(self, actor: crate::authorization::Actor) -> federation::SpawnSpec {
        federation::SpawnSpec {
            launch: self.launch,
            early_receipt: self.early_receipt,
            carried_files: self.carried_files,
            carried_paths: Vec::new(),
            actor,
            cwd: self.cwd,
            parent_id: self.parent_id,
            spawner_id: self.spawner_id,
            privilege_origin: None,
            adopt_session_id: self.adopt_session_id,
            command: self.command,
            inline_mode: self.inline_mode,
            inline_capture_provider_raw: self.inline_capture_provider_raw,
            sidecars_off: self.sidecars_off,
            finish_notice_muted: self.finish_notice_muted,
            lifecycle_managed: false,
            env: self.env,
            source_blocked_models: Vec::new(),
            source_tier_rules: Vec::new(),
            source_tier_sizes: Vec::new(),
            source_tier_caller_size: None,
            source_home: self.source_home,
            project: self.project,
            cwd_implicit: self.cwd_implicit,
            exec_explicit_cwd: self.exec_explicit_cwd,
            stdin_b64: self.stdin_b64,
            pty_raw_output: self.pty_raw_output,
            task_record: self.task_record,
            launch_token: self.launch_token,
        }
    }
}

#[derive(Deserialize, Serialize, utoipa::ToSchema)]
pub(super) struct MachineSpawnResp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    pub(super) reply_lost: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pending: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) preparing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) launch_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) resolve: Option<String>,
}

impl MachineSpawnResp {
    pub(super) fn started(session_id: String, reply_lost: bool) -> Self {
        Self {
            session_id: Some(session_id),
            reply_lost,
            pending: false,
            preparing: false,
            launch_token: None,
            machine: None,
            worktree: None,
            resolve: None,
        }
    }

    pub(super) fn pending(receipt: crate::launch_receipt::PendingLaunchReceipt) -> Self {
        Self {
            session_id: None,
            reply_lost: false,
            pending: true,
            preparing: receipt.preparing,
            launch_token: Some(receipt.launch_token),
            machine: (!receipt.machine.is_empty()).then_some(receipt.machine),
            worktree: receipt.worktree,
            resolve: Some(receipt.resolve),
        }
    }
}

/// `POST /api/machines/{id}/spawn` — ask a connected peer to spawn a new
/// local agent and return its new session id. The CLI
/// `tm _session --machine <id>` calls this against the coordinator.
#[utoipa::path(post, path = "/api/machines/{id}/spawn", tag = "federation",
    params(("id" = String, Path, description = "target machine id")),
    request_body = MachineSpawnBody,
    responses(
        (status = 200, body = MachineSpawnResp),
        (status = 422, description = "target machine refused the spawn"),
        (status = 502, description = "peer unreachable")))]
pub(super) async fn machine_spawn_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    axum::Json(mut body): axum::Json<MachineSpawnBody>,
) -> Result<axum::Json<MachineSpawnResp>, ApiError> {
    if machine.trim().is_empty() {
        return Err(ApiError::bad_request("machine reference must not be empty"));
    }
    if let Some(session_id) = body.adopt_session_id.as_deref() {
        paths::validate_session_id(session_id)
            .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    }
    if let Some(parent_id) = body.parent_id.as_deref() {
        paths::validate_session_id(parent_id)
            .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    }
    let actor = if let Some(source) = body.actor.take() {
        let paired = authenticate_paired_machine_headers(&headers).await?;
        if !state.coordinator
            || actor.kind != crate::authorization::ActorKind::Service
            || actor.machine_id.as_deref() != Some(paired.as_str())
            || source.machine_id.as_deref() != Some(paired.as_str())
            || !source.is_current(events::now_ms())
        {
            return Err(ApiError::forbidden(
                "slot relay requires its authenticated lead machine",
            ));
        }
        let fence = body
            .env
            .get(crate::task_slots::SERIES_FENCE_ENV)
            .ok_or_else(|| ApiError::bad_request("slot relay is missing its task fence"))?;
        serde_json::from_str::<crate::task_slots::SeriesFence>(fence)
            .map_err(ApiError::from_serde)?
            .validate_source(&source, body.parent_id.as_deref())
            .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
        source
    } else {
        body.env.remove(crate::task_slots::SERIES_FENCE_ENV);
        actor
    };
    let spec = body.into_spec(actor);
    match route_remote_spawn_any(&state, &machine, spec).await {
        Ok(RemoteSpawnOutcome::Started {
            session_id,
            reply_lost,
        }) => Ok(axum::Json(MachineSpawnResp::started(
            session_id, reply_lost,
        ))),
        Ok(RemoteSpawnOutcome::Pending(receipt)) => {
            Ok(axum::Json(MachineSpawnResp::pending(receipt)))
        }
        Err(error) => Err(remote_spawn_error_to_api(error)),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct LaunchLookupBody {
    pub(super) launch_token: String,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct LaunchLookupResp {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) record: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) session_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) progress: Option<Json>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) reserved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) found: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) failed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) live: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) exit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) startup_failed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) settled_absent: bool,
}

fn launch_lookup_resp(ack: RequestAck) -> LaunchLookupResp {
    let payload = ack.payload.unwrap_or(Json::Null);
    LaunchLookupResp {
        record: payload.get("record").cloned(),
        session_id: ack.session_id,
        pending: payload
            .get("pending")
            .and_then(Json::as_bool)
            .unwrap_or(false),
        progress: payload
            .get("progress")
            .filter(|value| !value.is_null())
            .cloned(),
        reserved: payload
            .get("reserved")
            .and_then(Json::as_bool)
            .unwrap_or(false),
        found: payload.get("found").and_then(Json::as_bool),
        failed: payload
            .get("failed")
            .and_then(Json::as_str)
            .map(str::to_string),
        live: payload.get("live").and_then(Json::as_bool),
        exit_reason: payload
            .get("exit_reason")
            .and_then(Json::as_str)
            .filter(|reason| !reason.is_empty())
            .map(str::to_string),
        startup_failed: payload
            .get("startup_failed")
            .and_then(Json::as_bool)
            .unwrap_or(false),
        settled_absent: payload
            .get("settled_absent")
            .and_then(Json::as_bool)
            .unwrap_or(false),
    }
}

// the cloud capability reads the same owner lookup without routing again.
pub(super) async fn local_launch_lookup_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(body): Query<LaunchLookupBody>,
) -> Result<axum::Json<LaunchLookupResp>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    if !crate::launch_receipt::is_launch_token(&body.launch_token) {
        return Err(ApiError::bad_request("invalid launch token"));
    }
    let ack = tokio::task::spawn_blocking(move || answer_spawn_lookup_readonly(&body.launch_token))
        .await
        .map_err(|error| ApiError::internal(format!("launch lookup join: {error}")))?
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(axum::Json(launch_lookup_resp(ack)))
}

// the cloud capability's settling lookup: a missing attempt is fenced as
// abandoned, so a spawn arriving later refuses to begin. settling writes a
// receipt, so it needs the spawn right on this machine, not mere observation.
pub(super) async fn local_launch_settle_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<LaunchLookupBody>,
) -> Result<axum::Json<LaunchLookupResp>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SessionSpawn,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    if !crate::launch_receipt::is_launch_token(&body.launch_token) {
        return Err(ApiError::bad_request("invalid launch token"));
    }
    let ack = tokio::task::spawn_blocking(move || answer_spawn_lookup(&body.launch_token))
        .await
        .map_err(|error| ApiError::internal(format!("launch settle join: {error}")))?
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(axum::Json(launch_lookup_resp(ack)))
}

/// `POST /api/machines/{id}/launch-lookup` — resolve a launch token on the
/// machine that is preparing it. Read only unless `settle` is set, in which
/// case a missing attempt is fenced as abandoned (spawn right required).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct MachineLaunchLookupBody {
    pub(super) launch_token: String,
    /// fence a missing attempt as abandoned so a late spawn refuses to
    /// begin. settling writes on the target, so it needs the spawn right
    /// there; without it the lookup stays read only.
    #[serde(default)]
    pub(super) settle: bool,
}

#[utoipa::path(post, path = "/api/machines/{id}/launch-lookup", tag = "federation",
    params(("id" = String, Path, description = "target machine id")),
    request_body = MachineLaunchLookupBody,
    responses(
        (status = 200, body = LaunchLookupResp),
        (status = 400, description = "invalid launch token"),
        (status = 502, description = "peer unreachable")))]
pub(super) async fn machine_launch_lookup_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine): Path<String>,
    axum::Json(body): axum::Json<MachineLaunchLookupBody>,
) -> Result<axum::Json<LaunchLookupResp>, ApiError> {
    if machine.trim().is_empty() {
        return Err(ApiError::bad_request("machine reference must not be empty"));
    }
    if !crate::launch_receipt::is_launch_token(&body.launch_token) {
        return Err(ApiError::bad_request("invalid launch token"));
    }
    require_actor(
        &actor,
        if body.settle {
            crate::authorization::Action::SessionSpawn
        } else {
            crate::authorization::Action::FleetObserve
        },
        &crate::authorization::Resource::machine(&machine),
    )?;
    // an unresolved label must never be minted as a machine id: it reads as a
    // 403 "machine is not approved" instead of the unknown-machine error.
    let machine_id = resolve_preview_machine_reference(&state, &machine).await?;
    let machine_id = machine_id.as_str();
    let local = machine_id == state.machine.id()
        || machine_id == state.machine_id.as_ref()
        || machine_id == state.machine.label()
        || machine_id == state.machine.hostname;
    let MachineLaunchLookupBody {
        launch_token,
        settle,
    } = body;
    let ack = if local {
        let token = launch_token;
        tokio::task::spawn_blocking(move || {
            if settle {
                answer_spawn_lookup(&token)
            } else {
                answer_spawn_lookup_readonly(&token)
            }
        })
        .await
        .map_err(|error| ApiError::internal(format!("launch lookup join: {error}")))?
        .map_err(|error| ApiError::internal(format!("{error:#}")))?
    } else {
        let peer = {
            let peers = state.peers.read().await;
            peers
                .get(machine_id)
                .filter(|peer| peer.is_online())
                .map(Arc::clone)
        };
        let Some(peer) = peer else {
            // without a cloud lane the only route is the federation link, so
            // say it is down instead of reporting the unused cloud lane as
            // unconfigured: the launch's outcome is unknown, not refused.
            if !crate::commands::cloud_writer::command_transport_available() {
                return Err(fleet_error_to_api(crate::fleet::FleetError::new(
                    crate::fleet::FleetErrorCode::RouteUnavailable,
                    format!(
                        "no live federation link to `{machine_id}` and this machine has no cloud lane; the launch outcome is unknown, so do not relaunch: retry the lookup once the link returns"
                    ),
                )));
            }
            let response = fetch_remote_launch_until(
                &state,
                &actor,
                machine_id,
                &launch_token,
                settle,
                session::now_ms().saturating_add(30_000),
            )
            .await?;
            bind_launch_lookup_owner(&state, machine_id, &response).await?;
            return Ok(axum::Json(response));
        };
        let token = launch_token;
        peer_request(&peer, MACHINE_LOOKUP_TIMEOUT, move |request_id| {
            FedServerMsg::SpawnLookup {
                request_id,
                launch_token: token,
                read_only: !settle,
            }
        })
        .await
        .map_err(|error| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: error.to_string(),
        })?
    };
    let response = launch_lookup_resp(ack);
    if !local {
        bind_launch_lookup_owner(&state, machine_id, &response).await?;
    }
    Ok(axum::Json(response))
}

// a resolved receipt carries the same owner binding as a spawn acknowledgement.
// retain routing identity only; content reads still authorize at the owner.
async fn bind_launch_lookup_owner(
    state: &AppState,
    machine_id: &str,
    response: &LaunchLookupResp,
) -> Result<(), ApiError> {
    let Some(id) = response.session_id.as_deref() else {
        return Ok(());
    };
    if !crate::session_id::is_canonical(id) {
        return Err(ApiError::internal(
            "launch lookup returned a noncanonical session id",
        ));
    }
    if let Some(record) = &response.record
        && (record.get("id").and_then(Json::as_str) != Some(id)
            || record
                .get("machine_id")
                .filter(|machine| !machine.is_null())
                .is_some_and(|machine| machine.as_str() != Some(machine_id)))
    {
        return Err(ApiError::internal(
            "launch lookup record does not match its session and owner",
        ));
    }
    if machine_id != state.machine_id.as_ref() {
        let mut owners = state.fleet_session_authorization.write().await;
        if owners
            .get(id)
            .is_some_and(|owner| owner.machine_id != machine_id)
        {
            return Err(ApiError::internal(
                "launch lookup conflicts with the resolved session owner",
            ));
        }
        owners
            .entry(id.to_string())
            .or_insert_with(|| FleetSessionAuthorizationContext::owner(machine_id));
    }
    Ok(())
}

// --- POST /api/machines/<id>/restart-daemon (coordinator) ------------------

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct MachineActionResp {
    pub(super) machine_id: String,
    pub(super) payload: Json,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct MachineAccountStatusReq {
    #[serde(default)]
    pub(super) provider: Option<String>,
    #[serde(default)]
    pub(super) account: Option<String>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) all: bool,
    pub(super) issued_at_ms: Option<u64>,
    #[serde(default)]
    pub(super) disabled_agents: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub(super) struct MachineAccountMeasurementReq {
    pub(super) provider: String,
    pub(super) account: String,
    pub(super) snapshot: crate::accounts::AccountStatusSnapshot,
}

#[derive(Deserialize)]
pub(super) struct MachineQuotaRefusalReq {
    pub(super) provider: String,
    pub(super) account: String,
    pub(super) refusal: crate::accounts::QuotaRefusal,
}

/// `POST /api/machines/{id}/version` — ask a connected peer to report the
/// package version and current executable sha for update decisions.
#[utoipa::path(post, path = "/api/machines/{id}/version", tag = "federation",
    params(("id" = String, Path, description = "target machine id")),
    responses((status = 200, body = MachineActionResp), (status = 502, description = "peer unreachable")))]
pub(super) async fn machine_version_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::Version,
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// `GET /api/machines/{id}/context-state` — ask a connected peer what managed
/// context it actually has. The coordinator's own deployment record only says
/// what it believes it sent, so this is the one way to catch a peer running
/// stale or hand-edited context before a spawn fails on it.
#[utoipa::path(get, path = "/api/machines/{id}/context-state", tag = "federation",
    params(("id" = String, Path, description = "target machine id")),
    responses((status = 200, body = MachineActionResp), (status = 502, description = "peer unreachable")))]
pub(super) async fn machine_context_state_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::ContextState,
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

async fn broadcast_fleet_policies(
    state: &AppState,
    summary: &crate::fleet_policies::PolicySummary,
) {
    let peers: Vec<Arc<federation::PeerFanout>> = state
        .peers
        .read()
        .await
        .values()
        .filter(|peer| peer.supports_fleet_policies())
        .cloned()
        .collect();
    for peer in peers {
        let _ = peer
            .outbound
            .send(FedServerMsg::FleetPolicies {
                summary: summary.clone(),
            })
            .await;
    }
}

pub(super) async fn fleet_policy_list_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<crate::fleet_policies::Update>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine.id()),
    )?;
    if state.participant {
        let updates = tokio::task::spawn_blocking(|| {
            let client = crate::commands::federated::DaemonClient::load_coordinator()?;
            client.get_json::<Vec<crate::fleet_policies::Update>>("/api/fleet/policies")
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: error.to_string(),
        })?;
        return Ok(axum::Json(updates));
    }
    let updates = tokio::task::spawn_blocking(crate::fleet_policies::read)
        .await
        .map_err(|error| ApiError::internal(error.to_string()))??;
    Ok(axum::Json(updates))
}

pub(super) async fn fleet_policy_append_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(mut draft): axum::Json<crate::fleet_policies::Draft>,
) -> Result<axum::Json<crate::fleet_policies::Update>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::PolicyWrite,
        &crate::authorization::Resource::machine(state.machine.id()),
    )?;
    draft
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if state.participant {
        let update = tokio::task::spawn_blocking(move || {
            let client = crate::commands::federated::DaemonClient::load_coordinator()?;
            client.post_json_idempotent::<_, crate::fleet_policies::Update>(
                "/api/fleet/policies",
                &draft,
            )
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: error.to_string(),
        })?;
        return Ok(axum::Json(update));
    }
    use crate::fleet_policies::AppendOutcome;
    let outcome =
        tokio::task::spawn_blocking(move || crate::fleet_policies::append(draft, &actor.id))
            .await
            .map_err(|error| ApiError::internal(error.to_string()))??;
    let update = match outcome {
        AppendOutcome::Saved(update) => update,
        AppendOutcome::Conflict(message) => {
            return Err(ApiError {
                status: StatusCode::CONFLICT,
                message: message.into(),
            });
        }
    };
    *state.reference_projection_next_reconcile.lock().await = Instant::now();
    if let Ok(summary) = tokio::task::spawn_blocking(crate::fleet_policies::summary)
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
    {
        broadcast_fleet_policies(&state, &summary).await;
    }
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(|| {
            if let Err(error) = crate::owner_status::sync_live_sessions(false) {
                tracing::warn!(%error, "owner status session sync failed after policy update");
            }
        })
        .await;
    });
    Ok(axum::Json(update))
}

pub(super) async fn machine_context_proposal_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(body): axum::Json<ContextProposalRequest>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::PolicyWrite,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::ContextProposal {
            target: body.target,
        },
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// `POST /api/machines/{id}/account-status` — set an account's status on a peer,
/// or clear every paused account there. Account status is per-machine state, so
/// without this an operator who unpauses on one box leaves every other box
/// refusing the same account.
#[utoipa::path(post, path = "/api/machines/{id}/account-status", tag = "federation",
    params(("id" = String, Path, description = "target machine id")),
    responses((status = 200, body = MachineActionResp), (status = 502, description = "peer unreachable")))]
pub(super) async fn machine_account_status_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(body): axum::Json<MachineAccountStatusReq>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    if body
        .issued_at_ms
        .is_some_and(|issued| issued == 0 || issued > events::now_ms().saturating_add(60_000))
    {
        return Err(ApiError::bad_request("invalid account decision timestamp"));
    }
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::SetAccountStatus {
            provider: body.provider,
            account: body.account,
            status: body.status,
            all: body.all,
            issued_at_ms: body.issued_at_ms,
            disabled_agents: body.disabled_agents,
        },
    )
    .await?;
    if machine_id == state.machine_id.as_ref() {
        mirror_accounts_to_sync(&state).await;
    }
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

#[utoipa::path(post, path = "/api/machines/{id}/account-credential", tag = "context",
    params(("id" = String, Path, description = "context writer machine id")),
    request_body(content = serde_json::Value),
    responses((status = 200, body = MachineActionResp), (status = 400, description = "invalid snapshot")))]
pub(super) async fn machine_account_credential_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(change): axum::Json<crate::account_credentials::CredentialChange>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::AccountWrite,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::AccountCredentialSave {
            change: Box::new(change),
        },
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

pub(crate) fn landing_check_error(error: anyhow::Error) -> ApiError {
    let status = match error.downcast_ref::<crate::landing_check::Rejection>() {
        Some(crate::landing_check::Rejection::Invalid) => StatusCode::BAD_REQUEST,
        Some(crate::landing_check::Rejection::Forbidden) => StatusCode::FORBIDDEN,
        Some(crate::landing_check::Rejection::Conflict) => StatusCode::CONFLICT,
        None => StatusCode::SERVICE_UNAVAILABLE,
    };
    ApiError {
        status,
        message: format!("{error:#}"),
    }
}

pub(crate) fn landing_check_cloud_result(payload: Json) -> Result<Json, ApiError> {
    if let Some(error) = payload.get("daemon_error") {
        let status = error
            .get("status")
            .and_then(Json::as_u64)
            .and_then(|status| u16::try_from(status).ok())
            .and_then(|status| StatusCode::from_u16(status).ok())
            .filter(|status| status.is_client_error() || status.is_server_error())
            .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
        return Err(ApiError {
            status,
            message: error.get("body").unwrap_or(error).to_string(),
        });
    }
    Ok(payload)
}

pub(super) async fn machine_landing_check_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(request): axum::Json<crate::landing_check::Request>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    crate::landing_check::require_grant(&actor, &request, &machine_id)
        .map_err(landing_check_error)?;
    let payload = if machine_id == state.machine_id.as_ref() {
        let machine = machine_id.clone();
        tokio::task::spawn_blocking(move || crate::landing_check::apply(&actor, request, &machine))
            .await
            .map_err(|error| ApiError::internal(error.to_string()))?
            .map_err(landing_check_error)?
    } else {
        // only this machine's authenticated operator principal may originate
        // a machine check. an agent cannot borrow its daemon's cloud identity.
        if actor.id != state.machine_id.as_ref()
            && actor.id != format!("daemon-client@{}", state.machine_id)
        {
            return Err(ApiError::forbidden(
                "landing check origin must be the local machine principal",
            ));
        }
        landing_check_cloud_result(
            cloud_command(
                &state,
                machine_id.clone(),
                None,
                crate::fleet::CommandKind::LandingCheck,
                serde_json::to_value(request)
                    .map_err(|error| ApiError::bad_request(error.to_string()))?,
                None,
            )
            .await
            .map_err(fleet_error_to_api)?,
        )?
    };
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// `POST /api/machines/{id}/quota-refusal` — store a quota refusal another
/// machine observed (`crate::commands::account::share_quota_refusal`).
pub(super) async fn machine_quota_refusal_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(body): axum::Json<MachineQuotaRefusalReq>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::RecordQuotaRefusal {
            provider: body.provider,
            account: body.account,
            refusal: body.refusal,
        },
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// `POST /api/machines/{id}/runner-balance` — merge the routing state a peer shared.
pub(super) async fn machine_runner_balance_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(quota): axum::Json<crate::accounts::QuotaState>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::SyncRunnerBalance {
            quota: Box::new(quota),
        },
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// `POST /api/machines/{id}/account-measurement` — store an account
/// measurement another machine's refresh took
/// (`crate::commands::account::share_measurements`).
pub(super) async fn machine_account_measurement_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(body): axum::Json<MachineAccountMeasurementReq>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::RecordAccountMeasurement {
            provider: body.provider,
            account: body.account,
            snapshot: Box::new(body.snapshot),
        },
    )
    .await?;
    if machine_id == state.machine_id.as_ref() && payload["stored"] == true {
        mirror_accounts_to_sync(&state).await;
    }
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// `POST /api/machines/{id}/codex-refresh` — the context writer answers a
/// peer's codex refresh for a vault-synced login (`crate::codex_refresh`).
pub(super) async fn machine_codex_refresh_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(request): axum::Json<crate::codex_refresh::RefreshRequest>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::CodexRefresh {
            request: Box::new(request),
        },
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// The token endpoint a local codex process reaches through
/// `CODEX_REFRESH_TOKEN_URL_OVERRIDE`. Only processes on this machine may use
/// it: the answer is a live credential.
pub(super) async fn codex_refresh_token_handler(
    Path(account): Path<String>,
    req: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    // a browser page could reach loopback; codex never sends an origin.
    if !peer_is_loopback(&req)
        || request_is_tunneled(&req)
        || req.headers().contains_key(header::ORIGIN)
    {
        return (StatusCode::FORBIDDEN, "codex refresh is local only").into_response();
    }
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(body) => body,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let answered = tokio::task::spawn_blocking(move || {
        crate::codex_refresh::local_refresh(
            &account,
            &body,
            &crate::codex_refresh::ask_fleet_writer,
            &crate::codex_refresh::upstream_http,
        )
    })
    .await;
    match answered {
        Ok(Ok(reply)) => (
            StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY),
            [(header::CONTENT_TYPE, "application/json")],
            reply.body,
        )
            .into_response(),
        // codex treats anything but 401 as transient and retries later.
        Ok(Err(error)) => (StatusCode::BAD_GATEWAY, format!("{error:#}")).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

/// `codex logout` revokes its refresh token; for a fleet login that would sign
/// out every machine, so the local logout only removes this machine's file.
pub(super) async fn codex_refresh_revoke_handler(
    req: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !peer_is_loopback(&req) || request_is_tunneled(&req) {
        return (StatusCode::FORBIDDEN, "codex revoke is local only").into_response();
    }
    axum::Json(serde_json::json!({})).into_response()
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", content = "body", rename_all = "kebab-case")]
pub(super) enum SessionPlacement {
    Organize(OrganizeBody),
    Detach,
    MoveToMachine(crate::session_move::MoveToMachineBody),
}

#[derive(Serialize, Deserialize)]
pub(super) struct SessionPlacementRelay {
    pub(super) actor: crate::authorization::Actor,
    pub(super) placement: SessionPlacement,
}

pub(super) async fn relay_session_placement<T: serde::de::DeserializeOwned + Send + 'static>(
    actor: crate::authorization::Actor,
    id: String,
    placement: SessionPlacement,
) -> Result<axum::Json<T>, ApiError> {
    let path = crate::commands::federated::session_path(&id, "placement-relay");
    let timeout = match placement {
        SessionPlacement::Organize(_) | SessionPlacement::Detach => Duration::from_secs(60),
        SessionPlacement::MoveToMachine(_) => crate::session_move::MOVE_REQUEST_TIMEOUT,
    };
    tokio::task::spawn_blocking(move || {
        crate::commands::federated::DaemonClient::load_coordinator()?.post_json_with_timeout(
            &path,
            &SessionPlacementRelay { actor, placement },
            timeout,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("session placement relay join: {err}")))?
    .map(axum::Json)
    .map_err(|err| ApiError {
        status: crate::commands::federated::daemon_rejection_status(&err)
            .and_then(|status| StatusCode::from_u16(status).ok())
            .unwrap_or(StatusCode::BAD_GATEWAY),
        message: crate::commands::federated::daemon_rejection_detail(&err)
            .unwrap_or_else(|| format!("{err:#}")),
    })
}

pub(super) async fn session_placement_relay_handler(
    State(state): State<AppState>,
    Extension(carrier): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(relay): axum::Json<SessionPlacementRelay>,
) -> Result<axum::Json<Json>, ApiError> {
    let source = carrier.machine_id.as_deref();
    if !state.coordinator
        || state.participant
        || carrier.kind != crate::authorization::ActorKind::Service
        || source != Some(carrier.id.as_str())
        || relay.actor.machine_id.as_deref() != source
        || !relay.actor.is_current(session::now_ms())
    {
        return Err(ApiError::forbidden("invalid session placement relay"));
    }
    let value = match relay.placement {
        SessionPlacement::Organize(body) => {
            serde_json::to_value(organize_session(state, relay.actor, id, body).await?.0)
        }
        SessionPlacement::Detach => {
            serde_json::to_value(detach_session(state, relay.actor, id).await?.0)
        }
        SessionPlacement::MoveToMachine(body) => serde_json::to_value(
            move_session_to_machine(state, relay.actor, id, body)
                .await?
                .0,
        ),
    }
    .map_err(ApiError::from_serde)?;
    Ok(axum::Json(value))
}

#[utoipa::path(post, path = "/api/sessions/{id}/move-to-machine", tag = "control",
    params(("id" = String, Path, description = "session id")),
    request_body = crate::session_move::MoveToMachineBody,
    responses((status = 200, body = crate::session_move::MoveToMachineResult), (status = 400, description = "move refused")))]
pub(super) async fn move_to_machine_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::session_move::MoveToMachineBody>,
) -> Result<axum::Json<crate::session_move::MoveToMachineResult>, ApiError> {
    if state.participant {
        return relay_session_placement(actor, id, SessionPlacement::MoveToMachine(body)).await;
    }
    move_session_to_machine(state, actor, id, body).await
}

async fn move_session_to_machine(
    state: AppState,
    actor: crate::authorization::Actor,
    session_ref: String,
    body: crate::session_move::MoveToMachineBody,
) -> Result<axum::Json<crate::session_move::MoveToMachineResult>, ApiError> {
    use crate::authorization::{Action, Resource};
    use crate::session_move as mv;

    let target = body.machine_id;
    paths::validate_machine_id(&target).map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    let id = resolve_operational_ref(&state, &session_ref).await?;
    require_actor(
        &actor,
        Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    require_actor(&actor, Action::SessionSpawn, &Resource::machine(&target))?;
    let record = session_record_for_placement(&state, &actor, &id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("session `{id}` was not found")))?;
    let source = mv::moved_owner(&id)
        .or_else(|| record.machine_id.clone())
        .ok_or_else(|| ApiError::bad_request(format!("session `{id}` has no owning machine")))?;
    if source == target {
        return Ok(axum::Json(mv::MoveToMachineResult { preflight: None }));
    }
    require_actor(&actor, Action::SessionSpawn, &Resource::machine(&source))?;
    mv::ensure_move_driver_survives(&id, Some(&actor.id), None)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;

    // the caller is authorized above. keep its grants usable through rollback
    // if a file transfer outlasts the transient request actor.
    let mut actor = actor;
    let now = session::now_ms();
    let deadline = now.saturating_add(mv::MOVE_REQUEST_TIMEOUT.as_millis() as u64);
    if actor.expires_at_ms < deadline {
        actor.issued_at_ms = now;
        actor.expires_at_ms = deadline;
    }
    // once release begins the transaction must finish even if the app disconnects.
    tokio::spawn(async move {
        mv::run_machine_move(
            &state,
            &actor,
            &record,
            &source,
            &target,
            body.account.as_deref(),
            body.replace,
        )
        .await
    })
    .await
    .map_err(|err| ApiError::internal(format!("move to machine join: {err}")))?
    .map(|preflight| {
        axum::Json(mv::MoveToMachineResult {
            preflight: Some(preflight),
        })
    })
    .map_err(|err| ApiError::bad_request(format!("{err:#}")))
}

pub(crate) async fn resume_moved_session(
    state: &AppState,
    actor: &crate::authorization::Actor,
    target: &str,
    account: Option<&str>,
    record: SessionRecord,
) -> Result<()> {
    let argv = crate::session_move::harness_resume(&record)
        .context("harness has no native resume command")?;
    let request = crate::commands::resume::resume_spawn_request(
        &record,
        argv,
        account,
        Some(target.to_string()),
        false,
    )?;
    let body = MachineSpawnBody {
        launch: request.launch,
        cwd: request
            .cwd
            .as_ref()
            .map(|cwd| cwd.to_string_lossy().into_owned()),
        adopt_session_id: request.adopt_session_id,
        command: request.command,
        env: request.env,
        parent_id: request.parent_id,
        spawner_id: request.spawner_id,
        sidecars_off: request.sidecars_off,
        early_receipt: true,
        ..Default::default()
    };
    let mut spec = body.into_spec(actor.clone());
    spec.lifecycle_managed = request.lifecycle_managed;
    let outcome = route_remote_spawn_any(state, target, spec)
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    // the import's archived record has the same id. wait for the new launch
    // receipt before checking readiness so the archive cannot look like an exit.
    let session_id = match outcome {
        RemoteSpawnOutcome::Started { session_id, .. } => session_id,
        RemoteSpawnOutcome::Pending(receipt) => reconcile_lost_spawn_token_until(
            state,
            actor,
            target,
            &receipt.launch_token,
            false,
            tokio::time::Instant::now()
                + launch_executor::preparation_timeout()
                + REMOTE_SPAWN_ACK_BUDGET,
        )
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))?,
    };
    anyhow::ensure!(
        session_id == record.id,
        "move launched unexpected session `{session_id}`"
    );
    let target = target.to_string();
    tokio::task::spawn_blocking(move || {
        let client = crate::commands::federated::DaemonClient::load()?;
        crate::commands::resume::wait_for_remote_ready_with_client(
            &client,
            &target,
            &target,
            &record.id,
            Duration::from_secs(120),
        )
    })
    .await?
}

/// route one relocation step to a machine and record ownership on import.
pub(super) async fn machine_session_move_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(action): axum::Json<crate::session_move::SessionMoveAction>,
) -> Result<axum::Json<Json>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionSpawn,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    if action.replacement_predecessor().is_some() {
        return Err(ApiError::forbidden(
            "replacement steps run through session lifecycle",
        ));
    }
    run_session_move_step(&state, &actor, machine_id, action)
        .await
        .map(axum::Json)
}

/// a participant's verified caller asking its coordinator to run one move step.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionMoveRelay {
    pub(super) action: crate::session_move::SessionMoveAction,
    pub(super) actor: crate::authorization::Actor,
}

pub(super) async fn session_move_relay_handler(
    State(state): State<AppState>,
    Extension(carrier): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(relay): axum::Json<SessionMoveRelay>,
) -> Result<axum::Json<Json>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    let source = carrier.machine_id.as_deref();
    if !state.coordinator
        || state.participant
        || carrier.kind != crate::authorization::ActorKind::Service
        || source != Some(carrier.id.as_str())
    {
        return Err(ApiError::forbidden("invalid session move relay"));
    }
    if let Some(predecessor) = relay.action.replacement_predecessor() {
        if identity_peer_owner(&state, predecessor).await.as_deref() != source {
            return Err(ApiError::forbidden(
                "replacement relay must come from the predecessor's owner",
            ));
        }
    } else if relay.actor.machine_id.as_deref() != source {
        return Err(ApiError::forbidden("invalid session move relay actor"));
    }
    require_actor(
        &relay.actor,
        crate::authorization::Action::SessionSpawn,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    run_session_move_step(&state, &relay.actor, machine_id, relay.action)
        .await
        .map(axum::Json)
}

pub(crate) async fn run_session_move_step(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: String,
    action: crate::session_move::SessionMoveAction,
) -> Result<Json, ApiError> {
    if state.participant {
        let path = format!("/api/machines/{machine_id}/session-move-relay");
        let timeout = action.timeout() + Duration::from_secs(5);
        let relay = SessionMoveRelay {
            action,
            actor: actor.clone(),
        };
        return tokio::task::spawn_blocking(move || {
            crate::commands::federated::DaemonClient::load_coordinator()?
                .post_json_with_timeout(&path, &relay, timeout)
        })
        .await
        .map_err(|error| ApiError::internal(format!("session move relay join: {error}")))?
        .map_err(|error| ApiError {
            status: crate::commands::federated::daemon_rejection_status(&error)
                .and_then(|status| StatusCode::from_u16(status).ok())
                .unwrap_or(StatusCode::BAD_GATEWAY),
            message: format!("session move relay failed: {error:#}"),
        });
    }
    use crate::session_move::SessionMoveAction;
    // ownership follows what a machine did, never what the caller claims:
    // Import makes the importing machine the owner, and a Rollback that
    // relaunched the session on its source makes that source the owner again.
    // An Abort may only undo the
    // entry naming the machine that aborted, and only toward a known machine.
    let owner = match &action {
        SessionMoveAction::Import { session_id, .. }
        | SessionMoveAction::Rollback { session_id } => {
            Some((session_id.clone(), machine_id.clone()))
        }
        SessionMoveAction::Abort {
            session_id,
            source_machine,
        } => {
            let known = source_machine.as_str() == state.machine.id()
                || state
                    .peers
                    .read()
                    .await
                    .values()
                    .any(|peer| peer.machine_id == *source_machine);
            (known
                && crate::session_move::moved_owner(session_id).as_deref()
                    == Some(machine_id.as_str()))
            .then(|| (session_id.clone(), source_machine.clone()))
        }
        _ => None,
    };
    let payload = apply_local_or_route_machine_action(
        state,
        actor,
        &machine_id,
        federation::MachineAction::SessionMove { action },
    )
    .await?;
    if let Some((session_id, owner)) = owner {
        let prefix_owner = session::owner_machine_for_session_id(&session_id);
        crate::session_move::set_owner(&session_id, &owner, prefix_owner.as_deref())
            .map_err(|error| ApiError::internal(format!("record session owner: {error:#}")))?;
        // the previous owner's mirror still lists the stopped session, which
        // would make the new owner's SessionStart look like a duplicate id.
        for peer in state.peers.read().await.values() {
            if peer.machine_id != owner {
                peer.sessions.write().await.remove(&session_id);
            }
        }
    }
    Ok(payload)
}

/// Run one move step here. Release needs the daemon's sync writer: the
/// session's cloud row must be gone before the target's writer puts its own,
/// or the edge refuses the put from a machine that does not own the row.
pub(super) async fn apply_session_move(
    state: &AppState,
    actor: crate::authorization::Actor,
    action: crate::session_move::SessionMoveAction,
) -> Result<Json> {
    use crate::session_move::{self as mv, SessionMoveAction};
    if let SessionMoveAction::LaunchReplacement { source, body } = action {
        authorize_local_machine_action(
            &actor,
            &federation::MachineAction::SessionMove {
                action: SessionMoveAction::LaunchReplacement {
                    source: source.clone(),
                    body: body.clone(),
                },
            },
            state.machine.id(),
        )?;
        let request_id = body
            .request_id
            .clone()
            .context("missing replacement request id")?;
        let gate = hold_launch_gate(state)?;
        let result = launch_executor::execute::<crate::commands::respawn::RespawnResult>(
            launch_executor::Request::RespawnCandidate {
                source,
                body,
                actor,
            },
            None,
            gate,
            None,
            launch_executor::LaunchWait::Complete,
        )
        .await;
        let result: std::result::Result<_, String> = match result {
            Ok(result) => {
                project_spawned_session_immediately(state, &result.new_id).await;
                Ok(result)
            }
            Err(error) if error.is::<launch_executor::Unconfirmed>() => return Err(error),
            Err(error) => {
                use crate::commands::respawn::{RespawnRequestOutcome, respawn_request_outcome};
                let outcome =
                    tokio::task::spawn_blocking(move || respawn_request_outcome(&request_id))
                        .await?;
                match outcome {
                    RespawnRequestOutcome::None | RespawnRequestOutcome::Absent { .. } => {
                        Err(format!("{error:#}"))
                    }
                    _ => return Err(error),
                }
            }
        };
        return Ok(serde_json::to_value(result)?);
    }
    let machine_id = state.machine_id.to_string();
    // release and abort both let go of the session here. an abort follows a
    // release, so the edge row is either absent or the one this target's
    // import published; it must be gone before the source relaunches, or the
    // source's put is refused and wedges its whole outbox.
    let hand_back = match &action {
        SessionMoveAction::Release { session_id, .. }
        | SessionMoveAction::Abort { session_id, .. } => Some(session_id.clone()),
        _ => None,
    };
    let finalized_away = match &action {
        SessionMoveAction::Finalize { session_id } => Some(session_id.clone()),
        _ => None,
    };
    let payload = tokio::task::spawn_blocking(move || -> Result<Json> {
        authorize_local_machine_action(
            &actor,
            &federation::MachineAction::SessionMove {
                action: action.clone(),
            },
            &machine_id,
        )?;
        Ok(match action {
            SessionMoveAction::LaunchReplacement { .. } => unreachable!(),
            SessionMoveAction::FinishReplacement {
                predecessor,
                successor,
                request_id,
                mail,
                activate,
            } => {
                let token = format!(
                    "respawn-{}",
                    crate::federation::sha256_hex(&serde_json::to_vec(&(
                        &predecessor,
                        &request_id
                    ))?,)
                );
                let record = session::load_record_readonly(&successor)?;
                anyhow::ensure!(
                    record.launch_token.as_deref() == Some(&token)
                        && session::is_record_live_fresh(&record),
                    "replacement `{successor}` is not ready"
                );
                let paused = crate::pause::is_paused(&record)?;
                for message in &mail {
                    crate::mailbox::deliver_transferred(
                        &record.scope,
                        &record.id,
                        paused,
                        message,
                    )?;
                }
                if activate {
                    crate::commands::respawn::activate_remote_candidate(
                        &predecessor,
                        &request_id,
                        &record,
                    )?;
                }
                serde_json::json!({ "ready": true })
            }
            SessionMoveAction::Prepare {
                session_id,
                target,
                replace,
            } => serde_json::to_value(mv::prepare(&session_id, &target, replace)?)?,
            SessionMoveAction::Preflight { requirements } => {
                serde_json::to_value(mv::preflight(&requirements)?)?
            }
            SessionMoveAction::Release {
                session_id,
                target,
                replace,
            } => {
                mv::ensure_move_driver_survives(&session_id, Some(&actor.id), None)?;
                match mv::release(&session_id, &target, replace)? {
                    Some(manifest) => serde_json::json!({
                        "files": manifest.files.len(),
                        "bytes": manifest.files.iter().map(|file| file.size).sum::<u64>(),
                    }),
                    None => serde_json::json!({ "busy": true }),
                }
            }
            SessionMoveAction::Manifest { session_id } => {
                serde_json::to_value(mv::manifest(&session_id)?)?
            }
            SessionMoveAction::Bundle {
                session_id,
                file,
                offset,
            } => serde_json::to_value(mv::bundle(&session_id, file, offset)?)?,
            SessionMoveAction::Import {
                source_machine,
                session_id,
                account,
            } => serde_json::to_value(mv::import(
                &source_machine,
                &session_id,
                account.as_deref(),
            )?)?,
            SessionMoveAction::Finalize { session_id } => {
                mv::retire(&session_id)?;
                serde_json::json!({ "finalized": true })
            }
            SessionMoveAction::TargetFinalize { session_id } => {
                mv::target_finalize(&session_id)?;
                serde_json::json!({ "target_finalized": true })
            }
            SessionMoveAction::Rollback { session_id } => {
                mv::rollback(&session_id)?;
                serde_json::json!({ "rolled_back": true })
            }
            SessionMoveAction::Abort { session_id, .. } => {
                mv::abort(&session_id)?;
                serde_json::json!({ "aborted": true })
            }
        })
    })
    .await
    .map_err(|error| anyhow::anyhow!("session move join: {error}"))??;
    if payload.get("busy").and_then(Json::as_bool) == Some(true) {
        return Ok(payload);
    }
    if let Some(session_id) = finalized_away {
        // the retirement fence is down, so nothing publishes this session
        // again; the source's own rows go before the move marker does. a
        // failed cleanup leaves the marker and fails the step, and the
        // retry is safe.
        if !state
            .sync_writer
            .forget_moved_session(&session_id)
            .await
            .with_context(|| format!("drop the local rows of moved `{session_id}`"))?
        {
            bail!("the local store kept rows of moved `{session_id}`");
        }
        let id = session_id.clone();
        tokio::task::spawn_blocking(move || mv::complete_finalize(&id))
            .await
            .map_err(|error| anyhow::anyhow!("session move join: {error}"))??;
    }
    if let Some(session_id) = hand_back {
        state
            .sync_writer
            .write_session_hand_back(&session_id)
            .await
            .with_context(|| format!("hand the cloud row of `{session_id}` back"))?;
        wait_cloud_outbox_acked()
            .await
            .with_context(|| format!("hand the cloud row of `{session_id}` back"))?;
    }
    Ok(payload)
}

/// How long the cloud edge may acknowledge nothing before a release gives up.
const CLOUD_ACK_STALL: Duration = Duration::from_secs(30);

/// Wait until the cloud edge has acknowledged everything appended so far.
/// A busy source drains a backlog for longer than any fixed budget while every
/// acknowledgement still advances, so only a stalled edge fails the wait;
/// `SessionMoveAction::RELEASE_ACK_CEILING` bounds a backlog that never ends.
async fn wait_cloud_outbox_acked() -> Result<()> {
    let Some(outbox) = crate::cloud_outbox::shared().await? else {
        return Ok(());
    };
    let head = outbox.lock().await.head_seq();
    let started = std::time::Instant::now();
    let mut acked = outbox.lock().await.acked_seq();
    let mut advanced = started;
    while acked < head {
        if advanced.elapsed() > CLOUD_ACK_STALL {
            bail!(
                "the cloud edge acknowledged nothing for {CLOUD_ACK_STALL:?} ({} entries still unacknowledged)",
                head - acked
            );
        }
        if started.elapsed() > crate::session_move::SessionMoveAction::RELEASE_ACK_CEILING {
            bail!(
                "the cloud edge was still {} entries behind after {:?}",
                head - acked,
                crate::session_move::SessionMoveAction::RELEASE_ACK_CEILING
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let now = outbox.lock().await.acked_seq();
        if now > acked {
            acked = now;
            advanced = std::time::Instant::now();
        }
    }
    Ok(())
}

/// `POST /api/machines/{id}/restart-daemon` — ask a connected peer to restart
/// its launchd-managed daemon after it has acknowledged the request.
#[utoipa::path(post, path = "/api/machines/{id}/restart-daemon", tag = "federation",
    params(("id" = String, Path, description = "target machine id")),
    responses((status = 200, body = MachineActionResp), (status = 502, description = "peer unreachable")))]
pub(super) async fn machine_restart_daemon_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = apply_local_or_route_machine_action(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::RestartDaemon,
    )
    .await?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

// --- POST /api/machines/<id>/update-binary (coordinator) -------------------

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct MachineUpdateBinaryBody {
    pub(super) bytes_b64: String,
    pub(super) sha256: String,
    pub(super) git_sha: String,
    runtime_bytes_b64: String,
    pub(super) runtime_sha256: String,
}

pub(crate) const PEER_UPDATE_TRANSFER_INTERRUPTED: &str =
    "peer update transfer stopped before staging";

/// `POST /api/machines/{id}/update-binary` pushes a replacement `tm`
/// binary over the authenticated federation channel, then restart the peer's
/// daemon so it re-execs the new binary.
#[utoipa::path(post, path = "/api/machines/{id}/update-binary", tag = "federation",
    params(("id" = String, Path, description = "target machine id")),
    request_body = MachineUpdateBinaryBody,
    responses(
        (status = 200, body = MachineActionResp),
        (status = 502, description = "restart acknowledgement ended"),
        (status = 503, description = "transfer stopped before staging")
    ))]
pub(super) async fn machine_update_binary_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(body): axum::Json<MachineUpdateBinaryBody>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    if body.bytes_b64.trim().is_empty() {
        return Err(ApiError::bad_request("bytes_b64 must not be empty"));
    }
    if body.sha256.trim().is_empty() {
        return Err(ApiError::bad_request("sha256 must not be empty"));
    }
    if body.git_sha.trim().is_empty() {
        return Err(ApiError::bad_request("git_sha must not be empty"));
    }
    if body.runtime_bytes_b64.trim().is_empty() {
        return Err(ApiError::bad_request("runtime_bytes_b64 must not be empty"));
    }
    if body.runtime_sha256.trim().is_empty() {
        return Err(ApiError::bad_request("runtime_sha256 must not be empty"));
    }
    let version = route_remote_machine_request(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::Version,
    )
    .await
    .map_err(|message| ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: format!("{PEER_UPDATE_TRANSFER_INTERRUPTED}: {message}"),
    })?;
    let update_protocol = version
        .get("update_protocol")
        .and_then(Json::as_u64)
        .unwrap_or(1);
    if update_protocol < u64::from(crate::commands::daemon::PEER_UPDATE_PROTOCOL_MIN_SUPPORTED) {
        return Err(ApiError {
            status: StatusCode::PRECONDITION_FAILED,
            message: format!(
                "peer {machine_id} uses legacy update protocol {update_protocol}; bootstrap it once with the checked `scripts/deploy-daemon.sh --artifact-key <key>` path before sending binary chunks"
            ),
        });
    }
    let binary_input = body.bytes_b64;
    let runtime_input = body.runtime_bytes_b64;
    let (bytes, runtime_bytes) = tokio::task::spawn_blocking(move || {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(binary_input.trim())
            .context("decode update binary")?;
        let runtime_bytes = base64::engine::general_purpose::STANDARD
            .decode(runtime_input.trim())
            .context("decode cloud writer runtime")?;
        Ok::<_, anyhow::Error>((bytes, runtime_bytes))
    })
    .await
    .map_err(|error| ApiError::internal(format!("decode update artifacts join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    if federation::sha256_hex(&bytes) != body.sha256.to_ascii_lowercase() {
        return Err(ApiError::bad_request(
            "update binary sha256 does not match its bytes",
        ));
    }
    if federation::sha256_hex(&runtime_bytes) != body.runtime_sha256.to_ascii_lowercase() {
        return Err(ApiError::bad_request(
            "cloud writer runtime sha256 does not match its bytes",
        ));
    }
    if let Some(refusal) = federation::peer_target_refusal(
        version.get("os").and_then(Json::as_str),
        version.get("arch").and_then(Json::as_str),
        federation::executable_target_os(&bytes),
        federation::executable_target_arch(&bytes),
    ) {
        return Err(ApiError {
            status: StatusCode::PRECONDITION_FAILED,
            message: format!(
                "peer {machine_id} {refusal}; bootstrap it once with the checked `scripts/deploy-daemon.sh` path before sending binary chunks"
            ),
        });
    }
    let transfer_id = federation::sha256_hex(
        format!(
            "{machine_id}\0{}\0{}\0{}",
            body.sha256, body.runtime_sha256, body.git_sha
        )
        .as_bytes(),
    )[..32]
        .to_string();
    let binary_bytes = u64::try_from(bytes.len())
        .map_err(|_| ApiError::bad_request("update binary is too large"))?;
    let runtime_bytes_len = u64::try_from(runtime_bytes.len())
        .map_err(|_| ApiError::bad_request("cloud writer runtime is too large"))?;
    {
        let mut sources = state
            .peer_update_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if sources.contains_key(&transfer_id) {
            return Err(ApiError {
                status: StatusCode::CONFLICT,
                message: format!("peer update for {machine_id} is already active"),
            });
        }
        sources.insert(
            transfer_id.clone(),
            PeerUpdateSource {
                machine_id: machine_id.clone(),
                binary: Arc::from(bytes),
                runtime: Arc::from(runtime_bytes),
            },
        );
    }
    let _source_guard = PeerUpdateSourceGuard {
        transfer_id: transfer_id.clone(),
        sources: Arc::clone(&state.peer_update_sources),
    };
    let payload = route_remote_machine_request(
        &state,
        &actor,
        &machine_id,
        federation::MachineAction::InstallBinaryUpdate {
            transfer_id,
            sha256: body.sha256,
            bytes: binary_bytes,
            git_sha: body.git_sha,
            runtime_sha256: body.runtime_sha256,
            runtime_bytes: runtime_bytes_len,
        },
    )
    .await
    .map_err(|message| ApiError {
        status: StatusCode::BAD_GATEWAY,
        message,
    })?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

pub(super) async fn machine_update_artifact_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path((machine_id, transfer_id, artifact)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    if actor.machine_id.as_deref() != Some(machine_id.as_str()) {
        return Err(ApiError::forbidden(
            "peer update artifacts are available only to their target machine",
        ));
    }
    let source = state
        .peer_update_sources
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&transfer_id)
        .cloned()
        .ok_or_else(|| ApiError::not_found("peer update transfer was not found"))?;
    if source.machine_id != machine_id {
        return Err(ApiError::not_found("peer update transfer was not found"));
    }
    let bytes = match artifact.as_str() {
        "binary" => source.binary,
        "runtime" => source.runtime,
        _ => return Err(ApiError::bad_request("unknown peer update artifact")),
    };
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_range_header(value, bytes.len() as u64))
        .ok_or_else(|| ApiError::bad_request("a satisfiable byte range is required"))?;
    let (start, end) = range;
    let mut body = bytes[start as usize..=end as usize].to_vec();
    let accepts_gzip = headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|encoding| encoding.trim().eq_ignore_ascii_case("gzip"));
    if accepts_gzip {
        body = tokio::task::spawn_blocking(move || {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder
                .write_all(&body)
                .context("compress peer update range")?;
            encoder.finish().context("finish peer update range")
        })
        .await
        .map_err(|error| ApiError::internal(format!("compress peer update range join: {error}")))?
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    }
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response_headers.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes {start}-{end}/{}", bytes.len()))
            .map_err(|error| ApiError::internal(format!("encode content range: {error}")))?,
    );
    response_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&body.len().to_string())
            .map_err(|error| ApiError::internal(format!("encode content length: {error}")))?,
    );
    if accepts_gzip {
        response_headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        response_headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    Ok((StatusCode::PARTIAL_CONTENT, response_headers, body).into_response())
}

/// The coordinator's network id. Stable across the coordinator's lifetime:
/// derived once from its machine id so every peer joins the same network.
pub(super) async fn coordinator_network_id(state: &AppState) -> Result<String, ApiError> {
    // A coordinator's network id is `net-<sha256(machine_id)[..16]>` — a
    // stable, deterministic value (no extra persisted file needed for R5).
    let hash = federation::sha256_hex(state.machine.id().as_bytes());
    Ok(format!("net-{}", &hash[..16]))
}
