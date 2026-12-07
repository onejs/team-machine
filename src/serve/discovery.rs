use super::*;

// --- /api/scopes -----------------------------------------------------------

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ScopeSummary {
    pub(super) scope: String,
    session_count: usize,
}

#[utoipa::path(get, path = "/api/scopes", tag = "meta",
    responses((status = 200, body = Vec<ScopeSummary>)))]
pub(super) async fn scopes_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<ScopeSummary>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let mut records = tokio::task::spawn_blocking(|| {
        session::list_records(ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(ApiError::from)?;
    records.retain(|record| SessionKindFilter::Worker.matches(record.kind));

    let mut counts: HashMap<String, usize> = HashMap::new();
    for r in records {
        *counts.entry(r.scope).or_insert(0) += 1;
    }
    let mut out: Vec<ScopeSummary> = counts
        .into_iter()
        .map(|(scope, session_count)| ScopeSummary {
            scope,
            session_count,
        })
        .collect();
    out.sort_by(|a, b| a.scope.cmp(&b.scope));
    Ok(axum::Json(out))
}

// --- /api/search -----------------------------------------------------------

pub(super) async fn owner_search_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(mut request): axum::Json<crate::cli::SearchRequest>,
) -> Result<axum::Json<crate::commands::search::LocalSearchResult>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &crate::authorization::Resource::Network,
    )?;
    if (request.query.trim().is_empty() && !request.human) || request.query.chars().count() > 1_024
    {
        return Err(ApiError::bad_request("invalid search query"));
    }
    request.machine = None;
    request.all_machines = false;
    request.limit = request.limit.min(crate::commands::search::MAX_LIMIT);
    request.per_session = request.per_session.min(100);
    tokio::task::spawn_blocking(move || {
        crate::commands::search::execute_local(&request, state.sync_writer.search_index())
    })
    .await
    .map_err(|error| ApiError::internal(format!("search task join failed: {error}")))?
    .map(axum::Json)
    .map_err(ApiError::from)
}

/// `POST /api/fleet/spawn-preview` carries structured selectors in the signed
/// JSON body. Preview uses the actor-aware resolver with no launch, task,
/// worktree, round-robin cursor or state workspace writes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SpawnPreviewBody {
    pub(super) plan: federation::SpawnSpec,
    #[serde(default)]
    pub(super) automated: bool,
}

/// Selector-only means exactly that: a plan carrying a launch command, env,
/// prompt, task contents, worktree, or launch token is refused rather than having the
/// dangerous field quietly ignored.
pub(super) fn reject_forbidden_preview_fields(
    spec: &federation::SpawnSpec,
) -> Result<(), ApiError> {
    if let Some(task) = spec.task.as_deref() {
        paths::validate_task_id(task)
            .map_err(|error| ApiError::bad_request(format!("invalid preview task: {error:#}")))?;
    }
    let forbidden = [
        (!spec.command.is_empty()).then_some("command"),
        (!spec.env.is_empty()).then_some("env"),
        (!spec.carried_files.is_empty()).then_some("carried_files"),
        spec.prompt_override.is_some().then_some("prompt_override"),
        spec.task_record.is_some().then_some("task_record"),
        spec.worktree.is_some().then_some("worktree"),
        spec.launch_token.is_some().then_some("launch_token"),
    ]
    .into_iter()
    .flatten()
    .next();
    match forbidden {
        Some(field) => Err(ApiError::bad_request(format!(
            "spawn preview plan must not carry `{field}`; previews are selector-only and never carry secrets or write intent"
        ))),
        None => Ok(()),
    }
}

/// Validate a preview plan's options against the runner the canonical chooser
/// resolves, before the plan is serialized into a request body or accepted from one.
/// One validator (`validate_preview_options`) runs at every boundary — the CLI,
/// the requester daemon, and the target — so no boundary has a second policy.
/// The resolution here is read-only (no launch, no round-robin commit, no
/// task/worktree write); when it cannot resolve a runner the validator fails
/// closed on any option.
pub(super) fn validate_preview_options_for_spec(
    spec: &federation::SpawnSpec,
) -> Result<(), ApiError> {
    let schema = if preview_has_runner_selector(spec) {
        let cwd = spec.cwd.clone().unwrap_or_else(|| ".".to_string());
        let mut request = spawn_request_from_spec(spec);
        request.cwd = Some(std::path::PathBuf::from(&cwd));
        request.dry_run = true;
        let (resolved, _, _) =
            crate::commands::spawn::resolved_spawn_request_for_actor_with_commit(
                &request,
                false,
                &spec.actor,
                crate::machine::this_machine_id().as_deref(),
            )
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        resolved.runner.as_deref().and_then(|runner| {
            crate::config_engine::runtime_snapshot(std::path::Path::new(&cwd))
                .ok()
                .and_then(|snapshot| {
                    snapshot
                        .runners
                        .get(runner)
                        .map(|entry| entry.value.options.clone())
                })
        })
    } else {
        None
    };
    crate::commands::spawn::validate_preview_options(&spec.options, schema.as_ref())
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))
}

fn preview_has_runner_selector(spec: &federation::SpawnSpec) -> bool {
    !spec.who.is_empty() || spec.agent.is_some() || spec.runner.is_some() || spec.group.is_some()
}

/// Read-only carried-reference preflight for a preview: the same checkout
/// admission the launch's `materialize` enforces, run against the
/// already-mapped target cwd. The preview carries only home-relative paths,
/// never prompt bytes. A reference that would refuse the launch refuses the
/// preview as data; admitted paths ride the outcome so the dry-run reports
/// exactly what the launch would carry. t-mv06z916-1zxt0.
pub(super) fn preview_carried_paths_for(
    relative_paths: &[String],
    cwd: &str,
) -> Result<Vec<String>, String> {
    if relative_paths.is_empty() {
        return Ok(Vec::new());
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "carried files need target HOME".to_string())?;
    preview_carried_for_cwd(&home, cwd, relative_paths)
}

pub(super) fn preview_carried_for_cwd(
    home: &std::path::Path,
    cwd: &str,
    relative_paths: &[String],
) -> Result<Vec<String>, String> {
    // Canonicalize exactly like the launch's `materialize`, so a
    // case/normalization alias of the checkout refuses here the way it
    // refuses there instead of slipping through the prefix test.
    let home = home
        .canonicalize()
        .map_err(|error| format!("resolve target home: {error:#}"))?;
    let cwd_path = FsPath::new(cwd);
    let project_root = crate::commands::spawn::git_toplevel(cwd_path)
        .unwrap_or_else(|_| cwd_path.to_path_buf())
        .canonicalize()
        .map_err(|error| format!("resolve target checkout: {error:#}"))?;
    let primary_root = crate::scope::project_root(&project_root)
        .canonicalize()
        .map_err(|error| format!("resolve target primary checkout: {error:#}"))?;
    crate::commands::spawn_files::preview_carried_paths(
        &home,
        &project_root,
        &primary_root,
        relative_paths,
    )
    .map_err(|error| format!("{error:#}"))
}

/// The target's own read-only resolution, shared by the in-process requester
/// branch and the `/api/fleet/spawn-preview` route.
///
/// It maps and validates the cwd with the same helper the real launch uses,
/// then runs the SAME actor-aware resolver with `commit_round_robin = false`
/// and a `dry_run` request. A raw command (no agent/runner/group) is validated
/// for cwd only and claims no account, because its argv — which can carry
/// secrets — is never sent. Every refusal (cwd, delegation, model, account)
/// comes back as data, never a launch.
pub(super) fn preview_spawn_spec(
    spec: &federation::SpawnSpec,
    automated_launch: bool,
) -> crate::commands::spawn::SpawnPreviewOutcome {
    use crate::commands::spawn::SpawnPreviewOutcome;
    let machine = crate::machine::this_machine_id();
    let cwd = match resolve_spawn_cwd_on_target(
        spec.cwd.clone(),
        spec.source_home.as_deref(),
        spec.project.as_ref(),
        spec.cwd_implicit,
        spec.exec_explicit_cwd,
    ) {
        Ok(cwd) => cwd,
        Err(error) => {
            return SpawnPreviewOutcome {
                cwd: spec.cwd.clone().unwrap_or_default(),
                machine,
                refusal: Some(format!("{error:#}")),
                ..Default::default()
            };
        }
    };
    if spec.task.is_some() {
        let permission = machine
            .as_deref()
            .ok_or_else(|| ApiError::forbidden("machine identity is unavailable"))
            .and_then(|machine_id| {
                require_actor(
                    &spec.actor,
                    crate::authorization::Action::TaskRead,
                    &crate::authorization::Resource::machine(machine_id),
                )
            });
        if let Err(error) = permission {
            return SpawnPreviewOutcome {
                cwd: cwd.to_string_lossy().into_owned(),
                machine,
                refusal: Some(error.message),
                ..Default::default()
            };
        }
    }
    let task = match crate::commands::spawn::preview_spawn_task(&cwd, spec.task.as_deref()) {
        Ok(task) => task,
        Err(error) => {
            return SpawnPreviewOutcome {
                cwd: cwd.to_string_lossy().into_owned(),
                machine,
                refusal: Some(format!("{error:#}")),
                ..Default::default()
            };
        }
    };
    let cwd = cwd.to_string_lossy().into_owned();
    // The preview never sees prompt bytes, but the launch would carry these
    // references: preflight the same checkout admission here so a
    // reference-only refusal surfaces in the dry-run instead of at launch.
    let (carried, carried_refusal) = match preview_carried_paths_for(&spec.carried_paths, &cwd) {
        Ok(carried) => (carried, None),
        Err(refusal) => (Vec::new(), Some(refusal)),
    };
    if !preview_has_runner_selector(spec) {
        return SpawnPreviewOutcome {
            cwd,
            machine,
            task,
            unresolved: Some(
                "a raw command preview validates the cwd only and claims no account".to_string(),
            ),
            refusal: carried_refusal,
            carried,
            ..Default::default()
        };
    }
    let mut request = spawn_request_from_spec(spec);
    request.cwd = Some(PathBuf::from(&cwd));
    request.dry_run = true;
    // The plan never carries prompt text, only automated intent. Reflect it here
    // so the shared signed-out-login decision matches the real prompted launch
    // instead of admitting a signed-out account a worker would refuse.
    if automated_launch {
        request.prompt_override = Some(String::new());
    }
    let (resolved, trace, refusal) =
        match crate::commands::spawn::resolved_spawn_request_for_actor_with_commit(
            &request,
            false,
            &spec.actor,
            machine.as_deref(),
        ) {
            Ok(plan) => plan,
            Err(error) => {
                return SpawnPreviewOutcome {
                    cwd,
                    machine,
                    refusal: Some(format!("{error:#}")),
                    ..Default::default()
                };
            }
        };
    let model_env = crate::commands::spawn::spawn_model_environment(&resolved.env);
    let human = spec.actor.launch_kind().is_human();
    let source_refusal = if human {
        None
    } else {
        crate::launch_plan::enforce_blocked_models(
            &spec.source_blocked_models,
            &resolved.command,
            &model_env,
            false,
        )
        .err()
        .map(|error| format!("{error:#}"))
        .or_else(|| {
            crate::launch_plan::enforce_tier_rules_for_resolved(
                &spec.source_tier_rules,
                crate::tier_admission::TierCaller {
                    sizes: &spec.source_tier_sizes,
                    caller_size: spec.source_tier_caller_size,
                },
                &resolved.command,
                &resolved.env,
                spec.actor.has_operator_tier_authority() || request.continues_admitted_session(),
                spec.tier_authority.as_deref(),
                resolved.tier_via_named_agent,
            )
            .err()
            .map(|error| format!("{error:#}"))
        })
    };
    let compaction_support = match resolved.compaction_support() {
        Ok(support) => support,
        Err(error) => {
            return SpawnPreviewOutcome {
                cwd,
                machine,
                refusal: Some(format!("{error:#}")),
                ..Default::default()
            };
        }
    };
    let launched: std::collections::BTreeMap<String, crate::config_engine::OptionValue> = resolved
        .env
        .get("TM_RUNNER_OPTIONS")
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let selector = |key: &str| match launched.get(key) {
        Some(crate::config_engine::OptionValue::String(value)) => Some(value.clone()),
        _ => None,
    };
    SpawnPreviewOutcome {
        task,
        compact_at: resolved.compact_at,
        compaction_support: Some(compaction_support),
        cwd,
        machine,
        runner: resolved.runner.clone(),
        agent: resolved.agent.clone(),
        model: selector("model"),
        effort: selector("effort"),
        account: resolved
            .launch_account
            .as_ref()
            .map(SpawnPreviewOutcome::account_from),
        skipped_runners: SpawnPreviewOutcome::skips_from(&trace.skipped),
        selection: trace.report,
        // launch order is resolve, then source policy, then carried files:
        // the first refusal wins, and the admitted carry list still reports.
        refusal: refusal.or(source_refusal).or(carried_refusal),
        unresolved: None,
        carried,
    }
}

pub(super) async fn spawn_preview_target_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<SpawnPreviewBody>,
) -> Result<axum::Json<crate::commands::spawn::SpawnPreviewOutcome>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &crate::authorization::Resource::Network,
    )?;
    // The option/schema validation resolves the plan (config, env) and can
    // block, so it runs with the preview on the blocking lane.
    let outcome = tokio::task::spawn_blocking(move || preview_spawn_target(body))
        .await
        .map_err(|error| ApiError::internal(format!("spawn preview join failed: {error}")))??;
    Ok(axum::Json(outcome))
}

/// The target side of a spawn preview, whichever lane carried it: refuse any
/// field a preview must not carry, validate the selectors, then resolve.
pub(super) fn preview_spawn_target(
    body: SpawnPreviewBody,
) -> Result<crate::commands::spawn::SpawnPreviewOutcome, ApiError> {
    reject_forbidden_preview_fields(&body.plan)?;
    validate_preview_options_for_spec(&body.plan)?;
    Ok(preview_spawn_spec(&body.plan, body.automated))
}

/// `POST /api/spawn-preview` — the requester-side preview. Resolutions happen on
/// the machine that will run them: a reference to this machine is resolved here,
/// a peer is asked over the cloud capability lane. The target route is
/// `/api/fleet/spawn-preview`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SpawnPreviewLoopbackRequest {
    pub(super) machine: String,
    pub(super) plan: crate::commands::spawn::SpawnPreviewRequest,
}

pub(super) async fn spawn_preview_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<SpawnPreviewLoopbackRequest>,
) -> Result<axum::Json<Json>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &crate::authorization::Resource::Network,
    )?;
    let automated = body.plan.automated_launch;
    let source_cwd = std::path::PathBuf::from(&body.plan.source_cwd);
    let mut spec = body.plan.into_spec(actor.clone());
    reject_forbidden_preview_fields(&spec)?;
    // Refuse any option that is not a declared public selector, and refuse a
    // configured `!` command indirection, BEFORE the plan is serialized into
    // the cloud request body or a machine reference is resolved. The resolution can load
    // config and block, so it runs off the async worker lane.
    let validation_cwd = source_cwd.clone();
    spec = tokio::task::spawn_blocking(move || {
        let mut source_spec = spec.clone();
        source_spec.cwd = Some(validation_cwd.to_string_lossy().into_owned());
        validate_preview_options_for_spec(&source_spec)?;
        Ok::<_, ApiError>(spec)
    })
    .await
    .map_err(|error| {
        ApiError::internal(format!("spawn preview validation join failed: {error}"))
    })??;
    let machine_id = resolve_preview_machine_reference(&state, &body.machine).await?;
    if spec.source_blocked_models.is_empty() || spec.source_tier_rules.is_empty() {
        let config_cwd = source_cwd.as_path();
        if spec.source_blocked_models.is_empty() {
            spec.source_blocked_models = crate::policy::load_blocked_models_for(config_cwd)
                .map_err(|error| {
                    ApiError::bad_request(format!("load source-machine model policy: {error:#}"))
                })?;
        }
        if spec.source_tier_rules.is_empty() {
            let context = crate::tier_admission::tier_context_for_caller(config_cwd, &spec.actor)
                .map_err(|error| {
                ApiError::bad_request(format!("load source-machine tier policy: {error:#}"))
            })?;
            spec.source_tier_rules = context.rules;
            spec.source_tier_sizes = context.sizes;
            spec.source_tier_caller_size = context.caller_size;
        }
    }
    if machine_id == state.machine_id.as_ref() {
        let outcome = tokio::task::spawn_blocking(move || preview_spawn_spec(&spec, automated))
            .await
            .map_err(|error| ApiError::internal(format!("spawn preview join failed: {error}")))?;
        return Ok(axum::Json(
            serde_json::to_value(outcome).map_err(ApiError::from_serde)?,
        ));
    }
    // the preview takes the lane the spawn itself would: the peer's
    // federation socket when it is connected here, otherwise the cloud
    // capability lane.
    let peer = state
        .peers
        .read()
        .await
        .get(&machine_id)
        .filter(|peer| peer.is_online())
        .cloned();
    if let Some(peer) = peer {
        return peer_data_request(
            &peer,
            &actor,
            "__spawn_preview__",
            DataRequestKind::SpawnPreview,
            serde_json::json!({ "plan": spec, "automated": automated }),
        )
        .await
        .map(axum::Json)
        .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "preview spawn on peer"));
    }
    let plan = serde_json::to_string(&spec)
        .map_err(|error| ApiError::internal(format!("encode spawn preview plan: {error}")))?;
    fetch_remote_target::<Json>(
        &state,
        crate::fleet::CapabilityTarget {
            machine_id,
            session_id: None,
        },
        crate::fleet::CapabilityFetchKind::SpawnPreview,
        serde_json::json!({ "plan": plan, "automated": automated }),
        crate::fleet::MAX_FETCH_BODY_BYTES,
    )
    .await
    .map(axum::Json)
}

pub(super) async fn search_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(mut request): axum::Json<crate::cli::SearchRequest>,
) -> Result<axum::Json<crate::commands::search::NetworkSearchResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &crate::authorization::Resource::Network,
    )?;
    if request.query.trim().is_empty() && !request.human {
        return Err(ApiError::bad_request("search query must not be empty"));
    }
    if request.query.chars().count() > 1_024 {
        return Err(ApiError::bad_request("search query is too long"));
    }
    if request.machine.is_some() && request.all_machines {
        return Err(ApiError::bad_request(
            "search accepts either machine or all_machines, not both",
        ));
    }
    request.limit = request.limit.min(crate::commands::search::MAX_LIMIT);
    request.per_session = request.per_session.min(100);

    let local_id = state.machine.id().to_string();
    let local_label = state.machine.current_label();
    let target = request
        .machine
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    let local_selected = machine_selected(
        request.all_machines,
        target.as_deref(),
        &local_id,
        &local_label,
    );
    if state.reads_fleet_from_cloud() {
        return cloud_search_response(
            &state,
            &request,
            target.as_deref(),
            local_selected,
            local_id,
            local_label,
        )
        .await
        .map(axum::Json);
    }

    let peers = {
        let peers = state.peers.read().await;
        peers
            .values()
            .filter_map(|peer| {
                let label = peer.label();
                let selected = machine_selected(
                    request.all_machines,
                    target.as_deref(),
                    &peer.machine_id,
                    &label,
                );
                selected.then(|| (peer.machine_id.clone(), label, Arc::clone(peer)))
            })
            .collect::<Vec<_>>()
    };
    if target.is_some() && !local_selected && peers.is_empty() {
        return Err(ApiError::bad_request(format!(
            "machine `{}` was not found",
            request.machine.as_deref().unwrap_or_default()
        )));
    }

    let mut owner_request = request.clone();
    owner_request.machine = None;
    owner_request.all_machines = false;
    let peer_params = serde_json::to_value(&owner_request)
        .map_err(|error| ApiError::internal(format!("encode owner search request: {error}")))?;
    let local_task = local_selected.then(|| {
        let request = owner_request.clone();
        let writer = Arc::clone(&state.sync_writer);
        tokio::task::spawn_blocking(move || {
            crate::commands::search::execute_local(&request, writer.search_index())
        })
    });
    let peer_requests = peers
        .iter()
        .map(|(machine_id, label, peer)| {
            let machine_id = machine_id.clone();
            let label = label.clone();
            let peer = Arc::clone(peer);
            let params = peer_params.clone();
            let actor = actor.clone();
            async move {
                if !peer.is_online() {
                    return Err(crate::commands::search::MachineSearchError {
                        machine_id,
                        label,
                        error: "peer is offline".to_string(),
                    });
                }
                let payload = peer_data_request(
                    &peer,
                    &actor,
                    "__machine_search__",
                    DataRequestKind::Search,
                    params,
                )
                .await
                .map_err(|error| crate::commands::search::MachineSearchError {
                    machine_id: machine_id.clone(),
                    label: label.clone(),
                    error: error.to_string(),
                })?;
                serde_json::from_value::<crate::commands::search::LocalSearchResult>(payload)
                    .map_err(|error| crate::commands::search::MachineSearchError {
                        machine_id,
                        label,
                        error: format!("decode bounded search hits: {error}"),
                    })
            }
        })
        .collect::<Vec<_>>();

    let local_search = async {
        let task = local_task?;
        Some(match task.await {
            Ok(Ok(local_hits)) => Ok(local_hits),
            Ok(Err(error)) => Err(crate::commands::search::MachineSearchError {
                machine_id: local_id.clone(),
                label: local_label.clone(),
                error: format!("{error:#}"),
            }),
            Err(error) => Err(crate::commands::search::MachineSearchError {
                machine_id: local_id.clone(),
                label: local_label.clone(),
                error: format!("search task join failed: {error}"),
            }),
        })
    };
    let (local_result, peer_results) =
        tokio::join!(local_search, futures::future::join_all(peer_requests));

    let mut hits = Vec::new();
    let mut errors = Vec::new();
    let mut corpus_issue_count = 0usize;
    let mut corpus_issues = Vec::new();
    let mut expected_absent_pty_count = 0usize;
    let mut pty_reaped_count = 0usize;
    let mut quarantined_session_count = 0usize;
    let mut quarantined_sessions = Vec::new();
    let mut dropped_at_limit = 0usize;
    let mut queried_machines = Vec::new();
    if let Some(result) = local_result {
        queried_machines.push(local_id.clone());
        match result {
            Ok(local) => merge_search_result(
                local,
                &mut hits,
                &mut corpus_issue_count,
                &mut corpus_issues,
                &mut expected_absent_pty_count,
                &mut pty_reaped_count,
                &mut quarantined_session_count,
                &mut quarantined_sessions,
                &mut dropped_at_limit,
            ),
            Err(error) => errors.push(error),
        }
    }
    for ((machine_id, _, _), result) in peers.iter().zip(peer_results) {
        queried_machines.push(machine_id.clone());
        match result {
            Ok(peer_result) => merge_search_result(
                peer_result,
                &mut hits,
                &mut corpus_issue_count,
                &mut corpus_issues,
                &mut expected_absent_pty_count,
                &mut pty_reaped_count,
                &mut quarantined_session_count,
                &mut quarantined_sessions,
                &mut dropped_at_limit,
            ),
            Err(error) => errors.push(error),
        }
    }
    if request.all_machines
        && let Some(network) = crate::federation::Network::load().map_err(ApiError::from)?
    {
        errors.push(crate::commands::search::MachineSearchError {
            machine_id: "upstream-coordinator".to_string(),
            label: network.name,
            error: format!(
                "upstream coordinator is not queryable from this participant; run the command on {}",
                network.coordinator_url
            ),
        });
    }
    dropped_at_limit += crate::commands::search::finalize_hits(&request, &mut hits);
    corpus_issues.truncate(100);
    queried_machines.sort();
    queried_machines.dedup();
    Ok(axum::Json(crate::commands::search::NetworkSearchResponse {
        complete: errors.is_empty() && corpus_issue_count == 0,
        scope: request.scope.clone(),
        all_scopes: request.all_scopes,
        queried_machines,
        errors,
        corpus_issue_count,
        corpus_issues,
        expected_absent_pty_count,
        pty_reaped_count,
        quarantined_session_count,
        quarantined_sessions,
        capped: dropped_at_limit > 0,
        dropped_at_limit,
        hits,
    }))
}

async fn cloud_search_response(
    state: &AppState,
    request: &crate::cli::SearchRequest,
    target: Option<&str>,
    local_selected: bool,
    local_id: String,
    local_label: String,
) -> Result<crate::commands::search::NetworkSearchResponse, ApiError> {
    // every owner answers inside the caller's window: a peer given the
    // whole window made the cli time out first, dropping the local and fast
    // peers' hits for a fallback that rescanned this machine.
    let deadline_ms = crate::session::now_ms()
        .saturating_add(crate::commands::search::FLEET_SEARCH_BUDGET.as_millis() as u64);
    let projection = cloud_machine_projection(state, false)
        .await
        .map_err(ApiError::from)?;
    let missing_machine_ids = projection.missing_machine_ids();
    let mut selected_any = local_selected;
    let mut queried_machines = Vec::new();
    let mut errors = Vec::new();
    let mut remote = Vec::new();
    for machine in projection.machines {
        let machine_id = machine.completeness.machine_id.clone();
        if machine_id == state.machine_id.as_ref() {
            continue;
        }
        let label = crate::fleet::machine_label(machine.machine.as_ref(), &machine_id);
        if !machine_selected(request.all_machines, target, &machine_id, &label) {
            continue;
        }
        selected_any = true;
        queried_machines.push(machine_id.clone());
        if machine.completeness.state != crate::fleet::ProjectionState::Complete {
            errors.push(crate::commands::search::MachineSearchError {
                machine_id,
                label,
                error: format!("cloud projection is {:?}", machine.completeness.state)
                    .to_ascii_lowercase(),
            });
            continue;
        }
        remote.push((machine_id, label));
    }
    if target.is_some() && !selected_any {
        return Err(ApiError::not_found(format!(
            "machine `{}` was not found{}",
            request.machine.as_deref().unwrap_or_default(),
            if missing_machine_ids.is_empty() {
                String::new()
            } else {
                format!(
                    " (fleet view incomplete: {} have no projection rows)",
                    missing_machine_ids.join(", ")
                )
            }
        )));
    }

    let mut owner_request = request.clone();
    owner_request.machine = None;
    owner_request.all_machines = false;
    let encoded_request = serde_json::to_string(&owner_request)
        .map_err(|error| ApiError::internal(format!("encode owner search request: {error}")))?;
    let local_task = local_selected.then(|| {
        queried_machines.push(local_id.clone());
        let request = owner_request.clone();
        let writer = Arc::clone(&state.sync_writer);
        tokio::task::spawn_blocking(move || {
            crate::commands::search::execute_local(&request, writer.search_index())
        })
    });
    let remote_results = futures::stream::iter(remote.into_iter().map(|(machine_id, label)| {
        let state = state.clone();
        let encoded_request = encoded_request.clone();
        async move {
            let result = fetch_remote_target_until::<crate::commands::search::LocalSearchResult>(
                &state,
                crate::fleet::CapabilityTarget {
                    machine_id: machine_id.clone(),
                    session_id: None,
                },
                crate::fleet::CapabilityFetchKind::MachineSearch,
                serde_json::json!({ "request": encoded_request }),
                crate::fleet::MAX_FETCH_BODY_BYTES,
                deadline_ms,
            )
            .await
            .map_err(|error| crate::commands::search::MachineSearchError {
                machine_id: machine_id.clone(),
                label,
                error: error.message,
            });
            (machine_id, result)
        }
    }))
    .buffer_unordered(8)
    .collect::<Vec<_>>();
    let local_result = async {
        let task = local_task?;
        Some(match task.await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) => Err(crate::commands::search::MachineSearchError {
                machine_id: local_id,
                label: local_label,
                error: format!("{error:#}"),
            }),
            Err(error) => Err(crate::commands::search::MachineSearchError {
                machine_id: local_id,
                label: local_label,
                error: format!("search task join failed: {error}"),
            }),
        })
    };
    let (local_result, remote_results) = tokio::join!(local_result, remote_results);

    let mut hits = Vec::new();
    let mut corpus_issue_count = 0usize;
    let mut corpus_issues = Vec::new();
    let mut expected_absent_pty_count = 0usize;
    let mut pty_reaped_count = 0usize;
    let mut quarantined_session_count = 0usize;
    let mut quarantined_sessions = Vec::new();
    let mut dropped_at_limit = 0usize;
    if let Some(result) = local_result {
        match result {
            Ok(local) => merge_search_result(
                local,
                &mut hits,
                &mut corpus_issue_count,
                &mut corpus_issues,
                &mut expected_absent_pty_count,
                &mut pty_reaped_count,
                &mut quarantined_session_count,
                &mut quarantined_sessions,
                &mut dropped_at_limit,
            ),
            Err(error) => errors.push(error),
        }
    }
    for (machine_id, result) in remote_results {
        if !queried_machines.contains(&machine_id) {
            queried_machines.push(machine_id);
        }
        match result {
            Ok(remote) => merge_search_result(
                remote,
                &mut hits,
                &mut corpus_issue_count,
                &mut corpus_issues,
                &mut expected_absent_pty_count,
                &mut pty_reaped_count,
                &mut quarantined_session_count,
                &mut quarantined_sessions,
                &mut dropped_at_limit,
            ),
            Err(error) => errors.push(error),
        }
    }
    dropped_at_limit += crate::commands::search::finalize_hits(request, &mut hits);
    corpus_issues.truncate(100);
    queried_machines.sort();
    queried_machines.dedup();
    Ok(crate::commands::search::NetworkSearchResponse {
        complete: errors.is_empty() && corpus_issue_count == 0,
        scope: request.scope.clone(),
        all_scopes: request.all_scopes,
        queried_machines,
        errors,
        corpus_issue_count,
        corpus_issues,
        expected_absent_pty_count,
        pty_reaped_count,
        quarantined_session_count,
        quarantined_sessions,
        capped: dropped_at_limit > 0,
        dropped_at_limit,
        hits,
    })
}

#[allow(clippy::too_many_arguments)]
fn merge_search_result(
    result: crate::commands::search::LocalSearchResult,
    hits: &mut Vec<crate::commands::search::SearchHit>,
    corpus_issue_count: &mut usize,
    corpus_issues: &mut Vec<crate::commands::search::SearchCorpusIssue>,
    expected_absent_pty_count: &mut usize,
    pty_reaped_count: &mut usize,
    quarantined_session_count: &mut usize,
    quarantined_sessions: &mut Vec<crate::commands::search::SearchQuarantine>,
    dropped_at_limit: &mut usize,
) {
    // quarantined file paths ride along so the coverage report names them;
    // bounded like the corpus issues (older peers send none at all).
    const QUARANTINE_MERGE_LIMIT: usize = 100;
    hits.extend(result.hits);
    *corpus_issue_count = corpus_issue_count.saturating_add(result.corpus_issue_count);
    corpus_issues.extend(result.corpus_issues);
    *expected_absent_pty_count =
        expected_absent_pty_count.saturating_add(result.expected_absent_pty_count);
    *pty_reaped_count = pty_reaped_count.saturating_add(result.pty_reaped_count);
    *quarantined_session_count =
        quarantined_session_count.saturating_add(result.quarantined_session_count);
    quarantined_sessions.extend(result.quarantined_sessions);
    quarantined_sessions.truncate(QUARANTINE_MERGE_LIMIT);
    *dropped_at_limit = dropped_at_limit.saturating_add(result.dropped_at_limit);
}

// --- /api/drift ------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct OwnerDriftQuery {
    pub(super) path_limit: Option<usize>,
    #[serde(default)]
    pub(super) refresh: bool,
}

pub(super) async fn owner_drift_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<OwnerDriftQuery>,
) -> Result<axum::Json<crate::drift::DriftSnapshot>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &crate::authorization::Resource::Network,
    )?;
    let path_limit = query
        .path_limit
        .unwrap_or(crate::drift::DEFAULT_PATH_LIMIT)
        .clamp(1, 500);
    tokio::task::spawn_blocking(move || {
        crate::drift::scan_local_cached(&[], path_limit, query.refresh)
    })
    .await
    .map_err(|error| ApiError::internal(format!("drift task join failed: {error}")))?
    .map(axum::Json)
    .map_err(ApiError::from)
}

/// Wait for an authenticated reconnect after route selection failed, including
/// when the previous socket has yet to report its disconnection. This runs
/// before a spawn is submitted, so no uncertain launch is repeated.
#[derive(Deserialize)]
pub(super) struct CoordinatorReconnectQuery {
    pub(super) since_ns: u64,
}

pub(super) async fn coordinator_reconnect_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<CoordinatorReconnectQuery>,
) -> Result<axum::Json<crate::commands::federated::CoordinatorReconnect>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    let mut link = state.coordinator_link.subscribe();
    let (connected, changed_at) = *link.borrow_and_update();
    if !state.participant || (connected && changed_at > query.since_ns) {
        return Ok(axum::Json(
            crate::commands::federated::CoordinatorReconnect {
                reconnected: state.participant && connected,
            },
        ));
    }
    let elapsed = if connected {
        0
    } else {
        crate::commands::federated::coordinator_link_now().saturating_sub(changed_at)
    };
    let remaining = PEER_RECONNECT_GRACE.saturating_sub(Duration::from_nanos(elapsed));
    let reconnected = tokio::time::timeout(remaining, async {
        while link.changed().await.is_ok() {
            let (connected, changed_at) = *link.borrow_and_update();
            if connected && changed_at > query.since_ns {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    Ok(axum::Json(
        crate::commands::federated::CoordinatorReconnect { reconnected },
    ))
}

pub(super) async fn drift_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(mut request): axum::Json<crate::cli::DriftRequest>,
) -> Result<axum::Json<crate::commands::drift::FleetDriftResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &crate::authorization::Resource::Network,
    )?;
    if request.machine.is_some() && request.all_machines {
        return Err(ApiError::bad_request(
            "drift accepts either machine or all_machines, not both",
        ));
    }
    if (!request.paths.is_empty()) && (request.machine.is_some() || request.all_machines) {
        return Err(ApiError::bad_request(
            "explicit drift paths are local-only and cannot be sent to a peer",
        ));
    }
    request.path_limit = request.path_limit.clamp(1, 500);

    let local_id = state.machine.id().to_string();
    let local_label = state.machine.current_label();
    let target = request
        .machine
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    let local_selected = machine_selected(
        request.all_machines,
        target.as_deref(),
        &local_id,
        &local_label,
    );
    if state.reads_fleet_from_cloud() {
        return cloud_drift_response(
            &state,
            &request,
            target.as_deref(),
            local_selected,
            local_id,
            local_label,
        )
        .await
        .map(axum::Json);
    }
    let peers = {
        let peers = state.peers.read().await;
        peers
            .values()
            .filter_map(|peer| {
                let label = peer.label();
                machine_selected(
                    request.all_machines,
                    target.as_deref(),
                    &peer.machine_id,
                    &label,
                )
                .then(|| (peer.machine_id.clone(), label, Arc::clone(peer)))
            })
            .collect::<Vec<_>>()
    };
    if target.is_some() && !local_selected && peers.is_empty() {
        return Err(ApiError::bad_request(format!(
            "machine `{}` was not found",
            request.machine.as_deref().unwrap_or_default()
        )));
    }

    let mut owner_request = request.clone();
    owner_request.machine = None;
    owner_request.all_machines = false;
    owner_request.paths.clear();
    owner_request.json = false;
    owner_request.check = false;
    let peer_params = serde_json::to_value(&owner_request)
        .map_err(|error| ApiError::internal(format!("encode owner drift request: {error}")))?;
    let peer_requests = peers
        .iter()
        .map(|(machine_id, label, peer)| {
            let machine_id = machine_id.clone();
            let label = label.clone();
            let peer = Arc::clone(peer);
            let params = peer_params.clone();
            let actor = actor.clone();
            async move {
                if !peer.is_online() {
                    return Err(crate::commands::drift::MachineDriftError {
                        machine_id,
                        label,
                        error: "peer is offline".to_string(),
                    });
                }
                // the owner scans every worktree it holds (the project filter
                // runs in the CLI). the drift budget in `data_request_timeout`
                // sits under the CLI's 120s, so a slow owner comes back as an
                // incomplete receipt, and the request's own timeout removes
                // its pending entry.
                let payload = peer_data_request(
                    &peer,
                    &actor,
                    "__machine_drift__",
                    DataRequestKind::Drift,
                    params,
                )
                .await
                .map_err(|error| crate::commands::drift::MachineDriftError {
                    machine_id: machine_id.clone(),
                    label: label.clone(),
                    error: error.to_string(),
                })?;
                serde_json::from_value::<crate::drift::DriftSnapshot>(payload).map_err(|error| {
                    crate::commands::drift::MachineDriftError {
                        machine_id,
                        label,
                        error: format!("decode bounded drift projection: {error}"),
                    }
                })
            }
        })
        .collect::<Vec<_>>();
    let local_scan = async {
        if !local_selected {
            return None;
        }
        Some(
            local_drift_scan(
                owner_request.path_limit,
                owner_request.refresh,
                local_id.clone(),
                local_label.clone(),
            )
            .await,
        )
    };
    let (local_result, peer_results) =
        tokio::join!(local_scan, futures::future::join_all(peer_requests));

    let mut snapshots = Vec::new();
    let mut errors = Vec::new();
    let mut queried_machines = Vec::new();
    if let Some(result) = local_result {
        queried_machines.push(local_id.clone());
        match result {
            Ok(snapshot) => snapshots.push(snapshot),
            Err(error) => errors.push(error),
        }
    }
    for ((machine_id, _, _), result) in peers.iter().zip(peer_results) {
        queried_machines.push(machine_id.clone());
        match result {
            Ok(snapshot) => snapshots.push(snapshot),
            Err(error) => errors.push(error),
        }
    }
    if request.all_machines
        && let Some(network) = crate::federation::Network::load().map_err(ApiError::from)?
    {
        errors.push(crate::commands::drift::MachineDriftError {
            machine_id: "upstream-coordinator".to_string(),
            label: network.name,
            error: format!(
                "upstream coordinator is not queryable from this participant; run the command on {}",
                network.coordinator_url
            ),
        });
    }
    queried_machines.sort();
    queried_machines.dedup();
    snapshots.sort_by(|left, right| left.machine_id.cmp(&right.machine_id));
    errors.sort_by(|left, right| left.machine_id.cmp(&right.machine_id));
    let complete = errors.is_empty() && snapshots.iter().all(|snapshot| snapshot.complete);
    Ok(axum::Json(crate::commands::drift::FleetDriftResponse {
        complete,
        queried_machines,
        snapshots,
        errors,
    }))
}

/// The requester's own whole-machine drift scan, held to the same budget as a
/// peer owner's: a slow local scan must not outlast the CLI's 120s window and
/// lose every other machine's receipt. The blocking scan keeps running and
/// fills the scan cache for the next request.
async fn local_drift_scan(
    path_limit: usize,
    refresh: bool,
    machine_id: String,
    label: String,
) -> Result<crate::drift::DriftSnapshot, crate::commands::drift::MachineDriftError> {
    let task = tokio::task::spawn_blocking(move || {
        crate::drift::scan_local_cached(&[], path_limit, refresh)
    });
    let error = match tokio::time::timeout(crate::commands::drift::OWNER_BUDGET, task).await {
        Ok(Ok(Ok(snapshot))) => return Ok(snapshot),
        Ok(Ok(Err(error))) => format!("{error:#}"),
        Ok(Err(error)) => format!("drift task join failed: {error}"),
        Err(_) => crate::commands::drift::owner_budget_message(),
    };
    Err(crate::commands::drift::MachineDriftError {
        machine_id,
        label,
        error,
    })
}

async fn cloud_drift_response(
    state: &AppState,
    request: &crate::cli::DriftRequest,
    target: Option<&str>,
    local_selected: bool,
    local_id: String,
    local_label: String,
) -> Result<crate::commands::drift::FleetDriftResponse, ApiError> {
    let projection = cloud_machine_projection(state, false)
        .await
        .map_err(ApiError::from)?;
    let mut selected_any = local_selected;
    let mut queried_machines = Vec::new();
    let mut errors = Vec::new();
    let mut remote = Vec::new();
    for machine in &projection.machines {
        let machine_id = machine.completeness.machine_id.clone();
        if machine_id == state.machine_id.as_ref() {
            continue;
        }
        let label = crate::fleet::machine_label(machine.machine.as_ref(), &machine_id);
        if !machine_selected(request.all_machines, target, &machine_id, &label) {
            continue;
        }
        selected_any = true;
        queried_machines.push(machine_id.clone());
        if machine.completeness.state != crate::fleet::ProjectionState::Complete {
            errors.push(crate::commands::drift::MachineDriftError {
                machine_id,
                label,
                error: match machine.completeness.state {
                    crate::fleet::ProjectionState::Missing => {
                        "cloud projection is missing; no verified owner route is available"
                            .to_string()
                    }
                    crate::fleet::ProjectionState::Stale => {
                        "cloud projection is stale; refusing to report an old owner route"
                            .to_string()
                    }
                    crate::fleet::ProjectionState::Complete => unreachable!(),
                },
            });
            continue;
        }
        remote.push((machine_id, label));
    }
    if target.is_some() && !selected_any {
        let missing_machine_ids = projection.missing_machine_ids();
        return Err(fleet_error_to_api(
            crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::UnknownTarget,
                format!(
                    "machine `{}` was not found{}",
                    request.machine.as_deref().unwrap_or_default(),
                    if missing_machine_ids.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (fleet view incomplete: {} have no projection rows)",
                            missing_machine_ids.join(", ")
                        )
                    }
                ),
            )
            .with_data(serde_json::json!({
                "projection_complete": projection.complete,
                "missing_machine_ids": missing_machine_ids,
            })),
        ));
    }

    if local_selected {
        queried_machines.push(local_id.clone());
    }
    let remote_results = futures::stream::iter(remote.into_iter().map(|(machine_id, label)| {
        let state = state.clone();
        let args = serde_json::json!({
            "path_limit": request.path_limit,
            "refresh": request.refresh,
        });
        async move {
            let result = fetch_remote_target::<crate::drift::DriftSnapshot>(
                &state,
                crate::fleet::CapabilityTarget {
                    machine_id: machine_id.clone(),
                    session_id: None,
                },
                crate::fleet::CapabilityFetchKind::Drift,
                args,
                crate::fleet::MAX_RESPONSE_BYTES,
            )
            .await
            .map_err(|error| crate::commands::drift::MachineDriftError {
                machine_id: machine_id.clone(),
                label,
                error: error.message,
            });
            (machine_id, result)
        }
    }))
    .buffer_unordered(8)
    .collect::<Vec<_>>();
    let local_result = async {
        if !local_selected {
            return None;
        }
        Some(local_drift_scan(request.path_limit, request.refresh, local_id, local_label).await)
    };
    let (local_result, remote_results) = tokio::join!(local_result, remote_results);
    let mut snapshots = Vec::new();
    if let Some(result) = local_result {
        match result {
            Ok(snapshot) => snapshots.push(snapshot),
            Err(error) => errors.push(error),
        }
    }
    for (machine_id, result) in remote_results {
        match result {
            Ok(snapshot) => snapshots.push(snapshot),
            Err(error) => errors.push(error),
        }
        if !queried_machines.contains(&machine_id) {
            queried_machines.push(machine_id);
        }
    }
    queried_machines.sort();
    queried_machines.dedup();
    snapshots.sort_by(|left, right| left.machine_id.cmp(&right.machine_id));
    errors.sort_by(|left, right| left.machine_id.cmp(&right.machine_id));
    Ok(crate::commands::drift::FleetDriftResponse {
        complete: errors.is_empty() && snapshots.iter().all(|snapshot| snapshot.complete),
        queried_machines,
        snapshots,
        errors,
    })
}

fn machine_selected(all_machines: bool, target: Option<&str>, id: &str, label: &str) -> bool {
    all_machines
        || target.is_none()
        || target.is_some_and(|query| {
            query == id.to_ascii_lowercase() || query == label.to_ascii_lowercase()
        })
}

// --- /api/summaries --------------------------------------------------------

/// how long after a session's archive is written a sidecar may still land
/// a summary; see the local scan in [`fleet_summaries_handler`].
const SUMMARY_AFTER_EXIT_GRACE_MS: u64 = 30 * 60_000;

#[derive(Debug, Deserialize)]
pub(super) struct FleetSummariesRequest {
    pub(super) since_ms: Option<u64>,
    pub(super) limit: usize,
}

pub(super) async fn fleet_summaries_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(request): axum::Json<FleetSummariesRequest>,
) -> Result<axum::Json<crate::commands::summary::FleetSummaryResponse>, ApiError> {
    // summaries are the coordination surface agents need from each other, so
    // this is deliberately a weaker gate than raw transcript/terminal access.
    require_actor(
        &actor,
        crate::authorization::Action::SessionSummaryRead,
        &crate::authorization::Resource::Network,
    )?;
    let limit = request.limit.min(500);
    let since_ms = request.since_ms;
    if state.reads_fleet_from_cloud() {
        let snapshot = cloud_fleet_snapshot(
            &state,
            &actor,
            &FleetSnapshotQuery {
                machine: None,
                ended: true,
                recent_exited: 0,
                recent_exited_since_ms: None,
                kind: SessionKindFilter::Worker,
                scope: None,
            },
        )
        .await
        .map_err(|error| match error {
            FleetHandlerError::Api(error) => error,
            FleetHandlerError::Fleet(error) => fleet_error_to_api(error),
        })?;
        let labels = snapshot
            .machines
            .iter()
            .map(|machine| (machine.machine_id.as_str(), machine.label.as_str()))
            .collect::<HashMap<_, _>>();
        let queried_machines = snapshot
            .fleet
            .machines
            .iter()
            .map(|machine| machine.machine_id.clone())
            .collect::<Vec<_>>();
        let errors = snapshot
            .fleet
            .machines
            .iter()
            .filter(|machine| machine.state != crate::fleet::ProjectionState::Complete)
            .map(|machine| crate::commands::summary::FleetSummaryError {
                machine_id: machine.machine_id.clone(),
                label: labels
                    .get(machine.machine_id.as_str())
                    .copied()
                    .unwrap_or(machine.machine_id.as_str())
                    .to_string(),
                error: format!("cloud projection is {:?}", machine.state).to_ascii_lowercase(),
            })
            .collect::<Vec<_>>();
        let mut summaries = snapshot
            .sessions
            .into_iter()
            .filter_map(|view| {
                let summary = view.record.latest_summary?;
                if since_ms.is_some_and(|cutoff| summary.ts_ms < cutoff) {
                    return None;
                }
                let machine_id = view
                    .record
                    .machine_id
                    .clone()
                    .unwrap_or_else(|| state.machine_id.to_string());
                Some(crate::commands::summary::FleetSummaryItem {
                    machine_label: labels
                        .get(machine_id.as_str())
                        .copied()
                        .unwrap_or(machine_id.as_str())
                        .to_string(),
                    machine_id,
                    session_id: view.record.id,
                    scope: view.record.scope,
                    harness: view.record.harness.as_str().to_string(),
                    model: view
                        .record
                        .model
                        .filter(|model| !model.trim().is_empty())
                        .unwrap_or_else(|| "unknown".to_string()),
                    state: view.record.state.as_str().to_string(),
                    live: view.local && view.live,
                    summary,
                })
            })
            .collect::<Vec<_>>();
        crate::commands::summary::finalize_fleet_items(&mut summaries, limit);
        return Ok(axum::Json(redact_response(
            crate::commands::summary::FleetSummaryResponse {
                complete: snapshot.fleet.complete && errors.is_empty(),
                queried_machines,
                errors,
                summaries,
            },
        )?));
    }
    let local_id = state.machine.id().to_string();
    let local_label = state.machine.current_label();
    let local_id_for_scan = local_id.clone();
    let local_label_for_scan = local_label.clone();
    let local = tokio::task::spawn_blocking(move || {
        let mut candidates = Vec::new();
        let filter = ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: true,
        };
        // a cutoff reads only archives written inside the window instead of
        // every archive on the machine (65k on the hub). an archive is
        // written at exit and a sidecar can finish after that, so the
        // window opens SUMMARY_AFTER_EXIT_GRACE_MS early; the exact summary
        // cutoff below still decides.
        let records = match since_ms {
            Some(cutoff) => session::list_records_since(
                filter,
                cutoff.saturating_sub(SUMMARY_AFTER_EXIT_GRACE_MS),
            )?,
            None => session::list_records(filter)?,
        };
        for mut record in records {
            if !matches!(record.kind, SessionKind::Worker) {
                continue;
            }
            session::enrich_latest_summary_read_only(&mut record);
            let Some(summary) = record.latest_summary.clone() else {
                continue;
            };
            if since_ms.is_some_and(|cutoff| summary.ts_ms < cutoff) {
                continue;
            }
            candidates.push((record, summary));
        }
        // Rank on the small summary preview first. Model enrichment reads an
        // event log, so do it only for the bounded candidates that can survive
        // this owner's contribution to the global result.
        candidates.sort_by(|a, b| b.1.ts_ms.cmp(&a.1.ts_ms).then(a.0.id.cmp(&b.0.id)));
        candidates.truncate(limit);
        let mut items = Vec::with_capacity(candidates.len());
        for (mut record, summary) in candidates {
            session::enrich_session_list_from_events(&mut record);
            let live = session::is_record_live(&record);
            items.push(crate::commands::summary::FleetSummaryItem {
                machine_id: local_id_for_scan.clone(),
                machine_label: local_label_for_scan.clone(),
                session_id: record.id,
                scope: record.scope,
                harness: record.harness.as_str().to_string(),
                model: record
                    .model
                    .filter(|model| !model.trim().is_empty())
                    .unwrap_or_else(|| "unknown".to_string()),
                state: record.state.as_str().to_string(),
                live,
                summary,
            });
        }
        Ok::<_, anyhow::Error>(items)
    })
    .await
    .map_err(|error| ApiError::internal(format!("fleet summary task join: {error}")))?
    .map_err(ApiError::from)?;

    let mut summaries = local;
    let mut queried_machines = vec![local_id];
    let mut errors = Vec::new();
    let peers = state.peers.read().await;
    for peer in peers.values() {
        let machine_id = peer.machine_id.clone();
        let label = peer.label();
        queried_machines.push(machine_id.clone());
        if !peer.is_online() {
            errors.push(crate::commands::summary::FleetSummaryError {
                machine_id: machine_id.clone(),
                label: label.clone(),
                error: "peer is offline; mirrored summaries may be stale".to_string(),
            });
        }
        let mirror = peer.sessions.read().await;
        for record in mirror.values() {
            if !matches!(record.kind, SessionKind::Worker) {
                continue;
            }
            let Some(summary) = record.latest_summary.clone() else {
                continue;
            };
            if since_ms.is_some_and(|cutoff| summary.ts_ms < cutoff) {
                continue;
            }
            summaries.push(crate::commands::summary::FleetSummaryItem {
                machine_id: machine_id.clone(),
                machine_label: label.clone(),
                session_id: record.id.clone(),
                scope: record.scope.clone(),
                harness: record.harness.as_str().to_string(),
                model: record
                    .model
                    .as_deref()
                    .filter(|model| !model.trim().is_empty())
                    .unwrap_or("unknown")
                    .to_string(),
                state: record.state.as_str().to_string(),
                live: peer.is_online() && !matches!(record.state, crate::state::State::Exited),
                summary,
            });
        }
    }
    drop(peers);

    // A joined participant can report its own hosted peers, but it cannot
    // reverse-query its upstream coordinator through the one-way data lane.
    // Say that explicitly so `--all-machines` can never present a local-only
    // answer as a complete federation view.
    if let Some(network) = crate::federation::Network::load().map_err(ApiError::from)? {
        errors.push(crate::commands::summary::FleetSummaryError {
            machine_id: "upstream-coordinator".to_string(),
            label: network.name,
            error: format!(
                "upstream coordinator is not queryable from this participant; run the command on {}",
                network.coordinator_url
            ),
        });
    }

    crate::commands::summary::finalize_fleet_items(&mut summaries, limit);
    queried_machines.sort();
    queried_machines.dedup();
    let response = crate::commands::summary::FleetSummaryResponse {
        complete: errors.is_empty(),
        queried_machines,
        errors,
        summaries,
    };
    Ok(axum::Json(redact_response(response)?))
}

pub(super) async fn search_index_external_loop(index: crate::search_index::SearchIndex) {
    const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
    const WORK_BUDGET: Duration = Duration::from_millis(250);

    // Native Codex history can be many gigabytes. Let startup and interactive
    // work settle first, then advance the derived index in short slices.
    let mut interval = time::interval_at(time::Instant::now() + REFRESH_INTERVAL, REFRESH_INTERVAL);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let index = index.clone();
        match tokio::task::spawn_blocking(move || {
            index.refresh_external_codex(Instant::now() + WORK_BUDGET)
        })
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!("search index: Codex refresh failed: {error:#}"),
            Err(error) => tracing::warn!("search index: Codex refresh task failed: {error}"),
        }
    }
}

pub(super) async fn search_index_team_machine_repair(index: crate::search_index::SearchIndex) {
    let needs_repair = match index.team_machine_complete() {
        Ok(complete) => !complete,
        Err(error) => {
            tracing::warn!("search index: completion check failed: {error:#}");
            return;
        }
    };
    if !needs_repair {
        return;
    }
    match tokio::task::spawn_blocking(move || index.rebuild_team_machine(None)).await {
        Ok(Ok(report)) => {
            if report.complete {
                tracing::info!(
                    quarantined = report.quarantined.len(),
                    "search index: durable Team Machine repair complete"
                );
            } else {
                tracing::warn!("search index: durable Team Machine repair incomplete");
            }
        }
        Ok(Err(error)) => {
            tracing::warn!("search index: durable Team Machine repair failed: {error:#}")
        }
        Err(error) => {
            tracing::warn!("search index: durable Team Machine repair task failed: {error}")
        }
    }
}
