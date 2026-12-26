use super::*;

pub(super) async fn task_mirror_loop(
    state: AppState,
    slots: watch::Sender<Vec<crate::task_slots::Snapshot>>,
) {
    let mut interval = time::interval(TASK_MIRROR_INTERVAL);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let slot_cache = Arc::new(std::sync::Mutex::new(SlotSnapshotCache::default()));
    loop {
        interval.tick().await;
        mirror_tasks_to_sync(&state, &slots, &slot_cache).await;
    }
}

pub(super) async fn task_slots_loop(
    state: AppState,
    mut snapshots: watch::Receiver<Vec<crate::task_slots::Snapshot>>,
) {
    while snapshots.changed().await.is_ok() {
        let scans = snapshots.borrow_and_update().clone();
        let scan_for_rules = scans.clone();
        let rules = match tokio::task::spawn_blocking(move || {
            crate::task_slots::enabled_rules(&scan_for_rules)
        })
        .await
        {
            Ok(Ok(rules)) => rules,
            Ok(Err(error)) => {
                tracing::warn!("read task slot rules: {error:#}");
                continue;
            }
            Err(error) => {
                tracing::warn!("task slot rules reader failed: {error}");
                continue;
            }
        };
        let fleet_sessions = Arc::new(std::sync::OnceLock::new());
        let mut lane_previews = std::collections::BTreeMap::new();
        for rule in rules {
            let mut remaining = rule.max_launches();
            let mut skipped = std::collections::HashSet::new();
            while remaining > 0 {
                let scans = scans.clone();
                let machine = state.machine_id.to_string();
                let observed_sessions = fleet_sessions.clone();
                let lane = rule.lane.clone();
                let rule_step = rule.clone();
                let skipped_series = skipped.clone();
                let (prepared, preview) = match tokio::task::spawn_blocking(move || {
                    let mut preview = None;
                    let prepared = crate::task_slots::prepare(
                        rule_step,
                        &scans,
                        &machine,
                        &|| {
                            observed_sessions
                                .get_or_init(crate::task_slots::read_fleet_live_sessions)
                                .clone()
                        },
                        &skipped_series,
                        &mut preview,
                    );
                    (prepared, preview)
                })
                .await
                {
                    Ok(result) => result,
                    Err(error) => {
                        tracing::warn!("task slot preparation failed: {error}");
                        break;
                    }
                };
                if let Some(preview) = preview {
                    lane_previews.insert(lane.clone(), preview);
                } else {
                    lane_previews.remove(&lane);
                }
                if prepared.is_ok()
                    && let Err(error) = crate::task_slots::clear_prepare_error(&lane)
                {
                    tracing::warn!("clear task slot error: {error:#}");
                }
                let launch = match prepared {
                    Ok(Some(launch)) => launch,
                    Ok(None) => break,
                    Err(error) => {
                        let error = remember_task_slot_error(&lane, None, &format!("{error:#}"));
                        if let Some(preview) = lane_previews.get_mut(&lane) {
                            preview.last_launch_error = error;
                        }
                        break;
                    }
                };
                match place_task_slot(&state, &launch).await {
                    Ok(session) => {
                        tracing::info!(lane, series = %launch.series, ?session, "task slot launch accepted");
                        if session.is_some()
                            && let Err(error) =
                                crate::task_slots::clear_launch_error(&lane, &launch.series)
                        {
                            tracing::warn!("clear task slot error: {error:#}");
                        }
                        if let Some(preview) = lane_previews.get_mut(&lane) {
                            preview.accept_launch(&launch.series, session.is_none());
                        }
                        remaining = remaining.min(launch.vacancies) - 1;
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        let error = remember_task_slot_error(&lane, Some(&launch.series), &message);
                        if let Some(preview) = lane_previews.get_mut(&lane) {
                            preview.last_launch_error = error;
                        }
                        skipped.insert(launch.series);
                    }
                }
            }
        }
        state
            .sync_writer
            .write_machine_task_slots(&state.machine_id, &lane_previews)
            .await;
    }
}

async fn place_task_slot(
    state: &AppState,
    launch: &crate::task_slots::Launch,
) -> Result<Option<String>> {
    use crate::task_slots::Placement;
    let previous = if !launch.prior_sessions.is_empty() {
        let sessions = launch.prior_sessions.clone();
        let slug = launch.slug.clone();
        tokio::task::spawn_blocking(move || {
            crate::task_slots::check_previous_workers(&sessions, &slug)
        })
        .await??
    } else {
        None
    };
    let workspace = launch.placement == Placement::Workspace;
    let mut spec = MachineSpawnBody {
        launch: crate::commands::spawn::LaunchSpec {
            slug: Some(launch.slug.clone()),
            task: Some(launch.series.clone()),
            worktree: (!workspace).then(|| launch.slug.clone()),
            prompt_override: Some(match previous {
                Some(id) => format!(
                    "Previous worker session: {id}. Pick up its remaining work.\n\n{}",
                    launch.prompt
                ),
                None => launch.prompt.clone(),
            }),
            ..launch.launch.clone()
        },
        cwd: Some(launch.cwd.clone()),
        finish_notice_muted: true,
        parent_id: Some(launch.actor.id.clone()),
        ..Default::default()
    }
    .into_spec(launch.actor.clone());
    spec.env.insert(
        crate::task_slots::SERIES_FENCE_ENV.into(),
        serde_json::to_string(&launch.fence)?,
    );
    let local = state.machine_id.as_ref();
    let label = state.machine.current_label();
    let mut refusals = Vec::new();
    let local_only = matches!(launch.placement, Placement::Workspace | Placement::Machine)
        || (launch.placement == Placement::Fleet && !launch.shared_lane);
    if local_only {
        let refusal = match dispatch_task_slot(state, launch, local, spec.clone()).await? {
            Ok(session) => return Ok(session),
            Err(reason) => reason,
        };
        refusals.push(format!("{label}: {refusal}"));
        if launch.placement == Placement::Fleet {
            anyhow::bail!("{}; the task lane is machine-local", refusals.join("; "));
        }
        anyhow::bail!("{}", refusals.join("; "));
    }
    let named = match &launch.placement {
        Placement::Named(name) => Some(name.clone()),
        _ => None,
    };
    let for_rank = spec.clone();
    let selector = named.clone();
    let (mut decision, project) = tokio::task::spawn_blocking(move || {
        let mut request = spawn_request_from_spec(&for_rank);
        request.machine = selector;
        let project = request.project_identity();
        let mut decision =
            crate::commands::spawn::choose_placement(&request, Some(Duration::from_secs(20)))?;
        crate::placement_blockers::apply_to_decision(
            &mut decision,
            request.machine.as_deref(),
            events::now_ms(),
        );
        Ok::<_, anyhow::Error>((decision, project))
    })
    .await?
    .map_err(|error| {
        if refusals.is_empty() {
            error.context("rank slot hosts")
        } else {
            anyhow::anyhow!(
                "rank slot hosts: {error:#}; local admission: {}",
                refusals.join("; ")
            )
        }
    })?;
    if let Some(name) = &named {
        let direct = decision
            .candidates
            .iter()
            .any(|candidate| candidate.matches(name));
        let engine = crate::config_engine::runtime_global_engine()?;
        decision.candidates.retain(|candidate| {
            if direct {
                candidate.matches(name)
            } else {
                engine.machine_in_group(&candidate.machine_id, &candidate.label, name)
            }
        });
        anyhow::ensure!(
            !decision.candidates.is_empty(),
            "no machine or machine group named `{name}`"
        );
    }
    for candidate in decision.candidates {
        if candidate
            .operating_system
            .as_deref()
            .is_some_and(|system| system != std::env::consts::OS)
        {
            continue;
        }
        let reason = if !candidate.eligible {
            candidate.reason
        } else if candidate.machine_id != local && !launch.shared_lane {
            "the task lane is machine-local".into()
        } else if candidate.machine_id != local && candidate.operating_system.is_none() {
            "daemon does not advertise its operating system".into()
        } else {
            let mut spec = spec.clone();
            if let Some(shell) = candidate.execution_target {
                spec.execution_target = Some(shell);
            }
            if candidate.machine_id != local {
                spec.project = project.clone();
                spec.cwd = candidate.target_cwd.or(spec.cwd);
                spec.task_record = Some(launch.task_record.clone());
            }
            match dispatch_task_slot(state, launch, &candidate.machine_id, spec).await? {
                Ok(session) => return Ok(session),
                Err(reason) => reason,
            }
        };
        refusals.push(format!("{}: {reason}", candidate.label));
    }
    anyhow::ensure!(
        !refusals.is_empty(),
        "no slot host matches the requested placement"
    );
    anyhow::bail!("{}", refusals.join("; "))
}

async fn dispatch_task_slot(
    state: &AppState,
    launch: &crate::task_slots::Launch,
    machine: &str,
    mut spec: federation::SpawnSpec,
) -> Result<Result<Option<String>, String>> {
    let remote = machine != state.machine_id.as_ref();
    if !remote && crate::windows::quiet_active() {
        return Ok(Err("resource windows hold background starts".into()));
    }
    let token =
        crate::task_slots::reserve_launch(&launch.lane, &launch.series, remote.then_some(machine))?;
    spec.launch_token = Some(token.clone());
    let result = if !remote {
        spawn_task_slot_locally(state, spec).await
    } else if state.participant {
        tokio::task::spawn_blocking({
            let machine = machine.to_owned();
            move || forward_task_slot(&machine, &spec)
        })
        .await?
    } else {
        route_remote_spawn_any(state, machine, spec).await
    };
    match result {
        Ok(RemoteSpawnOutcome::Started { session_id, .. }) => {
            if !remote {
                crate::task_slots::settle_launch(&launch.lane, &token, true)?;
            }
            Ok(Ok(Some(session_id)))
        }
        Ok(RemoteSpawnOutcome::Pending(_)) => Ok(Ok(None)),
        Err(RemoteSpawnError::Fleet(error))
            if error.code == crate::fleet::FleetErrorCode::CommandFailed
                && error.message.contains(TASK_SLOT_ADMISSION) =>
        {
            crate::task_slots::settle_launch(&launch.lane, &token, false)?;
            Ok(Err(error.message.replace(TASK_SLOT_ADMISSION, "")))
        }
        Err(RemoteSpawnError::Rejected(reason)) => {
            let admission = reason.contains(TASK_SLOT_ADMISSION);
            crate::task_slots::settle_launch(&launch.lane, &token, !admission)?;
            if admission {
                Ok(Err(reason.replace(TASK_SLOT_ADMISSION, "")))
            } else {
                anyhow::bail!("{machine}: {reason}");
            }
        }
        Err(error) => anyhow::bail!(
            "{machine}: {error}; launch receipt {token} will be reconciled before retry"
        ),
    }
}

pub(super) async fn spawn_task_slot_locally(
    state: &AppState,
    spec: federation::SpawnSpec,
) -> Result<RemoteSpawnOutcome, RemoteSpawnError> {
    let body = cloud_spawn_body(&spec).map_err(RemoteSpawnError::Rejected)?;
    let token = spec.launch_token.clone().unwrap_or_default();
    let worktree = spec.worktree.clone();
    match local_spawn(state, spec.actor, HeaderMap::new(), body).await {
        Ok(result) => Ok(RemoteSpawnOutcome::Started {
            session_id: result
                .0
                .session_id
                .ok_or_else(|| RemoteSpawnError::Route("slot launch returned no session".into()))?,
            reply_lost: false,
        }),
        Err(error) if error.is_pending_launch() => Ok(RemoteSpawnOutcome::Pending(
            crate::launch_receipt::PendingLaunchReceipt::preparing(
                token,
                state.machine_id.to_string(),
                worktree,
            ),
        )),
        Err(error) if error.status.is_client_error() => {
            Err(RemoteSpawnError::Rejected(error.client_message()))
        }
        Err(error) => Err(RemoteSpawnError::Route(error.client_message())),
    }
}

fn forward_task_slot(
    machine: &str,
    spec: &federation::SpawnSpec,
) -> Result<RemoteSpawnOutcome, RemoteSpawnError> {
    use crate::commands::federated::{DaemonClient, daemon_rejection_status};
    let client = DaemonClient::load_coordinator_for_spawn(Some(Duration::from_secs(20)))
        .map_err(|error| RemoteSpawnError::Rejected(format!("{error:#}; nothing was sent")))?;
    let path = format!("/api/machines/{machine}/spawn");
    match client.post_json_with_timeout::<_, MachineSpawnResp>(
        &path,
        spec,
        Duration::from_secs(120),
    ) {
        Ok(response) if response.pending => Ok(RemoteSpawnOutcome::Pending(
            crate::launch_receipt::PendingLaunchReceipt::preparing(
                response.launch_token.unwrap_or_default(),
                response.machine.unwrap_or_else(|| machine.to_owned()),
                response.worktree,
            ),
        )),
        Ok(response) => Ok(RemoteSpawnOutcome::Started {
            session_id: response
                .session_id
                .ok_or_else(|| RemoteSpawnError::Route("slot relay returned no session".into()))?,
            reply_lost: response.reply_lost,
        }),
        Err(error) => {
            let message = format!("{error:#}");
            match daemon_rejection_status(&error) {
                Some(400..=499) if !matches!(daemon_rejection_status(&error), Some(408 | 429)) => {
                    Err(RemoteSpawnError::Rejected(message))
                }
                _ => Err(RemoteSpawnError::Route(message)),
            }
        }
    }
}

fn remember_task_slot_error(
    lane: &str,
    series: Option<&str>,
    message: &str,
) -> Option<crate::task_slots::LaunchError> {
    match crate::task_slots::record_error(lane, Some((series, message))) {
        Ok(error) => error,
        Err(error) => {
            tracing::warn!("record task slot error: {error:#}");
            None
        }
    }
}

pub(crate) const TASK_SLOT_ADMISSION: &str = "task slot admission refused: ";

/// reconciles cloud-writer supervisor every 60s while respecting escalated failure markers
pub(super) async fn cloud_writer_watchdog_loop() {
    const WATCHDOG_INTERVAL: Duration = Duration::from_secs(60);
    let mut interval = time::interval(WATCHDOG_INTERVAL);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut last_error: Option<String> = None;
    loop {
        interval.tick().await;
        if crate::daemon_restart::requester_pid().is_some() {
            continue;
        }
        match tokio::task::spawn_blocking(crate::commands::cloud_writer::ensure_running).await {
            Ok(Ok(true)) => {
                tracing::info!("cloud writer watchdog: supervisor was not running; started it");
                last_error = None;
            }
            Ok(Ok(false)) => {
                last_error = None;
            }
            Ok(Err(error)) => {
                let rendered = format!("{error:#}");
                if last_error.as_deref() != Some(&rendered) {
                    tracing::warn!("cloud writer watchdog: ensure failed: {rendered}");
                }
                last_error = Some(rendered);
            }
            Err(error) => {
                let rendered = format!("join: {error}");
                if last_error.as_deref() != Some(&rendered) {
                    tracing::warn!("cloud writer watchdog: ensure task failed: {rendered}");
                }
                last_error = Some(rendered);
            }
        }
    }
}

async fn local_task_projects(state: &AppState) -> Vec<(String, String)> {
    let self_machine = state.machine.id().to_string();
    combined_projects(state)
        .await
        .into_iter()
        .filter(|project| {
            project
                .machine_id
                .as_deref()
                .is_none_or(|machine| machine == self_machine)
        })
        .map(|project| (project.git_root.unwrap_or(project.cwd), project.project_id))
        .collect()
}

/// local configured projects' task caches plus the global lane; never reconciles refs
async fn task_dirs(state: &AppState) -> Vec<(std::path::PathBuf, Option<String>)> {
    let projects = local_task_projects(state).await;
    tokio::task::spawn_blocking(move || {
        let mut seen: std::collections::HashSet<std::path::PathBuf> =
            std::collections::HashSet::new();
        let mut dirs: Vec<(std::path::PathBuf, Option<String>)> = Vec::new();
        for (root, project_id) in projects {
            let dir = crate::tasks::project_cache_dir_for_root(std::path::Path::new(&root));
            if seen.insert(dir.clone()) {
                dirs.push((dir, Some(project_id)));
            }
        }
        if let Ok(global) = crate::tasks::global_tasks_dir()
            && seen.insert(global.clone())
        {
            dirs.push((global, None));
        }
        dirs
    })
    .await
    .unwrap_or_default()
}

struct TaskMirrorDirs {
    inventory: Vec<(PathBuf, Option<String>)>,
    claim_only: Vec<PathBuf>,
}

/// reconciles task refs every 30s; returns None on enumeration failure so callers skip pruning
async fn reconciled_task_dirs(state: &AppState) -> Option<TaskMirrorDirs> {
    let projects = local_task_projects(state).await;
    tokio::task::spawn_blocking(move || {
        let mut seen: std::collections::HashSet<std::path::PathBuf> =
            std::collections::HashSet::new();
        let mut dirs: Vec<(std::path::PathBuf, Option<String>)> = Vec::new();
        for (root, project_id) in projects {
            let dir = crate::tasks::project_dir_for_mirror(std::path::Path::new(&root));
            if seen.insert(dir.clone()) {
                crate::tasks::compact_closed_refs_if_due(std::path::Path::new(&root));
                dirs.push((dir, Some(project_id)));
            }
        }
        if let Ok(global) = crate::tasks::global_dir_for_mirror()
            && seen.insert(global.clone())
        {
            dirs.push((global, None));
        }
        let claim_only = crate::tasks::sync_registered_publish_lanes(&seen);
        TaskMirrorDirs {
            inventory: dirs,
            claim_only,
        }
    })
    .await
    .ok()
}

#[derive(Default)]
struct SlotSnapshotCache {
    local_rule_lanes: std::collections::BTreeSet<(PathBuf, String)>,
    dirs: std::collections::HashMap<PathBuf, CachedSlotDir>,
}

type MaterializedTerminalMap =
    std::collections::HashMap<PathBuf, (Option<(u64, u128)>, Arc<crate::tasks::TaskRecord>)>;

struct CachedSlotDir {
    entries: Arc<Vec<crate::tasks::MirrorEntry>>,
    rows: Arc<Vec<Arc<crate::tasks::TaskRecord>>>,
    /// Terminal records materialized for `task_slots`, keyed by file path +
    /// fingerprint so an unrelated open-task edit reuses them without re-reading
    /// or re-parsing closed markdown files from disk.
    materialized: MaterializedTerminalMap,
}

/// Builds `task_slots` snapshots off the Tokio executor, materializing only
/// terminal records `task_slots` actually reads (slot-rule tasks, ancestors and
/// blockers of open tasks, terminal pieces of open series under slot lanes, and
/// claimed terminal children of slot lanes) and reusing unchanged scans/files.
fn build_slot_scans(
    scans: &[(PathBuf, Arc<Vec<crate::tasks::MirrorEntry>>)],
    local_rule_lanes: std::collections::BTreeSet<(PathBuf, String)>,
    cache: &mut SlotSnapshotCache,
) -> Vec<crate::task_slots::Snapshot> {
    let local_rules_changed = cache.local_rule_lanes != local_rule_lanes;
    if local_rules_changed {
        cache.local_rule_lanes = local_rule_lanes;
    }
    let active_dirs: HashSet<&PathBuf> = scans.iter().map(|(dir, _)| dir).collect();
    cache.dirs.retain(|dir, _| active_dirs.contains(dir));

    let mut slot_scans = Vec::with_capacity(scans.len());
    for (dir, entries) in scans {
        if !local_rules_changed
            && let Some(cached) = cache.dirs.get(dir)
            && Arc::ptr_eq(&cached.entries, entries)
        {
            slot_scans.push((dir.clone(), Arc::clone(&cached.rows)));
            continue;
        }

        let prev_materialized = cache
            .dirs
            .remove(dir)
            .map(|cached| cached.materialized)
            .unwrap_or_default();
        let mut by_id: std::collections::HashMap<&str, &crate::tasks::MirrorEntry> =
            std::collections::HashMap::with_capacity(entries.len());
        let mut slot_lane_ids: HashSet<&str> = HashSet::new();
        for entry in entries.iter() {
            by_id.insert(entry.id(), entry);
            if entry.has_slot_rule()
                || cache
                    .local_rule_lanes
                    .contains(&(dir.clone(), entry.id().to_string()))
            {
                slot_lane_ids.insert(entry.id());
            }
        }

        let mut open_count = 0usize;
        let mut open_series_ids: HashSet<&str> = HashSet::new();
        let mut referenced_ids: HashSet<String> = HashSet::new();
        for entry in entries.iter() {
            let Some(record) = entry.as_full() else {
                continue;
            };
            open_count += 1;
            if record.slot_rule().is_none()
                && record
                    .parent_id
                    .as_deref()
                    .is_some_and(|parent| slot_lane_ids.contains(parent))
            {
                open_series_ids.insert(record.id.as_str());
            }
            for blocker in record.blockers() {
                referenced_ids.insert(blocker);
            }
            let mut ancestor = record.parent_id.as_deref();
            while let Some(id) = ancestor {
                if !referenced_ids.insert(id.to_string()) {
                    break;
                }
                ancestor = by_id.get(id).and_then(|parent| parent.parent_id());
            }
        }

        let mut rows = Vec::with_capacity(open_count + 32);
        let mut next_materialized = std::collections::HashMap::new();
        for entry in entries.iter() {
            if let Some(record) = entry.as_full() {
                rows.push(Arc::clone(record));
                continue;
            }
            let needed = entry.has_slot_rule()
                || slot_lane_ids.contains(entry.id())
                || referenced_ids.contains(entry.id())
                || entry.parent_id().is_some_and(|parent| {
                    open_series_ids.contains(parent)
                        || (slot_lane_ids.contains(parent) && entry.claimed_by().is_some())
                });
            if !needed {
                continue;
            }
            if entry.fingerprint.is_some()
                && let Some((prev_fp, prev_record)) = prev_materialized.get(&entry.path)
                && *prev_fp == entry.fingerprint
            {
                rows.push(Arc::clone(prev_record));
                next_materialized.insert(
                    entry.path.clone(),
                    (entry.fingerprint, Arc::clone(prev_record)),
                );
                continue;
            }
            if let Ok(record) = entry.materialize() {
                rows.push(Arc::clone(&record));
                next_materialized.insert(entry.path.clone(), (entry.fingerprint, record));
            }
        }

        let rows = Arc::new(rows);
        cache.dirs.insert(
            dir.clone(),
            CachedSlotDir {
                entries: Arc::clone(entries),
                rows: Arc::clone(&rows),
                materialized: next_materialized,
            },
        );
        slot_scans.push((dir.clone(), rows));
    }
    slot_scans
}

/// reconciles task caches into Zero, releasing dead-session claims and pruning vanished tasks
async fn mirror_tasks_to_sync(
    state: &AppState,
    slots: &watch::Sender<Vec<crate::task_slots::Snapshot>>,
    slot_cache: &Arc<std::sync::Mutex<SlotSnapshotCache>>,
) {
    // skip git fetch during quiet windows; slots still refresh
    if crate::windows::quiet_active() {
        slots.send_modify(|_| {});
        return;
    }
    let self_machine = state.machine.id().to_string();
    // prune only when every inventory scan succeeded so scan failures cannot wipe the table
    let Some(TaskMirrorDirs {
        inventory,
        claim_only,
    }) = reconciled_task_dirs(state).await
    else {
        tracing::warn!("task mirror: dir enumeration failed; skipping prune this tick");
        return;
    };
    let config = tokio::task::spawn_blocking(crate::config::Config::load)
        .await
        .ok()
        .and_then(Result::ok)
        .map(Arc::new);
    let mut scan_complete = true;
    let revoked: std::collections::HashSet<String> =
        tokio::task::spawn_blocking(crate::cloud_fleet::revoked_machine_ids)
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();
    let mut scans = Vec::new();
    for (dir, project, in_inventory) in inventory
        .into_iter()
        .map(|(dir, project)| (dir, project, true))
        .chain(claim_only.into_iter().map(|dir| (dir, None, false)))
    {
        let task_dir = dir.clone();
        let revoked = revoked.clone();
        let lease_machine = self_machine.clone();
        let scanned = tokio::task::spawn_blocking(move || {
            crate::tasks::scan_and_release_dead_claims_entries(
                &dir,
                project.as_deref(),
                &crate::tasks::holder_liveness,
                Some(lease_machine.as_str()),
                &|machine: &str| revoked.contains(machine),
            )
        })
        .await;
        let entries = match scanned {
            Ok(entries) => entries,
            Err(error) => {
                // skip prune when a scan failed so missing rows are not deleted
                tracing::warn!("task mirror: a task dir scan failed ({error}); skipping prune");
                scan_complete &= !in_inventory;
                continue;
            }
        };
        if in_inventory {
            scans.push((task_dir, entries));
        }
    }
    if slots.receiver_count() > 0 {
        let scans_for_slots = scans.clone();
        let cache_for_slots = Arc::clone(slot_cache);
        if let Ok(slot_scans) = tokio::task::spawn_blocking(move || {
            let local_rule_lanes = crate::task_slots::local_rule_lanes();
            let mut cache = cache_for_slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            build_slot_scans(&scans_for_slots, local_rule_lanes, &mut cache)
        })
        .await
        {
            slots.send_replace(slot_scans);
        }
    }
    let closed_days = config
        .as_ref()
        .map_or(0, |config| config.tasks.mirror_closed_days);
    let closed_cutoff_ms = (closed_days > 0)
        .then(|| crate::events::now_ms().saturating_sub(closed_days.saturating_mul(86_400_000)));
    // project only the newest copy per id across lanes; cloud authority stays with the owning lane
    let capacity = scans.iter().map(|(_, entries)| entries.len()).sum();
    let mut newest = MirroredTasks::with_capacity(capacity);
    for (_, entries) in &scans {
        for entry in entries.iter() {
            let (latest, owned) = newest.entry(entry.id()).or_insert((entry, false));
            *owned |= entry.is_cloud_authority();
            if entry.updated_at() > latest.updated_at() {
                *latest = entry;
            }
        }
    }
    let mut ancestors = HashSet::new();
    for entry in newest
        .values()
        .map(|&(entry, _)| entry)
        .filter(|entry| !entry.status().is_terminal())
    {
        let mut parent = entry.parent_id();
        while let Some(id) = parent.filter(|id| ancestors.insert(*id)) {
            parent = newest.get(id).and_then(|&(entry, _)| entry.parent_id());
        }
    }
    let hot = launch_tasks(&newest);
    let mut counts = crate::sync::writer::TaskCounts::default();
    for &(entry, _) in newest.values() {
        let Some(record) = entry.as_full() else {
            continue;
        };
        match record.status {
            crate::tasks::TaskStatus::Open => counts.open += 1,
            crate::tasks::TaskStatus::InProgress => counts.in_progress += 1,
            crate::tasks::TaskStatus::Blocked => counts.blocked += 1,
            _ => continue,
        }
        if record.status == crate::tasks::TaskStatus::Blocked || owner_waiting(record) {
            counts.waiting_on_owner += 1;
        }
    }
    *state
        .task_counts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(counts);
    // keep closed ancestors while open children need their titles
    if let Some(cutoff) = closed_cutoff_ms {
        newest.retain(|id, (entry, _)| {
            !entry.status().is_terminal() || entry.updated_at() >= cutoff || ancestors.contains(id)
        });
    }
    let task_cloud_authority = state.sync_writer.task_cloud_authority();
    let mut keep = Vec::with_capacity(newest.len());
    let mut cloud_keep = Vec::with_capacity(newest.len());
    let mut pending = Vec::new();
    {
        let projected = state.task_projection_fingerprints.lock().await;
        for &(entry, owned) in newest.values() {
            keep.push(entry.id().to_string());
            if owned {
                cloud_keep.push(entry.id().to_string());
            }
            let authoritative = owned && task_cloud_authority;
            let flags = crate::sync::writer::TaskListFlags {
                active_ancestor: ancestors.contains(entry.id()),
                hot: hot.contains(entry.id()),
            };
            if projected.get(entry.id()).is_some_and(|held| {
                held.key.matches_entry(entry)
                    && held.authoritative == authoritative
                    && held.flags == flags
            }) {
                continue;
            }
            pending.push((entry, authoritative, flags));
        }
    }
    for (entry, authoritative, flags) in pending {
        let Ok(record) = entry.materialize() else {
            continue;
        };
        let fingerprint = serde_json::to_vec(&*record).ok().map(|encoded| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            encoded.hash(&mut hasher);
            authoritative.hash(&mut hasher);
            flags.active_ancestor.hash(&mut hasher);
            flags.hot.hash(&mut hasher);
            hasher.finish()
        });
        let Some(fingerprint) = fingerprint else {
            state
                .sync_writer
                .write_task_upsert_with_authority(
                    &record,
                    Some(&self_machine),
                    authoritative,
                    Some(flags),
                )
                .await;
            continue;
        };
        let projection = TaskProjection {
            key: ProjectedTaskKey::from_entry(entry),
            authoritative,
            flags,
            fingerprint,
        };
        {
            let mut projected = state.task_projection_fingerprints.lock().await;
            if let Some(held) = projected.get_mut(&record.id)
                && held.fingerprint == fingerprint
            {
                *held = projection;
                continue;
            }
        }
        if state
            .sync_writer
            .write_task_upsert_with_authority(
                &record,
                Some(&self_machine),
                authoritative,
                Some(flags),
            )
            .await
        {
            state
                .task_projection_fingerprints
                .lock()
                .await
                .insert(record.id.clone(), projection);
        }
    }
    if scan_complete {
        state
            .task_projection_fingerprints
            .lock()
            .await
            .retain(|id, _| newest.contains_key(id.as_str()));
        state
            .sync_writer
            .write_tasks_prune(&keep, &cloud_keep)
            .await;
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct TaskCreateBody {
    /// Caller-chosen task id used to reconcile an interrupted create.
    #[serde(default)]
    pub(super) request_id: Option<String>,
    /// Source of a non-agent CLI create, such as a scheduled command.
    #[serde(default)]
    pub(super) creator_origin: Option<String>,
    /// Use the configured global task lane instead of the caller's project.
    #[serde(default)]
    pub(super) global: bool,
    pub(super) title: String,
    #[serde(default)]
    pub(super) body: Option<String>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) assignees: Vec<String>,
    #[serde(default)]
    pub(super) labels: Vec<String>,
    #[serde(default)]
    pub(super) priority: Option<u8>,
    #[serde(default)]
    pub(super) placement: Option<String>,
    #[serde(default)]
    pub(super) parent_id: Option<String>,
    #[serde(default)]
    pub(super) blocked_by: Vec<String>,
    /// Position in the assignees' queue; lower runs first.
    #[serde(default)]
    pub(super) queue_order: Option<f64>,
    /// Working directory of the owning project. The task lands in that
    /// project's hidden Git-ref lane. Omitted → the global lane.
    #[serde(default)]
    pub(super) cwd: Option<String>,
    /// URL-safe base64 of the caller's Unix working-directory bytes.
    #[serde(default)]
    pub(super) cwd_bytes: Option<String>,
    /// Owning project id (alternative to `cwd`; resolved from the daemon's
    /// project inventory).
    #[serde(default)]
    pub(super) project: Option<String>,
    /// Opt into a publication receipt (`{task, publication}`) instead of a bare record.
    #[serde(default)]
    pub(super) receipt: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct TaskUpdateBody {
    /// Caller-chosen id that makes a retried update (append, claim, release)
    /// apply once. Requires `cwd`.
    #[serde(default)]
    pub(super) request_id: Option<String>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) status: Option<String>,
    /// Owner lane report in `STATE: one line` form (working|blocked|needs|landed).
    #[serde(default)]
    pub(super) owner_status: Option<String>,
    #[serde(default)]
    pub(super) placement: Option<String>,
    /// Reason to park the series, or an empty string to unpark it.
    #[serde(default)]
    pub(super) slot_park: Option<String>,
    #[serde(default)]
    pub(super) body: Option<String>,
    /// Opt into CLI update semantics using the caller's working directory.
    #[serde(default)]
    pub(super) cwd: Option<String>,
    /// URL-safe base64 of the caller's Unix working-directory bytes.
    #[serde(default)]
    pub(super) cwd_bytes: Option<String>,
    #[serde(default)]
    pub(super) append: Option<String>,
    #[serde(default)]
    pub(super) note: Option<String>,
    #[serde(default)]
    pub(super) priority: Option<u8>,
    #[serde(default)]
    pub(super) assignees: Vec<String>,
    #[serde(default)]
    pub(super) unassign: Vec<String>,
    #[serde(default)]
    pub(super) labels: Vec<String>,
    #[serde(default)]
    pub(super) remove_labels: Vec<String>,
    #[serde(default)]
    pub(super) parent_id: Option<String>,
    #[serde(default)]
    pub(super) blocked_by: Vec<String>,
    #[serde(default)]
    pub(super) remove_blockers: Vec<String>,
    /// Position in the assignees' queue; lower runs first.
    #[serde(default)]
    pub(super) queue_order: Option<f64>,
    /// Claim for this canonical session id (sets claimed_by, open → in_progress).
    #[serde(default)]
    pub(super) claim: Option<String>,
    /// Release any current claim (in_progress → open).
    #[serde(default)]
    pub(super) release: bool,
    /// Opt into a publication receipt (`{task, publication}` or `{tasks, publications}`).
    #[serde(default)]
    pub(super) receipt: bool,
}

/// Apply one ordinary update across multiple tasks under one deadline and batch publish.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct TaskBatchUpdateBody {
    /// Task ids or unambiguous prefixes, resolved from the caller's `cwd`.
    pub(super) ids: Vec<String>,
    #[serde(flatten)]
    pub(super) update: TaskUpdateBody,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct TaskLinkBody {
    /// Session id to attach as provenance.
    #[serde(default)]
    pub(super) session: Option<String>,
    /// Full commit sha to attach as provenance; abbreviations are rejected.
    #[serde(default)]
    pub(super) commit: Option<String>,
    /// Working directory; selects CLI link semantics when present.
    #[serde(default)]
    pub(super) cwd: Option<String>,
    /// URL-safe base64 of the caller's Unix working-directory bytes.
    #[serde(default)]
    pub(super) cwd_bytes: Option<String>,
    /// Resolved session ids to attach (requires `cwd`).
    #[serde(default)]
    pub(super) sessions: Vec<String>,
    /// Full commit shas to attach, applied before sessions (requires `cwd`).
    #[serde(default)]
    pub(super) commits: Vec<String>,
    /// Hexadecimal commit shas to remove and tombstone, applied last (requires `cwd`).
    #[serde(default)]
    pub(super) unlink_commits: Vec<String>,
    /// Opt into a publication receipt (`{task, publication}`) instead of a bare record.
    #[serde(default)]
    pub(super) receipt: bool,
}

/// Local publication state of a task write (`POST /api/tasks/{id}/publish` establishes remote acceptance).
#[derive(Serialize, utoipa::ToSchema)]
struct TaskPublicationReceipt {
    id: String,
    state: crate::tasks::PublicationState,
}

async fn task_publication_receipts(
    targets: Vec<(std::path::PathBuf, String)>,
) -> Result<Vec<TaskPublicationReceipt>, ApiError> {
    tokio::task::spawn_blocking(move || {
        targets
            .into_iter()
            .map(|(dir, id)| TaskPublicationReceipt {
                state: crate::tasks::task_publication_state(&dir, &id),
                id,
            })
            .collect()
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct TaskPublishBody {
    /// Caller working directory; its project lane selects the task, then the global lane.
    #[serde(default)]
    pub(super) cwd: Option<String>,
    /// URL-safe base64 of the caller's Unix working-directory bytes.
    #[serde(default)]
    pub(super) cwd_bytes: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct TaskPublishResponse {
    /// Full resolved task id.
    pub(super) id: String,
    /// Remote the origin acknowledged the task refs on.
    pub(super) remote: String,
    pub(super) published: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct TaskGetQuery {
    /// The caller's working directory determines project-lane precedence.
    #[serde(default)]
    pub(super) cwd: Option<String>,
    /// URL-safe base64 of the caller's Unix working-directory bytes.
    #[serde(default)]
    pub(super) cwd_bytes: Option<String>,
    /// Include the task's notes, which live in its log rather than the record.
    #[serde(default)]
    pub(super) notes: bool,
}

#[derive(Deserialize)]
pub(super) struct TaskSlotPreviewQuery {
    pub(super) machine: Option<String>,
    /// JSON of an unsaved rule to preview in place of the saved one.
    pub(super) rule: Option<String>,
    pub(super) release_series: Option<String>,
}

pub(super) async fn task_slot_preview_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(query): Query<TaskSlotPreviewQuery>,
) -> Result<axum::Json<Json>, ApiError> {
    paths::validate_task_id(&id).map_err(ApiError::from)?;
    let machine = query
        .machine
        .as_deref()
        .unwrap_or(state.machine_id.as_ref());
    paths::validate_machine_id(machine).map_err(ApiError::from)?;
    if machine != state.machine_id.as_ref() {
        require_actor(
            &actor,
            crate::authorization::Action::TaskRead,
            &crate::authorization::Resource::machine(machine),
        )?;
    }
    let rule = query
        .rule
        .as_deref()
        .map(serde_json::from_str::<Json>)
        .transpose()
        .map_err(|error| ApiError::bad_request(format!("invalid slot rule: {error}")))?;
    let release_series = query
        .release_series
        .map_or_else(Vec::new, |ids| ids.split(',').map(str::to_owned).collect());
    apply_local_or_route_machine_action(
        &state,
        &actor,
        machine,
        federation::MachineAction::TaskSlotPreview {
            lane: id,
            rule,
            release_series,
        },
    )
    .await
    .map(axum::Json)
}

pub(super) async fn local_task_slot_preview(
    state: &AppState,
    actor: &crate::authorization::Actor,
    lane: String,
    rule: Option<Json>,
    release_series: Vec<String>,
) -> Result<Json, ApiError> {
    paths::validate_task_id(&lane).map_err(ApiError::from)?;
    let (dir, project) = locate_task(state, &lane)
        .await
        .ok_or_else(|| ApiError::not_found(format!("no such task `{lane}`")))?;
    require_actor(
        actor,
        crate::authorization::Action::TaskRead,
        &crate::authorization::Resource::task(&lane, project, Some(state.machine_id.to_string())),
    )?;
    tokio::task::spawn_blocking(move || {
        crate::task_slots::preview_lane_rule(&dir, &lane, rule, &release_series)
    })
    .await
    .map_err(|error| ApiError::internal(format!("task slot preview join: {error}")))?
    .map_err(ApiError::from)
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct TaskGetResponse {
    /// The task's JSON representation includes its markdown body; its status
    /// accounts for open blockers.
    #[schema(value_type = crate::tasks::TaskRecord)]
    pub(super) task: serde_json::Value,
    pub(super) directory: String,
    freshness: Option<String>,
    /// Every task this one names as a blocker, in its own order.
    pub(super) blockers: Vec<crate::tasks::BlockerRow>,
    /// Tasks in any lane that name this one as a blocker.
    pub(super) blocks: Vec<crate::tasks::TaskRecord>,
    /// With `notes`: every note, oldest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) notes: Option<Vec<crate::tasks::TaskNote>>,
    /// With `notes`: notes the log names but could not supply.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    missing_notes: Option<crate::tasks::MissingTaskNotes>,
}

/// resolve task dir and project id from cwd/project, falling back to global
async fn resolve_create_dir(
    state: &AppState,
    cwd: Option<&str>,
    project: Option<&str>,
) -> Result<(std::path::PathBuf, Option<String>), ApiError> {
    if let Some(cwd) = cwd.filter(|c| !c.trim().is_empty()) {
        let self_machine = state.machine.id().to_string();
        let requested = crate::projects::ProjectRecord::derive_for_inventory(
            std::path::Path::new(cwd),
            Some(&self_machine),
        );
        let configured = combined_projects(state)
            .await
            .into_iter()
            .find(|project| {
                project.project_id == requested.project_id
                    && project
                        .machine_id
                        .as_deref()
                        .is_none_or(|machine| machine == self_machine)
            })
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "`{cwd}` is not one of this machine's configured workspaces"
                ))
            })?;
        let root = configured
            .git_root
            .clone()
            .unwrap_or_else(|| configured.cwd.clone());
        return Ok((
            crate::tasks::project_dir_for_write(std::path::Path::new(&root))
                .map_err(ApiError::from)?,
            Some(configured.project_id),
        ));
    }
    if let Some(project_id) = project.filter(|p| !p.trim().is_empty()) {
        for (dir, id) in task_dirs(state).await {
            if id.as_deref() == Some(project_id) {
                return Ok((dir, id));
            }
        }
        return Err(ApiError::not_found(format!(
            "unknown project `{project_id}`"
        )));
    }
    let dir = crate::tasks::global_tasks_dir().map_err(ApiError::from)?;
    Ok((dir, None))
}

pub(super) async fn locate_task(
    state: &AppState,
    task_id: &str,
) -> Option<(std::path::PathBuf, Option<String>)> {
    for (dir, project) in task_dirs(state).await {
        if crate::paths::task_record_path(&dir, task_id)
            .map(|p| p.exists())
            .unwrap_or(false)
        {
            return Some((dir, project));
        }
    }
    None
}

/// Read a single merged task using project-then-global lane precedence.
#[utoipa::path(get, path = "/api/tasks/{id}", tag = "tasks",
    params(("id" = String, Path, description = "task id"),
           ("cwd" = Option<String>, Query, description = "caller working directory"),
           ("cwd_bytes" = Option<String>, Query, description = "URL-safe base64 of the caller working-directory bytes"),
           ("notes" = Option<bool>, Query, description = "include the task's notes")),
    responses((status = 200, body = TaskGetResponse), (status = 400, description = "task read failed")))]
pub(super) async fn task_get_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(query): Query<TaskGetQuery>,
) -> Result<axum::Json<TaskGetResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::TaskRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let cwd = task_caller_cwd(query.cwd.as_deref(), query.cwd_bytes.as_deref())?;
    let response = tokio::task::spawn_blocking(move || -> anyhow::Result<TaskGetResponse> {
        let (dir, id) = crate::tasks::locate_for_read(&cwd, &id)?;
        let mut stale = None;
        let (dir, mut record) =
            crate::tasks::load_record_and_dir_for_read_reporting(&dir, &id, |error| {
                stale = Some(format!("Team Machine: {error}"));
            })?;
        crate::tasks::refresh_stale_lane(&dir);
        let listing = crate::commands::tasks::read_task_dependencies(&cwd, &record)?;
        if let Some(current) = listing.iter().find(|t| t.id == record.id) {
            record.status = current.status;
        }
        let blockers = record
            .blockers()
            .into_iter()
            .map(|blocker| {
                let task = listing.iter().find(|t| t.id == blocker);
                crate::tasks::BlockerRow {
                    title: task.map(|t| t.title.clone()),
                    status: task.map(|t| t.status),
                    id: blocker,
                }
            })
            .collect();
        let blocks = listing
            .into_iter()
            .filter(|t| t.blockers().contains(&record.id))
            .collect();
        let (notes, missing_notes) = if query.notes {
            // unflushed notes exist only in the local record
            let local = crate::tasks::load_local_record_for_read(&dir, &record.id)
                .unwrap_or_else(|_| record.clone());
            let log = crate::tasks::task_notes(&dir, &local)?;
            let notes = log
                .entries
                .into_iter()
                .map(|(id, text)| crate::tasks::TaskNote::new(&id, text))
                .collect();
            (Some(notes), log.missing)
        } else {
            (None, None)
        };
        Ok(TaskGetResponse {
            task: record.to_json()?,
            directory: dir.display().to_string(),
            freshness: stale.or_else(|| crate::tasks::sync_freshness_note(&dir)),
            blockers,
            blocks,
            notes,
            missing_notes,
        })
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(axum::Json(response))
}

/// locates a task by caller cwd (project lane then global) and returns its dir, id, and project_id
async fn locate_task_for_caller(
    state: &AppState,
    cwd: std::path::PathBuf,
    id: String,
) -> Result<(std::path::PathBuf, String, Option<String>), ApiError> {
    let dirs = task_dirs(state).await;
    let machine = state.machine.id().to_string();
    tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let cwd = cwd.as_path();
        let (dir, id) = crate::tasks::locate_for_read(cwd, &id)?;
        let project = dirs
            .into_iter()
            .find_map(|(candidate, project)| (candidate == dir).then_some(project))
            .unwrap_or_else(|| {
                let project =
                    crate::projects::ProjectRecord::derive_for_inventory(cwd, Some(&machine));
                project.git_root.as_deref().and_then(|root| {
                    (crate::tasks::project_cache_dir_for_root(std::path::Path::new(root)) == dir)
                        .then_some(project.project_id)
                })
            });
        Ok((dir, id, project))
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("{e:#}")))
}

fn task_caller_cwd(
    cwd: Option<&str>,
    cwd_bytes: Option<&str>,
) -> Result<std::path::PathBuf, ApiError> {
    if let Some(encoded) = cwd_bytes {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(encoded)
                .map_err(|error| ApiError::bad_request(format!("invalid cwd_bytes: {error}")))?;
            return Ok(std::path::PathBuf::from(std::ffi::OsString::from_vec(
                bytes,
            )));
        }
        #[cfg(not(unix))]
        {
            let _ = encoded;
            return Err(ApiError::bad_request("cwd_bytes requires Unix"));
        }
    }
    cwd.map(std::path::PathBuf::from)
        .ok_or_else(|| ApiError::bad_request("caller cwd is required"))
}

fn owner_waiting(record: &crate::tasks::TaskRecord) -> bool {
    record.owner_status.as_ref().is_some_and(|status| {
        matches!(
            status.state,
            crate::tasks::OwnerState::Needs | crate::tasks::OwnerState::Blocked
        )
    })
}

type MirroredTasks<'a> = HashMap<&'a str, (&'a crate::tasks::MirrorEntry, bool)>;

/// active tasks shown before any list is opened (in-motion work, two-level slot children, and ancestors)
fn launch_tasks<'a>(newest: &MirroredTasks<'a>) -> HashSet<&'a str> {
    let parent_of = |id: &str| newest.get(id).and_then(|&(entry, _)| entry.parent_id());
    let lanes: HashSet<&str> = newest
        .values()
        .filter_map(|&(entry, _)| entry.as_full())
        .filter(|record| !record.status.is_terminal() && record.slot_rule().is_some())
        .map(|record| record.id.as_str())
        .collect();
    let mut hot = HashSet::new();
    for record in newest
        .values()
        .filter_map(|&(entry, _)| entry.as_full())
        .filter(|record| !record.status.is_terminal())
    {
        let parent = record.parent_id.as_deref();
        let in_lane = [Some(record.id.as_str()), parent, parent.and_then(parent_of)]
            .into_iter()
            .flatten()
            .any(|id| lanes.contains(id));
        if !(in_lane
            || record.claimed_by.is_some()
            || !record.assignees.is_empty()
            || matches!(
                record.status,
                crate::tasks::TaskStatus::InProgress | crate::tasks::TaskStatus::Blocked
            ))
        {
            continue;
        }
        let mut id = Some(record.id.as_str());
        while let Some(current) = id.filter(|current| hot.insert(*current)) {
            id = parent_of(current);
        }
    }
    hot
}

pub(super) async fn persist_task_project(
    mut record: crate::tasks::TaskRecord,
    project: Option<String>,
    state: &AppState,
) -> crate::tasks::TaskRecord {
    record.project = project;
    write_task_row_outside_mirror(state, &record).await;
    record
}

/// invalidates mirror fingerprint after an out-of-band request write
async fn write_task_row_outside_mirror(state: &AppState, record: &crate::tasks::TaskRecord) {
    let flags = state
        .task_projection_fingerprints
        .lock()
        .await
        .get(&record.id)
        .map(|projected| projected.flags);
    state
        .sync_writer
        .write_task_upsert_with_authority(
            record,
            Some(state.machine.id()),
            record.is_cloud_authority() && state.sync_writer.task_cloud_authority(),
            flags,
        )
        .await;
    state
        .task_projection_fingerprints
        .lock()
        .await
        .remove(&record.id);
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct TasksListQuery {
    /// Return only the task with this id.
    pub(super) id: Option<String>,
    /// Return only tasks whose title equals this exactly.
    pub(super) title: Option<String>,
    /// Return only tasks carrying this label.
    pub(super) label: Option<String>,
    /// Return only direct children of this task.
    pub(super) parent_id: Option<String>,
    /// Return only tasks that are not done or canceled.
    #[serde(default)]
    pub(super) open: bool,
    /// Caller cwd enables the CLI-compatible lane listing response.
    pub(super) cwd: Option<String>,
    /// Encoded caller cwd for paths that are not UTF-8 (on Unix).
    pub(super) cwd_bytes: Option<String>,
    /// CLI status filter. Terminal tasks are included when explicitly selected.
    pub(super) status: Option<String>,
    /// Tasks assigned to or claimed by this session.
    pub(super) assignee: Option<String>,
    /// JSON array of labels; every label must match.
    pub(super) labels: Option<String>,
    /// Words the id, title and body must all hold between them; set `bodies` too.
    pub(super) search: Option<String>,
    #[serde(default)]
    pub(super) all_projects: bool,
    #[serde(default)]
    pub(super) all: bool,
    #[serde(default)]
    pub(super) global: bool,
    #[serde(default)]
    pub(super) bodies: bool,
    /// Include each task's field_marks; left out of listings by default.
    #[serde(default)]
    field_marks: bool,
    /// Return only this many rows, first in list order; needs `cwd` and no `title` or `open`.
    limit: Option<usize>,
    /// Count other project lanes only for an empty text listing.
    #[serde(default)]
    pub(super) other_project_count: bool,
}

/// List reconciled file-backend tasks with optional CLI lane filters.
#[utoipa::path(get, path = "/api/tasks", tag = "tasks", params(TasksListQuery),
    responses((status = 200, body = Vec<crate::tasks::TaskRecord>)))]
pub(super) async fn tasks_list_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<TasksListQuery>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::TaskRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    if query.cwd.is_some() || query.cwd_bytes.is_some() {
        #[cfg(unix)]
        let cwd = if let Some(encoded) = query.cwd_bytes.as_deref() {
            use std::os::unix::ffi::OsStringExt;
            let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(encoded)
                .map_err(|error| ApiError::bad_request(format!("invalid cwd_bytes: {error}")))?;
            std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes))
        } else {
            std::path::PathBuf::from(query.cwd.as_deref().unwrap_or_default())
        };
        #[cfg(not(unix))]
        let cwd = std::path::PathBuf::from(query.cwd.as_deref().unwrap_or_default());
        let status = query
            .status
            .as_deref()
            .map(crate::tasks::TaskStatus::parse)
            .transpose()
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        let mut labels: Vec<String> = query
            .labels
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| ApiError::bad_request(format!("invalid labels: {error}")))?
            .unwrap_or_default();
        if let Some(label) = query.label.clone() {
            labels.push(label);
        }
        let mut assignees = Vec::new();
        if let Some(assignee) = query.assignee.as_ref() {
            assignees.push(assignee.clone());
            let id = assignee.split('@').next().unwrap_or(assignee);
            if crate::session_id::is_canonical(id)
                && let Some(slug) = mail_sender_slug(&state, assignee).await
            {
                assignees.push(slug);
            }
        }
        let filter = crate::tasks::TaskFilter {
            status,
            include_terminal: query.all,
            assignees,
            labels,
            parent_ids: query.parent_id.iter().cloned().collect(),
            bodies: query.bodies,
            ids: query
                .id
                .clone()
                .map(|id| std::sync::Arc::new(std::collections::BTreeSet::from([id]))),
            words: crate::tasks::TaskFilter::search_words(
                query.search.as_deref().unwrap_or_default(),
            ),
            ..crate::tasks::TaskFilter::everything()
        };
        let response = tokio::task::spawn_blocking(move || -> anyhow::Result<serde_json::Value> {
            let mut listing = crate::commands::tasks::read_task_list(
                &cwd,
                query.all_projects,
                query.global,
                filter.clone(),
                query.limit.filter(|_| query.title.is_none() && !query.open),
            )?;
            listing.tasks.retain(|task| {
                query.id.as_deref().is_none_or(|id| task.id == id)
                    && query
                        .title
                        .as_deref()
                        .is_none_or(|title| task.title == title)
                    && !(query.open && task.status.is_terminal())
            });
            let other_project_count = if query.other_project_count
                && filter.words.is_empty()
                && listing.tasks.is_empty()
                && (query.global || !query.all_projects)
            {
                Some(crate::commands::tasks::count_other_project_tasks(&listing.dirs, filter)?)
            } else {
                None
            };
            let rows = listing
                .tasks
                .iter()
                .map(|task| task.to_json_fields(query.bodies, query.field_marks))
                .collect::<serde_json::Result<Vec<_>>>()?;
            let freshness: Vec<_> = if query.global {
                Vec::new()
            } else {
                listing
                    .dirs
                    .iter()
                    .filter_map(|dir| {
                        crate::tasks::refresh_stale_lane(dir);
                        crate::tasks::sync_freshness_note(dir)
                            .map(|note| serde_json::json!({"directory": dir.to_string_lossy(), "note": note}))
                    })
                    .collect()
            };
            let mut response = serde_json::json!({
                "directories": listing.dirs.iter().map(|dir| dir.to_string_lossy()).collect::<Vec<_>>(),
                "other_project_count": other_project_count,
                "partial": !listing.errors.is_empty(),
                "errors": listing.errors.iter().map(|(lane, reason)| {
                    serde_json::json!({"lane": lane, "reason": reason})
                }).collect::<Vec<_>>(),
                "freshness": freshness,
            });
            response["tasks"] = serde_json::Value::Array(rows);
            Ok(response)
        })
        .await
        .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        return Ok(axum::Json(response));
    }
    let dirs = task_dirs(&state).await;
    let include_field_marks = query.field_marks;
    let tasks = tokio::task::spawn_blocking(move || {
        let mut all = Vec::new();
        for (dir, project) in dirs {
            all.extend(crate::tasks::scan(&dir, project.as_deref()));
        }
        all.retain(|task| {
            query.id.as_deref().is_none_or(|id| task.id == id)
                && query
                    .parent_id
                    .as_deref()
                    .is_none_or(|id| task.parent_id.as_deref() == Some(id))
                && query
                    .title
                    .as_deref()
                    .is_none_or(|title| task.title == title)
                && query
                    .label
                    .as_deref()
                    .is_none_or(|label| task.labels.iter().any(|l| l == label))
                && !(query.open && task.status.is_terminal())
        });
        all.sort_by(crate::tasks::TaskRecord::cmp_newest_first);
        all
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?;
    let mut value =
        serde_json::to_value(tasks).map_err(|error| ApiError::internal(error.to_string()))?;
    if !include_field_marks && let Some(rows) = value.as_array_mut() {
        for row in rows {
            if let Some(row) = row.as_object_mut() {
                row.remove("field_marks");
            }
        }
    }
    Ok(axum::Json(value))
}

/// `POST /api/tasks` — create a task; returns the full record (id included).
#[utoipa::path(post, path = "/api/tasks", tag = "tasks",
    request_body = TaskCreateBody,
    responses((status = 200, body = crate::tasks::TaskRecord), (status = 400, description = "invalid task"), (status = 422, description = "identified create rejected before writing")))]
pub(super) async fn task_create_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<TaskCreateBody>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let rejection_status = if body.request_id.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::BAD_REQUEST
    };
    let rejected = |message: String| ApiError {
        status: rejection_status,
        message,
    };
    if body.title.trim().is_empty() {
        return Err(rejected("task title must not be empty".into()));
    }
    let status = match body.status.as_deref() {
        Some(s) => {
            Some(crate::tasks::TaskStatus::parse(s).map_err(|e| rejected(format!("{e:#}")))?)
        }
        None => None,
    };
    // cwd opts into CLI lane resolution and markdown response body
    let cli_semantics = body.global
        || body.cwd_bytes.is_some()
        || body
            .cwd
            .as_deref()
            .is_some_and(|cwd| !cwd.trim().is_empty());
    if body.global && body.project.is_some() {
        return Err(rejected(
            "global task creation cannot select a project".into(),
        ));
    }
    let (dir, project, hook_cwd, resolved_parent) = if body.global {
        let (dir, project) = tokio::task::spawn_blocking(|| {
            Ok::<_, anyhow::Error>((crate::tasks::global_tasks_dir()?, None))
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| rejected(format!("{e:#}")))?;
        (dir, project, None, None)
    } else if cli_semantics {
        let cwd = task_caller_cwd(body.cwd.as_deref(), body.cwd_bytes.as_deref())
            .map_err(|error| rejected(error.message))?;
        let hook_cwd = cwd.clone();
        let dirs = task_dirs(&state).await;
        let machine = state.machine.id().to_string();
        let parent_id = body.parent_id.clone();
        let (dir, project, parent_record) =
            tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                let cwd = cwd.as_path();
                let (dir, parent_record) =
                    crate::tasks::resolve_create_lane(cwd, parent_id.as_deref())?;
                let project = dirs
                    .into_iter()
                    .find_map(|(candidate, project)| (candidate == dir).then_some(project))
                    .unwrap_or_else(|| {
                        let project = crate::projects::ProjectRecord::derive_for_inventory(
                            cwd,
                            Some(&machine),
                        );
                        project.git_root.as_deref().and_then(|root| {
                            (crate::tasks::project_cache_dir_for_root(std::path::Path::new(root))
                                == dir)
                                .then_some(project.project_id)
                        })
                    });
                Ok((dir, project, parent_record))
            })
            .await
            .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
            .map_err(|e| {
                if e.is::<crate::tasks::CloudParentLookupUnavailable>() {
                    ApiError {
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        message: format!("{e:#}"),
                    }
                } else {
                    rejected(format!("{e:#}"))
                }
            })?;
        (dir, project, Some(hook_cwd), Some(parent_record))
    } else {
        let (dir, project) =
            resolve_create_dir(&state, body.cwd.as_deref(), body.project.as_deref()).await?;
        let hook_cwd = body
            .cwd
            .as_deref()
            .filter(|cwd| !cwd.trim().is_empty())
            .map(std::path::PathBuf::from);
        (dir, project, hook_cwd, None)
    };
    let resource = project
        .as_deref()
        .map(|project| {
            crate::authorization::Resource::project(project, Some(state.machine_id.to_string()))
        })
        .unwrap_or_else(|| crate::authorization::Resource::machine(state.machine_id.as_ref()));
    require_actor(&actor, crate::authorization::Action::TaskWrite, &resource)?;
    if cli_semantics
        && state.participant
        && !body.assignees.is_empty()
        && crate::tasks::task_lane_is_machine_local(&dir)
    {
        return Err(rejected(
            "this task lane is machine-local; use a shared task lane to assign work across machines".into(),
        ));
    }
    let patch = crate::tasks::TaskPatch {
        title: Some(body.title),
        status,
        owner_status: None,
        placement: body.placement,
        slot_park: None,
        body: body.body,
        append_body: None,
        note: None,
        note_author: None,
        editor: None,
        priority: body.priority,
        add_assignees: body.assignees,
        remove_assignees: Vec::new(),
        add_labels: body.labels,
        remove_labels: Vec::new(),
        parent_id: body.parent_id,
        add_blockers: body.blocked_by,
        remove_blockers: Vec::new(),
        queue_order: body.queue_order,
        request: None,
    };
    let creator = if actor.kind == crate::authorization::ActorKind::AgentSession {
        actor.id.clone()
    } else {
        body.creator_origin
            .as_deref()
            .filter(|origin| {
                origin.len() <= 256
                    && (origin.starts_with("schedule:") || origin.starts_with("command:"))
                    && !origin.chars().any(char::is_control)
            })
            .map(str::to_string)
            .unwrap_or_else(|| format!("service:{}", actor.id))
    };
    {
        let hook_dir = dir.clone();
        let hook_actor = actor.clone();
        let hook_patch = patch.clone();
        let hook_creator = creator.clone();
        let hook_request_id = cli_semantics.then(|| body.request_id.clone()).flatten();
        let hook_global = body.global;
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            if let Some(id) = hook_request_id.as_deref()
                && crate::tasks::has_local_create_receipt(
                    &hook_dir,
                    None,
                    &hook_patch,
                    Some(&hook_creator),
                    id,
                )?
            {
                return Ok(());
            }
            let cwd = match hook_cwd {
                Some(cwd) => Some(cwd),
                None => task_hook_cwd(&hook_dir)?,
            };
            if let Some(hook) = crate::hooks::task::TaskDecision::load(
                tm_policy::hooks::HookEvent::TaskCreateBefore,
                cwd.as_deref(),
                &hook_actor,
            )? && let Err(error) = hook.create(
                &hook_actor,
                &hook_dir,
                hook_patch.title.as_deref().unwrap_or(""),
                hook_patch.body.as_deref(),
                hook_patch.priority,
                hook_patch.parent_id.as_deref(),
                resolved_parent.as_ref().map(|parent| parent.as_ref()),
                &hook_patch.add_labels,
                hook_global,
            ) {
                if hook_request_id.as_deref().is_some_and(|id| {
                    crate::tasks::has_cloud_create_receipt(
                        &hook_dir,
                        None,
                        &hook_patch,
                        Some(&hook_creator),
                        id,
                        std::time::Duration::from_secs(3),
                    )
                }) {
                    return Ok(());
                }
                return Err(error);
            }
            Ok(())
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| rejected(format!("{e:#}")))?;
    }
    let receipt_dir = body.receipt.then(|| dir.clone());
    let stored_project = if cli_semantics { None } else { project.clone() };
    let mut record = tokio::task::spawn_blocking(move || match body.request_id {
        Some(id) => {
            crate::tasks::create_once(&dir, stored_project.as_deref(), patch, Some(creator), id)
        }
        None => crate::tasks::create_as(&dir, stored_project.as_deref(), patch, Some(creator)),
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|error| {
        if error.is::<crate::tasks::TaskCreateValidation>() {
            rejected(format!("{error:#}"))
        } else {
            ApiError::bad_request(format!("{error:#}"))
        }
    })?;
    let response = if cli_semantics {
        record.to_json()
    } else {
        serde_json::to_value(&record)
    }
    .map_err(|e| ApiError::internal(format!("serialize task: {e}")))?;
    if cli_semantics {
        record.project = project;
    }
    write_task_row_outside_mirror(&state, &record).await;
    let Some(dir) = receipt_dir else {
        return Ok(axum::Json(response));
    };
    let id = record.id;
    let publication = task_publication_receipts(vec![(dir, id)]).await?.remove(0);
    Ok(axum::Json(
        serde_json::json!({ "task": response, "publication": publication }),
    ))
}

/// `POST /api/tasks/{id}` — update a task (status/title/body/assignees/claim).
#[utoipa::path(post, path = "/api/tasks/{id}", tag = "tasks",
    params(("id" = String, Path, description = "task id")),
    request_body = TaskUpdateBody,
    responses((status = 200, body = crate::tasks::TaskRecord), (status = 404, description = "no such task")))]
pub(super) async fn task_update_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(mut body): axum::Json<TaskUpdateBody>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let status = match body.status.as_deref() {
        Some(s) => Some(
            crate::tasks::TaskStatus::parse(s)
                .map_err(|e| ApiError::bad_request(format!("{e:#}")))?,
        ),
        None => None,
    };
    let cli_semantics = body.cwd.is_some() || body.cwd_bytes.is_some();
    if body.request_id.is_some() && !cli_semantics {
        return Err(ApiError::bad_request(
            "an update request id requires a caller cwd",
        ));
    }
    let cwd = cli_semantics
        .then(|| task_caller_cwd(body.cwd.as_deref(), body.cwd_bytes.as_deref()))
        .transpose()?;
    let (dir, id, project) = if let Some(cwd) = &cwd {
        locate_task_for_caller(&state, cwd.clone(), id).await?
    } else {
        let (dir, project) = locate_task(&state, &id)
            .await
            .ok_or_else(|| ApiError::not_found(format!("no such task `{id}`")))?;
        (dir, id, project)
    };
    require_actor(
        &actor,
        crate::authorization::Action::TaskWrite,
        &crate::authorization::Resource::task(
            &id,
            project.clone(),
            Some(state.machine_id.to_string()),
        ),
    )?;
    let receipt_target = body.receipt.then(|| (dir.clone(), id.clone()));
    let record =
        tokio::task::spawn_blocking(move || -> anyhow::Result<crate::tasks::TaskRecord> {
            let patch = task_update_patch(&mut body, status, cli_semantics, &actor);
            let claim = body.claim.as_deref().filter(|s| !s.trim().is_empty());
            let cwd = match cwd {
                Some(cwd) => Some(cwd),
                None => task_hook_cwd(&dir)?,
            };
            if let Some(hook) = crate::hooks::task::TaskDecision::load(
                tm_policy::hooks::HookEvent::TaskUpdateBefore,
                cwd.as_deref(),
                &actor,
            )? {
                hook.update(
                    &actor,
                    [(dir.as_path(), id.as_str())],
                    &patch,
                    claim,
                    body.release,
                )?;
            }
            let _deadline = cli_semantics.then(crate::tasks::task_write_deadline);
            if cli_semantics {
                let mut patch = patch;
                if let Some(request_id) = body.request_id.as_deref() {
                    patch.request = Some(crate::tasks::UpdateRequest::new(
                        request_id,
                        &patch,
                        claim,
                        body.release,
                    )?);
                }
                return apply_cli_update(&dir, &id, patch, claim, body.release);
            }
            crate::tasks::apply_patch(&dir, &id, patch)?;
            if let Some(session) = claim {
                crate::tasks::claim_unheld(&dir, &id, session, None)?;
            }
            if body.release {
                crate::tasks::release(&dir, &id)?;
            }
            crate::tasks::load_record(&dir, &id)
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let response = if cli_semantics {
        let mut projected = record.clone();
        projected.project = project;
        write_task_row_outside_mirror(&state, &projected).await;
        record.to_json()
    } else {
        let record = persist_task_project(record, project, &state).await;
        serde_json::to_value(record)
    }
    .map_err(|e| ApiError::internal(format!("serialize task: {e}")))?;
    let Some(target) = receipt_target else {
        return Ok(axum::Json(response));
    };
    let publication = task_publication_receipts(vec![target]).await?.remove(0);
    Ok(axum::Json(
        serde_json::json!({ "task": response, "publication": publication }),
    ))
}

pub(super) fn task_hook_cwd(dir: &std::path::Path) -> anyhow::Result<Option<std::path::PathBuf>> {
    for project in crate::projects::configured_projects_present(None)? {
        let root = std::path::PathBuf::from(project.git_root.unwrap_or(project.cwd));
        if crate::tasks::project_cache_dir_for_root(&root) == dir {
            return Ok(Some(root));
        }
    }
    Ok(None)
}

fn task_update_patch(
    body: &mut TaskUpdateBody,
    status: Option<crate::tasks::TaskStatus>,
    cli_semantics: bool,
    actor: &crate::authorization::Actor,
) -> crate::tasks::TaskPatch {
    crate::tasks::TaskPatch {
        title: body.title.take(),
        status,
        owner_status: body.owner_status.take(),
        placement: body.placement.take(),
        slot_park: body.slot_park.take(),
        body: body.body.take(),
        append_body: if cli_semantics {
            body.append.take()
        } else {
            None
        },
        note_author: body
            .note
            .as_ref()
            .and_then(|_| crate::tasks::board::note_author(actor)),
        editor: Some(
            if actor.kind == crate::authorization::ActorKind::AgentSession {
                actor.id.clone()
            } else {
                crate::tasks::EDITOR_PERSON.to_string()
            },
        ),
        note: body.note.take(),
        priority: body.priority,
        add_assignees: std::mem::take(&mut body.assignees),
        remove_assignees: std::mem::take(&mut body.unassign),
        add_labels: std::mem::take(&mut body.labels),
        remove_labels: std::mem::take(&mut body.remove_labels),
        parent_id: body.parent_id.take(),
        add_blockers: std::mem::take(&mut body.blocked_by),
        remove_blockers: std::mem::take(&mut body.remove_blockers),
        queue_order: body.queue_order.take(),
        request: None,
    }
}

fn apply_cli_update(
    dir: &std::path::Path,
    id: &str,
    patch: crate::tasks::TaskPatch,
    claim: Option<&str>,
    release: bool,
) -> anyhow::Result<crate::tasks::TaskRecord> {
    if let Some(session) = claim {
        crate::tasks::claim_with_patch(dir, id, session, None, patch, release)
    } else if release {
        crate::tasks::release_with_patch(dir, id, patch)
    } else {
        crate::tasks::apply_patch(dir, id, patch)
    }
}

/// Apply one update patch across several task ids under one write deadline.
#[utoipa::path(post, path = "/api/task-updates", tag = "tasks",
    request_body = TaskBatchUpdateBody,
    responses((status = 200, body = Vec<crate::tasks::TaskRecord>), (status = 400, description = "unknown task or refused update")))]
pub(super) async fn task_batch_update_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(request): axum::Json<TaskBatchUpdateBody>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let TaskBatchUpdateBody {
        ids,
        update: mut body,
    } = request;
    let status = match body.status.as_deref() {
        Some(s) => Some(
            crate::tasks::TaskStatus::parse(s)
                .map_err(|e| ApiError::bad_request(format!("{e:#}")))?,
        ),
        None => None,
    };
    if ids.is_empty() {
        return Err(ApiError::bad_request("a batch update needs task ids"));
    }
    if body.request_id.is_some() {
        return Err(ApiError::bad_request(
            "a batch update cannot carry a request id",
        ));
    }
    let claim = body
        .claim
        .take()
        .filter(|session| !session.trim().is_empty());
    if claim.is_some() && ids.len() > 1 {
        return Err(ApiError::bad_request(
            "claim one task at a time: each claim needs its own remote lease receipt",
        ));
    }
    if body.body.is_some() && body.append.is_some() {
        return Err(ApiError::bad_request(
            "pass either body (replace) or append (add a paragraph), not both",
        ));
    }
    if let Some(report) = body.owner_status.as_deref() {
        crate::tasks::OwnerReport::parse(report)
            .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    }
    let cwd = task_caller_cwd(body.cwd.as_deref(), body.cwd_bytes.as_deref())?;
    // resolve and authorize every id before the first write.
    let mut targets: Vec<(std::path::PathBuf, String, Option<String>)> =
        Vec::with_capacity(ids.len());
    for id in ids {
        let (dir, id, project) = locate_task_for_caller(&state, cwd.clone(), id).await?;
        if targets.iter().any(|(_, seen, _)| seen == &id) {
            return Err(ApiError::bad_request(format!(
                "task `{id}` is listed twice; pass each id once"
            )));
        }
        require_actor(
            &actor,
            crate::authorization::Action::TaskWrite,
            &crate::authorization::Resource::task(
                &id,
                project.clone(),
                Some(state.machine_id.to_string()),
            ),
        )?;
        targets.push((dir, id, project));
    }
    let release = body.release;
    let receipt_targets = body.receipt.then(|| {
        targets
            .iter()
            .map(|(dir, id, _)| (dir.clone(), id.clone()))
            .collect::<Vec<_>>()
    });
    let records = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<_>> {
        let patch = task_update_patch(&mut body, status, true, &actor);
        if let Some(hook) = crate::hooks::task::TaskDecision::load(
            tm_policy::hooks::HookEvent::TaskUpdateBefore,
            Some(&cwd),
            &actor,
        )? {
            hook.update(
                &actor,
                targets
                    .iter()
                    .map(|(dir, id, _)| (dir.as_path(), id.as_str())),
                &patch,
                claim.as_deref(),
                release,
            )?;
        }
        let _deadline = crate::tasks::task_write_deadline();
        let _held = crate::tasks::hold_lane_syncs();
        targets
            .into_iter()
            .map(|(dir, id, project)| {
                apply_cli_update(&dir, &id, patch.clone(), claim.as_deref(), release)
                    .map(|record| (record, project))
            })
            .collect()
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let mut response = Vec::with_capacity(records.len());
    for (record, project) in records {
        let mut projected = record.clone();
        projected.project = project;
        write_task_row_outside_mirror(&state, &projected).await;
        response.push(
            record
                .to_json()
                .map_err(|e| ApiError::internal(format!("serialize task: {e}")))?,
        );
    }
    let Some(targets) = receipt_targets else {
        return Ok(axum::Json(response.into()));
    };
    let publications = task_publication_receipts(targets).await?;
    Ok(axum::Json(
        serde_json::json!({ "tasks": response, "publications": publications }),
    ))
}

/// `POST /api/tasks/{id}/link` — attach or remove session/commit provenance.
/// A caller `cwd` opts into CLI semantics: caller project-lane lookup, many
/// sessions and commits (and commit unlinks) in one request, full-record response.
#[utoipa::path(post, path = "/api/tasks/{id}/link", tag = "tasks",
    params(("id" = String, Path, description = "task id")),
    request_body = TaskLinkBody,
    responses((status = 200, body = crate::tasks::TaskRecord), (status = 404, description = "no such task")))]
pub(super) async fn task_link_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<TaskLinkBody>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let cli_semantics = body.cwd.is_some() || body.cwd_bytes.is_some();
    let batch =
        !(body.sessions.is_empty() && body.commits.is_empty() && body.unlink_commits.is_empty());
    if batch && !cli_semantics {
        return Err(ApiError::bad_request(
            "link sessions, commits and unlinks require a caller cwd",
        ));
    }
    let legacy_empty = body.session.as_deref().unwrap_or("").trim().is_empty()
        && body.commit.as_deref().unwrap_or("").trim().is_empty();
    if legacy_empty && !batch {
        return Err(ApiError::bad_request("link needs a session or commit"));
    }
    // reject a bad sha before any write so a batch never half-applies.
    if let Some(sha) = body
        .commits
        .iter()
        .find(|sha| !crate::tasks::is_full_commit_sha(sha.trim()))
    {
        return Err(ApiError::bad_request(format!(
            "commit links require a full hexadecimal SHA, got `{sha}`"
        )));
    }
    if let Some(sha) = body
        .unlink_commits
        .iter()
        .find(|sha| !crate::tasks::is_commit_sha(sha.trim()))
    {
        return Err(ApiError::bad_request(format!(
            "commit unlinks require a hexadecimal SHA, got `{sha}`"
        )));
    }
    let (dir, id, project) = if cli_semantics {
        let cwd = task_caller_cwd(body.cwd.as_deref(), body.cwd_bytes.as_deref())?;
        locate_task_for_caller(&state, cwd, id).await?
    } else {
        let (dir, project) = locate_task(&state, &id)
            .await
            .ok_or_else(|| ApiError::not_found(format!("no such task `{id}`")))?;
        (dir, id, project)
    };
    require_actor(
        &actor,
        crate::authorization::Action::TaskWrite,
        &crate::authorization::Resource::task(
            &id,
            project.clone(),
            Some(state.machine_id.to_string()),
        ),
    )?;
    let receipt_target = body.receipt.then(|| (dir.clone(), id.clone()));
    let record =
        tokio::task::spawn_blocking(move || -> anyhow::Result<crate::tasks::TaskRecord> {
            if let Some(session) = body.session.as_deref().filter(|s| !s.trim().is_empty()) {
                crate::tasks::link_session(&dir, &id, session)?;
            }
            if let Some(commit) = body.commit.as_deref().filter(|c| !c.trim().is_empty()) {
                crate::tasks::link_commit(&dir, &id, commit)?;
            }
            // commits before sessions so a bad session id does not drop a commit link
            for commit in &body.commits {
                crate::tasks::link_commit(&dir, &id, commit)?;
            }
            for session in &body.sessions {
                crate::tasks::link_session(&dir, &id, session)?;
            }
            for commit in &body.unlink_commits {
                crate::tasks::unlink_commit(&dir, &id, commit)?;
            }
            crate::tasks::load_record(&dir, &id)
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let record = persist_task_project(record, project, &state).await;
    let response = if cli_semantics {
        record.to_json()
    } else {
        serde_json::to_value(record)
    }
    .map_err(|e| ApiError::internal(format!("serialize task: {e}")))?;
    let Some(target) = receipt_target else {
        return Ok(axum::Json(response));
    };
    let publication = task_publication_receipts(vec![target]).await?.remove(0);
    Ok(axum::Json(
        serde_json::json!({ "task": response, "publication": publication }),
    ))
}

/// Push a task's refs and wait for origin acknowledgement.
#[utoipa::path(post, path = "/api/tasks/{id}/publish", tag = "tasks",
    params(("id" = String, Path, description = "task id or unambiguous prefix")),
    request_body = TaskPublishBody,
    responses((status = 200, body = TaskPublishResponse), (status = 400, description = "unknown task or not published")))]
pub(super) async fn task_publish_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<TaskPublishBody>,
) -> Result<axum::Json<TaskPublishResponse>, ApiError> {
    let cwd = task_caller_cwd(body.cwd.as_deref(), body.cwd_bytes.as_deref())?;
    let (dir, id, project) = locate_task_for_caller(&state, cwd, id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::TaskWrite,
        &crate::authorization::Resource::task(&id, project, Some(state.machine_id.to_string())),
    )?;
    let response = tokio::task::spawn_blocking(move || -> anyhow::Result<TaskPublishResponse> {
        let _deadline = crate::tasks::task_write_deadline();
        let remote = crate::tasks::publish(&dir, &id)?;
        Ok(TaskPublishResponse {
            id,
            remote,
            published: true,
        })
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    Ok(axum::Json(response))
}

/// Queue a lane sync to publish saved task changes.
#[utoipa::path(post, path = "/api/task-lane-sync", tag = "tasks",
    request_body = crate::tasks::LaneSyncRequest,
    responses((status = 200, description = "sync queued"), (status = 400, description = "not a task lane cache")))]
pub(super) async fn task_lane_sync_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<crate::tasks::LaneSyncRequest>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::TaskWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    tokio::task::spawn_blocking(move || crate::tasks::enqueue_lane_sync(&body.dir, &body.ids))
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    Ok(axum::Json(serde_json::json!({ "queued": true })))
}

const TASK_STORE_DEADLINE_MS: u64 = 15_000;
const LOCAL_TASK_STORE_TIMEOUT: Duration = Duration::from_millis(TASK_STORE_DEADLINE_MS);

pub(super) async fn task_store_get_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<crate::fleet::TaskGetQuery>,
) -> Result<axum::Json<Option<crate::fleet::FleetTask>>, FleetHandlerError> {
    require_task_store(&state, &actor)?;
    if local_task_store_enabled()? {
        return local_task_store_request(&state, "get", body, local_task_get).await;
    }
    let deadline = crate::session::now_ms() + TASK_STORE_DEADLINE_MS;
    let client = crate::fleet::Client::new(state.fleet_registry.clone());
    Ok(axum::Json(client.task_get(&body, deadline).await?))
}

pub(super) async fn task_store_list_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<crate::fleet::TaskListQuery>,
) -> Result<axum::Json<crate::fleet::TaskListResponse>, FleetHandlerError> {
    require_task_store(&state, &actor)?;
    if local_task_store_enabled()? {
        return local_task_store_request(&state, "list", body, local_task_list).await;
    }
    let deadline = crate::session::now_ms() + TASK_STORE_DEADLINE_MS;
    let client = crate::fleet::Client::new(state.fleet_registry.clone());
    Ok(axum::Json(client.task_list(&body, deadline).await?))
}

/// compact projection of absolute custody paths declared by open tasks
pub(super) async fn task_store_custody_paths_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<Json>,
) -> Result<axum::Json<Vec<String>>, FleetHandlerError> {
    require_task_store(&state, &actor)?;
    if local_task_store_enabled()? {
        return local_task_store_request(&state, "custody-paths", body, |_| local_custody_paths())
            .await;
    }
    Err(ApiError::bad_request("custody paths need the local task authority").into())
}

pub(super) async fn task_store_put_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<crate::fleet::TaskPutRequest>,
) -> Result<axum::Json<crate::fleet::TaskPutOutcome>, FleetHandlerError> {
    require_task_store(&state, &actor)?;
    let hook = crate::hooks::dispatch_available()
        .then(|| {
            crate::tasks::TaskStatus::parse(&body.status)
                .ok()
                .map(|status| {
                    (
                        body.updated_at,
                        crate::hooks::events::TaskUpdated {
                            id: body.id.clone(),
                            project: body.project.clone(),
                            status,
                            claimed_by: body.claimed_by.clone(),
                            version: None,
                        },
                    )
                })
        })
        .flatten();
    let outcome = if local_task_store_enabled()? {
        local_task_store_request(&state, "put", body, local_task_put)
            .await?
            .0
    } else {
        let deadline = crate::session::now_ms() + TASK_STORE_DEADLINE_MS;
        crate::fleet::Client::new(state.fleet_registry.clone())
            .task_put(&body, deadline)
            .await?
    };
    if let crate::fleet::TaskPutOutcome::Committed { task_version } = outcome
        && let Some((updated_at, mut task)) = hook
    {
        task.version = Some(task_version);
        crate::hooks::publish(crate::hooks::FleetEvent::Task { updated_at, task });
    }
    Ok(axum::Json(outcome))
}

fn local_task_store_enabled() -> Result<bool, ApiError> {
    crate::task_store::uses_local_authority()
        .map_err(|error| ApiError::internal(format!("task store configuration: {error:#}")))
}

async fn local_task_store_request<B, T, F>(
    state: &AppState,
    op: &'static str,
    body: B,
    execute: impl FnOnce(B) -> F,
) -> Result<axum::Json<T>, FleetHandlerError>
where
    B: Serialize + Send + 'static,
    T: serde::de::DeserializeOwned + Send + 'static,
    F: std::future::Future<Output = Result<T, ApiError>>,
{
    if !state.participant {
        return Ok(axum::Json(execute(body).await?));
    }
    let result = tokio::task::spawn_blocking(move || {
        let client = crate::commands::federated::DaemonClient::load_paired_coordinator(
            Duration::from_secs(2),
        )?;
        client.post_json_with_timeout(
            &format!("/api/task-store/relay/{op}"),
            &body,
            LOCAL_TASK_STORE_TIMEOUT + Duration::from_secs(2),
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("task coordinator join: {error}")))?;
    result.map(axum::Json).map_err(|error| {
        ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: format!("local task coordinator: {error:#}"),
        }
        .into()
    })
}

pub(super) async fn local_task_store_relay(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    Path(op): Path<String>,
    axum::Json(body): axum::Json<Json>,
) -> Result<axum::Json<Json>, ApiError> {
    if !state.coordinator
        || state.participant
        || !headers.contains_key(federation::MACHINE_ID_HEADER)
        || actor.kind != crate::authorization::ActorKind::Service
        || actor.machine_id.as_deref() != Some(actor.id.as_str())
        || !local_task_store_enabled()?
    {
        return Err(ApiError::forbidden("invalid local task store relay"));
    }
    require_actor_on_bound_machine(&actor, crate::authorization::Action::TaskWrite)?;

    fn decode<T: serde::de::DeserializeOwned>(body: Json) -> Result<T, ApiError> {
        serde_json::from_value(body)
            .map_err(|error| ApiError::bad_request(format!("task store request: {error}")))
    }

    let reply = match op.as_str() {
        "get" => serde_json::to_value(local_task_get(decode(body)?).await?),
        "list" => serde_json::to_value(local_task_list(decode(body)?).await?),
        "put" => serde_json::to_value(local_task_put(decode(body)?).await?),
        "custody-paths" => serde_json::to_value(local_custody_paths().await?),
        _ => return Err(ApiError::bad_request("unknown local task store operation")),
    };
    reply
        .map(axum::Json)
        .map_err(|error| ApiError::internal(format!("task store response: {error}")))
}

async fn local_task_get(
    query: crate::fleet::TaskGetQuery,
) -> Result<Option<crate::fleet::FleetTask>, ApiError> {
    let store = local_task_work(crate::task_store_local::local_store).await?;
    store
        .get(query, LOCAL_TASK_STORE_TIMEOUT)
        .await
        .map_err(|error| ApiError::internal(format!("local task lookup: {error:#}")))
}

async fn local_task_list(
    query: crate::fleet::TaskListQuery,
) -> Result<crate::fleet::TaskListResponse, ApiError> {
    local_task_work(move || crate::task_store_local::local_store()?.list(&query)).await
}

async fn local_custody_paths() -> Result<Vec<String>, ApiError> {
    local_task_work(|| crate::task_store_local::local_store()?.custody_paths()).await
}

async fn local_task_put(
    request: crate::fleet::TaskPutRequest,
) -> Result<crate::fleet::TaskPutOutcome, ApiError> {
    local_task_work(move || crate::task_store_local::local_store()?.put(&request)).await
}

async fn local_task_work<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ApiError::internal(format!("local task store join: {error}")))?
        .map_err(|error| ApiError::internal(format!("local task store: {error:#}")))
}

fn require_task_store(
    state: &AppState,
    actor: &crate::authorization::Actor,
) -> Result<(), ApiError> {
    require_actor(
        actor,
        crate::authorization::Action::TaskWrite,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )
}

#[cfg(test)]
mod slot_snapshot_cache_tests {
    use super::*;

    fn write_task_file(dir: &std::path::Path, id: &str, yaml: &str) {
        std::fs::write(dir.join(format!("{id}.md")), format!("---\n{yaml}\n---\n")).unwrap();
    }

    #[test]
    fn slot_snapshot_cache_skips_unrelated_closed_children_and_reuses_unchanged_rows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // open epic with an unrelated closed child (must never be materialized)
        write_task_file(root, "t-epic", "id: t-epic\ntitle: Epic\nstatus: open");
        write_task_file(
            root,
            "t-epic-closed",
            "id: t-epic-closed\ntitle: Closed epic child\nstatus: done\nparent_id: t-epic",
        );

        // closed ancestor chain above a slot lane (must be materialized for placement inheritance)
        write_task_file(
            root,
            "t-grandparent",
            "id: t-grandparent\ntitle: Grandparent\nstatus: done",
        );
        write_task_file(
            root,
            "t-parent",
            "id: t-parent\ntitle: Parent\nstatus: done\nparent_id: t-grandparent",
        );

        // open slot lane with a closed past series (skip) and an open series with a closed piece (keep)
        write_task_file(
            root,
            "t-lane",
            "id: t-lane\ntitle: Lane\nstatus: open\nparent_id: t-parent\nextra:\n  slots:\n    lead: lead\n    limit: 1\n    group: g\n    effort: standard",
        );
        write_task_file(
            root,
            "t-closed-series",
            "id: t-closed-series\ntitle: Past series\nstatus: done\nparent_id: t-lane",
        );
        write_task_file(
            root,
            "t-blocker",
            "id: t-blocker\ntitle: Done blocker\nstatus: done",
        );
        write_task_file(
            root,
            "t-open-series",
            "id: t-open-series\ntitle: Active series\nstatus: open\nparent_id: t-lane\nfield_marks:\n  'blocker_added:t-blocker': 1",
        );
        write_task_file(
            root,
            "t-done-piece",
            "id: t-done-piece\ntitle: Done piece\nstatus: done\nparent_id: t-open-series",
        );

        let entries = crate::tasks::scan_and_release_dead_claims_entries(
            root,
            None,
            &|_| crate::tasks::HolderLiveness::Live,
            None,
            &|_| false,
        );
        let scans = vec![(root.to_path_buf(), Arc::clone(&entries))];
        let mut cache = SlotSnapshotCache::default();
        let first = build_slot_scans(&scans, std::collections::BTreeSet::new(), &mut cache);
        let ids: std::collections::BTreeSet<&str> =
            first[0].1.iter().map(|t| t.id.as_str()).collect();

        assert!(ids.contains("t-epic"));
        assert!(ids.contains("t-lane"));
        assert!(ids.contains("t-open-series"));
        assert!(ids.contains("t-grandparent"));
        assert!(ids.contains("t-parent"));
        assert!(ids.contains("t-blocker"));
        assert!(ids.contains("t-done-piece"));
        assert!(!ids.contains("t-epic-closed"));
        assert!(!ids.contains("t-closed-series"));

        // unchanged scan Arc hits the O(1) pointer fast path
        let second = build_slot_scans(&scans, std::collections::BTreeSet::new(), &mut cache);
        assert!(Arc::ptr_eq(&first[0].1, &second[0].1));

        // delete the closed piece file from disk and rebuild with a fresh Vec Arc:
        // cached fingerprint must reuse the Arc<TaskRecord> without re-reading disk.
        let piece_before = first[0]
            .1
            .iter()
            .find(|t| t.id == "t-done-piece")
            .cloned()
            .unwrap();
        std::fs::remove_file(root.join("t-done-piece.md")).unwrap();
        let fresh_entries = Arc::new((*entries).clone());
        let third = build_slot_scans(
            &[(root.to_path_buf(), fresh_entries)],
            std::collections::BTreeSet::new(),
            &mut cache,
        );
        let piece_after = third[0]
            .1
            .iter()
            .find(|t| t.id == "t-done-piece")
            .cloned()
            .unwrap();
        assert!(Arc::ptr_eq(&piece_before, &piece_after));
    }
}
