use super::*;

#[derive(Serialize, utoipa::ToSchema)]
struct VersionResponse {
    name: &'static str,
    version: &'static str,
    pid: u32,
    uptime_ms: u64,
    build: crate::build_info::BuildInfo,
    repo_status: crate::build_info::RuntimeRepoStatus,
    compatibility: UpgradeCompatibility,
}

#[derive(Serialize, utoipa::ToSchema)]
struct UpgradeCompatibility {
    federation_protocol_min: u32,
    federation_protocol_current: u32,
    wrapper_protocol_min: u32,
    wrapper_protocol_current: u32,
    connect_payload_min: u32,
    connect_payload_current: u32,
    peer_update_protocol_min: u32,
    peer_update_protocol_current: u32,
    peer_upgrade_state_schema: u32,
    /// supports respawn `keep_original` without stopping predecessor and children
    respawn_keeps_original: bool,
    /// supports respawn `--idle` staging initial prompt as pending context
    respawn_idle: bool,
    /// supports respawn `--resume --cwd` across managed worktrees
    respawn_cwd: bool,
    /// supports respawn `--resume --cwd --stop-first` on working sessions
    respawn_cwd_stop_first: bool,
    respawn_reboot_guard: bool,
    /// supports respawn `target_machine` placement
    respawn_target_machine: bool,
}

#[derive(Deserialize)]
pub(super) struct ContextDeployBody {
    pub(super) machine_id: String,
    pub(super) bundle: crate::global_context::ContextBundle,
    #[serde(default)]
    pub(super) reviews: Vec<crate::global_context::ReviewedOverwrite>,
}

#[derive(Deserialize)]
pub(super) struct ContextProposalRequest {
    pub(super) target: String,
}

#[derive(Serialize)]
pub(super) struct ContextDeployResponse {
    pub(super) applied: crate::global_context::AppliedState,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ContextProposeBody {
    pub(super) machine_id: String,
    pub(super) proposal: crate::global_context::ContextProposal,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ContextProposeResponse {
    pub(super) id: String,
}

/// OpenAPI 3.1 schema served at `GET /doc` for generated clients
#[derive(utoipa::OpenApi)]
#[openapi(
    info(
        title = "Team Machine",
        description = "Headless engine wire surface — sessions, projects, local servers, diffs, federation.",
    ),
    paths(
        health, version, config_status_handler, speech_config_save_handler,
        messenger_telegram_setup_handler,
        messenger_telegram_setup_status_handler, messenger_telegram_setup_cancel_handler,
        messenger_account_remove_handler,
        messenger_account_binding_handler, messenger_account_routes_handler, messenger_account_choose_route_handler, messenger_account_inbound_handler, messenger_account_post_handler, messenger_account_react_handler,
        runners_handler, agents_handler, workflow_start_handler, workflow_run_handler,
        accounts_handler, scopes_handler,
        sessions_handler, session_handler, context_handler, terminal_diag_handler, terminal_handler, transcript_handler,
        transcript_detail_handler, conversation_export_handler,
        turns_handler, output_handler, timeline_handler, changes_handler, shown_secret_handler, diff_handler, session_git_handler, session_commits_handler,
        chunks_handler, chunks_write_handler, source_handler, session_servers_handler,
        projects_handler, project_handler, project_sessions_handler, project_servers_handler,
        project_worktrees_handler, project_worktree_create_handler,
        worktree_handler, worktree_sessions_handler, local_spawn_handler, spawn_inventory_handler, respawn_session_handler, respawn_abandon_handler, respawn_settle_handler,
        session_settings_handler, agent_adoption_handler, machine_agent_stop_handler, machine_agent_start_handler,
        worktree_git_handler, worktree_diff_handler, worktree_spawn_handler,
        local_servers_handler, local_servers_scan_handler,
        tasks_list_handler, task_get_handler, task_create_handler, task_update_handler,
        task_link_handler, task_publish_handler, task_batch_update_handler, task_lane_sync_handler,
        client_api::task_wait, fleet_waits_open_handler,
        share_handler, client_api::share_url, client_api::inbox_list, client_api::inbox_item_get, inbox_answer_http_handler,
        sites_handler,
        send_handler, slug_handler, command_handler, answer_handler, input_handler, interrupt_handler,
        continue_handler, stop_handler, organize_handler, move_to_machine_handler, detach_handler, handoff_prompt_handler,
        upload_attachment_handler, attachment_handler,
        voice_transcribe_handler,
        machines_handler,
        network_invite_handler, network_kick_handler, network_rename_handler, pair_handler,
        machine_spawn_handler, machine_launch_lookup_handler, machine_restart_daemon_handler, machine_update_binary_handler,
        context_deploy_handler, machine_account_credential_handler,
    ),
    components(schemas(
        crate::inbox::InboxKind,
        crate::session::SessionRecord, crate::session::SessionKind,
        crate::projects::ProjectRecord,
        crate::worktrees::WorktreeRecord, crate::worktrees::WorktreeKind,
        crate::worktrees::WorktreeState, crate::worktrees::WorktreeDirtySummary,
        crate::worktrees::StatusCache, crate::worktrees::WorktreeGitOverview,
        crate::worktrees::GitCommitSummary,
        crate::local_servers::LocalServerRecord, crate::local_servers::Framework,
        crate::sites::SiteRecord,
        crate::turns::Turn, crate::turns::TurnActivity, crate::turns::FinalOutput, crate::turns::Change,
        crate::activity::tool_output::ToolOutput, crate::activity::tool_output::ToolOutputRead,
        crate::turns::ChangeSet, crate::turns::ChangeSetFile,
        crate::turns::ChangeSetScope, crate::turns::ChangeStatus,
        crate::turns::CommitDiffResponse,
        crate::turns::Timeline, crate::turns::TimelineEntry,
        crate::turns::TimelineRole, crate::turns::TimelineKind,
        crate::activity::QuestionOption,
        crate::chunks::SummaryChunk, crate::chunks::SummaryPreview, crate::chunks::Segment, crate::chunks::SegmentSource,
        crate::events::Confidence, crate::events::TurnTrigger, crate::events::TurnStatus,
        crate::activity::Activity, crate::activity::FileChangeKind,
        crate::activity::FileDiffSummary, crate::activity::ToolStatus, crate::activity::ToolResult,
        crate::harness::Harness, crate::state::State,
        crate::attribution::CommitLink,
        crate::federation::PairRequestBody, crate::federation::PairResponseBody,
        VersionResponse, crate::build_info::BuildInfo, crate::build_info::RuntimeRepoStatus,
        UpgradeCompatibility,
        crate::config::SpeechConfig,
        crate::commands::messenger::MessengerOverview,
        crate::commands::messenger::PublicMessengerAccount,
        crate::commands::messenger::TelegramSetupRequest,
        crate::commands::messenger::TelegramSetup,
        crate::commands::messenger::TelegramSetupPoll,
        crate::commands::messenger_ingress::MessengerRoute,
        crate::commands::messenger_ingress::InboundRequest,
        crate::commands::messenger_ingress::InboundDeliveryResponse,
        crate::commands::messenger_ingress::SessionBindingResponse,
        crate::commands::messenger_ingress::MessengerPostRequest,
        crate::commands::messenger_ingress::MessengerPostResponse,
        crate::commands::messenger_ingress::MessengerReactRequest,
        AccountsResponse, AccountProviderResponse, ScopeSummary, ChunksResponse, SourceResponse,
        crate::accounts::AccountStatusSnapshot, crate::accounts::AccountStatusView,
        crate::accounts::AccountModelQuotaRefusal,
        crate::accounts::AccountStatus,
        crate::config_engine::ConfigRuntimeStatus, crate::config_engine::ConfigError,
        crate::config_engine::PublicRunnerCatalog, crate::config_engine::PublicRunner,
        crate::config_engine::RunnerMode, crate::config_engine::RunnerOptionSchema,
        crate::config_engine::RunnerOptionKind, crate::config_engine::RunnerOptionChoice,
        crate::config_engine::RunnerPresentation, crate::config_engine::OptionValue,
        crate::config_engine::CapabilitySupport, crate::config_engine::CapabilityFact,
        crate::config_engine::ProviderCapabilityCatalog,
        crate::config_engine::ProviderCapabilityEntry,
        crate::config_engine::HarnessCapabilityDescriptor,
        crate::config_engine::LaunchReceipt,
        crate::agents::AgentCatalog, crate::agents::AgentCatalogEntry,
        crate::agents::AgentLifecycleCatalog, crate::agents::AgentPresentationCatalog,
        crate::agents::AgentRuntimeStatus,
        crate::config_engine::WorkflowCatalog, crate::config_engine::WorkflowCatalogEntry,
        crate::config_engine::WorkflowTrigger,
        crate::commands::workflow::WorkflowRunRecord,
        crate::commands::workflow::WorkflowRunStatus, WorkflowRunBody,
        SessionKindFilter, SessionControls, SessionView, ContextResponse, TerminalDiagnosticsResponse, TerminalMetricsSnapshot, TerminalSnapshotResponse, TranscriptResponse,
        crate::conversation::TranscriptDetailResponse, crate::conversation::ConversationItem,
        crate::conversation::DetailAvailability, crate::conversation::ItemDetailAvailability,
        crate::chunks::SessionNotesWrite, crate::chunks::SummaryPost, crate::chunks::SessionNotesWritten,
        ControlBody, AnswerBody, InputBody, ContinueBody, ControlResponse, crate::delivery::SendDelivery, SendPriority,
        OrganizeBody, crate::commands::control_verbs::OrganizeResult,
        crate::session_move::MoveToMachineBody, crate::session_move::MoveToMachineResult, crate::session_move::PreflightReport,
        MachineInfo,
        crate::terminal_wire::TerminalCell, crate::terminal_wire::TerminalCursor,
        crate::terminal_wire::TerminalCursorShape, crate::terminal_wire::TerminalPatch,
        crate::terminal_wire::TerminalRowPatch, crate::terminal_wire::TerminalScrollbackMeta,
        AttachmentUploadResponse,
        WorktreeCreateBody, WorktreeDiffScope, WorktreeSpawnBody, WorktreeSpawnResp, VoiceTranscribeResponse,
        crate::commands::spawn::LaunchSpec,
        crate::spawn_inventory::SpawnInventoryResponse, crate::spawn_inventory::SpawnSnapshot, crate::spawn_inventory::SpawnPhase,
        NetworkInviteBody, NetworkInviteResp, NetworkKickBody, NetworkKickResp,
        NetworkRenameBody, NetworkRenameResp,
        MachineSpawnBody, MachineSpawnResp, MachineActionResp, MachineUpdateBinaryBody,
        WsEvent, TunnelClientFrame, TunnelOpenRequest, TunnelServerFrame, ClientOp, Viewport,
    )),
    tags(
        (name = "meta", description = "health, version, scopes"),
        (name = "sessions", description = "per-session lenses: state, transcript, turns, changes, diff, context"),
        (name = "projects", description = "projects and discovered local dev servers"),
        (name = "control", description = "send / answer / stop"),
        (name = "federation", description = "machines, pairing, network membership"),
    ),
)]
pub struct ApiDoc;

pub(super) async fn doc_handler() -> impl IntoResponse {
    use utoipa::OpenApi;
    axum::Json(ApiDoc::openapi())
}

#[utoipa::path(get, path = "/health", tag = "meta",
    responses((status = 200, description = "daemon is up")))]
pub(super) async fn health(State(state): State<AppState>) -> impl IntoResponse {
    // signature header lets local clients distinguish a real daemon from a port squatter
    (
        StatusCode::OK,
        [
            (
                "x-team-machine-started-at",
                state.boot_started_at_ms.to_string(),
            ),
            (DAEMON_SIGNATURE_HEADER, daemon_signature()),
        ],
        "ok\n",
    )
}

#[utoipa::path(get, path = "/api/version", tag = "meta",
    responses((status = 200, body = VersionResponse)))]
pub(super) async fn version(State(state): State<AppState>) -> impl IntoResponse {
    let body = VersionResponse {
        // fixed protocol value until durable identity cutover
        name: "team-machine",
        version: env!("CARGO_PKG_VERSION"),
        pid: std::process::id(),
        uptime_ms: crate::session::now_ms().saturating_sub(state.boot_started_at_ms),
        build: crate::build_info::current(),
        repo_status: crate::build_info::runtime_repo_status(),
        compatibility: UpgradeCompatibility {
            federation_protocol_min: federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
            federation_protocol_current: federation::FEDERATION_PROTOCOL_CURRENT,
            wrapper_protocol_min: crate::session::WRAPPER_PROTOCOL_MIN_SUPPORTED,
            wrapper_protocol_current: crate::session::WRAPPER_PROTOCOL_CURRENT,
            connect_payload_min: 1,
            connect_payload_current: 2,
            peer_update_protocol_min: crate::commands::daemon::PEER_UPDATE_PROTOCOL_MIN_SUPPORTED,
            peer_update_protocol_current: crate::commands::daemon::PEER_UPDATE_PROTOCOL_CURRENT,
            peer_upgrade_state_schema: crate::commands::daemon::PEER_UPGRADE_STATE_SCHEMA,
            respawn_keeps_original: true,
            respawn_idle: true,
            respawn_cwd: true,
            respawn_cwd_stop_first: true,
            respawn_reboot_guard: true,
            respawn_target_machine: true,
        },
    };
    axum::Json(body)
}

/// applies a signed context bundle locally or routes it to a paired peer
#[utoipa::path(
    post,
    path = "/api/context/deploy",
    tag = "context",
    request_body(content = serde_json::Value),
    responses((status = 200, body = serde_json::Value), (status = 400, body = serde_json::Value), (status = 502, body = serde_json::Value), (status = 504, body = serde_json::Value))
)]
pub(super) async fn context_deploy_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(mut body): axum::Json<ContextDeployBody>,
) -> Result<axum::Json<ContextDeployResponse>, ApiError> {
    if body.machine_id != body.bundle.machine_id {
        return Err(ApiError::bad_request(
            "context deployment machine id does not match bundle",
        ));
    }
    require_actor(
        &actor,
        crate::authorization::Action::PolicyWrite,
        &crate::authorization::Resource::machine(&body.machine_id),
    )?;
    for review in &mut body.reviews {
        review.authenticated_as = Some(actor.id.clone());
    }
    if body.machine_id == state.machine_id.as_ref() {
        let applied = tokio::task::spawn_blocking(move || {
            let applied =
                crate::global_context::apply_bundle_with_review(&body.bundle, &body.reviews)?;
            let _ = crate::commands::cloud_writer::ensure_running();
            crate::sync::writer::bump_cloud_lifecycle_generation();
            Ok::<_, anyhow::Error>(applied)
        })
        .await
        .map_err(|error| ApiError::internal(format!("context deploy join: {error}")))?
        .map_err(ApiError::from)?;
        return Ok(axum::Json(ContextDeployResponse { applied }));
    }
    // treat offline peers as 504 timeouts so unreviewed deploys can lag while reviewed overwrites fail closed
    let peer = state
        .peers
        .read()
        .await
        .get(&body.machine_id)
        .cloned()
        .ok_or_else(|| ApiError {
            status: StatusCode::GATEWAY_TIMEOUT,
            message: format!("no connected peer `{}`", body.machine_id),
        })?;
    if !peer.is_online() {
        return Err(ApiError {
            status: StatusCode::GATEWAY_TIMEOUT,
            message: format!("peer {} is offline", body.machine_id),
        });
    }
    let applied = peer_context_deploy(&peer, &actor, body.bundle, body.reviews)
        .await
        .map_err(|error| ApiError {
            // 504 preserves pending retry state; 502 signals an explicit peer refusal
            status: match error {
                PeerRequestError::Unreachable(_) => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_GATEWAY,
            },
            message: error.to_string(),
        })?;
    Ok(axum::Json(ContextDeployResponse { applied }))
}

pub(super) async fn notify_inbox_profile_of_proposal(
    state: &AppState,
    proposal: &crate::global_context::ContextProposal,
) -> Result<crate::delivery::SendDelivery, ApiError> {
    let recipient = resolve_alert_recipient(state, None).await?;
    let peer_machine_id = proposal.peer_machine_id.clone();
    let peer_label = tokio::task::spawn_blocking(move || {
        crate::federation::PeerRecord::load_all()
            .unwrap_or_default()
            .into_iter()
            .find(|m| m.machine_id == peer_machine_id)
            .map(|m| m.label)
            .unwrap_or(peer_machine_id)
    })
    .await
    .unwrap_or_else(|_| proposal.peer_machine_id.clone());
    let proposer = proposal
        .proposer
        .as_ref()
        .map(crate::global_context::ProposalProposer::display_label)
        .unwrap_or_else(|| "unknown (outside session)".to_string());
    let note = proposal
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| format!(" Note: {n}."))
        .unwrap_or_default();
    let text = format!(
        "Context proposal {} arrived from {} for {} (proposer: {}).{} Review with `tm context proposals` and `tm context accept {}` or `tm context reject {}`.",
        proposal.id, peer_label, proposal.source_path, proposer, note, proposal.id, proposal.id
    );
    let now_ms = crate::session::now_ms();
    let actor = crate::authorization::Actor {
        reply_source_session: None,
        claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
        permission_profile: None,
        large_model: false,
        kind: crate::authorization::ActorKind::Service,
        id: "context-proposal".to_string(),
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
        id: &recipient.session_id,
        text: &text,
        enter: true,
        source_session: None,
        client_message_id: Some(format!("context-proposal:{}", proposal.id)),
        bypass_attached_human: false,
        priority: SendPriority::Regular,
        hold: None,
        actor,
    };
    let result = safe_send(state, req).await;
    if let Err(ref error) = result {
        tracing::debug!(
            proposal_id = %proposal.id,
            ?error,
            "context proposal arrival notice skipped"
        );
    }
    result
}

/// accepts an edit proposal locally or forwards it to the owning writer peer
#[utoipa::path(
    post,
    path = "/api/context/propose",
    tag = "context",
    request_body(content = serde_json::Value),
    responses((status = 200, body = serde_json::Value), (status = 400, body = serde_json::Value), (status = 502, body = serde_json::Value))
)]
pub(super) async fn context_propose_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<ContextProposeBody>,
) -> Result<axum::Json<ContextProposeResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::PolicyWrite,
        &crate::authorization::Resource::machine(&body.machine_id),
    )?;
    if body.machine_id == state.machine_id.as_ref() {
        let proposal = body.proposal;
        let to_store = proposal.clone();
        let id =
            tokio::task::spawn_blocking(move || crate::global_context::store_proposal(&to_store))
                .await
                .map_err(|error| ApiError::internal(format!("context propose join: {error}")))?
                .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        let _ = notify_inbox_profile_of_proposal(&state, &proposal).await;
        return Ok(axum::Json(ContextProposeResponse { id }));
    }
    let peer = state
        .peers
        .read()
        .await
        .get(&body.machine_id)
        .cloned()
        .ok_or_else(|| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: format!("no connected peer `{}`", body.machine_id),
        })?;
    if !peer.is_online() {
        return Err(ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: format!("peer {} is offline", body.machine_id),
        });
    }
    let id = peer_context_propose(&peer, &actor, body.proposal)
        .await
        .map_err(|message| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message,
        })?;
    Ok(axum::Json(ContextProposeResponse { id }))
}

#[derive(Deserialize)]
pub(super) struct ConfigCatalogQuery {
    pub(super) cwd: Option<String>,
    pub(super) machine_id: Option<String>,
    pub(super) path: Option<String>,
}

#[utoipa::path(get, path = "/api/config", tag = "meta",
    params(("cwd" = Option<String>, Query), ("machine_id" = Option<String>, Query), ("path" = Option<String>, Query)),
    responses((status = 200, body = crate::config_engine::ConfigRuntimeStatus)))]
pub(super) async fn config_status_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<ConfigCatalogQuery>,
) -> Result<axum::Json<crate::config_engine::ConfigRuntimeStatus>, ApiError> {
    let target_machine = query
        .machine_id
        .as_deref()
        .unwrap_or(state.machine_id.as_ref());
    require_config_catalog_actor(&actor, target_machine)?;
    let status = if let Some(machine_id) = remote_catalog_machine(&state, query.machine_id.clone())
    {
        let payload = route_remote_machine_request(
            &state,
            &actor,
            &machine_id,
            federation::MachineAction::ConfigStatus {
                cwd: query.cwd,
                path: query.path,
            },
        )
        .await
        .map_err(|message| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message,
        })?;
        serde_json::from_value(payload)
            .map_err(|error| ApiError::internal(format!("decode remote config status: {error}")))?
    } else {
        let cwd = config_catalog_cwd(query.cwd)?;
        tokio::task::spawn_blocking(move || {
            let _ = crate::config_engine::refresh_runtime_snapshot(&cwd);
            crate::config_engine::runtime_status(&cwd, query.path.as_deref())
        })
        .await
        .map_err(|error| ApiError::internal(format!("config status join: {error}")))?
        .map_err(ApiError::from)?
    };
    Ok(axum::Json(status))
}

#[utoipa::path(put, path = "/api/config/speech", tag = "meta",
    request_body = crate::config::SpeechConfig,
    responses((status = 200, body = crate::config::SpeechConfig)))]
pub(super) async fn speech_config_save_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(speech): axum::Json<crate::config::SpeechConfig>,
) -> Result<axum::Json<crate::config::SpeechConfig>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::PolicyWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let speech = tokio::task::spawn_blocking(move || crate::config::save_speech_config(speech))
        .await
        .map_err(|error| ApiError::internal(format!("speech config save join: {error}")))?
        .map_err(ApiError::from)?;
    Ok(axum::Json(speech))
}

fn require_automation_operator(
    state: &AppState,
    actor: &crate::authorization::Actor,
) -> Result<(), ApiError> {
    let resource = crate::authorization::Resource::machine(state.machine_id.as_ref());
    if crate::authorization::authorize(
        actor,
        crate::authorization::Action::PolicyWrite,
        &resource,
        session::now_ms(),
    )
    .allowed
    {
        return Ok(());
    }
    require_actor(
        actor,
        crate::authorization::Action::AutomationWrite,
        &resource,
    )
}

pub(super) async fn tree_enabled_save_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path((folder, name)): Path<(String, String)>,
    axum::Json(body): axum::Json<crate::tree::Setting>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    require_automation_operator(&state, &actor)?;
    if matches!(folder.as_str(), "models" | "agents")
        && let Ok(writer) = crate::global_context::credential_writer()
        && writer != state.machine_id.as_ref()
    {
        require_actor(
            &actor,
            crate::authorization::Action::PolicyWrite,
            &crate::authorization::Resource::machine(&writer),
        )?;
        // the writer publishes to git before it answers. an agent's change is already on
        // screen, so once it is queued it is saved, and it stays queued while the writer is away.
        let agent = matches!(body, crate::tree::Setting::Agent(_));
        let sent = cloud_command_with_expiry(
            &state,
            writer,
            None,
            crate::fleet::CommandKind::ModelSettingSave,
            serde_json::json!({ "name":name, "change":body }),
            None,
            agent.then(|| crate::session::now_ms() + 24 * 60 * 60 * 1_000),
        )
        .await;
        return match sent {
            Err(error)
                if agent && error.code == crate::fleet::FleetErrorCode::EnqueuedUnacknowledged =>
            {
                Ok(axum::Json(serde_json::json!({ "publish_required": false })))
            }
            sent => sent.map(axum::Json).map_err(fleet_error_to_api),
        };
    }
    let publish_required =
        tokio::task::spawn_blocking(move || crate::tree::save_setting(&folder, &name, body))
            .await
            .map_err(|error| ApiError::internal(format!("automation save join: {error}")))?
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    *state.reference_projection_next_reconcile.lock().await = Instant::now();
    Ok(axum::Json(
        serde_json::json!({ "publish_required": publish_required }),
    ))
}

pub(super) async fn local_health_refresh_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<crate::local_health::AppStatus>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let status = tokio::task::spawn_blocking(crate::local_health::refresh_status_now)
        .await
        .map_err(|error| ApiError::internal(format!("local health refresh join: {error}")))?;
    *state.reference_projection_next_reconcile.lock().await = Instant::now();
    Ok(axum::Json(status))
}

fn require_messenger_actor(
    state: &AppState,
    actor: &crate::authorization::Actor,
) -> Result<(), ApiError> {
    require_actor(
        actor,
        crate::authorization::Action::PolicyWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )
}

pub(super) async fn load_messenger_overview()
-> Result<crate::commands::messenger::MessengerOverview> {
    tokio::task::spawn_blocking(crate::commands::messenger::messenger_overview)
        .await
        .context("messenger overview task failed")?
}

/// triggers full machine-row rebuild on the next reconcile tick instead of a partial cloud put
async fn mirror_messenger_overview_to_sync(state: &AppState) {
    *state.reference_projection_next_reconcile.lock().await = Instant::now();
}

#[utoipa::path(post, path = "/api/messenger/telegram/setups", tag = "meta",
    request_body = crate::commands::messenger::TelegramSetupRequest,
    responses((status = 201, body = crate::commands::messenger::TelegramSetup)))]
pub(super) async fn messenger_telegram_setup_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<crate::commands::messenger::TelegramSetupRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_messenger_actor(&state, &actor)?;
    let setup = crate::commands::messenger::start_telegram_setup(body)
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    mirror_messenger_overview_to_sync(&state).await;
    Ok((StatusCode::CREATED, axum::Json(setup)))
}

#[utoipa::path(get, path = "/api/messenger/telegram/setups/{id}", tag = "meta",
    params(("id" = String, Path)),
    responses((status = 200, body = crate::commands::messenger::TelegramSetupPoll)))]
pub(super) async fn messenger_telegram_setup_status_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<crate::commands::messenger::TelegramSetupPoll>, ApiError> {
    require_messenger_actor(&state, &actor)?;
    let setup = crate::commands::messenger::poll_telegram_setup(&id)
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    mirror_messenger_overview_to_sync(&state).await;
    Ok(axum::Json(setup))
}

#[utoipa::path(delete, path = "/api/messenger/telegram/setups/{id}", tag = "meta",
    params(("id" = String, Path)),
    responses((status = 204)))]
pub(super) async fn messenger_telegram_setup_cancel_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_messenger_actor(&state, &actor)?;
    tokio::task::spawn_blocking(move || crate::commands::messenger::cancel_telegram_setup(&id))
        .await
        .map_err(|error| ApiError::internal(format!("messenger setup cancel join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    mirror_messenger_overview_to_sync(&state).await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/api/messenger/accounts/{id}", tag = "meta",
    params(("id" = String, Path)),
    responses((status = 204)))]
pub(super) async fn messenger_account_remove_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_messenger_actor(&state, &actor)?;
    tokio::task::spawn_blocking(move || crate::commands::messenger::remove_account(&id))
        .await
        .map_err(|error| ApiError::internal(format!("messenger account remove join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    mirror_messenger_overview_to_sync(&state).await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/messenger/accounts/{id}/binding", tag = "meta",
    params(("id" = String, Path)),
    responses(
        (status = 200, body = crate::commands::messenger_ingress::SessionBindingResponse),
        (status = 404, description = "Target agent has no live session or is stopped")
    ))]
pub(super) async fn messenger_account_binding_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<crate::commands::messenger_ingress::SessionBindingResponse>, ApiError> {
    let machine_id = state.machine_id.clone();
    let target_session_id = tokio::task::spawn_blocking(move || {
        crate::commands::messenger_ingress::resolve_account_binding(&id, &machine_id)
    })
    .await
    .map_err(|error| ApiError::internal(format!("resolve account binding join: {error}")))?
    .map_err(|error| ApiError::not_found(format!("{error:#}")))?;

    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &target_session_id).await,
    )?;

    Ok(axum::Json(
        crate::commands::messenger_ingress::SessionBindingResponse {
            id: target_session_id,
        },
    ))
}

fn require_messenger_bridge(
    state: &AppState,
    actor: &crate::authorization::Actor,
) -> Result<(), ApiError> {
    if actor.kind != crate::authorization::ActorKind::Service
        || actor.id
            != crate::commands::messenger_ingress::messenger_bridge_subject(&state.machine_id)
    {
        return Err(ApiError::forbidden(
            "messenger ingress requires the registered service actor",
        ));
    }
    Ok(())
}

#[utoipa::path(get, path = "/api/messenger/accounts/{id}/routes", tag = "meta",
    params(("id" = String, Path)),
    responses((status = 200, body = crate::commands::messenger_ingress::ChannelTargets)))]
pub(super) async fn messenger_account_routes_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<crate::commands::messenger_ingress::ChannelTargets>, ApiError> {
    require_messenger_bridge(&state, &actor)?;
    let machine_id = state.machine_id.clone();
    tokio::task::spawn_blocking(move || {
        crate::commands::messenger_ingress::channel_targets(&id, &machine_id)
    })
    .await
    .map_err(|error| ApiError::internal(format!("channel routes join: {error}")))?
    .map(axum::Json)
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))
}

#[utoipa::path(post, path = "/api/messenger/accounts/{id}/routes", tag = "meta",
    params(("id" = String, Path)),
    request_body = crate::commands::messenger_ingress::ChooseRouteRequest,
    responses((status = 200, body = crate::commands::messenger_ingress::ChosenRoute)))]
pub(super) async fn messenger_account_choose_route_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::messenger_ingress::ChooseRouteRequest>,
) -> Result<axum::Json<crate::commands::messenger_ingress::ChosenRoute>, ApiError> {
    require_messenger_bridge(&state, &actor)?;
    tokio::task::spawn_blocking(move || {
        crate::commands::messenger_ingress::choose_route(&id, &body)
    })
    .await
    .map_err(|error| ApiError::internal(format!("choose route join: {error}")))?
    .map(axum::Json)
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))
}

#[utoipa::path(post, path = "/api/messenger/accounts/{id}/inbound", tag = "meta",
    params(("id" = String, Path)),
    request_body = crate::commands::messenger_ingress::InboundRequest,
    responses(
        (status = 200, body = crate::commands::messenger_ingress::InboundDeliveryResponse)
    ))]
pub(super) async fn messenger_account_inbound_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::messenger_ingress::InboundRequest>,
) -> Result<axum::Json<crate::commands::messenger_ingress::InboundDeliveryResponse>, ApiError> {
    require_messenger_bridge(&state, &actor)?;
    let machine_id = state.machine_id.clone();
    let route = body.route.clone();
    let account_id = id.clone();
    let (target_session_id, on_demand, platform, stamped_text, client_message_id, private) =
        tokio::task::spawn_blocking(move || {
            crate::commands::messenger_ingress::prepare_inbound(&account_id, &machine_id, &route)
        })
        .await
        .map_err(|error| ApiError::internal(format!("prepare inbound join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;

    let message_id = client_message_id.clone();
    let choice =
        tokio::task::spawn_blocking(move || crate::commands::messenger_route::chosen(&message_id))
            .await
            .map_err(|error| ApiError::internal(format!("messenger choice join: {error}")))?;
    if let Some(choice) = choice {
        return deliver_chosen(&state, &id, body.route, actor, choice, &platform)
            .await
            .map(axum::Json);
    }

    let Some(target_session_id) = target_session_id else {
        let starting = on_demand.is_some();
        if let Some(agent) = on_demand {
            state.agent_demand.lock().await.insert(agent);
            *state.agent_lifecycle_next_reconcile.lock().await = Instant::now();
        }
        return Ok(axum::Json(
            crate::commands::messenger_ingress::InboundDeliveryResponse {
                delivery: crate::delivery::SendDelivery::Offline {
                    reason: "target agent has no live session".to_string(),
                },
                session_id: None,
                starting,
                receipt: None,
            },
        ));
    };

    require_actor(
        &actor,
        crate::authorization::Action::SessionSend,
        &session_authorization_resource(&state, &target_session_id).await,
    )?;

    if private && let Some(command) = body.route.inbound_text.trim().strip_prefix("answer ") {
        let session_id = target_session_id.clone();
        let command = command.to_string();
        let answered = tokio::task::spawn_blocking(move || -> Result<_> {
            let (item_id, text) = command
                .split_once(char::is_whitespace)
                .context("Use answer followed by the question ID and your reply")?;
            let item = crate::inbox::load(item_id)?;
            if item.session_id.as_deref() != Some(session_id.as_str())
                || item.kind != crate::inbox::InboxKind::Question
                || item
                    .payload
                    .as_ref()
                    .is_some_and(|p| p.secret_request.is_some())
            {
                anyhow::bail!("Question unavailable for this session");
            }
            let text = text.trim();
            let option_index = if item.payload.as_ref().is_some_and(|p| !p.options.is_empty()) {
                text.parse::<usize>()
                    .ok()
                    .map(|number| number.checked_sub(1).context("Option numbers start at 1"))
                    .transpose()?
            } else {
                None
            };
            apply_inbox_answer(&crate::sync::mutation::InboxAnswer {
                id: item_id.to_string(),
                text: option_index.is_none().then(|| text.to_string()),
                option_index,
                answer_data: None,
            })
        })
        .await
        .map_err(|error| ApiError::internal(format!("messenger answer: {error}")))?;
        let receipt = match answered {
            Ok(item) if item.withdrawn.is_none() => {
                forward_inbox_answer(&state, &item).await;
                "Answer sent to the agent.".to_string()
            }
            Ok(_) => "The agent withdrew this question.".to_string(),
            Err(_) => "This question could not be answered. Open it in Team Machine.".to_string(),
        };
        return Ok(axum::Json(
            crate::commands::messenger_ingress::InboundDeliveryResponse {
                delivery: crate::delivery::SendDelivery::Delivered,
                session_id: Some(target_session_id),
                starting: false,
                receipt: Some(receipt),
            },
        ));
    }

    let source_session = format!("messenger:{platform}:{id}");
    let delivery = safe_send(
        &state,
        SafeSendRequest {
            id: &target_session_id,
            text: &stamped_text,
            enter: true,
            source_session: Some(source_session),
            client_message_id: Some(client_message_id),
            bypass_attached_human: false,
            priority: SendPriority::Regular,
            hold: None,
            actor,
        },
    )
    .await?;

    Ok(axum::Json(
        crate::commands::messenger_ingress::InboundDeliveryResponse {
            delivery,
            session_id: Some(target_session_id),
            starting: false,
            receipt: None,
        },
    ))
}

/// how long a message waits for the agent it was meant for to start
const CHOSEN_START_MS: u64 = 5 * 60 * 1000;

/// delivers to whoever the channel's `route` function chose, on any machine, and to the channel's
/// own session when that one is not running.
async fn deliver_chosen(
    state: &AppState,
    account: &str,
    route: crate::commands::messenger_ingress::MessengerRoute,
    actor: crate::authorization::Actor,
    choice: crate::commands::messenger_route::Choice,
    platform: &str,
) -> Result<crate::commands::messenger_ingress::InboundDeliveryResponse, ApiError> {
    use crate::commands::{messenger_ingress as ingress, messenger_route};
    use crate::delivery::SendDelivery;

    let Some(first) = choice.session.clone() else {
        return Err(ApiError::bad_request("nobody was chosen for this message"));
    };
    let (name, machine) = (account.to_string(), state.machine_id.to_string());
    let usual = tokio::task::spawn_blocking(move || ingress::channel_targets(&name, &machine))
        .await
        .map_err(|error| ApiError::internal(format!("channel routes join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?
        .targets
        .into_iter()
        .next()
        .map(|target| target.session);
    let mut targets = vec![(first.clone(), choice.note.clone())];
    if let Some(usual) = usual.filter(|usual| *usual != first) {
        targets.push((usual, Some(format!("`{first}` is not running"))));
    }
    let waited = crate::session::now_ms().saturating_sub(choice.at_ms) >= CHOSEN_START_MS;
    let last = targets.len() - 1;
    let mut offline = "nobody chosen for this message is running".to_string();
    for (index, (reference, note)) in targets.into_iter().enumerate() {
        match send_to_chosen(
            state,
            account,
            &route,
            &actor,
            platform,
            (&reference, note.as_deref()),
            choice.note.is_none(),
        )
        .await
        {
            Ok((_, SendDelivery::Offline { reason })) => offline = reason,
            Ok((session_id, delivery)) => {
                let (message_id, to) = (route.client_message_id.clone(), session_id.clone());
                tokio::task::spawn_blocking(move || {
                    messenger_route::delivered(&message_id, &reference, &to)
                })
                .await
                .map_err(|error| ApiError::internal(format!("messenger choice join: {error}")))?
                .map_err(|error| ApiError::internal(format!("{error:#}")))?;
                return Ok(ingress::InboundDeliveryResponse {
                    delivery,
                    session_id: Some(session_id),
                    starting: false,
                    receipt: None,
                });
            }
            // it may have arrived: the same target is tried again until it has waited long enough
            Err(error) if error.status.is_server_error() && !waited => return Err(error),
            Err(error) => offline = error.message,
        }
        if platform == "slack"
            && (index == last || !waited)
            && start_on_demand(state, &reference).await?
        {
            return Ok(ingress::InboundDeliveryResponse {
                delivery: SendDelivery::Offline { reason: offline },
                session_id: None,
                starting: true,
                receipt: None,
            });
        }
    }
    Ok(ingress::InboundDeliveryResponse {
        delivery: SendDelivery::Offline { reason: offline },
        session_id: None,
        starting: false,
        receipt: None,
    })
}

/// a configured agent that nobody paused is started by the next reconcile
async fn start_on_demand(state: &AppState, reference: &str) -> Result<bool, ApiError> {
    let Some(name) = reference.strip_prefix("global:").map(str::to_string) else {
        return Ok(false);
    };
    let (agent, machine) = (reference.to_string(), state.machine_id.to_string());
    let may_start = tokio::task::spawn_blocking(move || -> Result<bool> {
        Ok(
            crate::tree::global().is_ok_and(|tree| tree.agents.contains_key(&name))
                && crate::agent_desired_state::get(&agent, &machine)?
                    != crate::agent_desired_state::DesiredRuntimeState::Stopped,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("agent state join: {error}")))?
    .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    if may_start {
        state
            .agent_demand
            .lock()
            .await
            .insert(reference.to_string());
        *state.agent_lifecycle_next_reconcile.lock().await = Instant::now();
    }
    Ok(may_start)
}

async fn send_to_chosen(
    state: &AppState,
    account: &str,
    route: &crate::commands::messenger_ingress::MessengerRoute,
    actor: &crate::authorization::Actor,
    platform: &str,
    (reference, note): (&str, Option<&str>),
    may_fetch_files: bool,
) -> Result<(String, crate::delivery::SendDelivery), ApiError> {
    use crate::commands::{messenger_ingress as ingress, messenger_route};
    use crate::delivery::SendDelivery;

    let session_id = resolve_operational_ref(state, reference).await?;
    let remote = is_remote_session(state, &session_id).await;
    if !remote && !live_local_session_exists(&session_id).await {
        let reason = format!("`{reference}` is not running");
        return Ok((session_id, SendDelivery::Offline { reason }));
    }
    // replies on telegram are read from the session itself, which only its own machine can do
    if remote && platform != "slack" {
        let reason = format!("`{reference}` runs on another machine, which only Slack can reach");
        return Ok((session_id, SendDelivery::Offline { reason }));
    }
    let mut actor = actor.clone();
    let mut source = format!("messenger:{platform}:{account}");
    if remote {
        // another machine knows this one's services by their registered name, not its bridge
        source = format!("service:messenger@{}", state.machine_id);
        actor.id = source.clone();
        actor.machine_id = Some(state.machine_id.to_string());
    }

    let mut text = ingress::format_inbound_prompt(
        route,
        platform,
        &messenger_route::instructions(route, note),
    );
    if platform != "slack"
        && let Some(note) = note
    {
        text = format!("This came to you because {note}.\n\n{text}");
    }
    let deadline = tokio::time::Instant::now() + ingress::SLACK_FILES_TIMEOUT;
    for file in &route.files {
        let staged = tokio::time::timeout_at(deadline, async {
            // the function may be keeping this file from everyone, so without its answer none is read
            if !may_fetch_files {
                anyhow::bail!("nobody was chosen to receive it");
            }
            let response = ingress::open_slack_file(account, file).await?;
            let total = response
                .content_length()
                .context("Slack did not give its size")?;
            let body = response.bytes_stream();
            stage_attachment_stream(state, &actor, &session_id, &file.name, total, body).await
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("it took too long to copy")));
        // the sender chose the name: quoted, it stays on its own line
        text.push_str(&match staged {
            Ok(staged) => format!("\n\nAttached file {:?}: {}", file.name, staged.path),
            Err(error) => {
                format!(
                    "\n\nAttached file {:?} did not arrive: {error:#}",
                    file.name
                )
            }
        });
    }

    let delivery = safe_send(
        state,
        SafeSendRequest {
            id: &session_id,
            text: &text,
            enter: true,
            source_session: Some(source),
            client_message_id: Some(route.client_message_id.clone()),
            bypass_attached_human: false,
            priority: SendPriority::Regular,
            hold: None,
            actor,
        },
    )
    .await?;
    Ok((session_id, delivery))
}

/// whether the channel's `route` function chose this session for the thread it is posting in
async fn chosen_for_thread(
    state: &AppState,
    account: &str,
    actor: &crate::authorization::Actor,
    body: &crate::commands::messenger_ingress::MessengerPostRequest,
) -> bool {
    let (Some(channel), Some(thread)) = (body.channel.clone(), body.thread.clone()) else {
        return false;
    };
    if actor.kind != crate::authorization::ActorKind::AgentSession {
        return false;
    }
    let account = account.to_string();
    let choices = tokio::task::spawn_blocking(move || {
        crate::commands::messenger_route::thread_choices(&account, &channel, &thread)
    })
    .await
    .unwrap_or_default();
    if choices
        .iter()
        .any(|choice| choice.session_id.as_deref() == Some(actor.id.as_str()))
    {
        return true;
    }
    // its successor, after a handoff
    let mut sessions: Vec<String> = choices.into_iter().filter_map(|c| c.session).collect();
    sessions.sort();
    sessions.dedup();
    for session in sessions {
        if resolve_operational_ref(state, &session)
            .await
            .is_ok_and(|id| id == actor.id)
        {
            return true;
        }
    }
    false
}

async fn messenger_private_target(
    state: &AppState,
    actor: &crate::authorization::Actor,
    id: String,
) -> Result<String, ApiError> {
    if actor.kind != crate::authorization::ActorKind::Service
        || actor.id
            != crate::commands::messenger_ingress::messenger_bridge_subject(&state.machine_id)
    {
        return Err(ApiError::forbidden(
            "private messenger inbox requires the registered bridge",
        ));
    }
    let machine_id = state.machine_id.clone();
    let session = tokio::task::spawn_blocking(move || {
        let account = crate::commands::messenger_ingress::private_account(&id)?;
        crate::commands::messenger_ingress::resolve_binding_reference(
            account.session(),
            &machine_id,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("private messenger binding: {error}")))?
    .map_err(|error| ApiError::not_found(format!("{error:#}")))?;
    require_actor(
        actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(state, &session).await,
    )?;
    Ok(session)
}

#[derive(Deserialize)]
pub(super) struct MessengerInboxQuery {
    pub(super) since_ms: u64,
}

pub(super) async fn messenger_private_inbox_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<MessengerInboxQuery>,
) -> Result<axum::Json<Vec<crate::commands::messenger_ingress::PrivateInboxItem>>, ApiError> {
    let session = messenger_private_target(&state, &actor, id).await?;
    tokio::task::spawn_blocking(move || {
        crate::commands::messenger_ingress::list_private_inbox(&session, query.since_ms)
    })
    .await
    .map(axum::Json)
    .map_err(|error| ApiError::internal(format!("private messenger inbox: {error}")))
}

pub(super) async fn messenger_private_file_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path((id, item)): Path<(String, String)>,
) -> Result<axum::response::Response, ApiError> {
    let session = messenger_private_target(&state, &actor, id).await?;
    let file = tokio::task::spawn_blocking(move || {
        crate::commands::messenger_ingress::read_private_inbox_file(&session, &item)
    })
    .await
    .map_err(|error| ApiError::internal(format!("private messenger file: {error}")))?
    .map_err(|error| ApiError::not_found(format!("{error:#}")))?;
    Ok(([(header::CONTENT_TYPE, file.mime_type)], file.bytes).into_response())
}

pub(super) fn post_digest(
    body: &crate::commands::messenger_ingress::MessengerPostRequest,
) -> Result<String, ApiError> {
    serde_json::to_vec(body)
        .map(|bytes| federation::sha256_hex(&bytes))
        .map_err(ApiError::from_serde)
}

#[derive(Deserialize)]
pub(super) struct MessengerScheduleRun {
    id: String,
}

pub(super) async fn messenger_schedule_run_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(request): axum::Json<MessengerScheduleRun>,
) -> Result<axum::Json<String>, ApiError> {
    let machine = state.machine_id.to_string();
    if actor.machine_id.as_deref() != Some(&machine) {
        return Err(ApiError::forbidden("schedule runs require a local actor"));
    }
    require_automation_operator(&state, &actor)?;
    let label = state.machine.label().to_owned();
    tokio::task::spawn_blocking(move || {
        crate::scheduled_commands::run_messenger_schedule(&request.id, &machine, &label)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map(axum::Json)
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))
}

#[utoipa::path(post, path = "/api/messenger/accounts/{id}/post", tag = "meta",
    params(("id" = String, Path)),
    request_body = crate::commands::messenger_ingress::MessengerPostRequest,
    responses(
        (status = 200, body = crate::commands::messenger_ingress::MessengerPostResponse)
    ))]
pub(super) async fn messenger_account_post_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::messenger_ingress::MessengerPostRequest>,
) -> Result<axum::Json<crate::commands::messenger_ingress::MessengerPostResponse>, ApiError> {
    use crate::authorization::{Action, ActorKind};
    use crate::cloud_launch_authority::{CloudLaunchAuthority, LaunchOperation};
    if let Some(token) = actor_header(&headers, crate::scheduled_commands::MESSENGER_GRANT_HEADER)?
    {
        let machine = state.machine_id.to_string();
        if actor.kind != ActorKind::Service
            || actor.id != format!("daemon-client@{machine}")
            || actor.machine_id.as_deref() != Some(&machine)
        {
            return Err(ApiError::forbidden(
                "schedule messenger grants require a local daemon client",
            ));
        }
        let grant = crate::scheduled_commands::messenger_grant(token)
            .ok_or_else(|| ApiError::forbidden("no active schedule messenger grant"))?;
        let schedule_actor = crate::authorization::Actor::unprivileged(
            ActorKind::Service,
            format!("schedule:{}@{machine}", grant.schedule),
            session::now_ms(),
        );
        let (post, id, body) = tokio::task::spawn_blocking(move || {
            crate::commands::messenger_ingress::prepare_scheduled_post(&id, &machine, &grant, &body)
                .map(|post| (post, id, body))
        })
        .await
        .map_err(|error| ApiError::internal(format!("prepare scheduled post: {error}")))?
        .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
        return crate::commands::messenger_ingress::execute_slack_post(
            &schedule_actor,
            &id,
            &body,
            &post,
        )
        .await
        .map(axum::Json)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")));
    }
    let operation = LaunchOperation::MessengerPost;
    let origin = actor_header(&headers, "x-team-machine-messenger-origin")?;
    let fleet_channel = state.participant
        && body.route.is_none()
        && !crate::commands::messenger::load_config()
            .map_err(|error| ApiError::bad_request(error.to_string()))?
            .is_some_and(|config| config.accounts.iter().any(|account| account.id() == id));
    let host = if origin.is_some() || fleet_channel {
        crate::cloud_fleet::network_host_machine_id()
            .map_err(|error| ApiError::internal(error.to_string()))?
            .ok_or_else(|| ApiError::bad_request("no verified messenger network host"))?
    } else {
        state.machine_id.to_string()
    };
    let actor = if let Some(proof) = origin {
        require_cloud_sidecar(&headers)?;
        let source = actor_header(&headers, "x-team-machine-cloud-device")?;
        if host != state.machine_id.as_ref()
            || actor.kind != ActorKind::Service
            || source != Some(actor.id.as_str())
            || actor.id == host
            || body.route.is_some()
        {
            return Err(ApiError::forbidden("invalid messenger post carrier"));
        }
        let digest = post_digest(&body)?;
        CloudLaunchAuthority::decode(proof)
            .and_then(|proof| {
                proof.verify_body(
                    &state.machine,
                    &actor.id,
                    &id,
                    operation,
                    &digest,
                    session::now_ms(),
                )
            })
            .map_err(|_| ApiError::unauthorized("invalid messenger post origin"))?
    } else if host != state.machine_id.as_ref() {
        if actor.kind != ActorKind::AgentSession
            || actor.machine_id.as_deref() != Some(state.machine_id.as_ref())
        {
            return Err(ApiError::forbidden(
                "fleet posts require a verified local session",
            ));
        }
        let machine = state.machine.clone();
        let target = host.clone();
        let account = id.clone();
        let digest = post_digest(&body)?;
        let proof = tokio::task::spawn_blocking(move || {
            let now = session::now_ms();
            let mut actor =
                crate::authorization::current_owned_session_actor(&actor.id, machine.id(), now)?;
            actor
                .grants
                .retain(|grant| grant.action == Action::SessionSend.as_str());
            crate::authorization::enforce(
                &actor,
                Action::SessionSend,
                &crate::authorization::Resource::session(&actor.id),
                now,
            )
            .map_err(|decision| anyhow::anyhow!(decision.reason))?;
            CloudLaunchAuthority::mint_body(
                &machine, &target, &account, operation, &actor, digest, now,
            )
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError::forbidden(format!("messenger post authority: {error:#}")))?;
        let result = cloud_command(
            &state,
            host,
            None,
            crate::fleet::CommandKind::MessengerPost,
            serde_json::json!({"account": id, "body": body, "origin": proof}),
            None,
        )
        .await
        .map_err(fleet_error_to_api)?;
        return serde_json::from_value(result)
            .map(axum::Json)
            .map_err(ApiError::from_serde);
    } else {
        actor
    };
    let chosen = chosen_for_thread(&state, &id, &actor, &body).await;
    let (post, actor, id, body) = tokio::task::spawn_blocking(move || {
        if chosen {
            crate::commands::messenger_ingress::prepare_chosen_post(&id, &actor, &body)
        } else {
            crate::commands::messenger_ingress::prepare_post(&id, &host, &actor, &body)
        }
        .map(|post| (post, actor, id, body))
    })
    .await
    .map_err(|error| ApiError::internal(format!("prepare post join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;

    let session = post
        .session_id()
        .ok_or_else(|| ApiError::internal("missing messenger post binding"))?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionSend,
        &session_authorization_resource(&state, session).await,
    )?;

    let response =
        crate::commands::messenger_ingress::execute_slack_post(&actor, &id, &body, &post)
            .await
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;

    Ok(axum::Json(response))
}

#[utoipa::path(post, path = "/api/messenger/accounts/{id}/react", tag = "meta",
    params(("id" = String, Path)),
    request_body = crate::commands::messenger_ingress::MessengerReactRequest,
    responses(
        (status = 200, body = crate::commands::messenger_ingress::MessengerPostResponse)
    ))]
pub(super) async fn messenger_account_react_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::messenger_ingress::MessengerReactRequest>,
) -> Result<axum::Json<crate::commands::messenger_ingress::MessengerPostResponse>, ApiError> {
    let machine_id = state.machine_id.clone();
    let account_id = id.clone();
    let actor_clone = actor.clone();
    let body_clone = body.clone();
    let (target_session_id, bot_token, channel, message_ts, emoji) =
        tokio::task::spawn_blocking(move || {
            crate::commands::messenger_ingress::prepare_react(
                &account_id,
                &machine_id,
                &actor_clone,
                &body_clone,
            )
        })
        .await
        .map_err(|error| ApiError::internal(format!("prepare react join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;

    require_actor(
        &actor,
        crate::authorization::Action::SessionSend,
        &session_authorization_resource(&state, &target_session_id).await,
    )?;

    let response = crate::commands::messenger_ingress::execute_slack_react(
        &actor,
        &id,
        &body.route,
        &bot_token,
        &channel,
        &message_ts,
        &emoji,
    )
    .await
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;

    Ok(axum::Json(response))
}

#[utoipa::path(get, path = "/api/runners", tag = "meta",
    params(("cwd" = Option<String>, Query), ("machine_id" = Option<String>, Query)),
    responses((status = 200, body = crate::config_engine::PublicRunnerCatalog)))]
pub(super) async fn runners_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<ConfigCatalogQuery>,
) -> Result<axum::Json<crate::config_engine::PublicRunnerCatalog>, ApiError> {
    let target_machine = query
        .machine_id
        .as_deref()
        .unwrap_or(state.machine_id.as_ref());
    require_config_catalog_actor(&actor, target_machine)?;
    let catalog = if let Some(machine_id) = remote_catalog_machine(&state, query.machine_id.clone())
    {
        let payload = route_remote_machine_request(
            &state,
            &actor,
            &machine_id,
            federation::MachineAction::Runners { cwd: query.cwd },
        )
        .await
        .map_err(|message| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message,
        })?;
        serde_json::from_value(payload)
            .map_err(|error| ApiError::internal(format!("decode remote runners: {error}")))?
    } else {
        let cwd = config_catalog_cwd(query.cwd)?;
        tokio::task::spawn_blocking(move || {
            crate::config_engine::runtime_snapshot(&cwd)
                .map(|snapshot| snapshot.public_runner_catalog())
        })
        .await
        .map_err(|error| ApiError::internal(format!("runner catalog join: {error}")))?
        .map_err(ApiError::from)?
    };
    Ok(axum::Json(catalog))
}

/// effective canonical agents for a repo context; project definitions override same-named globals
#[utoipa::path(get, path = "/api/agents", tag = "meta",
    params(("cwd" = Option<String>, Query), ("machine_id" = Option<String>, Query)),
    responses((status = 200, body = crate::agents::AgentCatalog)))]
pub(super) async fn agents_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<ConfigCatalogQuery>,
) -> Result<axum::Json<crate::agents::AgentCatalog>, ApiError> {
    let target_machine = query
        .machine_id
        .as_deref()
        .unwrap_or(state.machine_id.as_ref());
    require_config_catalog_actor(&actor, target_machine)?;
    let agents = if let Some(machine_id) = remote_catalog_machine(&state, query.machine_id.clone())
    {
        let payload = route_remote_machine_request(
            &state,
            &actor,
            &machine_id,
            federation::MachineAction::Agents { cwd: query.cwd },
        )
        .await
        .map_err(|message| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message,
        })?;
        serde_json::from_value(payload)
            .map_err(|error| ApiError::internal(format!("decode remote agents: {error}")))?
    } else {
        let cwd = config_catalog_cwd(query.cwd)?;
        tokio::task::spawn_blocking(move || crate::agents::catalog(&cwd))
            .await
            .map_err(|error| ApiError::internal(format!("agent catalog join: {error}")))?
            .map_err(ApiError::from)?
    };
    Ok(axum::Json(agents))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkflowRunBody {
    pub(super) workflow_id: String,
    definition_revision: String,
    composer_text: Option<String>,
    #[serde(default)]
    pub(super) args: std::collections::BTreeMap<String, String>,
}

async fn route_remote_workflow_request(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
    data_kind: DataRequestKind,
    cloud_kind: crate::fleet::CommandKind,
    params: Json,
) -> Result<Json, ApiError> {
    match select_remote_transport(
        peer_for_session(state, session_id).await.is_ok(),
        crate::commands::cloud_writer::command_transport_available(),
    ) {
        RemoteTransport::Federation => {
            route_remote_data_request(state, actor, session_id, data_kind, params)
                .await
                .map_err(|err| {
                    err.api(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "remote workflow request failed",
                    )
                })
        }
        RemoteTransport::Cloud => {
            cloud_session_command(state, session_id, cloud_kind, params, None)
                .await
                .map_err(fleet_error_to_api)
        }
    }
}

#[utoipa::path(post, path = "/api/sessions/{id}/workflow-runs", tag = "sessions",
    params(("id" = String, Path, description = "source session id")),
    request_body = WorkflowRunBody,
    responses((status = 202, body = crate::commands::workflow::WorkflowRunRecord)))]
pub(super) async fn workflow_start_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<WorkflowRunBody>,
) -> Result<impl IntoResponse, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    let resource = session_authorization_resource(&state, &id).await;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &resource,
    )?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &resource,
    )?;
    let request = crate::commands::workflow::WorkflowRunStartRequest {
        workflow_id: body.workflow_id,
        definition_revision: body.definition_revision,
        source_session_id: id.clone(),
        composer_text: body.composer_text,
        args: body.args,
    };
    let record = if is_remote_session(&state, &id).await {
        serde_json::from_value(
            route_remote_workflow_request(
                &state,
                &actor,
                &id,
                DataRequestKind::WorkflowStart,
                crate::fleet::CommandKind::WorkflowStart,
                serde_json::to_value(request).map_err(ApiError::from_serde)?,
            )
            .await?,
        )
        .map_err(ApiError::from_serde)?
    } else {
        tokio::task::spawn_blocking(move || {
            crate::commands::workflow::start_configured_workflow(request)
        })
        .await
        .map_err(|error| ApiError::internal(format!("workflow start join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("workflow start failed: {error:#}")))?
    };
    Ok((StatusCode::ACCEPTED, axum::Json(record)))
}

#[utoipa::path(get, path = "/api/sessions/{id}/workflow-runs/{run_id}", tag = "sessions",
    params(
        ("id" = String, Path, description = "source session id"),
        ("run_id" = String, Path, description = "workflow run id")
    ),
    responses((status = 200, body = crate::commands::workflow::WorkflowRunRecord)))]
pub(super) async fn workflow_run_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path((id, run_id)): Path<(String, String)>,
) -> Result<axum::Json<crate::commands::workflow::WorkflowRunRecord>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    let record = if is_remote_session(&state, &id).await {
        serde_json::from_value(
            route_remote_workflow_request(
                &state,
                &actor,
                &id,
                DataRequestKind::WorkflowStatus,
                crate::fleet::CommandKind::WorkflowStatus,
                serde_json::json!({ "run_id": run_id }),
            )
            .await?,
        )
        .map_err(ApiError::from_serde)?
    } else {
        tokio::task::spawn_blocking(move || {
            crate::commands::workflow::load_workflow_run(&id, &run_id)
        })
        .await
        .map_err(|error| ApiError::internal(format!("workflow run join: {error}")))?
        .map_err(|error| ApiError::not_found(format!("workflow run not found: {error:#}")))?
    };
    Ok(axum::Json(record))
}

pub(super) fn config_catalog_cwd(cwd: Option<String>) -> Result<std::path::PathBuf, ApiError> {
    cwd.filter(|cwd| !cwd.trim().is_empty())
        .map(std::path::PathBuf::from)
        .map_or_else(|| crate::paths::state_dir().map_err(ApiError::from), Ok)
}

fn remote_catalog_machine(state: &AppState, machine_id: Option<String>) -> Option<String> {
    machine_id
        .filter(|machine_id| !machine_id.trim().is_empty())
        .filter(|machine_id| machine_id != state.machine_id.as_ref())
}

/// suppression window for identical alerts
const ALERT_DEDUPE_WINDOW: Duration = Duration::from_secs(30 * 60);

pub(super) struct AlertRepeat {
    window_started: Instant,
    pub(super) suppressed: u64,
}

pub(super) enum AlertDecision {
    Deliver {
        suppressed_since: u64,
    },
    Suppress,
    /// inbox row and escalation stand, but sound and notifications are suppressed
    Muted,
}

/// records alert into inbox (updating `repeat_count`) before deciding whether to notify
pub(super) async fn record_then_decide(
    state: &AppState,
    request: &crate::commands::alert::AlertRequest,
) -> (Option<crate::inbox::InboxItem>, AlertDecision) {
    let posted = post_alert_to_inbox(request);
    let decision = match &posted {
        // durable inbox row carries repeat suppression across daemon restarts
        Some(item) if item.repeat_count > 0 => AlertDecision::Suppress,
        Some(item) if item.muted => AlertDecision::Muted,
        _ => alert_decision(state, request).await,
    };
    (posted, decision)
}

/// shared dedupe gate for local HTTP and federated coordinator alert paths
async fn alert_decision(
    state: &AppState,
    request: &crate::commands::alert::AlertRequest,
) -> AlertDecision {
    let digest = request.content_digest();
    let now = Instant::now();
    let mut recent = state.recent_alerts.lock().await;
    match recent.get_mut(&digest) {
        Some(entry) if now.duration_since(entry.window_started) < ALERT_DEDUPE_WINDOW => {
            entry.suppressed += 1;
            AlertDecision::Suppress
        }
        // re-announce once the dedupe window expires
        Some(entry) => {
            let suppressed_since = entry.suppressed;
            entry.window_started = now;
            entry.suppressed = 0;
            AlertDecision::Deliver { suppressed_since }
        }
        None => {
            // drop expired entries so alerts with embedded timestamps cannot leak memory
            recent.retain(|_, entry| {
                now.duration_since(entry.window_started) < ALERT_DEDUPE_WINDOW * 2
            });
            recent.insert(
                digest,
                AlertRepeat {
                    window_started: now,
                    suppressed: 0,
                },
            );
            AlertDecision::Deliver {
                suppressed_since: 0,
            }
        }
    }
}

/// appends suppressed count after digest computation so dedupe keys stay stable
pub(super) fn annotate_suppressed(
    request: &crate::commands::alert::AlertRequest,
    suppressed_since: u64,
) -> crate::commands::alert::AlertRequest {
    if suppressed_since == 0 {
        return request.clone();
    }
    let mut annotated = request.clone();
    annotated.message = format!(
        "{}\n(+{suppressed_since} identical alert{} suppressed in the last {} minutes)",
        request.message,
        if suppressed_since == 1 { "" } else { "s" },
        ALERT_DEDUPE_WINDOW.as_secs() / 60,
    );
    annotated
}

pub(super) async fn permissions_status_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<crate::commands::permissions::PermissionStatus>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let status = tokio::task::spawn_blocking(crate::commands::permissions::status)
        .await
        .map_err(|error| ApiError::internal(format!("read macOS permissions: {error}")))?;
    Ok(axum::Json(status))
}

pub(super) async fn permissions_grant_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    axum::Json(request): axum::Json<crate::commands::permissions::GrantRequest>,
) -> Result<axum::Json<crate::commands::permissions::PermissionStatus>, ApiError> {
    if !peer.ip().is_loopback() || actor.kind != crate::authorization::ActorKind::Service {
        return Err(ApiError::forbidden(
            "privacy grants require the local machine's CLI",
        ));
    }
    if request.confirm != crate::commands::permissions::GRANT_CONFIRMATION {
        return Err(ApiError::bad_request(
            "explicit grant confirmation is required",
        ));
    }
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let status = tokio::task::spawn_blocking(crate::commands::permissions::request_grants)
        .await
        .map_err(|error| ApiError::internal(format!("request macOS permissions: {error}")))?
        .map_err(|error| ApiError::internal(format!("request macOS permissions: {error:#}")))?;
    Ok(axum::Json(status))
}

pub(super) async fn plugin_rows_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<crate::sync::writer::PluginRow>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    state
        .sync_writer
        .plugin_rows()
        .await
        .map(axum::Json)
        .map_err(ApiError::from)
}

pub(super) async fn plugin_publish_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(request): axum::Json<crate::commands::plugin::Publication>,
) -> Result<axum::Json<()>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::AutomationWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let publication =
        tokio::task::spawn_blocking(move || crate::commands::plugin::validate(request))
            .await
            .map_err(|error| ApiError::internal(error.to_string()))?
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if !state
        .sync_writer
        .publish_plugin(
            &state.machine_id,
            &publication.scope,
            &publication.plugin,
            publication.key.as_deref(),
            publication.result,
        )
        .await
    {
        return Err(ApiError::internal("plugin publish failed"));
    }
    Ok(axum::Json(()))
}

pub(super) async fn plugin_action_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(request): axum::Json<crate::commands::plugin::ActionRequest>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::AutomationWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    tokio::task::spawn_blocking(move || crate::commands::plugin::start_action(request))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(axum::Json(serde_json::json!({})))
}

pub(super) async fn alert_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(mut request): axum::Json<crate::commands::alert::AlertRequest>,
) -> Result<axum::Json<crate::commands::alert::AlertResponse>, ApiError> {
    let target = request
        .session_id
        .as_deref()
        .map(crate::authorization::Resource::session)
        .unwrap_or_else(|| crate::authorization::Resource::machine(state.machine_id.as_ref()));
    require_actor(
        &actor,
        crate::authorization::Action::NotificationSend,
        &target,
    )?;
    crate::commands::alert::stamp_origin(&mut request);
    dispatch_alert(&state, request).await.map(axum::Json)
}

/// shared alert delivery for authorized HTTP callers and daemon producers.
pub(crate) async fn dispatch_alert(
    state: &AppState,
    request: crate::commands::alert::AlertRequest,
) -> Result<crate::commands::alert::AlertResponse, ApiError> {
    validate_alert(&request)?;
    if state.participant && (request.wants_triage() || request.require_coordinator) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = {
            // shared lock prevents heartbeat ack races during registration
            let mut pending = state
                .participant_alert_results
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let id = crate::commands::alert::queue_for_coordinator(&request).map_err(|error| {
                ApiError::internal(format!(
                    "coordinator did not accept alert: queue failed: {error:#}"
                ))
            })?;
            pending.insert(id.clone(), tx);
            id
        };
        state.participant_alert_notify.notify_one();
        let accepted = tokio::time::timeout(Duration::from_secs(10), rx).await;
        state
            .participant_alert_results
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
        let (coordinator_accepted, warning) = match accepted {
            Ok(Ok(true)) => (true, None),
            Ok(Ok(false)) => (
                false,
                Some(format!(
                    "coordinator did not accept alert {id}: durable inbox write rejected"
                )),
            ),
            Ok(Err(error)) => (
                false,
                Some(format!(
                    "coordinator acceptance unconfirmed for alert {id}: {error}"
                )),
            ),
            Err(_) => (
                false,
                Some(format!(
                    "coordinator did not acknowledge alert {id} within 10 seconds"
                )),
            ),
        };
        return Ok(crate::commands::alert::AlertResponse {
            coordinator_accepted,
            delivered: false,
            listeners: 0,
            warning,
            suppressed: false,
            silent: false,
            handling: Some(crate::commands::alert::AlertHandling::Recorded),
            item_id: None,
        });
    }
    let (posted, decided) = record_then_decide(state, &request).await;
    let suppressed_since = match decided {
        AlertDecision::Muted => None,
        AlertDecision::Suppress => {
            return Ok(crate::commands::alert::AlertResponse {
                coordinator_accepted: !state.participant && posted.is_some(),
                delivered: false,
                listeners: 0,
                warning: None,
                suppressed: true,
                silent: false,
                handling: Some(crate::commands::alert::AlertHandling::SuppressedDuplicate),
                item_id: posted.as_ref().map(|item| item.item_id.clone()),
            });
        }
        AlertDecision::Deliver { suppressed_since } => Some(suppressed_since),
    };
    let decision = inbox_delivery_for(posted.as_ref());
    // require both a stored item and escalation target to count as owned
    let handed_to_agent = posted.is_some() && decision.escalate_to.is_some();
    if let (Some(item), Some(target)) = (&posted, decision.escalate_to) {
        let item = item.clone();
        tokio::task::spawn_blocking(move || match crate::inbox::escalate(&item, &target) {
            Ok(Some(session_id)) => {
                tracing::info!(session_id, "escalated an inbox item to its agent")
            }
            Ok(None) => {}
            Err(error) => tracing::warn!("inbox escalation failed: {error:#}"),
        });
    }

    let mut response = match suppressed_since {
        Some(suppressed_since) => {
            broadcast_alert(state, annotate_suppressed(&request, suppressed_since), None)
        }
        None => crate::commands::alert::AlertResponse {
            coordinator_accepted: false,
            delivered: false,
            listeners: 0,
            warning: None,
            suppressed: false,
            silent: true,
            handling: None,
            item_id: None,
        },
    };
    response.coordinator_accepted = !state.participant && posted.is_some();
    response.item_id = posted.as_ref().map(|item| item.item_id.clone());
    response.handling = Some(if handed_to_agent {
        crate::commands::alert::AlertHandling::Dispatching
    } else {
        crate::commands::alert::AlertHandling::Recorded
    });
    Ok(response)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InboxNotifyRequest {
    pub(super) item_id: String,
}

/// broadcasts an existing inbox item to connected apps without creating a duplicate alert row
pub(super) async fn inbox_notify_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<InboxNotifyRequest>,
) -> Result<axum::Json<crate::commands::alert::AlertResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::NotificationSend,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let item = tokio::task::spawn_blocking(move || crate::inbox::load(&body.item_id))
        .await
        .map_err(|error| ApiError::internal(format!("load inbox item: {error}")))?
        .map_err(|error| ApiError::not_found(format!("{error:#}")))?;
    if item.muted {
        return Ok(axum::Json(crate::commands::alert::AlertResponse {
            coordinator_accepted: false,
            delivered: false,
            listeners: 0,
            warning: None,
            suppressed: false,
            silent: true,
            handling: None,
            item_id: Some(item.item_id),
        }));
    }

    // run desktop alerts from the daemon so headless agent processes reach the GUI session
    let request = crate::commands::alert::AlertRequest {
        require_coordinator: false,
        title: item.title.clone(),
        message: if item.body.is_empty() {
            item.title.clone()
        } else {
            item.body.clone()
        },
        tier: crate::commands::alert::AlertTier::Strong,
        // info prevents re-escalating an already-posted inbox item
        severity: Some(crate::commands::alert::AlertSeverity::Info),
        reference: None,
        session_id: item.session_id.clone(),
        session_label: Some(item.thread_title.clone()),
        machine: None,
        project: item.project_id.clone(),
    };
    // spawn_blocking keeps afplay/osascript off the request handler so federation does not wait
    let local_delivery = request.clone();
    tokio::task::spawn_blocking(move || {
        crate::commands::alert::deliver_on_this_machine(&local_delivery);
    });
    let presented = matches!(
        item.kind,
        crate::inbox::InboxKind::Share
            | crate::inbox::InboxKind::Question
            | crate::inbox::InboxKind::Update
    )
    .then_some(item.item_id);
    Ok(axum::Json(broadcast_alert(&state, request, presented)))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InboxFederateRequest {
    pub(super) item_id: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InboxFederateResponse {
    pub(super) accepted: bool,
}

/// queues a local inbox item to the coordinator and waits for its ack
pub(super) async fn inbox_federate_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<InboxFederateRequest>,
) -> Result<axum::Json<InboxFederateResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::InboxWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let item_id = body.item_id.clone();
    let item = tokio::task::spawn_blocking(move || crate::inbox::load(&body.item_id))
        .await
        .map_err(|error| ApiError::internal(format!("load inbox item: {error}")))?
        .map_err(|error| ApiError::not_found(format!("{error:#}")))?;
    if !crate::inbox::federates_to_reader(item.kind) {
        return Err(ApiError::bad_request(
            "only questions, shares, and updates federate to the reader inbox",
        ));
    }
    if !state.participant {
        return Ok(axum::Json(InboxFederateResponse { accepted: true }));
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut pending = state
            .participant_alert_results
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pending.insert(item_id.clone(), tx);
    }
    if let Err(error) = tokio::task::spawn_blocking({
        let item = item.clone();
        move || crate::inbox::queue_for_coordinator(&item)
    })
    .await
    .map_err(|error| ApiError::internal(format!("queue inbox item: {error}")))?
    {
        state
            .participant_alert_results
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&item_id);
        return Err(ApiError::internal(format!(
            "coordinator did not accept item: queue failed: {error:#}"
        )));
    }
    state.participant_alert_notify.notify_one();
    // periodic re-notify covers lost wakes; coordinator deduplicates by item_id
    let kicker_state = state.clone();
    let kicker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            kicker_state.participant_alert_notify.notify_one();
        }
    });
    let accepted = tokio::time::timeout(Duration::from_secs(20), rx).await;
    kicker.abort();
    state
        .participant_alert_results
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&item_id);
    let accepted = match accepted {
        Ok(Ok(true)) => true,
        Ok(Ok(false)) | Ok(Err(_)) | Err(_) => false,
    };
    Ok(axum::Json(InboxFederateResponse { accepted }))
}

#[utoipa::path(post, path = "/api/inbox/answer", tag = "inbox",
    request_body = crate::sync::mutation::InboxAnswer,
    responses((status = 200, body = crate::inbox::InboxItem)))]
pub(super) async fn inbox_answer_http_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(input): axum::Json<crate::sync::mutation::InboxAnswer>,
) -> Result<axum::Json<crate::inbox::InboxItem>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::InboxWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    if actor.kind == crate::authorization::ActorKind::AgentSession
        && crate::inbox::load(&input.id).is_ok_and(|item| {
            item.payload
                .is_some_and(|payload| payload.approval_request.is_some())
        })
    {
        return Err(ApiError::forbidden(
            "only a person answers an approval request",
        ));
    }
    let answered = tokio::task::spawn_blocking({
        let input = input.clone();
        move || apply_inbox_answer(&input)
    })
    .await
    .map_err(|error| ApiError::internal(format!("inbox answer task failed: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    forward_inbox_answer(&state, &answered).await;
    Ok(axum::Json(answered))
}

/// defaults to ping if inbox storage failed so alerts are not silently lost
pub(super) fn inbox_delivery_for(
    item: Option<&crate::inbox::InboxItem>,
) -> crate::inbox::InboxDelivery {
    let Some(item) = item else {
        return crate::inbox::InboxDelivery {
            notify: crate::config::InboxNotify::Push,
            escalate_to: None,
        };
    };
    let config = crate::config::Config::load().unwrap_or_default();
    crate::inbox::decide(item, &config.inbox, crate::session::now_ms())
}

/// writes an alert into the inbox threaded by lane (`project`, else `session_id`)
fn post_alert_to_inbox(
    request: &crate::commands::alert::AlertRequest,
) -> Option<crate::inbox::InboxItem> {
    let thread = request
        .project
        .clone()
        .or_else(|| request.session_id.clone());
    // store severity (`info`/`warn`/`critical`), not loudness tier
    let severity = request.severity().as_str();
    crate::inbox::post(crate::inbox::NewInboxItem {
        kind: Some(crate::inbox::InboxKind::Alert),
        title: request.title.trim().to_string(),
        body: request.message.trim().to_string(),
        thread,
        session_id: request.session_id.clone(),
        project_id: request.project.clone(),
        severity: Some(severity.to_string()),
        ..crate::inbox::NewInboxItem::default()
    })
    .inspect_err(|error| tracing::warn!("post alert to inbox: {error:#}"))
    .ok()
}

pub(super) fn validate_alert(
    request: &crate::commands::alert::AlertRequest,
) -> Result<(), ApiError> {
    let title = request.title.trim();
    let message = request.message.trim();
    if title.is_empty() || message.is_empty() {
        return Err(ApiError::bad_request(
            "alert title and message must not be empty",
        ));
    }
    if title.chars().count() > 120 || message.chars().count() > 1_000 {
        return Err(ApiError::bad_request("alert title or message is too long"));
    }
    Ok(())
}

async fn resolve_alert_recipient(
    state: &AppState,
    project: Option<&str>,
) -> Result<AlertRoute, ApiError> {
    let project = project.map(str::trim).filter(|scope| !scope.is_empty());
    let (local, peers) = gather_live_session_records(state).await;
    let records = local.iter().chain(&peers);
    if let Some(project) = project
        && let Some(owner) = records
            .clone()
            .filter(|record| {
                crate::scope::resolve(crate::session::config_resolution_cwd(record)) == project
                    && crate::session::agent_contributes_project_activity(record)
            })
            .max_by_key(|record| (record.last_state_change_ms, record.id.clone()))
    {
        return Ok(AlertRoute {
            session_id: owner.id.clone(),
            reason: "project_activity_agent".to_string(),
        });
    }
    let configured = crate::agents::inbox_profile()
        .map_err(|error| ApiError::internal(format!("load alert routing: {error:#}")))?;
    let mut recipient = configured.as_deref().and_then(|id| {
        records
            .filter(|record| record.agent.as_deref() == Some(id))
            .max_by(|left, right| {
                (left.last_state_change_ms, &left.id).cmp(&(right.last_state_change_ms, &right.id))
            })
            .map(|record| record.id.clone())
    });
    if recipient.is_none()
        && let Some(profile) = configured.as_deref()
    {
        recipient = resolve_agent_ref(state, profile, true).await?;
    }
    let session_id = recipient.ok_or_else(|| {
        ApiError::not_found("no live session is configured to receive this alert")
    })?;
    Ok(AlertRoute {
        session_id,
        reason: if project.is_some() {
            "coordinator_lane_unmanaged"
        } else {
            "coordinator_no_lane"
        }
        .to_string(),
    })
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct AlertRouteQuery {
    /// Lane the alert belongs to, as a scope name.
    #[serde(default)]
    pub(super) project: Option<String>,
}

/// resolves the recipient session for an external alert without sending
#[utoipa::path(get, path = "/api/alerts/route", tag = "meta", params(AlertRouteQuery),
    responses((status = 200, body = AlertRoute), (status = 404)))]
pub(super) async fn alert_route_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<AlertRouteQuery>,
) -> Result<axum::Json<AlertRoute>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    Ok(axum::Json(
        resolve_alert_recipient(&state, query.project.as_deref()).await?,
    ))
}

pub(super) fn broadcast_alert(
    state: &AppState,
    request: crate::commands::alert::AlertRequest,
    item_id: Option<String>,
) -> crate::commands::alert::AlertResponse {
    let listeners = state.global_tx.receiver_count();
    let event = WsEvent::Alert {
        seq: next_global_seq(state),
        title: request.title.trim().to_string(),
        message: request.message.trim().to_string(),
        tier: request.tier,
        session_id: request
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(str::to_string),
        session_label: request.session_label.clone(),
        machine: request.machine.clone(),
        item_id,
    };
    let delivered = state.global_tx.send(Arc::new(event)).is_ok();
    crate::commands::alert::AlertResponse {
        coordinator_accepted: false,
        delivered,
        listeners,
        warning: None,
        suppressed: false,
        silent: false,
        handling: None,
        item_id: None,
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct AccountsQuery {
    #[serde(default)]
    pub(super) fleet: bool,
    #[serde(default)]
    pub(super) refresh: bool,
    /// with `refresh`, probe only this provider's named account.
    #[serde(default)]
    pub(super) provider: Option<String>,
    #[serde(default)]
    pub(super) account: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct AccountsResponse {
    providers: Vec<AccountProviderResponse>,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct AccountProviderResponse {
    pub(crate) provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) active_account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_account: Option<String>,
    pub(crate) accounts: Vec<crate::accounts::AccountStatusView>,
}

#[utoipa::path(get, path = "/api/accounts", tag = "meta",
    params(
        ("refresh" = Option<bool>, Query, description = "probe provider CLIs before returning status"),
        ("provider" = Option<String>, Query, description = "with refresh and account, probe only this provider's account"),
        ("account" = Option<String>, Query, description = "with refresh and provider, the one account to probe"),
    ),
    responses((status = 200, body = AccountsResponse)))]
pub(super) async fn accounts_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<AccountsQuery>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    require_actor(
        &actor,
        if query.refresh {
            crate::authorization::Action::AccountWrite
        } else {
            crate::authorization::Action::AccountRead
        },
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    if query.fleet {
        let machines = fleet_account_status(&state, &actor).await?;
        return Ok(axum::Json(machines).into_response());
    }
    let refresh = match (query.refresh, query.provider, query.account) {
        (false, _, _) => None,
        (true, provider @ Some(_), account @ Some(_)) => Some((provider, account)),
        (true, None, None) => Some((None, None)),
        (true, _, _) => {
            return Err(ApiError::bad_request(
                "refresh one account with both provider and account".to_string(),
            ));
        }
    };
    let probed = refresh.is_some();
    let response = tokio::task::spawn_blocking(move || {
        if let Some((provider, account)) = refresh {
            let statuses = crate::commands::account::collect_statuses(
                provider.as_deref(),
                account.as_deref(),
            )?;
            crate::commands::account::share_measurements_background(statuses);
        }
        accounts_response()
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))??;
    if probed {
        mirror_accounts_to_sync(&state).await;
    }
    Ok(axum::Json(response).into_response())
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FleetAccountMachine {
    pub(crate) machine_id: String,
    pub(crate) label: String,
    pub(crate) providers: Option<Vec<AccountProviderResponse>>,
    pub(crate) harness_versions: Option<crate::scripts::HarnessVersions>,
}

pub(crate) fn local_account_status(
    machine: &crate::machine::Machine,
) -> Result<FleetAccountMachine> {
    Ok(FleetAccountMachine {
        machine_id: machine.id().to_string(),
        label: machine.current_label(),
        providers: Some(accounts_response()?.providers),
        harness_versions: crate::scripts::scheduled_harness_versions(),
    })
}

async fn fleet_account_status(
    state: &AppState,
    actor: &crate::authorization::Actor,
) -> Result<Vec<FleetAccountMachine>, ApiError> {
    let machine = state.machine.clone();
    let local = tokio::task::spawn_blocking(move || local_account_status(&machine))
        .await
        .map_err(|error| ApiError::internal(format!("local account status: {error}")))??;
    let mut rows = vec![local];
    if crate::cloud_outbox::reads_fleet_projection() {
        let snapshot = cloud_machine_projection(state, true)
            .await
            .map_err(ApiError::from)?;
        for machine in snapshot.machines {
            let id = machine.completeness.machine_id;
            if id == state.machine_id.as_ref()
                || !crate::authorization::authorize(
                    actor,
                    crate::authorization::Action::AccountRead,
                    &crate::authorization::Resource::machine(&id),
                    events::now_ms(),
                )
                .allowed
            {
                continue;
            }
            let label = crate::fleet::machine_label(machine.machine.as_ref(), &id);
            let row = (machine.completeness.state == crate::fleet::ProjectionState::Complete)
                .then_some(machine.machine)
                .flatten();
            let providers = row
                .as_ref()
                .and_then(|row| row.get("account_providers"))
                .map(Deserialize::deserialize)
                .transpose()
                .map_err(|error| {
                    ApiError::internal(format!("decode {label} account status: {error}"))
                })?
                .flatten();
            let harness_versions = row
                .as_ref()
                .and_then(|row| row.get("harness_versions"))
                .map(Deserialize::deserialize)
                .transpose()
                .map_err(|error| {
                    ApiError::internal(format!("decode {label} harness versions: {error}"))
                })?
                .flatten();
            rows.push(FleetAccountMachine {
                machine_id: id,
                label,
                providers,
                harness_versions,
            });
        }
    } else {
        if state.participant {
            return Err(ApiError::gateway_timeout(
                "fleet account status requires the paired coordinator",
            ));
        }
        let peers = state.peers.read().await.clone();
        let paired = tokio::task::spawn_blocking(crate::federation::PeerRecord::load_all)
            .await
            .map_err(|error| ApiError::internal(format!("read paired machines: {error}")))?
            .map_err(ApiError::from)?;
        let now_ms = events::now_ms();
        let mut targets: Vec<(String, String, Option<Arc<crate::federation::PeerFanout>>)> = paired
            .into_iter()
            .filter(|record| {
                record.machine_id != state.machine_id.as_ref()
                    && !peers.contains_key(&record.machine_id)
            })
            .map(|record| (record.machine_id, record.label, None))
            .collect();
        targets.extend(
            peers
                .into_values()
                .filter(|peer| peer.machine_id != state.machine_id.as_ref())
                .map(|peer| (peer.machine_id.clone(), peer.label(), Some(peer))),
        );
        targets.retain(|(id, _, _)| {
            crate::authorization::authorize(
                actor,
                crate::authorization::Action::AccountRead,
                &crate::authorization::Resource::machine(id),
                now_ms,
            )
            .allowed
        });
        let remote =
            futures::stream::iter(targets.into_iter().map(|(id, label, peer)| async move {
                let mut row = FleetAccountMachine {
                    machine_id: id,
                    label,
                    providers: None,
                    harness_versions: None,
                };
                let Some(peer) =
                    peer.filter(|peer| peer.is_online() && peer.supports_fleet_accounts())
                else {
                    return row;
                };
                match peer_data_request(
                    &peer,
                    actor,
                    "__machine_accounts__",
                    DataRequestKind::Accounts,
                    serde_json::json!({}),
                )
                .await
                {
                    Ok(value) => match serde_json::from_value::<FleetAccountMachine>(value) {
                        Ok(remote) if remote.machine_id == row.machine_id => {
                            row.providers = remote.providers;
                            row.harness_versions = remote.harness_versions;
                        }
                        Ok(_) => tracing::warn!(
                            machine_id = %row.machine_id,
                            "remote account status names a different machine"
                        ),
                        Err(error) => {
                            tracing::warn!(
                                machine_id = %row.machine_id,
                                "decode remote account status failed: {error}"
                            );
                        }
                    },
                    Err(error) => tracing::warn!(
                        machine_id = %row.machine_id,
                        "remote account status request failed: {}",
                        error.message
                    ),
                }
                row
            }))
            .buffer_unordered(crate::fleet::MAX_MACHINES);
        let remote_rows: Vec<_> = futures::StreamExt::collect(remote).await;
        rows.extend(remote_rows);
    }
    rows.sort_by(|left, right| left.label.cmp(&right.label));
    Ok(rows)
}

pub(super) async fn mirror_accounts_to_sync(state: &AppState) {
    let response = tokio::task::spawn_blocking(|| {
        Ok::<_, anyhow::Error>((
            accounts_response()?,
            crate::scripts::scheduled_harness_versions(),
        ))
    })
    .await;
    let response =
        response
            .map_err(anyhow::Error::from)
            .and_then(|r| r)
            .map(|(mut response, versions)| {
                for provider in &mut response.providers {
                    for account in &mut provider.accounts {
                        let snapshot = &mut account.snapshot;
                        // publish observed credential status only; skip passive read timestamps
                        if snapshot.status == crate::accounts::AccountStatus::SignedOut
                            && matches!(
                                snapshot.source.as_deref(),
                                Some(crate::accounts::LOCAL_SIGN_IN_SOURCE)
                            )
                        {
                            snapshot.last_checked_ms = None;
                            snapshot.last_success_ms = None;
                        }
                    }
                }
                (response, versions)
            });
    match response {
        Ok((response, versions)) => match serde_json::to_value(&response.providers) {
            Ok(providers) => {
                state
                    .sync_writer
                    .write_machine_accounts(&state.machine_id, &providers, &versions)
                    .await;
            }
            Err(error) => tracing::warn!("serialize account statuses: {error:#}"),
        },
        Err(error) => tracing::warn!("read account statuses for sync: {error:#}"),
    }
}

fn accounts_response() -> Result<AccountsResponse> {
    let cfg = crate::config_engine::runtime_global_snapshot()?;
    let providers = crate::accounts::configured_provider_names(cfg.as_ref())
        .into_iter()
        .map(|name| {
            account_provider_response(
                cfg.as_ref(),
                crate::accounts::AccountProvider::parse(&name)?,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(AccountsResponse { providers })
}

fn account_provider_response(
    cfg: &crate::config_engine::EffectiveConfigSnapshot,
    provider: crate::accounts::AccountProvider,
) -> Result<AccountProviderResponse> {
    let mut accounts = crate::accounts::account_statuses(cfg, &provider, None)?;
    let active_account = crate::accounts::active_account_name(cfg, &provider)?;
    let settings = cfg
        .engine
        .as_ref()
        .and_then(|engine| engine.value.accounts.providers.get(provider.as_str()));
    for account in &mut accounts {
        if account
            .identity
            .as_ref()
            .and_then(|identity| identity.email.as_ref())
            .is_none()
            && let Some(email) = settings
                .and_then(|settings| settings.accounts.get(&account.account))
                .and_then(|settings| settings.display_email.as_deref())
                .map(str::trim)
                .filter(|email| !email.is_empty())
        {
            account
                .identity
                .get_or_insert(crate::accounts::AccountIdentity {
                    email: None,
                    account_id: None,
                    subject: None,
                })
                .email = Some(email.to_owned());
        }
    }
    let mut accounts = crate::accounts::account_status_views(accounts)?;
    for account in &mut accounts {
        account.api_key = settings
            .and_then(|settings| settings.accounts.get(&account.snapshot.account))
            .is_some_and(|settings| settings.api_key);
    }
    Ok(AccountProviderResponse {
        provider: provider.as_str().to_string(),
        active_account,
        default_account: settings.and_then(|settings| settings.default_account.clone()),
        accounts,
    })
}
