use super::*;

async fn gather_live_session_views(
    state: &AppState,
    kind_filter: SessionKindFilter,
) -> Vec<SessionView> {
    let local_state = state.clone();
    let mut views = tokio::task::spawn_blocking(move || {
        let records = session::list_records(ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })
        .unwrap_or_default();
        records
            .into_iter()
            .filter(|record| kind_filter.matches(record.kind))
            .map(|mut record| {
                normalize_local_record_identity(&mut record, &local_state);
                session::enrich_latest_summary(&mut record);
                session::enrich_session_list_from_events(&mut record);
                let live = session::is_record_live(&record);
                session_view(record, live, true, None)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    if state.coordinator {
        let peers = state.peers.read().await;
        for peer in peers.values() {
            let mirror = peer.sessions.read().await;
            for rec in mirror.values() {
                let live = peer.is_online() && !matches!(rec.state, crate::state::State::Exited);
                if live && kind_filter.matches(rec.kind) {
                    views.push(session_view(rec.clone(), live, false, None));
                }
            }
        }
    }
    views
}

/// The configured project inventory for this machine and its peers. Sessions,
/// local servers, temporary clones, and worktrees remain addressable through
/// their own APIs but never create project-picker rows.
pub(super) async fn combined_projects(state: &AppState) -> Vec<ProjectRecord> {
    build_combined_projects(state).await
}

async fn build_combined_projects(state: &AppState) -> Vec<ProjectRecord> {
    let self_machine = state.machine_id.to_string();
    let mut projects = tokio::task::spawn_blocking(move || {
        crate::projects::configured_projects(Some(&self_machine))
    })
    .await
    .unwrap_or_default();
    // Each peer reports the same configured-only inventory from its own disk.
    let inventories = state.peer_inventories.read().await;
    for inventory in inventories.values() {
        for project in &inventory.projects {
            if !projects.iter().any(|p| p.project_id == project.project_id) {
                projects.push(project.clone());
            }
        }
    }
    // A participant has no peer inventories; the cloud projection carries the
    // same configured-project rows instead. /api/projects gains the fleet the
    // way /api/machines already did.
    if state.reads_fleet_from_cloud()
        && let Some(mirror) = fleet_mirror_cached(state).await
    {
        for project in &mirror.projects {
            if !projects.iter().any(|p| p.project_id == project.project_id) {
                projects.push(project.clone());
            }
        }
    }
    projects
}

/// `GET /api/projects` — the derived project inventory.
#[utoipa::path(get, path = "/api/projects", tag = "projects",
    responses((status = 200, body = Vec<crate::projects::ProjectRecord>)))]
pub(super) async fn projects_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<ProjectRecord>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::Network,
    )?;
    Ok(axum::Json(combined_projects(&state).await))
}

/// `GET /api/projects/{id}` — one project + its `active_server_count`.
#[utoipa::path(get, path = "/api/projects/{id}", tag = "projects",
    params(("id" = String, Path, description = "project id")),
    responses((status = 200, body = crate::projects::ProjectRecord), (status = 404, description = "no such project")))]
pub(super) async fn project_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<Json>, ApiError> {
    let project = combined_projects(&state)
        .await
        .into_iter()
        .find(|p| p.project_id == id)
        .ok_or_else(|| ApiError::not_found(format!("no project {id}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::project(
            &project.project_id,
            project
                .machine_id
                .clone()
                .or_else(|| Some(state.machine_id.to_string())),
        ),
    )?;

    let active_server_count = state
        .local_servers
        .read()
        .await
        .iter()
        .filter(|s| s.project_id.as_deref() == Some(id.as_str()))
        .count();

    let mut json = serde_json::to_value(&project).map_err(ApiError::from_serde)?;
    if let Json::Object(ref mut m) = json {
        m.insert(
            "active_server_count".to_string(),
            Json::from(active_server_count),
        );
    }
    Ok(axum::Json(json))
}

/// `GET /api/projects/{id}/sessions` — sessions grouped under the project.
#[utoipa::path(get, path = "/api/projects/{id}/sessions", tag = "projects",
    params(("id" = String, Path, description = "project id"), ProjectSessionsQuery),
    responses((status = 200, body = Vec<SessionView>)))]
pub(super) async fn project_sessions_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(q): Query<ProjectSessionsQuery>,
    Path(id): Path<String>,
) -> Result<axum::Json<Vec<SessionView>>, ApiError> {
    let project = combined_projects(&state)
        .await
        .into_iter()
        .find(|project| project.project_id == id)
        .ok_or_else(|| ApiError::not_found(format!("no project {id}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::project(
            &id,
            project
                .machine_id
                .clone()
                .or_else(|| Some(state.machine_id.to_string())),
        ),
    )?;
    let sessions = gather_live_session_views(&state, q.kind).await;
    let mut out: Vec<_> = sessions
        .into_iter()
        .filter(|view| {
            ProjectRecord::derive(
                FsPath::new(&view.record.cwd),
                view.record.machine_id.as_deref(),
            )
            .project_id
                == id
        })
        .collect();
    project_session_views_for_actor(&actor, &mut out);
    Ok(axum::Json(redact_response(out)?))
}

/// `GET /api/projects/{id}/worktrees` — derived worktree sidebar inventory.
#[utoipa::path(get, path = "/api/projects/{id}/worktrees", tag = "projects",
    params(("id" = String, Path, description = "project id")),
    responses((status = 200, body = Vec<crate::worktrees::WorktreeRecord>), (status = 404, description = "no such project")))]
pub(super) async fn project_worktrees_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<Vec<crate::worktrees::WorktreeRecord>>, ApiError> {
    let project = combined_projects(&state)
        .await
        .into_iter()
        .find(|project| project.project_id == id)
        .ok_or_else(|| ApiError::not_found(format!("no project {id}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::project(
            &id,
            project
                .machine_id
                .clone()
                .or_else(|| Some(state.machine_id.to_string())),
        ),
    )?;
    // dirty scans shell out to git per worktree — run them off the async runtime
    // so a many-worktree repo can't starve the PTY loop, and coalesce the GUI's
    // burst polls (≈7 identical requests at once) onto one scan. the whole
    // resolve+scan is inside the cache, so a cache hit does no git work.
    let cache_state = state.clone();
    let cache_id = id.clone();
    let worktrees = state
        .worktrees_cache
        .get_or_try(&id, move || async move {
            let state = cache_state;
            let id = cache_id;
            let sessions = gather_live_sessions(&state, SessionKindFilter::Worker).await;
            let project = combined_projects(&state)
                .await
                .into_iter()
                .find(|p| p.project_id == id)
                .ok_or_else(|| ApiError::not_found(format!("no project {id}")))?;
            // a peer project's git tree lives on the peer — serve its
            // federation-reported inventory (identity-only, no dirty), never a
            // local scan of a coincidentally-identical path.
            if project
                .machine_id
                .as_deref()
                .is_some_and(|m| m != state.machine_id.as_ref())
            {
                let inventories = state.peer_inventories.read().await;
                let peer_worktrees: Vec<crate::worktrees::WorktreeRecord> = inventories
                    .values()
                    .flat_map(|inventory| inventory.worktrees.iter())
                    .filter(|wt| wt.project_id == id && wt.listed())
                    .cloned()
                    .collect();
                return Ok(peer_worktrees);
            }
            tokio::task::spawn_blocking(move || {
                crate::worktrees::list_for_project_with_dirty(&project, &sessions)
            })
            .await
            .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))
        })
        .await?;
    Ok(axum::Json((*worktrees).clone()))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct WorktreeCreateBody {
    /// new branch name for the task tree.
    pub(super) branch: String,
    /// optional worktree path. relative paths resolve next to the primary checkout.
    #[serde(default)]
    pub(super) path: Option<String>,
    /// optional commit-ish to branch from. defaults to the project's current HEAD.
    #[serde(default)]
    pub(super) base: Option<String>,
    /// stable client command id used to replay the original durable receipt.
    #[serde(default)]
    pub(super) request_id: Option<String>,
    /// finish dependency setup on the checkout held by this create receipt.
    #[serde(default)]
    pub(super) prepare: bool,
}

/// `POST /api/projects/{id}/worktrees` — create a local task worktree.
#[utoipa::path(post, path = "/api/projects/{id}/worktrees", tag = "projects",
    params(("id" = String, Path, description = "project id")),
    request_body = WorktreeCreateBody,
    responses((status = 200, body = crate::worktrees::WorktreeRecord), (status = 400, description = "invalid request or non-local project"), (status = 404, description = "no such project")))]
pub(super) async fn project_worktree_create_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<WorktreeCreateBody>,
) -> Result<axum::Json<crate::worktrees::WorktreeRecord>, ApiError> {
    let projects = combined_projects(&state).await;
    let project = projects
        .into_iter()
        .find(|project| project.project_id == id)
        .ok_or_else(|| ApiError::not_found(format!("no project {id}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceWrite,
        &crate::authorization::Resource::project(
            &id,
            project
                .machine_id
                .clone()
                .or_else(|| Some(state.machine_id.to_string())),
        ),
    )?;

    if project
        .machine_id
        .as_deref()
        .is_some_and(|machine_id| machine_id != state.machine_id.as_ref())
    {
        return Err(ApiError::bad_request(
            "worktree creation is only supported on this machine",
        ));
    }

    let request = crate::worktrees::CreateWorktreeRequest {
        branch: body.branch,
        path: body.path.map(std::path::PathBuf::from),
        base: body.base,
        request_id: body.request_id,
        prepare: body.prepare,
        actor: Some(format!("{}:{}", actor.kind.as_str(), actor.id)),
    };
    let record = tokio::task::spawn_blocking(move || {
        crate::worktrees::create_for_project(&project, request)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;

    Ok(axum::Json(record))
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorktreeDiffScope {
    #[default]
    WorkingTree,
    Target,
    Branch,
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct WorktreeDiffQuery {
    #[serde(default)]
    pub(super) scope: WorktreeDiffScope,
    #[serde(default = "default_worktree_diff_patches")]
    patches: bool,
    pub(super) path: Option<String>,
}

fn default_worktree_diff_patches() -> bool {
    true
}

async fn review_checkout(
    state: &AppState,
    actor: &crate::authorization::Actor,
    id: &str,
    action: crate::authorization::Action,
) -> Result<
    (
        crate::worktrees::WorktreeRecord,
        crate::projects::ProjectRecord,
        String,
    ),
    ApiError,
> {
    let projects = combined_projects(state).await;
    let worktree = crate::worktrees::find_worktree(id, &projects, &[])
        .or(find_peer_inventory_worktree(state, id).await)
        .ok_or_else(|| ApiError::not_found("checkout is missing"))?;
    let machine = worktree
        .machine_id
        .clone()
        .unwrap_or_else(|| state.machine_id.to_string());
    require_actor(
        actor,
        action,
        &crate::authorization::Resource::worktree(
            id,
            Some(worktree.project_id.clone()),
            Some(machine.clone()),
        ),
    )?;
    let project = projects
        .into_iter()
        .find(|project| project.project_id == worktree.project_id)
        .ok_or_else(|| ApiError::not_found("project is unavailable"))?;
    Ok((worktree, project, machine))
}

#[derive(Deserialize)]
pub(super) struct WorktreeReviewQuery {
    #[serde(default)]
    forge: bool,
}

pub(super) async fn worktree_review_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(query): Query<WorktreeReviewQuery>,
) -> Result<axum::Json<crate::git_operations::review::GitReview>, ApiError> {
    let (worktree, project, machine) = review_checkout(
        &state,
        &actor,
        &id,
        crate::authorization::Action::WorkspaceRead,
    )
    .await?;
    if machine != state.machine_id.as_ref() {
        let review = fetch_remote_target(
            &state,
            crate::fleet::CapabilityTarget {
                machine_id: machine,
                session_id: None,
            },
            crate::fleet::CapabilityFetchKind::WorktreeGit,
            serde_json::json!({ "resource_id": id, "review": true, "forge": query.forge }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return Ok(axum::Json(redact_response(review)?));
    }
    let review = tokio::task::spawn_blocking(move || {
        crate::git_operations::GitOperations::resolve(project, &machine, "workspace-read")?
            .read_review(
                FsPath::new(&worktree.path),
                worktree.target_branch,
                query.forge,
            )
    })
    .await
    .map_err(|error| ApiError::internal(format!("review worker: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(axum::Json(redact_response(review)?))
}

pub(super) async fn worktree_review_action_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(request): axum::Json<crate::git_operations::review::ReviewRequest>,
) -> Result<axum::Json<crate::git_operations::review::ReviewReceipt>, ApiError> {
    let (worktree, project, machine) = review_checkout(
        &state,
        &actor,
        &id,
        crate::authorization::Action::WorkspaceWrite,
    )
    .await?;
    if machine != state.machine_id.as_ref() {
        return Err(ApiError::bad_request(
            "send this Git action to the machine that owns the checkout",
        ));
    }
    let session_id = match &request.action {
        crate::git_operations::review::ReviewAction::Commit {
            session_id: Some(session_id),
            ..
        } => {
            crate::paths::validate_session_id(session_id)
                .map_err(|error| ApiError::bad_request(error.to_string()))?;
            require_actor(
                &actor,
                crate::authorization::Action::SessionContentRead,
                &session_authorization_resource(&state, session_id).await,
            )?;
            Some(session_id.clone())
        }
        _ => None,
    };
    let actor = format!("{}:{}", actor.kind.as_str(), actor.id);
    let receipt = tokio::task::spawn_blocking({
        let state = state.clone();
        move || {
            if let Some(session_id) = &session_id
                && session::load_record(session_id)?.worktree_id.as_deref() != Some(&id)
            {
                anyhow::bail!("session is in another checkout");
            }
            let service = crate::git_operations::GitOperations::resolve(project, &machine, actor)?;
            let checkout = FsPath::new(&worktree.path);
            let receipt = service.write_review(checkout, request)?;
            crate::turns::invalidate_worktree_diffs(checkout);
            state.diff_cache.invalidate(&format!("wt:{id}:"));
            if let Some(session_id) = session_id {
                state
                    .session_git_cache
                    .invalidate(&format!("session-git:{session_id}:"));
            }
            Ok::<_, anyhow::Error>(receipt)
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("review action worker: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(axum::Json(redact_response(receipt)?))
}

/// `GET /api/worktrees/{id}` — one derived worktree record.
#[utoipa::path(get, path = "/api/worktrees/{id}", tag = "projects",
    params(("id" = String, Path, description = "worktree id")),
    responses((status = 200, body = crate::worktrees::WorktreeRecord), (status = 404, description = "no such worktree")))]
pub(super) async fn worktree_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<crate::worktrees::WorktreeRecord>, ApiError> {
    let sessions = gather_live_sessions(&state, SessionKindFilter::Worker).await;
    let projects = combined_projects(&state).await;
    let worktree = crate::worktrees::find_worktree(&id, &projects, &sessions)
        .ok_or_else(|| ApiError::not_found(format!("no worktree {id}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::worktree(
            &worktree.worktree_id,
            Some(worktree.project_id.clone()),
            worktree
                .machine_id
                .clone()
                .or_else(|| Some(state.machine_id.to_string())),
        ),
    )?;
    // lookup is identity-only; fill the single record's dirty off-thread.
    let worktree = tokio::task::spawn_blocking(move || {
        let mut record = worktree;
        crate::worktrees::fill_dirty(std::slice::from_mut(&mut record));
        record
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?;
    Ok(axum::Json(worktree))
}

/// `GET /api/worktrees/{id}/sessions` — sessions grouped under one tree.
#[utoipa::path(get, path = "/api/worktrees/{id}/sessions", tag = "projects",
    params(("id" = String, Path, description = "worktree id"), ProjectSessionsQuery),
    responses((status = 200, body = Vec<SessionView>)))]
pub(super) async fn worktree_sessions_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(q): Query<ProjectSessionsQuery>,
    Path(id): Path<String>,
) -> Result<axum::Json<Vec<SessionView>>, ApiError> {
    let records = gather_live_sessions(&state, SessionKindFilter::Worker).await;
    let projects = combined_projects(&state).await;
    let (project, worktree) =
        crate::worktrees::find_worktree_with_project(&id, &projects, &records)
            .ok_or_else(|| ApiError::not_found(format!("no worktree {id}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::worktree(
            &worktree.worktree_id,
            Some(project.project_id.clone()),
            worktree
                .machine_id
                .clone()
                .or_else(|| Some(state.machine_id.to_string())),
        ),
    )?;
    let sessions = gather_live_session_views(&state, q.kind).await;
    let mut out: Vec<_> = sessions
        .into_iter()
        .filter(|view| {
            crate::worktrees::session_matches_worktree(&view.record, &project, &worktree)
        })
        .collect();
    project_session_views_for_actor(&actor, &mut out);
    Ok(axum::Json(redact_response(out)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorktreeAdoptBody {
    pub(super) target: String,
    #[serde(default)]
    pub(super) machine: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorktreeRemoveBody {
    pub(super) target: String,
    pub(super) machine: String,
    pub(super) command_id: String,
    pub(super) expires_at_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorktreeAdoptRemoteBody {
    pub(super) target: String,
    owner_session: String,
    pub(super) owner_machine: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorktreeAuthorityBody {
    pub(super) worktree_id: String,
    pub(super) project_id: String,
    pub(super) machine_id: String,
}

pub(super) async fn worktree_adopt_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<WorktreeAdoptBody>,
) -> Result<axum::Json<crate::git_operations::ManagedWorktree>, ApiError> {
    worktree_attachment(state, actor, body, AttachmentOp::Adopt)
        .await
        .map(axum::Json)
}

pub(super) async fn worktree_release_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<WorktreeAdoptBody>,
) -> Result<axum::Json<crate::git_operations::ManagedWorktree>, ApiError> {
    worktree_attachment(state, actor, body, AttachmentOp::Release)
        .await
        .map(axum::Json)
}

pub(super) async fn worktree_remove_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<WorktreeRemoveBody>,
) -> Result<axum::Json<crate::worktree_lifecycle::ReleaseReport>, ApiError> {
    if actor.kind != crate::authorization::ActorKind::AgentSession
        || actor.machine_id.as_deref() != Some(state.machine_id.as_ref())
        || !crate::session_id::is_canonical(&actor.id)
    {
        return Err(ApiError::forbidden(
            "worktree removal requires a verified local session",
        ));
    }
    let target_machine = resolve_preview_machine_reference(&state, &body.machine).await?;
    if target_machine == state.machine_id.as_ref() {
        return perform_remote_removal(
            state.clone(),
            body.target,
            actor.id,
            state.machine_id.to_string(),
        )
        .await
        .map(axum::Json);
    }
    if body.command_id.len() != 26
        || !body
            .command_id
            .bytes()
            .all(|c| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&c))
        || body.expires_at_ms
            > session::now_ms()
                .saturating_add(crate::fleet::CommandKind::WorktreeRemove.default_expiry_ms())
    {
        return Err(ApiError::bad_request("invalid removal command receipt"));
    }
    if body.expires_at_ms <= session::now_ms() {
        return Err(fleet_error_to_api(crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::EnqueuedUnacknowledged,
            format!(
                "remote worktree removal outcome is unconfirmed; {}",
                crate::fleet::command_recovery_guidance(&body.command_id)
            ),
        )));
    }
    let result = cloud_command_with_expiry(
        &state,
        target_machine,
        Some(actor.id),
        crate::fleet::CommandKind::WorktreeRemove,
        serde_json::json!({ "target": body.target }),
        Some(&body.command_id),
        Some(body.expires_at_ms),
    )
    .await
    .map_err(fleet_error_to_api)?;
    serde_json::from_value(result)
        .map(axum::Json)
        .map_err(|error| ApiError::internal(format!("invalid removal result: {error}")))
}

pub(super) async fn worktree_remove_remote_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<WorktreeAdoptRemoteBody>,
) -> Result<axum::Json<crate::worktree_lifecycle::ReleaseReport>, ApiError> {
    require_cloud_sidecar(&headers)?;
    if actor.kind != crate::authorization::ActorKind::Service
        || actor.id != body.owner_machine
        || !crate::session_id::is_canonical(&body.owner_session)
        || body.owner_machine == state.machine_id.as_ref()
    {
        return Err(ApiError::forbidden(
            "removal owner must match the authenticated issuing machine",
        ));
    }
    crate::paths::validate_machine_id(&body.owner_machine)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    perform_remote_removal(state, body.target, body.owner_session, body.owner_machine)
        .await
        .map(axum::Json)
}

async fn perform_remote_removal(
    state: AppState,
    target: String,
    owner_session: String,
    owner_machine: String,
) -> Result<crate::worktree_lifecycle::ReleaseReport, ApiError> {
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let (_, path) = resolve_adoption_source(&target, state.machine_id.as_ref())?;
        crate::worktree_lifecycle::on_remote_remove(
            &owner_session,
            &owner_machine,
            &path,
            &|source| owner_authority(&state, &runtime, source, &owner_session, &owner_machine),
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("removal worker: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("worktree removal: {error:#}")))
}

/// a session attaching itself to, or releasing itself from, a worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AttachmentOp {
    Adopt,
    Release,
}

async fn worktree_attachment(
    state: AppState,
    actor: crate::authorization::Actor,
    body: WorktreeAdoptBody,
    op: AttachmentOp,
) -> Result<crate::git_operations::ManagedWorktree, ApiError> {
    if actor.kind != crate::authorization::ActorKind::AgentSession
        || actor.machine_id.as_deref() != Some(state.machine_id.as_ref())
        || !crate::session_id::is_canonical(&actor.id)
    {
        return Err(ApiError::forbidden(match op {
            AttachmentOp::Adopt => "worktree adoption requires a verified local session",
            AttachmentOp::Release => "attachment release requires a verified local session",
        }));
    }
    let Some(reference) = body.machine.as_deref() else {
        return perform_local_attachment(state, body.target, actor.id, op).await;
    };
    // a participant holds no links to other participants; its coordinator
    // does, and resolves names this hop never learned. the coordinator trusts
    // this daemon for its own verified sessions, so the relay keeps the
    // caller's identity without the cloud.
    if state.participant {
        let peers = machine_reference_candidates(&state).await;
        let resolved = resolve_spawn_machine_reference(
            reference,
            state.machine.id(),
            state.machine.label(),
            &state.machine.hostname,
            &peers,
        )
        .map_err(ApiError::bad_request)?;
        if resolved.as_deref() != Some(state.machine_id.as_ref()) {
            let relay = WorktreeAttachmentRelay {
                op,
                target: body.target,
                machine: reference.to_string(),
                actor,
            };
            return tokio::task::spawn_blocking(move || {
                crate::commands::federated::DaemonClient::load_coordinator()?
                    .post_json("/api/worktrees/attachment-relay", &relay)
            })
            .await
            .map_err(|error| ApiError::internal(format!("attachment relay join: {error}")))?
            .map_err(|error| ApiError {
                status: StatusCode::BAD_GATEWAY,
                message: format!("attachment relay failed: {error:#}"),
            });
        }
    }
    let source_machine = resolve_preview_machine_reference(&state, reference).await?;
    if source_machine == state.machine_id.as_ref() {
        return perform_local_attachment(state, body.target, actor.id, op).await;
    }
    if let Some(peer) = linked_attachment_peer(&state, &source_machine).await? {
        return attach_on_peer(&peer, op, body.target, actor).await;
    }
    if !crate::commands::cloud_writer::command_transport_available() {
        return Err(ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: format!(
                "machine `{source_machine}` has no federation link and the cloud is off; nothing was sent"
            ),
        });
    }
    let result = cloud_command(
        &state,
        source_machine,
        Some(actor.id),
        match op {
            AttachmentOp::Adopt => crate::fleet::CommandKind::WorktreeAdopt,
            AttachmentOp::Release => crate::fleet::CommandKind::WorktreeRelease,
        },
        serde_json::json!({ "target": body.target }),
        None,
    )
    .await
    .map_err(fleet_error_to_api)?;
    serde_json::from_value(result)
        .map_err(|error| ApiError::internal(format!("invalid {op:?} result: {error}")))
}

async fn perform_local_attachment(
    state: AppState,
    target: String,
    owner_session: String,
    op: AttachmentOp,
) -> Result<crate::git_operations::ManagedWorktree, ApiError> {
    let owner_machine = state.machine_id.to_string();
    match op {
        AttachmentOp::Adopt => {
            perform_worktree_adoption(state, target, owner_session, owner_machine).await
        }
        AttachmentOp::Release => {
            perform_attachment_release(state, target, owner_session, owner_machine).await
        }
    }
}

/// a participant's verified session asking its coordinator to adopt or release
/// a tree on another machine. the paired machine vouches only for its own
/// sessions.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorktreeAttachmentRelay {
    pub(super) op: AttachmentOp,
    pub(super) target: String,
    pub(super) machine: String,
    pub(super) actor: crate::authorization::Actor,
}

pub(super) async fn worktree_attachment_relay_handler(
    State(state): State<AppState>,
    Extension(carrier): Extension<crate::authorization::Actor>,
    axum::Json(relay): axum::Json<WorktreeAttachmentRelay>,
) -> Result<axum::Json<crate::git_operations::ManagedWorktree>, ApiError> {
    let source = carrier.machine_id.as_deref();
    if !state.coordinator
        || state.participant
        || carrier.kind != crate::authorization::ActorKind::Service
        || source != Some(carrier.id.as_str())
        || relay.actor.machine_id.as_deref() != source
    {
        return Err(ApiError::forbidden("invalid worktree attachment relay"));
    }
    let source_machine = resolve_preview_machine_reference(&state, &relay.machine).await?;
    if source_machine == state.machine_id.as_ref() {
        return perform_federated_attachment(state, relay.op, relay.target, relay.actor)
            .await
            .map(axum::Json);
    }
    let Some(peer) = linked_attachment_peer(&state, &source_machine).await? else {
        return Err(ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: format!(
                "machine `{source_machine}` has no federation link to the coordinator; nothing was sent"
            ),
        });
    };
    attach_on_peer(&peer, relay.op, relay.target, relay.actor)
        .await
        .map(axum::Json)
}

async fn linked_attachment_peer(
    state: &AppState,
    machine_id: &str,
) -> Result<Option<Arc<federation::PeerFanout>>, ApiError> {
    let Some(peer) = state.peers.read().await.get(machine_id).cloned() else {
        return Ok(None);
    };
    if !peer.is_online() {
        return Err(ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: format!("peer {} is offline", peer.machine_id),
        });
    }
    Ok(Some(peer))
}

// the link carries the caller's verified identity; the peer checks custody.
async fn attach_on_peer(
    peer: &Arc<federation::PeerFanout>,
    op: AttachmentOp,
    target: String,
    actor: crate::authorization::Actor,
) -> Result<crate::git_operations::ManagedWorktree, ApiError> {
    let kind = match op {
        AttachmentOp::Adopt => crate::fleet::CommandKind::WorktreeAdopt,
        AttachmentOp::Release => crate::fleet::CommandKind::WorktreeRelease,
    };
    let result = peer_request(
        peer,
        Duration::from_millis(kind.wait_timeout_ms()),
        move |request_id| match op {
            AttachmentOp::Adopt => FedServerMsg::AuthorizedWorktreeAdopt {
                actor,
                request_id,
                target,
            },
            AttachmentOp::Release => FedServerMsg::AuthorizedWorktreeRelease {
                actor,
                request_id,
                target,
            },
        },
    )
    .await
    .map_err(|error| ApiError {
        status: StatusCode::BAD_GATEWAY,
        message: String::from(error),
    })?
    .payload
    .ok_or_else(|| ApiError::internal("peer did not return an attachment result"))?;
    serde_json::from_value(result)
        .map_err(|error| ApiError::internal(format!("invalid {op:?} result: {error}")))
}

pub(super) async fn worktree_adopt_remote_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<WorktreeAdoptRemoteBody>,
) -> Result<axum::Json<crate::git_operations::ManagedWorktree>, ApiError> {
    require_cloud_sidecar(&headers)?;
    if actor.kind != crate::authorization::ActorKind::Service
        || actor.id != body.owner_machine
        || !crate::session_id::is_canonical(&body.owner_session)
        || body.owner_machine == state.machine_id.as_ref()
    {
        return Err(ApiError::forbidden(
            "adoption owner must match the authenticated issuing machine",
        ));
    }
    crate::paths::validate_machine_id(&body.owner_machine)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    perform_worktree_adoption(state, body.target, body.owner_session, body.owner_machine)
        .await
        .map(axum::Json)
}

pub(super) async fn worktree_authority_handler(
    State(state): State<AppState>,
    Extension(service): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<WorktreeAuthorityBody>,
) -> Result<axum::Json<crate::authorization::Actor>, ApiError> {
    require_cloud_sidecar(&headers)?;
    if service.kind != crate::authorization::ActorKind::Service || service.id != body.machine_id {
        return Err(ApiError::forbidden(
            "authority resource must belong to the requesting machine",
        ));
    }
    crate::paths::validate_machine_id(&body.machine_id)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let actor = tokio::task::spawn_blocking(move || {
        let actor = crate::authorization::current_owned_session_actor(
            &id,
            state.machine_id.as_ref(),
            session::now_ms(),
        )?;
        let decision = crate::authorization::authorize(
            &actor,
            crate::authorization::Action::WorkspaceWrite,
            &crate::authorization::Resource::worktree(
                body.worktree_id,
                Some(body.project_id),
                Some(body.machine_id),
            ),
            session::now_ms(),
        );
        if !decision.allowed {
            bail!("worktree authority denied: {}", decision.reason);
        }
        Ok(actor)
    })
    .await
    .map_err(|error| ApiError::internal(format!("authority worker: {error}")))?
    .map_err(|error: anyhow::Error| {
        ApiError::forbidden(format!("worktree authority: {error:#}"))
    })?;
    Ok(axum::Json(actor))
}

/// where a retired tree's files and snapshot went, so a failed adoption of its
/// old path names the recovery location instead of only "no such path".
fn retired_tree_note(path: &std::path::Path, machine: &str) -> Option<String> {
    // an absent unrelated checkout must not hide the recovery location.
    let projects = crate::projects::configured_projects_present(Some(machine)).ok()?;
    for project in projects
        .into_iter()
        .filter(|project| project.git_root.is_some())
    {
        let Ok(service) =
            crate::git_operations::GitOperations::resolve(project, machine, "adoption")
        else {
            continue;
        };
        let Ok(listed) = service.list_managed() else {
            continue;
        };
        for managed in listed {
            if std::path::Path::new(&managed.canonical_path) != path {
                continue;
            }
            let Some(receipt) = managed.retirement else {
                continue;
            };
            let files = if receipt.retains_files {
                format!("its files are archived at {}/tree", receipt.entry_path)
            } else {
                format!("its source was retired to {}/tree", receipt.entry_path)
            };
            let refs = if managed.safety_refs.is_empty() {
                format!("refs/recovery/worktrees/{}", managed.managed_worktree_id)
            } else {
                managed.safety_refs.join(", ")
            };
            return Some(format!(
                "the tree was released ({}); {files}; uncommitted tracked edits are snapshotted in {refs} of the repository",
                managed.managed_worktree_id
            ));
        }
    }
    None
}

pub(super) fn resolve_adoption_source(
    target: &str,
    machine: &str,
) -> Result<(crate::git_operations::GitOperations, PathBuf)> {
    if target.is_empty()
        || target.len() > 4096
        || target.bytes().any(|byte| byte.is_ascii_control())
    {
        bail!("invalid existing worktree target");
    }
    if target.starts_with("wt_") {
        // an absent checkout holds no ledger row, so it is skipped; a root
        // that is present but unreadable still fails, since it may hold the
        // target.
        let projects = crate::projects::configured_projects_present(Some(machine))?;
        let mut found = None;
        for project in projects
            .into_iter()
            .filter(|project| project.git_root.is_some())
        {
            let service =
                crate::git_operations::GitOperations::resolve(project, machine, "adoption")?;
            for managed in service.list_managed()? {
                if managed.managed_worktree_id == target {
                    if found.is_some() {
                        bail!("managed worktree identity is ambiguous");
                    }
                    found = Some((service.clone(), PathBuf::from(managed.canonical_path)));
                }
            }
        }
        return found.context("existing worktree id is absent from the source machine");
    }
    let path = PathBuf::from(crate::paths::expand_home(target));
    if !path.is_absolute() {
        bail!("existing worktree path must be absolute on the source machine");
    }
    let path = match fs::canonicalize(&path) {
        Ok(path) => path,
        Err(error) => {
            if let Some(retired) = retired_tree_note(&path, machine) {
                bail!(
                    "existing worktree root {} is gone: {retired}",
                    path.display()
                );
            }
            return Err(error).context("resolve existing worktree root");
        }
    };
    let project = crate::projects::configured_project_for_path(&path, Some(machine))?;
    let service = crate::git_operations::GitOperations::resolve(project, machine, "adoption")?;
    Ok((service, path))
}

async fn perform_worktree_adoption(
    state: AppState,
    target: String,
    owner_session: String,
    owner_machine: String,
) -> Result<crate::git_operations::ManagedWorktree, ApiError> {
    let runtime = tokio::runtime::Handle::current();
    adopt_worktree_with(state, target, move |state, source| {
        owner_authority(state, &runtime, source, &owner_session, &owner_machine)
    })
    .await
}

/// adopt on behalf of a session of the machine at the other end of an
/// authenticated federation link; the link vouches for the forwarded actor, so
/// no cloud round trip back to the owner is needed.
pub(super) async fn perform_federated_attachment(
    state: AppState,
    op: AttachmentOp,
    target: String,
    actor: crate::authorization::Actor,
) -> Result<crate::git_operations::ManagedWorktree, ApiError> {
    if actor.kind != crate::authorization::ActorKind::AgentSession
        || !crate::session_id::is_canonical(&actor.id)
        || actor.machine_id.is_none()
        || actor.machine_id.as_deref() == Some(state.machine_id.as_ref())
    {
        return Err(ApiError::forbidden(
            "a federated attachment requires a verified session of the sending machine",
        ));
    }
    match op {
        AttachmentOp::Adopt => {
            adopt_worktree_with(state, target, move |_, _| Ok(actor.clone())).await
        }
        AttachmentOp::Release => tokio::task::spawn_blocking(move || {
            let (_, path) = resolve_adoption_source(&target, state.machine_id.as_ref())?;
            crate::worktree_lifecycle::release_own_attachment_as(&path, || Ok(actor))
        })
        .await
        .map_err(|error| ApiError::internal(format!("release worker: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("attachment release: {error:#}"))),
    }
}

async fn adopt_worktree_with(
    state: AppState,
    target: String,
    mut verify_owner: impl FnMut(
        &AppState,
        &crate::git_operations::ManagedWorktree,
    ) -> Result<crate::authorization::Actor>
    + Send
    + 'static,
) -> Result<crate::git_operations::ManagedWorktree, ApiError> {
    tokio::task::spawn_blocking(move || {
        let (service, path) = resolve_adoption_source(&target, state.machine_id.as_ref())?;
        service.adopt_existing(&path, |source| verify_owner(&state, source))
    })
    .await
    .map_err(|error| ApiError::internal(format!("adoption worker: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("worktree adoption: {error:#}")))
}

/// the owner's current authority over `source`: read locally when this machine
/// owns the session, otherwise refreshed on the owner through `worktree-authority`.
pub(super) fn owner_authority(
    state: &AppState,
    runtime: &tokio::runtime::Handle,
    source: &crate::git_operations::ManagedWorktree,
    owner_session: &str,
    owner_machine: &str,
) -> Result<crate::authorization::Actor> {
    let actor = if owner_machine == state.machine_id.as_ref() {
        crate::authorization::current_owned_session_actor(
            owner_session,
            owner_machine,
            session::now_ms(),
        )?
    } else {
        let result = runtime.block_on(cloud_command(
            state,
            owner_machine.to_string(),
            Some(owner_session.to_string()),
            crate::fleet::CommandKind::WorktreeAuthority,
            serde_json::to_value(WorktreeAuthorityBody {
                worktree_id: source.managed_worktree_id.clone(),
                project_id: source.project_id.clone(),
                machine_id: source.machine_id.clone(),
            })?,
            None,
        ))?;
        serde_json::from_value::<crate::authorization::Actor>(result)?
    };
    if actor.id != owner_session || actor.machine_id.as_deref() != Some(owner_machine) {
        bail!("authority response does not match the session's owner");
    }
    Ok(actor)
}

pub(super) async fn worktree_release_remote_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<WorktreeAdoptRemoteBody>,
) -> Result<axum::Json<crate::git_operations::ManagedWorktree>, ApiError> {
    require_cloud_sidecar(&headers)?;
    if actor.kind != crate::authorization::ActorKind::Service
        || actor.id != body.owner_machine
        || !crate::session_id::is_canonical(&body.owner_session)
        || body.owner_machine == state.machine_id.as_ref()
    {
        return Err(ApiError::forbidden(
            "release owner must match the authenticated issuing machine",
        ));
    }
    crate::paths::validate_machine_id(&body.owner_machine)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    perform_attachment_release(state, body.target, body.owner_session, body.owner_machine)
        .await
        .map(axum::Json)
}

async fn perform_attachment_release(
    state: AppState,
    target: String,
    owner_session: String,
    owner_machine: String,
) -> Result<crate::git_operations::ManagedWorktree, ApiError> {
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let (service, path) = resolve_adoption_source(&target, state.machine_id.as_ref())?;
        let source = service
            .find_managed_by_path(&path)?
            .context("path is not a managed worktree")?;
        crate::worktree_lifecycle::release_own_attachment_as(&path, || {
            owner_authority(&state, &runtime, &source, &owner_session, &owner_machine)
        })
    })
    .await
    .map_err(|error| ApiError::internal(format!("release worker: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("attachment release: {error:#}")))
}

/// `GET /api/worktrees/{id}/diff` — working-tree diff for one tree.
#[utoipa::path(get, path = "/api/worktrees/{id}/diff", tag = "projects",
    params(("id" = String, Path, description = "worktree id"), WorktreeDiffQuery),
    responses((status = 200, body = crate::turns::ChangeSet), (status = 400, description = "unsupported diff scope"), (status = 404, description = "no such worktree")))]
pub(super) async fn worktree_diff_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(q): Query<WorktreeDiffQuery>,
    Path(id): Path<String>,
) -> Result<axum::Json<crate::turns::ChangeSet>, ApiError> {
    let sessions = gather_live_sessions(&state, SessionKindFilter::Worker).await;
    let projects = combined_projects(&state).await;
    let worktree = crate::worktrees::find_worktree(&id, &projects, &sessions)
        .or(find_peer_inventory_worktree(&state, &id).await)
        .ok_or_else(|| ApiError::not_found(format!("no worktree {id}")))?;
    let machine_id = worktree
        .machine_id
        .clone()
        .unwrap_or_else(|| state.machine_id.to_string());
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::worktree(
            &worktree.worktree_id,
            Some(worktree.project_id.clone()),
            Some(machine_id.clone()),
        ),
    )?;
    if machine_id != state.machine_id.as_ref() {
        let mut args = serde_json::json!({ "resource_id": id, "patches": q.patches });
        args["scope"] = serde_json::json!(q.scope);
        if let Some(path) = &q.path {
            args["path"] = serde_json::json!(path);
        }
        let body = fetch_remote_target(
            &state,
            crate::fleet::CapabilityTarget {
                machine_id,
                session_id: None,
            },
            crate::fleet::CapabilityFetchKind::WorktreeDiff,
            args,
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return Ok(axum::Json(redact_response(body)?));
    }
    // the GUI polls this in bursts and the diff costs hundreds of ms; coalesce
    // concurrent/near-repeat polls onto one computation. the whole resolve+diff
    // is inside the cache, so a cache hit does no session-gathering or diffing.
    let cache_key = format!("wt:{id}:{:?}:{:?}:{}", q.scope, q.path, q.patches);
    let body = state
        .diff_cache
        .get_or_try(&cache_key, move || async move {
            let path = worktree.path.clone();
            let target_branch = worktree.target_branch.clone();
            let diff_id = id.clone();
            tokio::task::spawn_blocking(move || match q.scope {
                WorktreeDiffScope::WorkingTree => crate::turns::worktree_change_set(
                    &diff_id,
                    FsPath::new(&path),
                    q.patches,
                    q.path.as_deref(),
                ),
                WorktreeDiffScope::Target | WorktreeDiffScope::Branch => {
                    crate::turns::worktree_target_change_set(
                        &diff_id,
                        FsPath::new(&path),
                        target_branch.as_deref(),
                        q.patches,
                        q.path.as_deref(),
                        matches!(q.scope, WorktreeDiffScope::Branch),
                    )
                }
            })
            .await
            .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
            .map_err(|e| ApiError::not_found(format!("{e:#}")))
        })
        .await?;
    Ok(axum::Json(redact_response((*body).clone())?))
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct WorktreeGitQuery {
    #[serde(default = "default_git_history_limit")]
    pub(super) limit: usize,
    #[serde(default)]
    pub(super) remote: bool,
}

fn default_git_history_limit() -> usize {
    12
}

/// `GET /api/worktrees/{id}/git` — status, upstream divergence, and recent
/// commit history for the selected worktree.
#[utoipa::path(get, path = "/api/worktrees/{id}/git", tag = "projects",
    params(("id" = String, Path, description = "worktree id"), WorktreeGitQuery),
    responses((status = 200, body = crate::worktrees::WorktreeGitOverview), (status = 404, description = "no such worktree")))]
pub(super) async fn worktree_git_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(q): Query<WorktreeGitQuery>,
    Path(id): Path<String>,
) -> Result<axum::Json<crate::worktrees::WorktreeGitOverview>, ApiError> {
    let sessions = gather_live_sessions(&state, SessionKindFilter::Worker).await;
    let projects = combined_projects(&state).await;
    let worktree = crate::worktrees::find_worktree(&id, &projects, &sessions)
        .or(find_peer_inventory_worktree(&state, &id).await)
        .ok_or_else(|| ApiError::not_found(format!("no worktree {id}")))?;
    let machine_id = worktree
        .machine_id
        .clone()
        .unwrap_or_else(|| state.machine_id.to_string());
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::worktree(
            &worktree.worktree_id,
            Some(worktree.project_id.clone()),
            Some(machine_id.clone()),
        ),
    )?;
    if machine_id != state.machine_id.as_ref() {
        let body = fetch_remote_target(
            &state,
            crate::fleet::CapabilityTarget {
                machine_id,
                session_id: None,
            },
            crate::fleet::CapabilityFetchKind::WorktreeGit,
            serde_json::json!({ "resource_id": id, "limit": q.limit, "remote": q.remote }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return Ok(axum::Json(redact_response(body)?));
    }
    let path = worktree.path;
    if q.remote {
        // every client's Code view polls this; serve one origin probe per window.
        let limit = q.limit.clamp(1, 50);
        let overview = state
            .remote_git_cache
            .get_or_try(&format!("{limit}:{path}"), move || async move {
                tokio::task::spawn_blocking(move || {
                    crate::worktrees::remote_git_overview(FsPath::new(&path), limit)
                })
                .await
                .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
                .map_err(|e| ApiError::not_found(format!("{e:#}")))
            })
            .await?;
        if worktree.kind == crate::worktrees::WorktreeKind::Primary {
            let repo_id = projects
                .iter()
                .find(|p| p.project_id == worktree.project_id)
                .and_then(|p| p.root_commit.as_deref())
                .filter(|r| !r.is_empty())
                .unwrap_or(&worktree.project_id);
            state
                .sync_writer
                .write_project_git_overview(&worktree.project_id, &machine_id, repo_id, &overview)
                .await;
        }
        return Ok(axum::Json((*overview).clone()));
    }
    let overview = tokio::task::spawn_blocking(move || {
        crate::worktrees::git_overview(FsPath::new(&path), q.limit)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(overview))
}

const PROJECT_GIT_OVERVIEW_COMMIT_LIMIT: usize = 30;
const PROJECT_GIT_OVERVIEW_INTERVAL: Duration = Duration::from_secs(60);
const PROJECT_GIT_OVERVIEW_STALE_REFRESH: Duration = Duration::from_secs(300);
const PROJECT_GIT_OVERVIEW_FAILURE_BACKOFF: Duration = Duration::from_secs(15 * 60);

fn project_overview_sync_deferred(quiet_active: bool, failed_elapsed: Option<Duration>) -> bool {
    quiet_active
        || failed_elapsed.is_some_and(|elapsed| elapsed < PROJECT_GIT_OVERVIEW_FAILURE_BACKOFF)
}

fn fresh_project_overview(checked_at_ms: u64, now_ms: u64) -> bool {
    now_ms
        .checked_sub(checked_at_ms)
        .is_some_and(|age| age < PROJECT_GIT_OVERVIEW_STALE_REFRESH.as_millis() as u64)
}

/// Materialize each local primary repository's remote default-branch history
/// and 24-hour commit pace into Zero so every GUI client renders the Code tab
/// immediately without waiting on REST fetches.
pub(super) async fn project_git_overview_loop(state: AppState) {
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut last_synced: HashMap<String, (crate::worktrees::RemoteHead, Instant)> = HashMap::new();
    let mut shared_checks = HashMap::new();
    let mut last_failed: HashMap<String, Instant> = HashMap::new();
    let mut tick = tokio::time::interval(PROJECT_GIT_OVERVIEW_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if crate::windows::quiet_active() {
            continue;
        }
        let self_machine = state.machine_id.to_string();
        let machine_for_scan = self_machine.clone();
        let projects = tokio::task::spawn_blocking(move || {
            if let Err(error) = crate::worktrees::reap_git_overview_attempts() {
                tracing::debug!("reap interrupted git overviews: {error:#}");
            }
            crate::projects::configured_projects(Some(&machine_for_scan))
        })
        .await
        .unwrap_or_default();

        let now = crate::session::now_ms();
        let mut peer_overviews = HashMap::new();
        if state.participant && crate::cloud_outbox::is_policy_off() {
            shared_checks.retain(|_, checked| fresh_project_overview(*checked, now));
            for (repo, checked) in state
                .sync_writer
                .peer_git_overview_checks(
                    &self_machine,
                    now.saturating_sub(PROJECT_GIT_OVERVIEW_STALE_REFRESH.as_millis() as u64),
                )
                .await
            {
                if fresh_project_overview(checked, now) {
                    let latest = shared_checks.entry(repo).or_default();
                    *latest = (*latest).max(checked);
                }
            }
            let missing: std::collections::BTreeSet<_> = projects
                .iter()
                .filter(|project| {
                    !project_overview_sync_deferred(
                        false,
                        last_failed.get(&project.project_id).map(Instant::elapsed),
                    )
                })
                .filter_map(|project| project.root_commit.as_deref())
                .filter(|repo| !shared_checks.contains_key(*repo))
                .collect();
            if !missing.is_empty()
                && !crate::windows::quiet_active()
                && state.fleet_registry.current().await.is_some()
            {
                let client = crate::fleet::Client::new(state.fleet_registry.clone());
                let ids: Vec<_> = missing.iter().take(200).copied().collect();
                if let Ok(overviews) = client.project_git_overviews(&ids, now + 4_000).await {
                    peer_overviews = overviews;
                }
            }
        } else {
            shared_checks.clear();
        }

        for project in projects {
            let Some(git_root) = project.git_root.clone() else {
                continue;
            };
            if project_overview_sync_deferred(
                crate::windows::quiet_active(),
                last_failed.get(&project.project_id).map(Instant::elapsed),
            ) {
                continue;
            }
            let repo_id = project
                .root_commit
                .as_deref()
                .filter(|r| !r.is_empty())
                .unwrap_or(&project.project_id);
            if shared_checks
                .get(repo_id)
                .is_some_and(|checked| fresh_project_overview(*checked, crate::session::now_ms()))
            {
                continue;
            }
            if let Some(peer) = peer_overviews.remove(repo_id)
                && fresh_project_overview(peer.checked_at_ms, crate::session::now_ms())
            {
                let checked_at_ms = peer.checked_at_ms;
                let overview = crate::worktrees::remote_overview(
                    peer.branch,
                    peer.head,
                    checked_at_ms,
                    peer.commits,
                    peer.pace,
                );
                if state
                    .sync_writer
                    .reuse_project_git_overview(
                        &project.project_id,
                        &self_machine,
                        repo_id,
                        &overview,
                    )
                    .await
                {
                    shared_checks.insert(repo_id.to_string(), checked_at_ms);
                    continue;
                }
            }
            let prev = last_synced.get(&project.project_id).cloned();
            let path = git_root.clone();
            let result = tokio::task::spawn_blocking(move || {
                let head = crate::worktrees::remote_head(FsPath::new(&path))?;
                if let Some((prev_head, prev_at)) = prev
                    && prev_head == head
                    && prev_at.elapsed() < PROJECT_GIT_OVERVIEW_STALE_REFRESH
                {
                    return Ok(None);
                }
                let overview = crate::worktrees::remote_git_overview_for_head(
                    FsPath::new(&path),
                    PROJECT_GIT_OVERVIEW_COMMIT_LIMIT,
                    &head,
                )?;
                Ok::<_, anyhow::Error>(Some((head, overview)))
            })
            .await;

            match result {
                Ok(Ok(Some((head, overview)))) => {
                    last_failed.remove(&project.project_id);
                    state
                        .sync_writer
                        .write_project_git_overview(
                            &project.project_id,
                            &self_machine,
                            repo_id,
                            &overview,
                        )
                        .await;
                    last_synced.insert(project.project_id, (head, Instant::now()));
                }
                Ok(Ok(None)) => {
                    last_failed.remove(&project.project_id);
                }
                Ok(Err(err)) => {
                    tracing::debug!(
                        project_id = %project.project_id,
                        "project git overview sync skipped: {err:#}"
                    );
                    last_failed.insert(project.project_id, Instant::now());
                }
                Err(err) => {
                    tracing::debug!(
                        project_id = %project.project_id,
                        "project git overview task join error: {err}"
                    );
                    last_failed.insert(project.project_id, Instant::now());
                }
            }
        }
    }
}

/// `GET /api/projects/{id}/servers` — discovered servers for the project.
#[utoipa::path(get, path = "/api/projects/{id}/servers", tag = "projects",
    params(("id" = String, Path, description = "project id")),
    responses((status = 200, body = Vec<crate::local_servers::LocalServerRecord>)))]
pub(super) async fn project_servers_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<Vec<LocalServerRecord>>, ApiError> {
    let project = combined_projects(&state)
        .await
        .into_iter()
        .find(|project| project.project_id == id)
        .ok_or_else(|| ApiError::not_found(format!("no project {id}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::project(
            &id,
            project
                .machine_id
                .or_else(|| Some(state.machine_id.to_string())),
        ),
    )?;
    let out = state
        .local_servers
        .read()
        .await
        .iter()
        .filter(|s| s.project_id.as_deref() == Some(id.as_str()))
        .cloned()
        .collect();
    Ok(axum::Json(out))
}

/// `GET /api/local-servers` — the most recent scan (cached).
#[utoipa::path(get, path = "/api/local-servers", tag = "projects",
    responses((status = 200, body = Vec<crate::local_servers::LocalServerRecord>)))]
pub(super) async fn local_servers_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<LocalServerRecord>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    Ok(axum::Json(state.local_servers.read().await.clone()))
}

/// `POST /api/local-servers/scan` — force a fresh scan, update the cache.
#[utoipa::path(post, path = "/api/local-servers/scan", tag = "projects",
    responses((status = 200, body = Vec<crate::local_servers::LocalServerRecord>)))]
pub(super) async fn local_servers_scan_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<LocalServerRecord>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let servers = run_scan(&state).await;
    apply_local_server_scan(&state, servers.clone()).await;
    Ok(axum::Json(servers))
}

/// `GET /api/sessions/{id}/servers` — servers for the session's project.
#[utoipa::path(get, path = "/api/sessions/{id}/servers", tag = "projects",
    params(("id" = String, Path, description = "session id")),
    responses((status = 200, body = Vec<crate::local_servers::LocalServerRecord>)))]
pub(super) async fn session_servers_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<Vec<LocalServerRecord>>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    let id_for_local = id.clone();
    let local = tokio::task::spawn_blocking(move || session::load_record(&id_for_local))
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?;

    let cwd_and_machine = match local {
        Ok(r) => Some((r.cwd, r.machine_id)),
        Err(_) => remote_session_record(&state, &id)
            .await
            .map(|(r, _live)| (r.cwd, r.machine_id)),
    };
    let Some((cwd, machine_id)) = cwd_and_machine else {
        return Err(ApiError::not_found(format!("no session {id}")));
    };

    let project_id = ProjectRecord::derive(FsPath::new(&cwd), machine_id.as_deref()).project_id;
    let out = state
        .local_servers
        .read()
        .await
        .iter()
        .filter(|s| s.project_id.as_deref() == Some(project_id.as_str()))
        .cloned()
        .collect();
    Ok(axum::Json(out))
}

/// Idle gap left between dev-server scans. A scan over many listeners takes
/// several seconds; this gap is applied *after* each scan completes so the
/// loop never runs back-to-back (which a fixed `interval` shorter than the
/// scan time would, via `MissedTickBehavior::Burst`).
const SCAN_IDLE_GAP: Duration = Duration::from_secs(20);

/// How long a previously-detected local server is retained after a scan stops
/// seeing it. A heavy dev server busy serving proxied traffic can miss the
/// scan's TCP-gate/HTTP probe (or `lsof` itself can hiccup under load and return
/// nothing), and a wholesale cache replace would drop the site mid-load — every
/// in-flight proxy request then 404s ("no such live site"). Holding a port for a
/// few missed scans past its `last_seen_ms` smooths those transient misses while
/// still dropping a genuinely-stopped server within a bounded window.
const SCAN_GRACE: Duration = Duration::from_secs(75);

/// Run one local-server scan off the request path (it shells out to `lsof` +
/// HTTP probes), excluding Team Machine's daemon and capability listeners. The `scan_lock`
/// coalesces concurrent callers (background loop + any `POST .../scan`) onto
/// one scan at a time so probe threads never multiply.
async fn run_scan(state: &AppState) -> Vec<LocalServerRecord> {
    let _guard = state.scan_lock.lock().await;
    let machine_id = state.machine_id.to_string();
    let self_port = state.self_port.load(std::sync::atomic::Ordering::SeqCst);
    let scanner = Arc::clone(&state.local_server_scanner);
    let previous = state.local_servers.read().await.clone();
    tokio::task::spawn_blocking(move || {
        let Ok(Some(_window)) =
            crate::windows::BackgroundWindow::try_acquire("local server discovery")
        else {
            return previous;
        };
        let exclude = [
            self_port,
            crate::commands::daemon_tunnel::CAPABILITY_SIDECAR_PORT,
        ];
        scanner
            .lock()
            .expect("local server scanner lock poisoned")
            .scan(&exclude, Some(&machine_id))
    })
    .await
    .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LocalServerDelta {
    Started(LocalServerRecord),
    Updated(LocalServerRecord),
    Stopped {
        server_id: String,
        machine_id: Option<String>,
    },
}

/// Merge a fresh scan with the previous cache, carrying forward any server the
/// scan missed this cycle that was seen within [`SCAN_GRACE`]. Fresh records win
/// (they refresh `last_seen_ms` and any changed fields); a missed server keeps
/// its old record — and thus its old `last_seen_ms` — so the grace is measured
/// from the last *real* detection and it eventually drops if it stays gone.
pub(super) fn merge_scan_with_grace(
    previous: &[LocalServerRecord],
    fresh: Vec<LocalServerRecord>,
    now_ms: u64,
) -> Vec<LocalServerRecord> {
    let fresh_ports: HashSet<u16> = fresh.iter().map(|s| s.port).collect();
    let grace_ms = SCAN_GRACE.as_millis() as u64;
    let mut out = fresh;
    for prev in previous {
        if fresh_ports.contains(&prev.port) {
            continue;
        }
        if now_ms.saturating_sub(prev.last_seen_ms) <= grace_ms {
            out.push(prev.clone());
        }
    }
    out.sort_by_key(|s| s.port);
    out
}

pub(super) fn local_server_deltas(
    old: &[LocalServerRecord],
    new: &[LocalServerRecord],
) -> Vec<LocalServerDelta> {
    let old_by_id: HashMap<&str, &LocalServerRecord> =
        old.iter().map(|s| (s.server_id.as_str(), s)).collect();
    let new_by_id: HashMap<&str, &LocalServerRecord> =
        new.iter().map(|s| (s.server_id.as_str(), s)).collect();

    let mut out = Vec::new();
    for server in new {
        match old_by_id.get(server.server_id.as_str()) {
            None => out.push(LocalServerDelta::Started(server.clone())),
            Some(previous) if local_server_changed(previous, server) => {
                out.push(LocalServerDelta::Updated(server.clone()));
            }
            Some(_) => {}
        }
    }
    for server in old {
        if !new_by_id.contains_key(server.server_id.as_str()) {
            out.push(LocalServerDelta::Stopped {
                server_id: server.server_id.clone(),
                machine_id: server.machine_id.clone(),
            });
        }
    }
    out
}

fn local_server_changed(old: &LocalServerRecord, new: &LocalServerRecord) -> bool {
    old.server_id != new.server_id
        || old.machine_id != new.machine_id
        || old.project_id != new.project_id
        || old.pid != new.pid
        || old.cwd != new.cwd
        || old.scheme != new.scheme
        || old.host != new.host
        || old.port != new.port
        || old.framework != new.framework
        || old.name != new.name
        || old.url != new.url
        || old.bundle_url != new.bundle_url
        || old.hmr_url != new.hmr_url
}

async fn apply_local_server_scan(state: &AppState, servers: Vec<LocalServerRecord>) {
    let deltas = {
        let mut cache = state.local_servers.write().await;
        // retain recently-seen servers the scan transiently missed (SCAN_GRACE)
        // so a busy/slow dev server doesn't flap out of the cache and 404 the proxy.
        let merged = merge_scan_with_grace(&cache, servers, events::now_ms());
        let deltas = local_server_deltas(&cache, &merged);
        *cache = merged;
        deltas
    };

    for delta in deltas {
        let seq = next_global_seq(state);
        let event = match delta {
            LocalServerDelta::Started(server) => WsEvent::LocalServerStarted {
                seq,
                origin_machine_id: server.machine_id.clone(),
                server,
            },
            LocalServerDelta::Updated(server) => WsEvent::LocalServerUpdated {
                seq,
                origin_machine_id: server.machine_id.clone(),
                server,
            },
            LocalServerDelta::Stopped {
                server_id,
                machine_id,
            } => WsEvent::LocalServerStopped {
                seq,
                origin_machine_id: machine_id,
                server_id,
            },
        };
        let _ = state.global_tx.send(Arc::new(event));
    }
}

pub(super) fn next_global_seq(state: &AppState) -> u64 {
    state
        .global_seq
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        + 1
}

/// Periodically refresh the local dev-server scan cache. The first scan runs
/// immediately (so the cache warms within one scan duration of startup),
/// then a fixed [`SCAN_IDLE_GAP`] is left *after* each scan completes — so a
/// long scan can never make the loop run continuously.
pub(super) async fn local_server_scan_loop(state: AppState, self_port: u16) {
    state
        .self_port
        .store(self_port, std::sync::atomic::Ordering::SeqCst);
    loop {
        let servers = run_scan(&state).await;
        apply_local_server_scan(&state, servers).await;
        time::sleep(SCAN_IDLE_GAP).await;
    }
}

#[cfg(test)]
mod project_git_overview_loop_tests {
    use super::*;

    #[tokio::test]
    async fn git_overview_reuses_peer_payload_and_preserves_newer_manual_refresh() {
        let store = tempfile::tempdir().unwrap();
        let engine = Arc::new(crate::sync::SyncEngine::open(store.path().to_path_buf()).unwrap());
        let writer = crate::sync::writer::SyncWriter::new(engine.clone());
        let now = crate::session::now_ms();
        let overview = crate::worktrees::WorktreeGitOverview {
            remote: Some(crate::worktrees::RemoteGitSource {
                name: "origin".into(),
                checked_at_ms: now - 1,
            }),
            branch: "main".into(),
            head: "a".repeat(40),
            upstream: None,
            ahead: None,
            behind: None,
            dirty: crate::worktrees::WorktreeDirtySummary::unavailable(),
            additions: 0,
            deletions: 0,
            commits: vec![crate::worktrees::GitCommitSummary {
                sha: "a".repeat(40),
                short_sha: "a".repeat(10),
                subject: "Publish".into(),
                author: "T".into(),
                authored_at_ms: now - 5_000,
                committed_at_ms: now - 5_000,
                landed_at_ms: Some(now - 3_000),
                sessions: vec!["fixture".into()],
            }],
            pace: vec![crate::worktrees::GitPacePoint {
                committed_at_ms: now - 5_000,
                sessions: vec!["fixture".into()],
            }],
        };
        let repo_id = "b".repeat(40);
        assert!(
            writer
                .write_project_git_overview("peer-project", "peer", &repo_id, &overview)
                .await
        );
        let mut local = overview.clone();
        local.remote.as_mut().unwrap().checked_at_ms = now - 2;
        assert!(
            writer
                .write_project_git_overview("self-project", "self", "self-repo", &local)
                .await
        );
        let checks = writer.peer_git_overview_checks("self", now - 120_000).await;
        assert_eq!(checks.len(), 1);
        assert!(fresh_project_overview(checks[&repo_id], now));
        assert!(!fresh_project_overview(checks[&repo_id], now + 600_000));
        assert!(
            writer
                .reuse_project_git_overview("self-project", "self", &repo_id, &overview)
                .await
        );
        let rows = engine
            .sql(
                crate::sync::NAMESPACE,
                "SELECT commits, pace FROM project_git_overview WHERE project_id = 'self-project'",
                &[],
            )
            .await
            .unwrap();
        for (column, expected) in [
            ("commits", serde_json::json!(overview.commits)),
            ("pace", serde_json::json!(overview.pace)),
        ] {
            let value = &rows[0][column];
            let actual = value
                .as_str()
                .map(|json| serde_json::from_str::<serde_json::Value>(json).unwrap())
                .unwrap_or_else(|| value.clone());
            assert_eq!(actual, expected);
        }

        let mut manual = overview.clone();
        manual.remote.as_mut().unwrap().checked_at_ms = now;
        manual.head = "c".repeat(40);
        assert!(
            writer
                .write_project_git_overview("self-project", "self", &repo_id, &manual)
                .await
        );
        assert!(
            writer
                .reuse_project_git_overview("self-project", "self", &repo_id, &overview)
                .await
        );
        let rows = engine.sql(crate::sync::NAMESPACE,
            "SELECT head, checked_at_ms FROM project_git_overview WHERE project_id = 'self-project'", &[]).await.unwrap();
        assert_eq!(rows[0]["head"].as_str(), Some(manual.head.as_str()));
        assert_eq!(rows[0]["checked_at_ms"].as_u64(), Some(now));
    }

    #[test]
    fn defers_during_quiet_and_within_failure_backoff() {
        assert!(project_overview_sync_deferred(true, None));
        assert!(project_overview_sync_deferred(
            false,
            Some(Duration::from_secs(60))
        ));
        assert!(!project_overview_sync_deferred(
            false,
            Some(PROJECT_GIT_OVERVIEW_FAILURE_BACKOFF)
        ));
        assert!(!project_overview_sync_deferred(false, None));
    }
}
