use super::*;

/// reconciles live sessions every 2s and manages per-session fanouts
pub(super) async fn session_manager_loop(state: AppState) {
    let mut interval = time::interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut last_waits = None;
    let mut machine_resources = None;
    let mut next_placement_refresh = Instant::now();
    loop {
        interval.tick().await;
        if let Err(err) = reconcile_fanouts(
            &state,
            &mut last_waits,
            &mut machine_resources,
            &mut next_placement_refresh,
        )
        .await
        {
            tracing::warn!("session manager reconcile failed: {err:#}");
        }
    }
}

async fn reconcile_fanouts(
    state: &AppState,
    last_waits: &mut Option<Vec<crate::commands::wait::ActiveWait>>,
    machine_resources: &mut Option<crate::sync::machine_resources::FleetResourceHistory>,
    next_placement_refresh: &mut Instant,
) -> Result<()> {
    let refresh_references = {
        let next = state.reference_projection_next_reconcile.lock().await;
        let now = Instant::now();
        *next <= now
    };
    // defer exited backfill by one tick so live sessions enter the outbox first
    let reconcile_exited = state
        .live_sessions_seeded
        .load(std::sync::atomic::Ordering::Acquire)
        && !state
            .exited_history_reconciled
            .load(std::sync::atomic::Ordering::Acquire);
    let (records, versions, recent_exited, waits) = tokio::task::spawn_blocking(move || {
        if let Err(e) = crate::access::member::drain() {
            tracing::error!("deliver collaborator prompt: {e}")
        }
        let filter = ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        };
        // fast path reads wrapper-maintained records; repair pass probes sockets
        let mut versions = HashMap::new();
        let records = if refresh_references {
            session::list_records(filter)?
        } else {
            session::list_observed_live_records(filter, |_, observed| {
                if let Some((record, stamp)) = observed {
                    versions.insert(record.id.clone(), stamp);
                }
            })?
        };
        let recent_exited = if reconcile_exited {
            let cutoff = crate::events::now_ms()
                .saturating_sub(crate::sync::writer::EXITED_HISTORY_RETENTION_MS);
            session::list_recent_exited_records(
                ScopeFilter {
                    scope: None,
                    all_scopes: true,
                    include_exited: true,
                },
                RECENT_EXITED_RECONCILE_LIMIT,
                Some(cutoff),
            )?
        } else {
            Vec::new()
        };
        Ok::<_, anyhow::Error>((
            records,
            versions,
            recent_exited,
            crate::commands::wait::active_waits(),
        ))
    })
    .await
    .context("spawn list_records")??;
    match waits {
        Ok(waits) if refresh_references || last_waits.as_ref() != Some(&waits) => {
            *last_waits = state
                .sync_writer
                .write_session_waits(&state.machine_id, &waits)
                .await
                .then_some(waits);
        }
        Ok(_) => {}
        Err(error) => tracing::warn!("active wait projection failed: {error:#}"),
    }
    if refresh_references {
        *state.reference_projection_next_reconcile.lock().await =
            Instant::now() + REFERENCE_PROJECTION_INTERVAL;
    }
    let (live, mut exited): (Vec<_>, Vec<_>) = records
        .into_iter()
        .partition(|record| !matches!(record.state, crate::state::State::Exited));
    exited.extend(recent_exited);
    let mut live = if refresh_references {
        reap_stale_sessions(state, live).await
    } else {
        live
    };
    if refresh_references {
        session::consume_shutdown_snapshot_before(state.boot_started_at_ms);
        let alive = live
            .iter()
            .map(|record| session::ShutdownSession {
                id: record.id.clone(),
                state: record.state,
                last_state_change_ms: record.last_state_change_ms,
                awaiting_answer: record.awaiting_answer,
            })
            .collect();
        let ledger = state.live_ledger.clone();
        let _ = tokio::task::spawn_blocking(move || ledger.refresh(alive)).await;
    }
    if refresh_references {
        let _ = tokio::task::spawn_blocking(crate::commands::model_api::sweep_dead_servers).await;
    }
    let mut live_sources = HashMap::with_capacity(live.len());

    // enrich before mirroring; repair refreshes git identity for repos initialized post-launch
    for record in &mut live {
        let durable_record = if let Some(stamp) = versions.get(&record.id) {
            SessionRecordVersion::File(*stamp)
        } else if let Ok(digest) = session_record_digest(record) {
            SessionRecordVersion::Reconciled(digest)
        } else {
            enrich_session_for_zero_mirror(record, state);
            continue;
        };
        let source = SessionEnrichmentSource {
            durable_record,
            shell_output: if record.harness == crate::harness::Harness::Shell {
                crate::projection::event_file_fingerprint(&record.pty_log_path)
            } else {
                None
            },
            events: crate::projection::event_file_fingerprint(&record.events_path),
            summaries: crate::projection::event_file_fingerprint(
                &chunks::chunks_path_from_summary_path(&record.summary_path),
            ),
        };
        let cached = state
            .session_enrichment_cache
            .lock()
            .expect("session enrichment cache lock poisoned")
            .get(&record.id)
            .filter(|cached| cached.source == source)
            .cloned();
        if let Some(cached) = cached {
            *record = cached.record;
            if !refresh_references {
                live_sources.insert(record.id.clone(), (source, cached.digest));
                continue;
            }
            normalize_local_record_identity(record, state);
        } else {
            enrich_session_for_zero_mirror(record, state);
        }
        if let Ok(digest) = session_record_digest(record) {
            live_sources.insert(record.id.clone(), (source.clone(), digest));
            state
                .session_enrichment_cache
                .lock()
                .expect("session enrichment cache lock poisoned")
                .insert(
                    record.id.clone(),
                    CachedSessionEnrichment {
                        source,
                        record: record.clone(),
                        digest,
                    },
                );
        }
    }
    // newest first so active sessions land at the front of the outbox
    crate::sync::writer::order_newest_first(&mut live);

    let live_ids: std::collections::HashSet<String> = live.iter().map(|r| r.id.clone()).collect();

    // prune exited sessions so the enrichment cache cannot grow unboundedly
    state
        .session_enrichment_cache
        .lock()
        .expect("session enrichment cache lock poisoned")
        .retain(|id, _| live_ids.contains(id));

    // defer staged respawn candidates until custody commits and the real slug transfers
    for record in &live {
        if crate::commands::respawn::staged_candidate_pending(record).unwrap_or(false) {
            continue;
        }
        install_local_fanout(state, record.clone()).await;
        let enriched = live_sources.get(&record.id);
        write_session_to_sync_if_changed(state, record, enriched.map(|(_, digest)| *digest)).await;
        let mirror_current = match enriched {
            Some((source, _)) => {
                state
                    .sync_writer
                    .session_mirror_is_current(record, source.events, source.summaries)
                    .await
            }
            None => false,
        };
        if !mirror_current {
            let fold_now = state
                .fanouts
                .read()
                .await
                .get(&record.id)
                .is_some_and(|fanout| {
                    fanout
                        .fold_now
                        .swap(false, std::sync::atomic::Ordering::AcqRel)
                });
            state
                .sync_writer
                .mirror_live_session_if_due(record, fold_now)
                .await;
        }
    }
    state
        .live_sessions_seeded
        .store(true, std::sync::atomic::Ordering::Release);

    // backfill recently-exited sessions once after live sessions enter the outbox
    if reconcile_exited {
        let parked = state.sync_writer.parked_keep_sessions().await?;
        let mut known: HashSet<_> = exited.iter().map(|record| record.id.clone()).collect();
        for id in &parked {
            if known.insert(id.clone()) {
                match session::load_record_readonly(id) {
                    Ok(record) if record.state == crate::state::State::Exited => {
                        exited.push(record)
                    }
                    _ => {}
                }
            }
        }
        let cutoff = crate::events::now_ms()
            .saturating_sub(crate::sync::writer::EXITED_HISTORY_RETENTION_MS);
        exited.retain(|record| {
            parked.contains(&record.id)
                || record
                    .exited_at_ms
                    .is_none_or(|exited_at| exited_at >= cutoff)
        });
        crate::sync::writer::order_newest_first(&mut exited);
        for record in &mut exited {
            enrich_session_for_zero_mirror(record, state);
            state.sync_writer.write_session_upsert(record).await;
            state
                .sync_writer
                .mirror_exited_session_timeline(record)
                .await;
            state.sync_writer.forget_session_mirror(&record.id).await;
        }
        state
            .exited_history_reconciled
            .store(true, std::sync::atomic::Ordering::Release);
    }

    let to_drop: Vec<(SessionRecord, EventFileCursor)> = {
        let guard = state.fanouts.read().await;
        guard
            .iter()
            .filter(|(id, _)| !live_ids.contains(*id))
            .map(|(_, fanout)| {
                (
                    fanout
                        .record
                        .lock()
                        .expect("fanout record lock poisoned")
                        .clone(),
                    *fanout
                        .event_cursor
                        .lock()
                        .expect("event cursor lock poisoned"),
                )
            })
            .collect()
    };
    if !to_drop.is_empty() {
        let mut guard = state.fanouts.write().await;
        for (record, _) in &to_drop {
            guard.remove(&record.id);
            tracing::debug!("fanout dropped for {}", record.id);
        }
        drop(guard);
        crate::access::member::SESSIONS.send_replace(());
        {
            let mut fingerprints = state.session_projection_fingerprints.lock().await;
            for (record, _) in &to_drop {
                fingerprints.remove(&record.id);
            }
        }
        {
            let mut cache = state
                .session_enrichment_cache
                .lock()
                .expect("session enrichment cache lock poisoned");
            for (record, _) in &to_drop {
                cache.remove(&record.id);
            }
        }
        // flush durable events before marking exited so detail survives fanout drop
        let now = crate::events::now_ms();
        for (record, cursor) in &to_drop {
            let events_path = record.events_path.clone();
            let cursor = *cursor;
            match tokio::task::spawn_blocking(move || {
                let cursor = read_event_file_cursor_suffix(&events_path, cursor)?;
                persist_event_file_cursor(&events_path, cursor)
            })
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::warn!(
                    session_id = %record.id,
                    error = %error,
                    "failed to persist final event cursor"
                ),
                Err(error) => tracing::warn!(
                    session_id = %record.id,
                    error = %error,
                    "final event cursor task failed"
                ),
            }
            // prefer the wrapper's archived exit timestamp; fall back to tick clock if absent
            let id = record.id.clone();
            let durable = tokio::task::spawn_blocking(move || session::load_record_readonly(&id))
                .await
                .ok()
                .and_then(Result::ok);
            let exited_at_ms = durable
                .as_ref()
                .map(|durable| session::exit_time_or(durable, now))
                .unwrap_or(now);
            let mut ended = durable.unwrap_or_else(|| record.clone());
            ended.state = crate::state::State::Exited;
            ended.exited_at_ms = Some(exited_at_ms);
            ended.last_state_change_ms = exited_at_ms;
            enrich_session_for_zero_mirror(&mut ended, state);
            state
                .sync_writer
                .mirror_session_timeline(&ended, false)
                .await;
            state
                .sync_writer
                .write_session_stopped(&record.id, exited_at_ms)
                .await;
            state.sync_writer.write_session_upsert(&ended).await;
            state.sync_writer.forget_session_mirror(&record.id).await;
        }
    }

    reconcile_agent_activation(state, &live).await;

    // refresh TTL-gated fleet catalogs concurrently; failures keep last good snapshots
    tokio::join!(
        refresh_fleet_endpoint_catalog(state),
        refresh_fleet_mirror(state)
    );
    let now = Instant::now();
    if *next_placement_refresh <= now {
        *next_placement_refresh = now + COORDINATOR_PLACEMENT_TTL;
        update_cached_placement_ranking(state).await;
    }

    let peer_sessions = peer_sessions_for_zero_mirror(state).await;
    for record in &peer_sessions {
        write_session_to_sync_if_changed(state, record, None).await;
    }
    if refresh_references {
        let local_config = tokio::task::spawn_blocking(crate::config::Config::load)
            .await
            .ok()
            .and_then(Result::ok);
        let mut keep: HashSet<_> = live_ids.into_iter().collect();
        keep.extend(peer_sessions.iter().map(|record| record.id.clone()));
        state
            .session_projection_fingerprints
            .lock()
            .await
            .retain(|id, _| keep.contains(id));
        state
            .session_enrichment_cache
            .lock()
            .expect("session enrichment cache lock poisoned")
            .retain(|id, _| keep.contains(id));
        if machine_resources.is_none() {
            *machine_resources = Some(state.sync_writer.read_machine_resources().await);
        }
        mirror_projects_and_machines_to_sync(
            state,
            &live,
            local_config.as_ref(),
            machine_resources.as_mut().unwrap(),
        )
        .await;
    }

    Ok(())
}

struct HashWriter<'a>(&'a mut std::hash::DefaultHasher);

impl std::io::Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::hash::Hasher::write(self.0, buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn session_record_digest(record: &SessionRecord) -> serde_json::Result<u64> {
    use std::hash::{DefaultHasher, Hasher};
    let mut hash = DefaultHasher::new();
    serde_json::to_writer(HashWriter(&mut hash), record)?;
    Ok(hash.finish())
}

pub(super) async fn write_session_to_sync_if_changed(
    state: &AppState,
    record: &SessionRecord,
    cached_digest: Option<u64>,
) -> bool {
    use std::hash::{Hash, Hasher};

    // skip socket probes for peer-owned records whose sockets do not exist locally
    let owned = record
        .machine_id
        .as_deref()
        .is_none_or(|machine| machine == state.machine_id.as_ref());
    let live = owned && session::is_record_live_settled(record);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if owned {
        crate::projection::event_file_fingerprint(
            &record.events_path.with_extension("causes.json"),
        )
        .hash(&mut hasher);
    }
    // move markers and unknown-roster visibility alter cloud projection even when record JSON is identical
    let Ok(digest) = cached_digest.map_or_else(|| session_record_digest(record), Ok) else {
        return state.sync_writer.write_session_upsert(record).await;
    };
    let skills = if owned {
        state.sync_writer.session_skills_for(record).await
    } else {
        Vec::new()
    };
    let pause = if owned {
        crate::pause::projection_for_machine(record, &state.machine_id)
    } else {
        record.pause
    };
    if let Err(error) = serde_json::to_writer(
        HashWriter(&mut hasher),
        &(
            digest,
            &skills,
            record.roster_hidden,
            live,
            crate::session_move::cloud_publish_withheld(&record.id),
            pause,
        ),
    ) {
        tracing::warn!(
            session_id = record.id,
            "session projection fingerprint failed: {error}"
        );
        return state.sync_writer.write_session_upsert(record).await;
    }
    let fingerprint = hasher.finish();
    if state
        .session_projection_fingerprints
        .lock()
        .await
        .get(&record.id)
        == Some(&fingerprint)
    {
        return true;
    }
    let landed = state.sync_writer.write_session_upsert(record).await;
    if landed {
        state
            .session_projection_fingerprints
            .lock()
            .await
            .insert(record.id.clone(), fingerprint);
    }
    landed
}

async fn install_local_fanout(state: &AppState, record: SessionRecord) {
    let mut fanouts = state.fanouts.write().await;
    if let Some(fanout) = fanouts.get(&record.id) {
        *fanout.record.lock().expect("fanout record lock poisoned") = record;
        return;
    }
    let id = record.id.clone();
    let kind = record.kind;
    let fanout = SessionFanout::spawn(record, state.global_tx.clone());
    fanouts.insert(id.clone(), Arc::new(fanout));
    crate::access::member::SESSIONS.send_replace(());
    tracing::info!("fanout spawned for {} ({})", id, kind.as_str());
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalFanout {
    Running,
    Exited,
    Absent,
}

pub(super) async fn ensure_local_fanout(state: &AppState, session_id: &str) -> LocalFanout {
    if state.fanouts.read().await.contains_key(session_id) {
        return LocalFanout::Running;
    }
    let session_id = session_id.to_string();
    let record = tokio::task::spawn_blocking(move || session::load_record(&session_id).ok())
        .await
        .ok()
        .flatten();
    let Some(mut record) = record else {
        return LocalFanout::Absent;
    };
    if matches!(record.state, crate::state::State::Exited) {
        return LocalFanout::Exited;
    }
    if session::is_shadowed_claude_shim_wrapper(&record) {
        return LocalFanout::Absent;
    }
    enrich_session_for_zero_mirror(&mut record, state);
    install_local_fanout(state, record).await;
    LocalFanout::Running
}

pub(super) async fn project_spawned_session_immediately(state: &AppState, session_id: &str) {
    let session_id_owned = session_id.to_string();
    let record = tokio::task::spawn_blocking(move || session::load_record(&session_id_owned).ok())
        .await
        .ok()
        .flatten();
    let Some(mut record) = record else {
        return;
    };
    enrich_session_for_zero_mirror(&mut record, state);
    install_local_fanout(state, record.clone()).await;
    write_session_to_sync_if_changed(state, &record, None).await;
    state
        .sync_writer
        .mirror_live_session_if_due(&record, false)
        .await;
}

pub(super) async fn project_retired_predecessor_immediately(state: &AppState, session_id: &str) {
    let session_id_owned = session_id.to_string();
    let record =
        tokio::task::spawn_blocking(move || session::load_record_readonly(&session_id_owned).ok())
            .await
            .ok()
            .flatten();
    let Some(mut record) = record else {
        return;
    };
    enrich_session_for_zero_mirror(&mut record, state);
    if let Some(fanout) = state.fanouts.read().await.get(&record.id).cloned() {
        *fanout.record.lock().expect("fanout record lock poisoned") = record.clone();
    }
    write_session_to_sync_if_changed(state, &record, None).await;
    state.participant_identity_notify.notify_waiters();
}

pub(super) fn enrich_session_for_zero_mirror(record: &mut SessionRecord, state: &AppState) {
    // normalize local machine_id so Zero upserts and presence reconcile agree
    normalize_local_record_identity(record, state);
    session::enrich_latest_summary(record);
    session::enrich_session_list_from_events(record);
    if let Err(error) = session::enrich_usage(record) {
        tracing::warn!(session_id = record.id, "project session usage: {error:#}");
    }
}

/// refreshes participant fleet mirror from signed cloud projection on `FLEET_MIRROR_TTL`;
/// failures retain the last good mirror and still bump the TTL clock
async fn refresh_fleet_mirror(state: &AppState) {
    if !state.reads_fleet_from_cloud() {
        return;
    }
    let now = Instant::now();
    {
        let cache = state.fleet_mirror.read().await;
        if cache
            .as_ref()
            .is_some_and(|entry| now.duration_since(entry.attempted_at) <= FLEET_MIRROR_TTL)
        {
            return;
        }
    }
    match fetch_fleet_mirror(state).await {
        Ok(data) => {
            *state.fleet_mirror.write().await = Some(FleetMirrorCache {
                data,
                attempted_at: now,
                fetched_at: now,
            });
        }
        Err(message) => {
            tracing::warn!("fleet mirror refresh failed: {message}");
            let mut cache = state.fleet_mirror.write().await;
            match cache.as_mut() {
                Some(entry) => {
                    entry.attempted_at = now;
                }
                // start TTL clock on cold-boot failure too
                None => {
                    *cache = Some(FleetMirrorCache {
                        data: FleetMirrorData::default(),
                        attempted_at: now,
                        fetched_at: now - FLEET_MIRROR_STALE_MAX,
                    });
                }
            }
        }
    }
}

/// returns cached fleet mirror when fresh; missing or expired reads as local-only
pub(super) async fn fleet_mirror_cached(state: &AppState) -> Option<FleetMirrorData> {
    let cache = state.fleet_mirror.read().await;
    let entry = cache.as_ref()?;
    if Instant::now().duration_since(entry.fetched_at) > FLEET_MIRROR_STALE_MAX {
        return None;
    }
    // clone out of read lock so callers do not hold it across awaits
    Some(FleetMirrorData {
        sessions: entry.data.sessions.clone(),
        projected_machines: entry.data.projected_machines.clone(),
        projects: entry.data.projects.clone(),
        worktrees: entry.data.worktrees.clone(),
    })
}

async fn fetch_fleet_mirror(state: &AppState) -> Result<FleetMirrorData, String> {
    let now_ms = crate::session::now_ms();
    let snapshot = crate::fleet::Client::new(state.fleet_registry.clone())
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
        .await
        .map_err(|error| format!("fleet snapshot: {error}"))?;
    Ok(decode_fleet_mirror(snapshot, state.machine_id.as_ref()))
}

/// decodes a fleet snapshot into mirror rows, skipping self and corrupt entries
pub(super) fn decode_fleet_mirror(
    snapshot: crate::fleet::SnapshotResponse,
    self_machine_id: &str,
) -> FleetMirrorData {
    let mut sessions = Vec::new();
    let mut projected_machines = Vec::with_capacity(snapshot.machines.len());
    let mut projects = Vec::new();
    let mut worktrees = Vec::new();
    let mut skipped_sessions = 0u32;
    let mut skipped_projects = 0u32;
    let mut skipped_worktrees = 0u32;
    for machine in snapshot.machines {
        let crate::fleet::ProjectedMachine {
            completeness,
            machine: machine_row,
            sessions: projected_sessions,
            projects: projected_projects,
            worktrees: projected_worktrees,
        } = machine;
        let machine_id = completeness.machine_id.clone();
        let local = machine_id == self_machine_id;
        // retain projected shell for all machines; merge prefers direct rows
        projected_machines.push(crate::fleet::ProjectedMachine {
            completeness,
            machine: machine_row,
            sessions: Vec::new(),
            projects: Vec::new(),
            worktrees: Vec::new(),
        });
        for projected in &projected_sessions {
            if local {
                continue;
            }
            let mut record = match projected_session_record(projected.row.clone()) {
                Ok(record) => record,
                Err(error) => {
                    skipped_sessions += 1;
                    tracing::warn!(
                        machine_id = %machine_id,
                        error = %error.client_message(),
                        "fleet mirror: skipping undecodable projected session row",
                    );
                    continue;
                }
            };
            if matches!(record.state, crate::state::State::Exited) {
                continue;
            }
            // attribute row to the envelope's machine_id
            record.machine_id = Some(machine_id.clone());
            // drop stale-lease rows so reconcile transitions existing ones to exited
            let live = matches!(
                projected.liveness.state,
                crate::fleet::LivenessState::Live | crate::fleet::LivenessState::Fresh
            );
            if !live {
                continue;
            }
            sessions.push(record);
        }
        if !local {
            for project in &projected_projects {
                match serde_json::from_value::<ProjectRecord>(project.clone()) {
                    Ok(mut decoded) => {
                        decoded.machine_id = Some(machine_id.clone());
                        projects.push(decoded);
                    }
                    Err(error) => {
                        skipped_projects += 1;
                        tracing::warn!(
                            machine_id = %machine_id,
                            error = %error,
                            "fleet mirror: skipping undecodable projected project row",
                        );
                    }
                }
            }
            for worktree in &projected_worktrees {
                match serde_json::from_value::<crate::worktrees::WorktreeRecord>(worktree.clone()) {
                    Ok(mut decoded) => {
                        decoded.machine_id = Some(machine_id.clone());
                        worktrees.push(decoded);
                    }
                    Err(error) => {
                        skipped_worktrees += 1;
                        tracing::warn!(
                            machine_id = %machine_id,
                            error = %error,
                            "fleet mirror: skipping undecodable projected worktree row",
                        );
                    }
                }
            }
        }
    }
    if skipped_sessions + skipped_projects + skipped_worktrees > 0 {
        tracing::warn!(
            skipped_sessions,
            skipped_projects,
            skipped_worktrees,
            "fleet mirror: skipped undecodable projected rows",
        );
    }
    FleetMirrorData {
        sessions,
        projected_machines,
        projects,
        worktrees,
    }
}

/// keeps held peer catalogs only when `catalogs_unchanged` and digests match; else forces full pull
pub(super) fn resolve_peer_inventory_catalogs(
    machine_id: &str,
    payload: &MachineInventoryPayload,
    existing: Option<&PeerInventory>,
) -> (
    Option<Vec<crate::agents::AgentCatalogContext>>,
    Option<String>,
) {
    if payload.catalogs_unchanged {
        match existing {
            Some(existing)
                if existing.catalogs_digest == payload.catalogs_digest
                    && existing.agent_catalogs.is_some() =>
            {
                (
                    existing.agent_catalogs.clone(),
                    payload.catalogs_digest.clone(),
                )
            }
            Some(existing)
                if existing.catalogs_digest == payload.catalogs_digest
                    && existing.agent_catalogs.is_none() =>
            {
                tracing::warn!(
                    "peer {machine_id} reported catalogs unchanged but coordinator has \
                     no cached catalog; requesting full catalog on next tick"
                );
                (None, None)
            }
            Some(existing) => {
                tracing::warn!(
                    "peer {machine_id} reported catalogs unchanged but digest mismatched \
                     (cached {:?}, peer {:?}); clearing digest",
                    existing.catalogs_digest.as_deref(),
                    payload.catalogs_digest.as_deref()
                );
                (None, None)
            }
            None => {
                tracing::warn!(
                    "peer {machine_id} reported catalogs unchanged but no existing \
                     inventory found; clearing digest"
                );
                (None, None)
            }
        }
    } else {
        if payload.agent_catalogs.is_none() && payload.agent_catalogs_error.is_none() {
            tracing::warn!(
                "peer {machine_id} returned inventory with no agent catalogs (digest: {:?})",
                payload.catalogs_digest
            );
        }
        (
            payload.agent_catalogs.clone(),
            payload.catalogs_digest.clone(),
        )
    }
}

/// keeps coordinator peer inventories current on connect and TTL independently of slow reconcile ticks
pub(super) async fn peer_inventory_loop(state: AppState) {
    if !state.coordinator {
        return;
    }
    loop {
        let registered = state.peer_registered.notified();
        tokio::pin!(registered);
        registered.as_mut().enable();
        refresh_peer_inventories(&state).await;
        tokio::select! {
            _ = &mut registered => {}
            _ = tokio::time::sleep(PEER_INVENTORY_POLL) => {}
        }
    }
}

/// refreshes stale peer project/worktree inventories concurrently; failures keep last good state and bump TTL
async fn refresh_peer_inventories(state: &AppState) {
    if !state.coordinator {
        return;
    }
    let now = Instant::now();
    let stale: Vec<(Arc<federation::PeerFanout>, Option<String>)> = {
        let peers = state.peers.read().await;
        let inventories = state.peer_inventories.read().await;
        peers
            .values()
            .filter(|peer| peer.is_online())
            .filter_map(|peer| match inventories.get(&peer.machine_id) {
                None => Some((Arc::clone(peer), None)),
                Some(inv) if now.duration_since(inv.refreshed_at) > PEER_INVENTORY_TTL => {
                    Some((Arc::clone(peer), inv.catalogs_digest.clone()))
                }
                Some(_) => None,
            })
            .collect()
    };
    if stale.is_empty() {
        return;
    }
    let Ok(actor) = configured_principal_actor(
        crate::config_engine::PrincipalKind::Service,
        &format!("daemon-client@{}", state.machine_id),
        crate::session::now_ms(),
    ) else {
        return;
    };
    let fetches = stale.into_iter().map(|(peer, known_catalogs_digest)| {
        let actor = actor.clone();
        async move {
            let result = peer_machine_request(
                &peer,
                &actor,
                federation::MachineAction::Inventory {
                    known_catalogs_digest,
                },
            )
            .await;
            (peer.machine_id.clone(), result)
        }
    });
    for (machine_id, result) in futures::future::join_all(fetches).await {
        let mut inventories = state.peer_inventories.write().await;
        let result = result.and_then(|payload| {
            let payload = serde_json::from_value::<MachineInventoryPayload>(payload)
                .map_err(|error| format!("invalid peer inventory: {error}"))?;
            if payload.machine_id != machine_id {
                return Err(format!(
                    "peer inventory machine mismatch: expected {machine_id}, got {}",
                    payload.machine_id
                ));
            }
            Ok(payload)
        });
        match result {
            Ok(payload) => {
                if let Some(detail) = &payload.agent_catalogs_error {
                    tracing::warn!(
                        "peer {machine_id} reported checkouts without an agent catalog: {detail}"
                    );
                }
                let (agent_catalogs, catalogs_digest) = resolve_peer_inventory_catalogs(
                    &machine_id,
                    &payload,
                    inventories.get(&machine_id),
                );
                let mut projects = payload.projects;
                let mut worktrees = payload.worktrees;
                let fleet_configuration = payload.fleet_configuration.map(|mut config| {
                    config.policies = None;
                    config
                });
                // attribute rows to the connection's peer machine_id
                for project in &mut projects {
                    project.machine_id = Some(machine_id.clone());
                }
                for worktree in &mut worktrees {
                    worktree.machine_id = Some(machine_id.clone());
                }
                inventories.insert(
                    machine_id,
                    PeerInventory {
                        projects,
                        worktrees,
                        agent_catalogs,
                        fleet_configuration,
                        catalogs_digest,
                        reported: true,
                        read_error: None,
                        refreshed_at: Instant::now(),
                    },
                );
            }
            Err(message) => {
                tracing::warn!("peer inventory refresh failed for {machine_id}: {message}");
                match inventories.get_mut(&machine_id) {
                    Some(existing) => {
                        existing.refreshed_at = Instant::now();
                        existing.read_error = Some(message);
                    }
                    None => {
                        inventories.insert(
                            machine_id,
                            PeerInventory {
                                projects: Vec::new(),
                                worktrees: Vec::new(),
                                agent_catalogs: None,
                                fleet_configuration: None,
                                catalogs_digest: None,
                                reported: false,
                                read_error: Some(message),
                                refreshed_at: Instant::now(),
                            },
                        );
                    }
                }
            }
        }
    }
}

async fn mirror_projects_and_machines_to_sync(
    state: &AppState,
    live: &[crate::session::SessionRecord],
    config: Option<&crate::config::Config>,
    resources: &mut crate::sync::machine_resources::FleetResourceHistory,
) {
    mirror_accounts_to_sync(state).await;
    // fold cloud projection over self row on participants
    let machines = if state.reads_fleet_from_cloud() {
        match fleet_mirror_cached(state).await {
            Some(mirror) => merge_projected_machines(
                mirror.projected_machines,
                build_machines(state).await,
                state.machine_id.as_ref(),
            ),
            None => build_machines(state).await,
        }
    } else {
        build_machines(state).await
    };
    let messenger_overview = match load_messenger_overview().await {
        Ok(overview) => Some(overview),
        Err(error) => {
            tracing::warn!("messenger overview read failed: {error:#}");
            None
        }
    };
    let inbox_profile = if state.participant {
        None
    } else {
        crate::agents::inbox_profile().unwrap_or_default()
    };
    let speech = config
        .map(|config| &config.speech)
        .filter(|speech| speech.validate().is_ok());
    let mut inbox_session = inbox_profile.as_ref().and_then(|profile| {
        live.iter()
            .find(|record| {
                record.agent.as_ref() == Some(profile)
                    && !crate::agent_holder::is_helper(&record.id)
            })
            .map(|record| record.id.clone())
    });
    if inbox_session.is_none()
        && let Some(profile) = &inbox_profile
    {
        inbox_session = peer_sessions_for_zero_mirror(state)
            .await
            .into_iter()
            .find(|record| {
                record.agent.as_ref() == Some(profile) && session::is_mirror_record_live(record)
            })
            .map(|record| record.id);
    }
    let engine = crate::config_engine::runtime_global_engine().ok();
    let now_ms = events::now_ms();
    for m in &machines {
        let is_self = m.machine_id == state.machine.id();
        state
            .sync_writer
            .write_machine_upsert(crate::sync::writer::MachineUpsert {
                machine_id: &m.machine_id,
                label: m.shown_name.as_ref().unwrap_or(&m.label),
                online: m.online,
                last_seen_ms: m.last_seen_ms,
                role: m.role,
                load: m.load.clone(),
                retention: m.retention.as_ref(),
                launch_admission: crate::sync::machine_resources::launch_admission(
                    m,
                    engine.as_deref(),
                    now_ms,
                ),
                legacy_inbox: is_self.then_some(crate::sync::writer::LegacyInboxProjection {
                    enabled: inbox_profile.is_some(),
                    session_id: inbox_session.as_deref(),
                    agent_id: inbox_profile.as_deref(),
                }),
                speech_config: if is_self { speech } else { None },
                messenger_overview: if is_self {
                    messenger_overview.as_ref()
                } else {
                    None
                },
                task_counts: if is_self {
                    *state
                        .task_counts
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                } else {
                    None
                },
            })
            .await;
    }
    resources
        .reconcile(&state.sync_writer, &machines, now_ms)
        .await;
    // prune machine rows no longer in self + connected peers
    let keep_machines: Vec<String> = machines.iter().map(|m| m.machine_id.clone()).collect();
    state.sync_writer.write_machines_prune(&keep_machines).await;

    let projects = combined_projects(state).await;
    super::session_list::forget_identities_on_project_change(state, &projects);
    let unreported = unreported_peers(state).await;
    let (machine_agents, machine_config_catalogs, catalogs_complete, missing_catalogs) =
        combined_machine_agent_projections(state, &projects).await;
    let catalogs_preserved: Vec<String> =
        unreported.iter().cloned().chain(missing_catalogs).collect();
    for target in &machine_agents {
        state
            .sync_writer
            .write_machine_agent_upsert(crate::sync::writer::MachineAgentUpsert {
                machine_agent_id: &target.machine_agent_id,
                machine_id: &target.machine_id,
                project_id: target.project_id.as_deref(),
                agent_key: &target.agent_key,
                label: &target.label,
                adapter: &target.adapter,
                runners: &target.runners,
                available: target.available,
                config_revision: &target.config_revision,
            })
            .await;
    }
    if catalogs_complete {
        let keep_targets: Vec<String> = machine_agents
            .iter()
            .map(|target| target.machine_agent_id.clone())
            .collect();
        state
            .sync_writer
            .write_machine_agents_replace(&keep_targets, &catalogs_preserved)
            .await;
    }
    let fleet_configuration = {
        let label = state.machine.label().to_owned();
        let id = state.machine.id().to_owned();
        let participant = state.participant;
        tokio::task::spawn_blocking(move || {
            let mut config = crate::fleet_policies::configuration(&label, &id, participant);
            config.access = crate::access::projection().unwrap_or_else(|e| {
                tracing::error!("project access: {e}");
                None
            });
            config.pending_device_approval =
                crate::cloud_devices::pending_approval(crate::session::now_ms());
            config
        })
        .await
        .ok()
    };
    for target in &machine_config_catalogs {
        state
            .sync_writer
            .write_machine_config_catalog_upsert(crate::sync::writer::MachineConfigCatalogUpsert {
                machine_config_catalog_id: &target.machine_config_catalog_id,
                machine_id: &target.machine_id,
                project_id: target.project_id.as_deref(),
                agent_catalog: &target.agent_catalog,
                workflow_catalog: &target.workflow_catalog,
                plugin_catalog: &target.plugin_catalog,
                fleet_configuration: if target.machine_id == state.machine.id()
                    && target.project_id.is_none()
                {
                    fleet_configuration.as_ref()
                } else {
                    target.fleet_configuration.as_ref()
                },
            })
            .await;
    }
    if catalogs_complete {
        let keep_catalogs: Vec<String> = machine_config_catalogs
            .iter()
            .map(|target| target.machine_config_catalog_id.clone())
            .collect();
        state
            .sync_writer
            .write_machine_config_catalogs_replace(&keep_catalogs, &catalogs_preserved)
            .await;
    }
    let participant = state.participant;
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = crate::owner_status::sync_live_sessions(participant) {
                tracing::debug!(%error, "owner status session sync failed");
            }
        })
        .await;
    });

    // preserve rows for disconnected/unsynced paired peers until unpair or reconnect
    let mut live_ids: Vec<String> = live.iter().map(|r| r.id.clone()).collect();
    let peer_sessions = peer_sessions_for_zero_mirror(state).await;
    for record in &peer_sessions {
        if !matches!(record.state, crate::state::State::Exited) {
            live_ids.push(record.id.clone());
        }
    }
    let stale_paired = paired_machine_ids_without_fresh_rows(state).await;
    let stale: std::collections::HashSet<&str> = stale_paired.iter().map(String::as_str).collect();
    let fresh_machines: Vec<String> = keep_machines
        .iter()
        .filter(|id| !stale.contains(id.as_str()))
        .cloned()
        .collect();
    reconcile_session_table_if_changed(state, &keep_machines, &live_ids, &fresh_machines).await;

    let self_machine = state.machine.id();
    for p in &projects {
        state
            .sync_writer
            .write_project_upsert(crate::sync::writer::ProjectUpsert {
                project_id: &p.project_id,
                color_slot: p.color_slot,
                machine_id: p.machine_id.as_deref().unwrap_or(self_machine),
                name: &p.name,
                cwd: &p.cwd,
                git_root: p.git_root.as_deref(),
                root_commit: p.root_commit.as_deref(),
                branch: p.branch.as_deref(),
                head: p.head.as_deref(),
                scope: &p.scope,
            })
            .await;
    }
    // prune stale project_ids because upserts never delete
    let keep_projects: Vec<String> = projects.iter().map(|p| p.project_id.clone()).collect();
    state
        .sync_writer
        .write_projects_prune(&keep_projects, &unreported)
        .await;

    // walk local git worktrees off-runtime; peer worktrees come from federation inventories
    let local_projects: Vec<crate::projects::ProjectRecord> = projects
        .into_iter()
        .filter(|p| p.machine_id.as_deref().is_none_or(|m| m == self_machine))
        .collect();
    let mut worktrees = Vec::new();
    if !local_projects.is_empty() {
        let sessions = live.to_vec();
        worktrees = tokio::task::spawn_blocking(move || {
            let mut all = Vec::new();
            for project in &local_projects {
                all.extend(crate::worktrees::list_for_project_projection(
                    project, &sessions, false,
                ));
            }
            all
        })
        .await
        .unwrap_or_default();
    }
    {
        let inventories = state.peer_inventories.read().await;
        for inventory in inventories.values() {
            worktrees.extend(inventory.worktrees.iter().filter(|wt| wt.listed()).cloned());
        }
        // fold cloud-projected peer checkouts on participants
        if state.reads_fleet_from_cloud()
            && let Some(mirror) = fleet_mirror_cached(state).await
        {
            worktrees.extend(mirror.worktrees);
        }
    }
    if !worktrees.is_empty() {
        for wt in &worktrees {
            state.sync_writer.write_worktree_upsert(wt).await;
        }
        let keep_worktrees: Vec<String> =
            worktrees.iter().map(|wt| wt.worktree_id.clone()).collect();
        state
            .sync_writer
            .write_worktrees_prune(&keep_worktrees, &unreported)
            .await;
    }

    let local_servers = state.local_servers.read().await.clone();
    let keep: Vec<String> = local_servers.iter().map(|s| s.server_id.clone()).collect();
    for s in &local_servers {
        state.sync_writer.write_local_server_upsert(s).await;
    }
    state.sync_writer.write_local_servers_prune(&keep).await;
}

/// paired peers offline or awaiting their first `SessionSync`; reconcile preserves their rows
pub(super) async fn paired_machine_ids_without_fresh_rows(state: &AppState) -> Vec<String> {
    if !state.coordinator {
        return Vec::new();
    }
    let connected: std::collections::HashSet<String> = state
        .peers
        .read()
        .await
        .iter()
        .filter(|(_, peer)| peer.is_online() && peer.is_synced())
        .map(|(id, _)| id.clone())
        .collect();
    let paired = tokio::task::spawn_blocking(crate::federation::PeerRecord::load_all)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    paired
        .into_iter()
        .map(|record| record.machine_id)
        .filter(|id| !connected.contains(id))
        .collect()
}

async fn reconcile_session_table_if_changed(
    state: &AppState,
    keep_machines: &[String],
    live_ids: &[String],
    fresh_machines: &[String],
) {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    state.machine.id().hash(&mut hasher);
    keep_machines.hash(&mut hasher);
    live_ids.hash(&mut hasher);
    fresh_machines.hash(&mut hasher);
    let fingerprint = hasher.finish();

    if state.session_reconcile_fingerprint.lock().await.as_ref() == Some(&fingerprint) {
        return;
    }

    if state
        .sync_writer
        .write_sessions_reconcile(
            state.machine.id(),
            keep_machines,
            live_ids,
            fresh_machines,
            crate::events::now_ms(),
        )
        .await
    {
        *state.session_reconcile_fingerprint.lock().await = Some(fingerprint);
    }
}

pub(crate) async fn governor_remote_claim_owners(
    state: &AppState,
    holders: &HashSet<String>,
) -> Vec<SessionRecord> {
    if holders.is_empty() {
        return Vec::new();
    }
    peer_sessions_for_zero_mirror(state)
        .await
        .into_iter()
        .filter(|record| {
            record.headless
                && !matches!(record.state, crate::state::State::Exited)
                && (holders.contains(&record.id)
                    || record
                        .slug
                        .as_ref()
                        .is_some_and(|slug| holders.contains(slug)))
        })
        .collect()
}

pub(super) async fn peer_sessions_for_zero_mirror(
    state: &AppState,
) -> Vec<crate::session::SessionRecord> {
    if !state.coordinator && !state.reads_fleet_from_cloud() {
        return Vec::new();
    }
    let peers = state.peers.read().await;
    let mut records = Vec::new();
    for peer in peers.values() {
        let mirror = peer.sessions.read().await;
        for record in mirror.values() {
            let mut record = record.clone();
            record.machine_id = Some(peer.machine_id.clone());
            records.push(record);
        }
    }
    if state.reads_fleet_from_cloud()
        && let Some(mirror) = fleet_mirror_cached(state).await
    {
        // prefer live socket rows over cloud lease rows on dual-role daemons
        let peer_ids: HashSet<String> = records.iter().map(|record| record.id.clone()).collect();
        records.extend(
            mirror
                .sessions
                .into_iter()
                .filter(|record| !peer_ids.contains(&record.id)),
        );
    }
    records
}
