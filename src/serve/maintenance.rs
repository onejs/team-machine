use super::*;

/// Why the daemon decided an agent session is reapable. Each reason has a
/// different correct teardown (see [`reap_stale_sessions`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReapReason {
    /// A live headless agent that finished its one-shot and now sits idle
    /// forever with no terminal to close. Its recorded pid IS the live agent.
    IdleHeadless,
    /// An orphan: the recorded agent process is defunct (zombie, or macOS
    /// `P_WEXIT`/`ps E`), so the wrapper is wedged and never reaped it. The
    /// control socket lingers and the session reports "live" forever. This is
    /// the closed-lid / closed-terminal case the idle rule never caught.
    DefunctAgent,
    /// The recorded agent pid is gone (ESRCH), but an older `tm _session`
    /// wrapper is still serving the control socket with no child left to wait
    /// on. This is deliberately narrower than "pid gone": real shell/sandbox
    /// handoffs keep some process alive with `TM_SESSION=<id>` in env.
    WedgedWrapper { wrapper_pid: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentPidState {
    Live,
    Gone,
    Defunct,
}

/// Grace after a session's last state change before a defunct-agent orphan is
/// reaped — long enough for a just-exited session to finalize itself first, so
/// the daemon only steps in for genuinely wedged wrappers.
pub(super) const DEFUNCT_ORPHAN_GRACE_MS: u64 = 120_000;

/// How often the orphan-socket backstop runs. Lifecycle paths unlink a
/// session's own sockets promptly; this only mops up the ones a killed session
/// left behind, so it can be lazy.
const ORPHAN_SOCKET_SWEEP_SECS: u64 = 300;
/// Never unlink a socket younger than this — covers the startup race between a
/// session binding its socket and writing its `<id>.json` record (mirrors
/// `session::STARTUP_GRACE_MS`, with extra slack).
const SCHEDULED_WORKFLOW_POLL_SECS: u64 = 10;

pub(super) async fn scheduled_workflow_loop() {
    let mut interval = time::interval(Duration::from_secs(SCHEDULED_WORKFLOW_POLL_SECS));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut last_run: HashMap<String, Instant> = HashMap::new();
    let running: Arc<StdMutex<HashSet<String>>> = Arc::new(StdMutex::new(HashSet::new()));

    loop {
        interval.tick().await;

        let snapshot = match crate::config_engine::runtime_global_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::debug!(error = %error, "scheduled workflows: could not load global snapshot");
                continue;
            }
        };

        let now = Instant::now();
        for workflow in snapshot.effective_workflow_records() {
            let Some(trigger) = &workflow.value.definition.trigger else {
                continue;
            };
            let Some(interval_secs) = trigger.interval_seconds else {
                continue;
            };
            if interval_secs == 0 {
                continue;
            }

            let workflow_id = workflow.id.clone();
            let is_due = match last_run.get(&workflow_id) {
                Some(prev) => now.duration_since(*prev) >= Duration::from_secs(interval_secs),
                None => true,
            };

            if !is_due {
                continue;
            }

            {
                let mut lock = running.lock().unwrap();
                if lock.contains(&workflow_id) {
                    continue;
                }
                lock.insert(workflow_id.clone());
            }

            last_run.insert(workflow_id.clone(), now);

            let id_for_task = workflow_id.clone();
            let running_set = running.clone();
            tokio::task::spawn_blocking(move || {
                let result = crate::commands::workflow::run_scheduled_workflow(&id_for_task, None);
                match result {
                    Ok(record) => {
                        if record.status == crate::commands::workflow::WorkflowRunStatus::Succeeded
                        {
                            tracing::debug!(workflow = %id_for_task, run_id = %record.run_id, "scheduled workflow succeeded");
                        } else {
                            tracing::warn!(
                                workflow = %id_for_task,
                                run_id = %record.run_id,
                                error = ?record.error,
                                "scheduled workflow finished with failure"
                            );
                        }
                    }
                    Err(error) => {
                        tracing::error!(
                            workflow = %id_for_task,
                            error = %error,
                            "scheduled workflow failed to execute"
                        );
                    }
                }
                let mut lock = running_set.lock().unwrap();
                lock.remove(&id_for_task);
            });
        }
    }
}

const ORPHAN_SOCKET_GRACE_SECS: u64 = 120;
pub(super) async fn process_hygiene_loop(
    transitions: crate::scripts::standing::Transitions,
    machine_label: String,
) {
    let Some(settings) = crate::process_hygiene::Settings::from_env() else {
        return;
    };
    let mut interval = time::interval(Duration::from_millis(settings.tick_ms));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut hygiene = None;
    loop {
        interval.tick().await;
        let current = hygiene.take();
        let transitions = transitions.clone();
        let machine_label = machine_label.clone();
        // a tick that panics starts the next one from fresh state rather than
        // ending hygiene for the daemon's lifetime.
        hygiene = tokio::task::spawn_blocking(move || {
            let mut current =
                current.unwrap_or_else(|| crate::process_hygiene::Hygiene::new(settings));
            current.tick(&transitions, &machine_label);
            current
        })
        .await
        .ok();
    }
}

pub(super) async fn orphan_socket_reaper_loop() {
    let mut interval = time::interval(Duration::from_secs(ORPHAN_SOCKET_SWEEP_SECS));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let removed = tokio::task::spawn_blocking(reap_orphaned_sockets)
            .await
            .unwrap_or(0);
        if removed > 0 {
            tracing::info!(removed, "swept orphaned session sockets");
        }
    }
}

fn reap_orphaned_sockets() -> usize {
    let Ok(dir) = crate::paths::sessions_dir() else {
        return 0;
    };
    move_legacy_session_sidecars(&dir);
    let sockets = reap_orphaned_sockets_in(&dir, Duration::from_secs(ORPHAN_SOCKET_GRACE_SECS))
        + crate::session::prune_dead_session_locks(&dir);
    let retention_days = crate::config::Config::load()
        .map(|config| config.terminal.ended_delivery_log_retention_days)
        .unwrap_or(0);
    if retention_days == 0 {
        return sockets;
    }
    sockets
        + reap_ended_session_delivery_logs_in(
            &dir,
            Duration::from_secs(retention_days.saturating_mul(86_400)),
        )
}

/// One-time move of sidecars that older builds wrote beside the records: briefs
/// (kept for respawn) go to `briefs/`, permanent hook locks to `locks/`. Left in
/// `dir` they make every session listing walk thousands of entries.
fn move_legacy_session_sidecars(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".brief") {
            if let Ok(target) = crate::paths::launch_briefs_dir() {
                let _ = std::fs::rename(&path, target.join(name));
            }
        } else if name.ends_with(".hk.lock") {
            // never rename over a lock a bridge may hold: a link keeps a held legacy
            // inode reachable at the new path. when the destination already exists,
            // unlinking a held legacy inode would orphan an older bridge's lock and
            // let a newer one start beside it, so remove it only once nobody holds
            // it; a held one is retried on the next sweep.
            if let Ok(target) = crate::paths::session_locks_dir() {
                match std::fs::hard_link(&path, target.join(name)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        match crate::session_id::FileLock::try_acquire(&path) {
                            Ok(Some(_idle)) => {}
                            _ => continue,
                        }
                    }
                    Err(_) => continue,
                }
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Remove `<id>.spawn-delivery.log` files in `dir` whose
/// session has no live `<id>.json` record and that were last written more
/// than `retention` ago. Keep launch briefs: archived sessions still read them
/// for fresh respawn and handoff, regardless of their age. Best-effort.
/// Returns the count removed.
fn reap_ended_session_delivery_logs_in(dir: &std::path::Path, retention: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut live: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut sidecars: Vec<(PathBuf, String, std::fs::Metadata)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(id) = name.strip_suffix(".json") {
            live.insert(id.to_string());
        } else if let Some(id) = name.strip_suffix(".spawn-delivery.log")
            && let Ok(meta) = entry.metadata()
        {
            sidecars.push((path.clone(), id.to_string(), meta));
        }
    }
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;
    for (path, id, meta) in sidecars {
        if live.contains(&id) {
            continue;
        }
        let aged = meta
            .modified()
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age >= retention);
        if aged && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Remove `*.sock` (control) and `*.hk.sock` (hook) files in `dir` that have no
/// `<id>.json` record. A session that exits cleanly — or is reaped by
/// `list_records` — unlinks its own sockets; this is the backstop for the ones
/// a *killed* session never cleaned up. The keep-set is derived straight from
/// the surviving record filenames (`<id>.json` → `socket_file_name(id)` +
/// `hook_socket_file_name(id)`), so it reads no record bodies and runs no
/// liveness probes. A socket younger than `grace` is left alone (startup race
/// between binding the socket and writing the record). Best-effort: any fs
/// error skips that entry. Returns the count removed.
pub(super) fn reap_orphaned_sockets_in(dir: &std::path::Path, grace: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut keep: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut socket_files: Vec<(PathBuf, std::fs::Metadata)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("json") => {
                if let Some(id) = path.file_stem().and_then(|s| s.to_str()) {
                    keep.insert(dir.join(crate::paths::socket_file_name(id)));
                    keep.insert(dir.join(crate::paths::hook_socket_file_name(id)));
                }
            }
            Some("sock") => {
                if let Ok(meta) = entry.metadata() {
                    socket_files.push((path, meta));
                }
            }
            _ => {}
        }
    }
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;
    for (path, meta) in socket_files {
        if keep.contains(&path) {
            continue;
        }
        // age guard: never unlink a freshly-created socket (startup race).
        // Unknown mtime → treat as fresh and skip.
        let recent = meta
            .modified()
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_none_or(|age| age < grace);
        if recent {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub(super) async fn reap_stale_sessions(
    state: &AppState,
    live: Vec<SessionRecord>,
) -> Vec<SessionRecord> {
    let Ok(Ok((cfg, finish_settings))) = tokio::task::spawn_blocking(|| -> anyhow::Result<_> {
        let cfg = crate::config::Config::load()?;
        let snapshot = crate::config_engine::runtime_global_snapshot()?;
        let finish_settings = snapshot
            .engine
            .as_ref()
            .map(|engine| engine.value.session.clone())
            .unwrap_or_default();
        Ok((cfg, finish_settings))
    })
    .await
    else {
        return live;
    };
    let idle_records = live.clone();
    let idle_config = cfg.session.clone();
    drop(tokio::task::spawn_blocking(move || {
        crate::events::trim_shared_logs();
        crate::idle_sessions::run(idle_records, idle_config)
    }));
    let reap_after_ms = cfg.session.idle_reap_minutes.saturating_mul(60_000);
    let now = session::now_ms();
    // ownership oracles for the finish lifecycle: which sessions are live
    // (resource attribution) and which have live worker children (the
    // backstop never finishes a parent out from under its children).
    let live_ids: HashSet<String> = live.iter().map(|record| record.id.clone()).collect();
    let has_live_worker_child: HashSet<String> = live
        .iter()
        .filter_map(|record| record.parent_id.clone())
        .collect();
    let mut retained = Vec::with_capacity(live.len());
    for mut record in live {
        match finish_sweep_step(
            state,
            &record,
            &cfg.session,
            &finish_settings,
            now,
            &live_ids,
            &has_live_worker_child,
        )
        .await
        {
            FinishSweep::Retain => {
                retained.push(record);
                continue;
            }
            FinishSweep::Closed => continue,
            FinishSweep::FallThrough => {}
        }
        let initial_pid_state = agent_pid_state(&record);
        let wedged_wrapper_pid = if should_probe_wedged_wrapper(&record, now, initial_pid_state) {
            let probe_record = record.clone();
            tokio::task::spawn_blocking(move || find_wedged_wrapper_pid(&probe_record))
                .await
                .unwrap_or(None)
        } else {
            None
        };
        let Some(reason) = daemon_reap_reason(
            &record,
            now,
            reap_after_ms,
            initial_pid_state,
            wedged_wrapper_pid,
        ) else {
            retained.push(record);
            continue;
        };
        // a LIVE agent with fresh unread mail should be nudged, not reaped.
        // Stale unread mail is not a permanent pin; otherwise a detached
        // agent that ignored a nudge would stay "active" for days. A defunct
        // agent will never read its mail, so this guard doesn't apply there.
        if let Some(stale_after_ms) = mail_stale_after_ms(reason, reap_after_ms) {
            let scope = record.scope.clone();
            let id = record.id.clone();
            let mail_allows_reap = tokio::task::spawn_blocking(move || {
                crate::mailbox::unread_empty_or_stale(&scope, &id, now, stale_after_ms)
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            if !mail_allows_reap {
                retained.push(record);
                continue;
            }
        }
        // preserve-first: snapshot any uncommitted work in the session's cwd so
        // an automatic reap can never silently destroy work-in-progress.
        let preserve_record = record.clone();
        let preserved = tokio::task::spawn_blocking(move || {
            crate::recovery::preserve_worktree(
                &preserve_record.cwd,
                &preserve_record.id,
                "daemon auto-reap",
                false,
            )
        })
        .await
        .unwrap_or_else(|error| crate::recovery::PreserveOutcome::Error {
            error: format!("recovery task join failed: {error}"),
        });
        if let crate::recovery::PreserveOutcome::Error { error } = &preserved {
            tracing::error!(
                session_id = record.id,
                pid = record.pid,
                reason = ?reason,
                error,
                "[RECOVERY:ERROR] refusing to reap session because WIP preservation failed"
            );
            retained.push(record);
            continue;
        }

        // preservation can take seconds. reload every mutable decision input
        // before signalling: the agent may have resumed, received mail, exited,
        // or handed work to another owned process while the snapshot ran.
        let reload_id = record.id.clone();
        let Ok(Ok(current_record)) =
            tokio::task::spawn_blocking(move || session::load_record(&reload_id)).await
        else {
            continue;
        };
        record = current_record;
        let current_now = session::now_ms();
        let current_pid_state = agent_pid_state(&record);
        let current_wedged_wrapper =
            if should_probe_wedged_wrapper(&record, current_now, current_pid_state) {
                let probe_record = record.clone();
                tokio::task::spawn_blocking(move || find_wedged_wrapper_pid(&probe_record))
                    .await
                    .unwrap_or(None)
            } else {
                None
            };
        let has_owned_process = crate::process_env::session_has_live_process(&record.id);
        let Some(reason) = revalidated_daemon_reap_reason(
            reason,
            &record,
            current_now,
            reap_after_ms,
            current_pid_state,
            current_wedged_wrapper,
            has_owned_process,
        ) else {
            retained.push(record);
            continue;
        };
        if let Some(stale_after_ms) = mail_stale_after_ms(reason, reap_after_ms) {
            let scope = record.scope.clone();
            let id = record.id.clone();
            let mail_allows_reap = tokio::task::spawn_blocking(move || {
                crate::mailbox::unread_empty_or_stale(&scope, &id, current_now, stale_after_ms)
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            if !mail_allows_reap {
                retained.push(record);
                continue;
            }
        }
        let (preserved_ref, preserved_files, preserved_bytes) = match &preserved {
            crate::recovery::PreserveOutcome::Preserved {
                refname,
                files,
                bytes,
                ..
            } => (refname.as_str(), *files, *bytes),
            crate::recovery::PreserveOutcome::Clean => ("none", 0, 0),
            crate::recovery::PreserveOutcome::Error { .. } => unreachable!(),
        };
        tracing::info!(
            session_id = record.id,
            pid = record.pid,
            reason = ?reason,
            preserved_ref,
            preserved_files,
            preserved_bytes,
            "daemon reaping stale session"
        );
        if let Err(error) = crate::events::record_action(
            &record.id,
            &record.scope,
            &record.events_path,
            crate::events::SessionActionKind::Stop,
            crate::events::ActionActor::system("daemon_reaper"),
            crate::events::ActionCause::Direct {
                reason: Some(format!("{reason:?}")),
            },
            None,
        ) {
            tracing::error!(session_id = record.id, "record reaper cause: {error:#}");
            retained.push(record);
            continue;
        }
        match reason {
            // live agent: hang it up so `run`'s `child.wait()` returns and the
            // normal finalize path archives the session + removes the socket.
            ReapReason::IdleHeadless => {
                let pid = record.pid;
                let id = record.id.clone();
                let wrapper = crate::process_env::proven_session_wrapper(&record);
                drop(tokio::task::spawn_blocking(move || {
                    crate::pty::shutdown_live_session_leader(&id, pid, wrapper)
                }));
            }
            // revalidation proved the defunct leader has no live owned
            // processes. unlink its control socket so `list_records` archives
            // the stale record; never signal with the defunct numeric pid.
            ReapReason::DefunctAgent => {
                let _ = std::fs::remove_file(&record.socket_path);
                // no wrapper exit runs for these two reasons, so no exit hook
                // frees their sims and browsers — do it here. (live-leader
                // reaps hang up the leader, whose wrapper exit covers it.)
                let cleanup_record = record.clone();
                let cleanup_live = live_ids.clone();
                drop(tokio::task::spawn_blocking(move || {
                    crate::session_resources::cleanup_session_resources(
                        &cleanup_record,
                        &cleanup_live,
                    )
                }));
            }
            // gone agent + empty wrapper: terminate the wrapper only while its
            // command still proves the wrapper identity.
            ReapReason::WedgedWrapper { wrapper_pid } => {
                let started_at_ms = record.started_at_ms;
                drop(tokio::task::spawn_blocking(move || {
                    crate::pty::shutdown_process_if(wrapper_pid, || {
                        crate::process_env::process_is_session_wrapper(wrapper_pid)
                            && crate::process_env::process_matches_session_start(
                                wrapper_pid,
                                started_at_ms,
                            )
                    });
                }));
                let cleanup_record = record.clone();
                let cleanup_live = live_ids.clone();
                drop(tokio::task::spawn_blocking(move || {
                    crate::session_resources::cleanup_session_resources(
                        &cleanup_record,
                        &cleanup_live,
                    )
                }));
            }
        }
    }
    retained
}

/// Decide whether — and why — the daemon should reap `record`. The process
/// probes are threaded in by the caller so this stays a pure, unit-testable
/// predicate.
/// managed workers still reconcile dead processes when idle cleanup is disabled.
/// idle cleanup requires its own consent and a detached/headless worker session.
pub(super) fn daemon_reap_reason(
    record: &SessionRecord,
    now_ms: u64,
    reap_after_ms: u64,
    agent_pid_state: AgentPidState,
    wedged_wrapper_pid: Option<u32>,
) -> Option<ReapReason> {
    let idle_for = now_ms.saturating_sub(record.last_state_change_ms);
    if orphan_reap_eligible(record) {
        // orphan: recorded agent is defunct and the wrapper never finalized.
        // Applies regardless of headless — this is the interactive closed-lid
        // case too.
        if agent_pid_state == AgentPidState::Defunct && idle_for >= DEFUNCT_ORPHAN_GRACE_MS {
            return Some(ReapReason::DefunctAgent);
        }
        if agent_pid_state == AgentPidState::Gone
            && idle_for >= DEFUNCT_ORPHAN_GRACE_MS
            && let Some(wrapper_pid) = wedged_wrapper_pid
        {
            return Some(ReapReason::WedgedWrapper { wrapper_pid });
        }
    }
    // live idle headless agent (the original spawn-worker reap).
    if reap_after_ms > 0
        && session::is_idle_headless_auto_reap_eligible(record)
        && matches!(record.state, crate::state::State::Idle)
        && !record.awaiting_answer
        && idle_for >= reap_after_ms
        && !session::idle_cleanup_held(record)
    {
        return Some(ReapReason::IdleHeadless);
    }
    None
}

/// How stale unread mail must be before `reason` may reap. Fresh mail is work
/// arriving, so the session is kept and nudged instead. `None` for reasons
/// whose leader is already gone and will never read anything.
pub(super) fn mail_stale_after_ms(reason: ReapReason, reap_after_ms: u64) -> Option<u64> {
    match reason {
        ReapReason::IdleHeadless => Some(reap_after_ms),
        ReapReason::DefunctAgent | ReapReason::WedgedWrapper { .. } => None,
    }
}

/// where the finish lifecycle leaves a record for this sweep tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinishSweep {
    /// still decided by the finish lifecycle (in grace, or just marked):
    /// keep it and skip the reap reasons this tick.
    Retain,
    /// the grace closer ended it: drop it from the live set.
    Closed,
    /// not finish-managed: run the reap reasons as usual.
    FallThrough,
}

/// one tick of the finish lifecycle for one live record: close finished
/// sessions past their grace, and backstop-finish abandoned children that
/// never called `tm finish`. runs before the reap reasons because a
/// finished session is already decided — it only waits out its grace.
async fn finish_sweep_step(
    state: &AppState,
    record: &SessionRecord,
    cfg: &crate::config::SessionConfig,
    finish_settings: &crate::config_engine::SessionSettings,
    now_ms: u64,
    live_ids: &HashSet<String>,
    has_live_worker_child: &HashSet<String>,
) -> FinishSweep {
    if let Some(finished_at) = record.finished_at_ms {
        return finish_grace_step(
            state,
            record,
            now_ms,
            finished_at,
            live_ids,
            finish_settings,
        )
        .await;
    }
    if finish_settings.finish_grace_ms.is_none() {
        return FinishSweep::FallThrough;
    }
    // an ignored delivered nudge finishes through the same backstop. the
    // fleet and process probes run only after the cheap predicate is due.
    if let Some(finish) =
        ignored_nudge_ready(state, record, cfg, now_ms, has_live_worker_child).await
    {
        backstop_finish_session(
            record,
            now_ms,
            "ignored its idle nudge and stayed idle, with no wait, question, mail, or child",
            BackstopKind::IgnoredNudge {
                handoff: finish.handoff,
            },
        )
        .await;
        return FinishSweep::Retain;
    }
    if crate::idle_sessions::eligible(record) {
        return FinishSweep::FallThrough;
    }
    if finish_settings.finish_backstop_idle_ms == Some(0) {
        return FinishSweep::FallThrough;
    }
    let ordinary_ms = finish_settings.finish_backstop_idle_ms;
    // a child that sits idle while its processes burn CPU has delivered and
    // is costing the machine: take it after the idle-burn window. a runner
    // whose config sets `idle_finish` is taken that long after going idle,
    // burning or not.
    let burn_window = crate::process_hygiene::burned_while_idle(&record.id, now_ms);
    // only an idle child can qualify; skip the config read for everyone else.
    let idle_child = matches!(record.kind, session::SessionKind::Worker)
        && record.parent_id.is_some()
        && matches!(
            record.state,
            crate::state::State::Idle | crate::state::State::Errored
        );
    let runner_idle_finish = if idle_child {
        let lookup = record.clone();
        tokio::task::spawn_blocking(move || runner_idle_finish_ms(&lookup))
            .await
            .unwrap_or(None)
    } else {
        None
    };
    let Some(backstop_ms) = [ordinary_ms, burn_window, runner_idle_finish]
        .into_iter()
        .flatten()
        .min()
    else {
        return FinishSweep::FallThrough;
    };
    // configured deadlines use the completed-turn clock below, not a mutable
    // state-change clock. record-only eligibility still applies.
    let candidate_window = if runner_idle_finish.is_some() {
        0
    } else {
        backstop_ms
    };
    if !is_finish_backstop_candidate(record, now_ms, candidate_window, has_live_worker_child) {
        return FinishSweep::FallThrough;
    }
    let consent_record = record.clone();
    if !tokio::task::spawn_blocking(move || finish_backstop_consented(&consent_record))
        .await
        .unwrap_or(false)
    {
        return FinishSweep::FallThrough;
    }
    if finish_has_daemon_presence(state, &record.id).await {
        return FinishSweep::FallThrough;
    }
    // an early take (idle burn or the runner's idle_finish) also needs the
    // agent to have spoken last and no job of its own still running: a quiet
    // terminal alone can be a long tool call, a model request, or the agent
    // waiting on a background script it started.
    // The own-job presence gate protects short runner-specific takes. Once
    // the ordinary window has elapsed, only recent CPU work keeps a helper
    // alive; an idle language server cannot pin the session indefinitely.
    let early = ordinary_ms.is_none_or(|ordinary_ms| {
        backstop_ms < ordinary_ms
            && now_ms.saturating_sub(record.last_state_change_ms) < ordinary_ms
    });
    if early
        && runner_idle_finish.is_none()
        && crate::process_hygiene::runs_own_job(&record.id, now_ms)
    {
        return FinishSweep::FallThrough;
    }
    let probe_record = record.clone();
    let quiet = tokio::task::spawn_blocking(move || {
        if let Some(deadline_ms) = runner_idle_finish {
            session_completed_reply_at(&probe_record)
                .is_some_and(|ended| now_ms.saturating_sub(ended) >= deadline_ms)
                && crate::process_hygiene::runs_own_job_now(&probe_record) == Some(false)
                && finish_backstop_activity_quiet(&probe_record, now_ms, deadline_ms)
        } else {
            finish_backstop_probes_quiet(&probe_record, now_ms, backstop_ms)
                && (!early || session_turn_settled(&probe_record))
        }
    })
    .await
    .unwrap_or(false);
    if !quiet {
        return FinishSweep::FallThrough;
    }
    // the local probes only see this machine's waits. a wait runs where its
    // command runs, so ask the fleet before marking an otherwise-idle child.
    if session_has_fleet_open_wait(state, &record.id).await {
        return FinishSweep::FallThrough;
    }
    let reason = if runner_idle_finish.is_some_and(|ms| ms == backstop_ms) {
        "backstop: idle past its runner's idle_finish, with no children, question, attach, or service"
    } else if burn_window.is_some() {
        "backstop: idle child burning CPU, with no children, question, attach, or service"
    } else {
        "backstop: idle child with no children, question, attach, or service"
    };
    backstop_finish_session(record, now_ms, reason, BackstopKind::Consented).await;
    FinishSweep::Retain
}

/// the ignored-nudge predicate plus the guards that touch the fleet or this
/// machine's processes. `None` keeps the worker on its current path.
async fn ignored_nudge_ready(
    state: &AppState,
    record: &SessionRecord,
    cfg: &crate::config::SessionConfig,
    now_ms: u64,
    has_live_worker_child: &HashSet<String>,
) -> Option<crate::idle_sessions::IgnoredNudgeFinish> {
    let has_child = has_live_worker_child.contains(&record.id);
    if !crate::idle_sessions::ignored_nudge_candidate(record, cfg, has_child) {
        return None;
    }
    let probe = record.clone();
    let cfg = cfg.clone();
    let due = tokio::task::spawn_blocking(move || {
        let rows = crate::events::read_all(&probe.events_path).ok()?;
        // waits, owner questions and mail only veto a finish, and the wait scan
        // reads every job on disk, so ask them only once the nudge is due.
        let due = crate::idle_sessions::ignored_nudge_finish(
            &probe, &cfg, now_ms, &rows, false, false, has_child,
        )?;
        let items = crate::inbox::snapshot();
        let continuing = crate::commands::wait::has_open_wait(&probe.id, now_ms)
            || crate::idle_sessions::waiting_on_owner(&probe, &items);
        let unread = match crate::mailbox::read_unread(&probe.scope, &probe.id) {
            Ok(mail) => !mail.is_empty(),
            Err(_) => return None,
        };
        (!continuing && !unread).then_some(due)
    })
    .await
    .ok()
    .flatten()?;
    if finish_has_daemon_presence(state, &record.id).await {
        return None;
    }
    if session_has_fleet_open_wait(state, &record.id).await {
        return None;
    }
    let window = due.quiet_window_ms;
    let probe = record.clone();
    let quiet =
        tokio::task::spawn_blocking(move || finish_backstop_probes_quiet(&probe, now_ms, window))
            .await
            .unwrap_or(false);
    quiet.then_some(due)
}

/// whether the session's transcript ends with the agent speaking and no tool
/// call still running. an open call is a command the harness backgrounded
/// (agy replies while its run continues), so only the ordinary window may
/// take it. blocking IO.
fn session_turn_settled(record: &SessionRecord) -> bool {
    crate::events::read_all(&record.events_path).is_ok_and(|events| {
        let turns = crate::turns::build_turns(&events);
        crate::turns::last_activity_is_reply(&turns) && !crate::turns::has_open_tool_call(&turns)
    })
}

/// completed substantive work is the shared turn-data predicate, excluding
/// empty/setup-only turns and provider refusal. the latest turn must be settled.
pub(super) fn session_completed_reply_at(record: &SessionRecord) -> Option<u64> {
    if session::startup_prompt_pending(&record.id).unwrap_or(true) {
        return None;
    }
    let events = crate::events::read_all(&record.events_path).ok()?;
    let turns = crate::turns::build_turns(&events);
    if !crate::turns::last_activity_is_reply(&turns) || crate::turns::has_open_tool_call(&turns) {
        return None;
    }
    let latest = turns
        .iter()
        .max_by_key(|turn| turn.started_ms.unwrap_or(0))?;
    if !latest.has_agent_work() {
        return None;
    }
    let ended = match latest.status {
        Some(crate::events::TurnStatus::Completed) => latest.ended_ms,
        // agy's log closes a turn only when the next prompt arrives, so its
        // finished reply stays an open turn and idle_finish never fired
        // (p67067 sat idle 29m). an open turn whose agent spoke last with no
        // tool running, in an idle session, ended at that reply.
        None if record.state == crate::state::State::Idle => {
            latest.activities.iter().map(|row| row.ts_ms).max()
        }
        _ => None,
    };
    ended.filter(|ended| *ended >= record.started_at_ms)
}

/// whether unattended cleanup may finish `record`: its agent opted in to
/// reaping, or its runner sets
/// `idle_finish` and its agent did not opt out. routers, the coordinator,
/// standing owners and bare workers never consent. every backstop step asks
/// again, so a mark made before consent changed is withdrawn. blocking IO.
pub(super) fn finish_backstop_consented(record: &SessionRecord) -> bool {
    session::is_auto_reap_eligible(record)
        || (session::agent_auto_reap_optin(record) != Some(false)
            && runner_idle_finish_ms(record).is_some())
}

/// the `idle_finish` of the runner `record` launched with, from the cached
/// config snapshot its launch resolved against. no runner, no setting, a
/// renamed runner, or an unreadable config: none, and the backstop keeps its
/// usual window. blocking IO.
fn runner_idle_finish_ms(record: &SessionRecord) -> Option<u64> {
    let spec = record.runner.as_deref()?;
    let snapshot =
        crate::config_engine::runtime_snapshot(crate::session::config_resolution_cwd(record))
            .ok()?;
    let (configured, _) = crate::launch_plan::configured_runner(&snapshot, spec).ok()?;
    let duration = configured.value.idle_finish.as_deref()?;
    crate::timeutil::parse_duration_ms(duration)
        .ok()
        .filter(|ms| *ms > 0)
}

/// Whether any machine in the fleet holds an open `tm wait` for this
/// session. Two roles, both read-only: this daemon asks its own online peers
/// directly (the coordinator role; a standalone daemon has no peers), and a
/// daemon that joined a network also asks its coordinator over the paired
/// route, whose answer covers the coordinator's local jobs plus all of its
/// peers. Either yes vetoes. Unreachable means unvetoed (the local probes
/// already ran): a peer whose daemon cannot report is noted in the answer,
/// never treated as proof.
async fn session_has_fleet_open_wait(state: &AppState, session_id: &str) -> bool {
    if direct_fleet_open_wait(state, session_id).await {
        return true;
    }
    coordinator_route_open_wait(session_id).await
}

/// Ask our own online peers. Runs under the daemon's own client identity;
/// without it (or without peers) there is nothing to ask.
async fn direct_fleet_open_wait(state: &AppState, session_id: &str) -> bool {
    let actor = configured_principal_actor_off_thread(
        crate::config_engine::PrincipalKind::Service,
        format!("daemon-client@{}", state.machine_id),
        crate::session::now_ms(),
    )
    .await;
    let Ok(actor) = actor else {
        return false;
    };
    fleet_waits_open(state, &actor, session_id).await.open
}

/// Ask our coordinator's `/api/fleet/waits-open`, which answers local jobs
/// plus every peer it can reach. Daemons outside a network skip this: their
/// local probes already ran and there is no coordinator to ask.
async fn coordinator_route_open_wait(session_id: &str) -> bool {
    let session_id = session_id.to_string();
    tokio::task::spawn_blocking(move || {
        if !matches!(crate::federation::Network::load(), Ok(Some(_))) {
            return false;
        }
        let client = match crate::commands::federated::DaemonClient::load_fleet() {
            Ok(client) => client,
            Err(_) => return false,
        };
        client
            .get_json_with_timeout::<serde_json::Value>(
                &format!("/api/fleet/waits-open?session={session_id}"),
                std::time::Duration::from_secs(20),
            )
            .ok()
            .and_then(|answer| answer.get("open").and_then(serde_json::Value::as_bool))
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

/// cheap record-only gates for the finish backstop. a child session (it has a
/// parent) idle past the window, with no children of its own and no pending
/// question. top-level sessions — everything a human started — never qualify.
pub(super) fn is_finish_backstop_candidate(
    record: &SessionRecord,
    now_ms: u64,
    backstop_ms: u64,
    has_live_worker_child: &HashSet<String>,
) -> bool {
    matches!(record.kind, session::SessionKind::Worker)
        && record.parent_id.is_some()
        && record.finished_at_ms.is_none()
        // an errored worker is parked at its prompt just like an idle one;
        // leaving it out meant a failed model call never reached the parent.
        && matches!(
            record.state,
            crate::state::State::Idle | crate::state::State::Errored
        )
        && !record.awaiting_answer
        && record.pending_question.is_none()
        && now_ms.saturating_sub(record.last_state_change_ms) >= backstop_ms
        && !has_live_worker_child.contains(&record.id)
}

/// the expensive half of the backstop: no recent CPU work in its descendant
/// process tree, human attachment, fresh mail, or owned listening service.
/// blocking
/// IO, runs on the blocking pool. any unreadable answer pins the session —
/// the backstop may only fire on proven-idle.
fn finish_backstop_probes_quiet(record: &SessionRecord, now_ms: u64, backstop_ms: u64) -> bool {
    if crate::windows::quiet_active() {
        return false;
    }
    // an open `tm wait` is the session waiting on slow work, not abandoned.
    if !crate::process_hygiene::descendants_quiet_now(record, now_ms, backstop_ms) {
        return false;
    }
    finish_backstop_activity_quiet(record, now_ms, backstop_ms)
}

fn finish_backstop_activity_quiet(record: &SessionRecord, now_ms: u64, backstop_ms: u64) -> bool {
    if (record.finished_at_ms.is_none() || record.finish_backstop)
        && crate::commands::tasks::holds_open_task_recent(&record.id, FsPath::new(&record.cwd))
            .unwrap_or(true)
    {
        return false;
    }
    if !crate::process_hygiene::session_activity_quiet(record, now_ms, backstop_ms) {
        return false;
    }
    let mut exclude = vec![record.pid];
    if let Some(wrapper) = crate::process_env::proven_session_wrapper(record) {
        exclude.push(wrapper);
    }
    !crate::session_resources::session_owns_listening_service(&record.id, &exclude)
}

#[derive(Debug, Clone)]
pub(super) enum BackstopKind {
    /// ordinary backstop: auto-reap consent or a runner `idle_finish`.
    Consented,
    /// the worker ignored a delivered idle nudge. bare workers qualify.
    IgnoredNudge { handoff: Option<String> },
}

/// mark an abandoned child finished: the durable mark and its Finish action.
/// the grace closer confirms it on a later tick (`confirm_backstop_finish`:
/// waits cancelled, resources freed, one parent notice) or activity inside
/// the grace withdraws it with nothing destroyed.
pub(super) async fn backstop_finish_session(
    record: &SessionRecord,
    now_ms: u64,
    reason: &str,
    kind: BackstopKind,
) {
    let id = record.id.clone();
    let candidate_state = record.state;
    let candidate_change = record.last_state_change_ms;
    let kind_for_mark = kind.clone();
    // the durable mark, not this tick's snapshot: it keys the parent notice,
    // and the retry sweep reads the same mark from a fresh record. when the
    // mark already exists this tick's snapshot was stale (a concurrent CLI
    // finish or retry won): bow out, their notify path owns the notice, so a
    // stale tick can never record a second mark or send a second notice.
    let marked = tokio::task::spawn_blocking(move || {
        session::mutate_record(&id, |current| {
            let allowed = match &kind_for_mark {
                BackstopKind::Consented => finish_backstop_consented(current),
                BackstopKind::IgnoredNudge { .. } => {
                    crate::idle_sessions::nudge_finish_guards_hold(current)
                }
            };
            let marked = current.finished_at_ms.is_none()
                && current.state == candidate_state
                && current.last_state_change_ms == candidate_change
                && !current.awaiting_answer
                && current.pending_question.is_none()
                && allowed;
            if marked {
                current.finished_at_ms = Some(now_ms);
                current.finish_grace_ms = None;
                current.finish_backstop = true;
                if let BackstopKind::IgnoredNudge {
                    handoff: Some(handoff),
                } = &kind_for_mark
                {
                    current.finish_result = Some(handoff.clone());
                }
            }
            marked
        })
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false);
    if !marked {
        return;
    }
    let detail = match &kind {
        BackstopKind::Consented => serde_json::json!({ "auto": true }),
        BackstopKind::IgnoredNudge { handoff } => {
            let mut detail = serde_json::json!({
                "auto": true,
                "idle_nudge_finish": true,
            });
            if let Some(handoff) = handoff {
                detail["message"] = serde_json::Value::String(handoff.clone());
            }
            detail
        }
    };
    // only the mark and its action here. the parent notice, cancelled waits
    // and freed resources wait for the grace to close quietly: a backstop
    // mark on a turn that was only waiting on a background command is
    // withdrawn when it resumes, and a parent that acted on an early notice
    // had already removed the child's worktree.
    let _ = crate::events::record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        crate::events::SessionActionKind::Finish,
        crate::events::ActionActor::system("finish_backstop"),
        crate::events::ActionCause::Direct {
            reason: Some(reason.to_string()),
        },
        Some(detail),
    );
    tracing::info!(
        session_id = record.id,
        "finish backstop marked idle child finished"
    );
}

/// Whether the daemon owes this finished session a parent notice: the CLI
/// never reported one, the mark is old enough that its notify is not still
/// in flight (the CLI cleans up sims and browsers between marking and
/// notifying), and a fresh read — the tick's snapshot may predate the CLI's
/// notify by a whole sweep — still shows this same mark un-notified.
async fn finish_notify_retry_due(
    record: &SessionRecord,
    now_ms: u64,
    finished_at: u64,
    delay_ms: u64,
) -> bool {
    if !finish_notify_retry_due_ms(
        finished_at,
        record.finish_notified_at_ms.is_some(),
        now_ms,
        delay_ms,
    ) {
        return false;
    }
    let id = record.id.clone();
    tokio::task::spawn_blocking(move || {
        crate::session::load_record(&id)
            .map(|fresh| {
                fresh.finish_notified_at_ms.is_none() && fresh.finished_at_ms == Some(finished_at)
            })
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

pub(super) fn finish_notify_retry_due_ms(
    finished_at_ms: u64,
    notified: bool,
    now_ms: u64,
    delay_ms: u64,
) -> bool {
    !notified && now_ms.saturating_sub(finished_at_ms) >= delay_ms
}

/// harness idle burn is never descendant work. configured deadlines use an
/// on-demand own-job scan during grace; real descendant work still withdraws it.
async fn finish_descendant_evidence(
    record: &SessionRecord,
    finished_at: u64,
    now_ms: u64,
) -> Option<bool> {
    let sampled = crate::process_hygiene::descendants_worked_since(&record.id, finished_at, now_ms);
    if sampled == Some(true) {
        return sampled;
    }
    let probe = record.clone();
    tokio::task::spawn_blocking(move || {
        let Some(window) = runner_idle_finish_ms(&probe) else {
            return sampled;
        };
        let clear = matches!(
            probe.state,
            crate::state::State::Idle | crate::state::State::Errored
        ) && !probe.awaiting_answer
            && probe.pending_question.is_none()
            && session_completed_reply_at(&probe).is_some_and(|ended| ended <= finished_at)
            && crate::process_hygiene::runs_own_job_now(&probe) == Some(false)
            && finish_backstop_activity_quiet(&probe, now_ms, window);
        clear.then_some(false)
    })
    .await
    .ok()
    .flatten()
}

/// `true` when this tick must keep the finish mark where it is, or has just
/// withdrawn it. an ignored-nudge mark skips ordinary auto-reap consent and
/// withdraws when the worker starts another turn or the session stops being
/// one the nudge may finish.
async fn idle_nudge_grace_blocks(record: &SessionRecord, finished_at: u64) -> bool {
    if !record.finish_backstop {
        return false;
    }
    let probe = record.clone();
    let grace = tokio::task::spawn_blocking(move || {
        let resumed = crate::idle_sessions::idle_nudge_finish_resumed(&probe)?;
        if resumed {
            return Some(crate::idle_sessions::IdleNudgeGrace::Resumed);
        }
        crate::idle_sessions::idle_nudge_grace(&probe)
    })
    .await
    .ok()
    .flatten();
    match grace {
        Some(crate::idle_sessions::IdleNudgeGrace::Resumed) => {
            unfinish_session(
                &record.id,
                finished_at,
                "turn resumed after the idle nudge finish",
            )
            .await;
            true
        }
        Some(crate::idle_sessions::IdleNudgeGrace::Abandoned) => {
            unfinish_session(
                &record.id,
                finished_at,
                "idle nudge finish no longer applies",
            )
            .await;
            true
        }
        Some(crate::idle_sessions::IdleNudgeGrace::Hold) => false,
        Some(crate::idle_sessions::IdleNudgeGrace::Ordinary) => {
            if finish_backstop_consented(record) {
                false
            } else {
                unfinish_session(&record.id, finished_at, "unattended cleanup consent absent")
                    .await;
                true
            }
        }
        None => true,
    }
}

/// one tick for a finished session: complete a pending parent notice, cancel
/// the close on any human activity inside the grace window, and close past
/// the grace with the same preserve-first + revalidation the reaps use.
pub(super) async fn finish_grace_step(
    state: &AppState,
    record: &SessionRecord,
    now_ms: u64,
    finished_at: u64,
    live_ids: &HashSet<String>,
    finish_settings: &crate::config_engine::SessionSettings,
) -> FinishSweep {
    if idle_nudge_grace_blocks(record, finished_at).await {
        return FinishSweep::Retain;
    }
    if record.finish_backstop {
        match finish_descendant_evidence(record, finished_at, now_ms).await {
            Some(true) => {
                unfinish_session(
                    &record.id,
                    finished_at,
                    "descendant process resumed CPU work",
                )
                .await;
                return FinishSweep::Retain;
            }
            None => return FinishSweep::Retain,
            Some(false) => {}
        }
    }
    // a backstop mark notifies only once its grace closes quietly, below.
    if !record.finish_backstop
        && record.finish_notified_at_ms.is_none()
        && let Some(delay_ms) = finish_settings.finish_notify_retry_ms
        && finish_notify_retry_due(record, now_ms, finished_at, delay_ms).await
    {
        // the CLI died between marking and notifying. a failed notify retries
        // next tick; it never blocks the close.
        let notify_record = record.clone();
        let notified = tokio::task::spawn_blocking(move || {
            crate::commands::finish::daemon_complete_finish_notify(&notify_record).is_ok()
        })
        .await
        .unwrap_or(false);
        if notified {
            let id = record.id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                session::mutate_record(&id, |current| {
                    current.finish_notified_at_ms = Some(session::now_ms());
                })
            })
            .await;
        }
    }
    // a human watching or typing through the daemon cancels the close the
    // same way a terminal attach does: the session stays open.
    if finish_has_daemon_presence(state, &record.id).await {
        unfinish_session(
            &record.id,
            finished_at,
            "daemon presence (viewer/attach/input)",
        )
        .await;
        return FinishSweep::Retain;
    }
    let probe_record = record.clone();
    match tokio::task::spawn_blocking(move || finish_grace_activity(&probe_record, finished_at))
        .await
    {
        Ok(Some(FinishActivity::Active { trigger })) => {
            unfinish_session(&record.id, finished_at, trigger).await;
            return FinishSweep::Retain;
        }
        Ok(Some(FinishActivity::Quiet)) => {}
        // unreadable: neither provably quiet (no close, no un-finish) nor a
        // reason to hold the record back. fall through so the reap reasons
        // still see it; the next tick retries the grace check.
        Ok(None) | Err(_) => return FinishSweep::FallThrough,
    }
    let Some(grace_ms) = record.finish_grace_ms.or(finish_settings.finish_grace_ms) else {
        return FinishSweep::Retain;
    };
    if now_ms.saturating_sub(finished_at) < grace_ms {
        return FinishSweep::Retain;
    }
    // a backstop close waits for its notice: a failed delivery retries next
    // tick, and after twice the grace it closes anyway with an error logged so
    // a broken mailbox cannot pin the session open.
    if record.finish_backstop
        && record.finish_notified_at_ms.is_none()
        && !confirm_backstop_finish(record, finished_at, live_ids, now_ms).await
    {
        if now_ms.saturating_sub(finished_at) < grace_ms.saturating_mul(2) {
            return FinishSweep::Retain;
        }
        tracing::error!(
            session_id = record.id,
            "closing backstop-finished session without a parent notice: delivery kept failing"
        );
    }
    finish_close_session(state, record, finished_at).await
}

/// the side effects a backstop mark defers until its grace closed with no
/// activity: tell the parent once, then cancel the session's waits and free
/// its resources. `false` when the notice was not delivered; nothing else has
/// run then, so the caller can retry on a later tick.
async fn confirm_backstop_finish(
    record: &SessionRecord,
    finished_at_ms: u64,
    live_ids: &HashSet<String>,
    now_ms: u64,
) -> bool {
    let notify_record = record.clone();
    let notified = tokio::task::spawn_blocking(move || {
        crate::session::load_record(&notify_record.id).is_ok_and(|current| {
            current.finished_at_ms == Some(finished_at_ms)
                && current.finish_backstop
                && crate::commands::finish::daemon_complete_finish_notify(&notify_record).is_ok()
        })
    })
    .await
    .unwrap_or(false);
    if !notified {
        return false;
    }
    let id = record.id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        session::mutate_record(&id, |current| {
            if current.finished_at_ms == Some(finished_at_ms) && current.finish_backstop {
                current.finish_notified_at_ms = Some(now_ms);
            }
        })
    })
    .await;
    if let Err(error) = crate::commands::wait::cancel_jobs_for_session(&record.id) {
        tracing::error!(
            session_id = record.id,
            "could not cancel waits on backstop finish: {error:#}"
        );
    }
    let cleanup_record = record.clone();
    let cleanup_live = live_ids.clone();
    drop(tokio::task::spawn_blocking(move || {
        crate::session_resources::cleanup_session_resources(&cleanup_record, &cleanup_live)
    }));
    true
}

/// daemon-side human presence for the finish lifecycle: a real viewer on the
/// session fanout, an attached terminal lens, or unsubmitted/pending human
/// input. unlike `session_has_daemon_presence`, this excludes the board
/// bridge's permanent subscription (`fanout_real_subscribers`) — the raw
/// receiver count reads true for every fanned-out session, which would veto
/// every backstop and cancel every grace.
async fn finish_has_daemon_presence(state: &AppState, session_id: &str) -> bool {
    let fanouts = state.fanouts.read().await;
    if let Some(fanout) = fanouts.get(session_id) {
        if fanout_real_subscribers(&fanout.tx) > 0 {
            return true;
        }
        if fanout.term.has_attached_clients() {
            return true;
        }
        if fanout.term.human_input.has_unsubmitted_input() || fanout.term.human_input.pending() {
            return true;
        }
    }
    false
}

/// clear a finish mark: a human attached or a message landed inside the grace
/// window, so the session stays open. the backstop re-marks after the next
/// idle window if this is still an abandoned child.
async fn unfinish_session(session_id: &str, finished_at: u64, trigger: &str) {
    let id = session_id.to_string();
    let cleared = tokio::task::spawn_blocking(move || {
        session::mutate_record(&id, |current| {
            if current.finished_at_ms != Some(finished_at) {
                return None;
            }
            // a backstop mark notifies only when its grace closes, so there is
            // nothing to withdraw unless that notice already went out.
            let withdraw_notice =
                current.finish_backstop && current.finish_notified_at_ms.is_some();
            current.finished_at_ms = None;
            current.finish_grace_ms = None;
            current.finish_notified_at_ms = None;
            current.finish_result = None;
            current.finish_backstop = false;
            Some((current.clone(), withdraw_notice))
        })
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    if let Some((record, withdraw_notice)) = cleared {
        let reopen_record = record.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = crate::execution_target::reopen_finished(&reopen_record) {
                tracing::warn!(
                    session_id = reopen_record.id,
                    %error,
                    "could not reopen finished execution workspace on grace cancel"
                );
            }
        })
        .await;
        if withdraw_notice {
            let _ = tokio::task::spawn_blocking(move || {
                crate::commands::finish::daemon_notify_backstop_withdrawn(&record, finished_at)
            })
            .await;
        }
    }
    tracing::info!(
        session_id = session_id,
        trigger = trigger,
        "finish cancelled: activity during grace window"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinishActivity {
    Active { trigger: &'static str },
    Quiet,
}

/// inbound activity since the finish mark: live-delivered human or operator
/// input (an app, terminal, or device send, or any command or answer — each
/// durably logged beside the PTY bytes by [`crate::control::record_injection`]),
/// an attached terminal or unsubmitted input, or unread mail newer than the
/// mark (a held send that has not run yet). agent mail and daemon automation
/// are NOT activity: they must not cancel an explicit finish's close.
/// the session's own state churn after the mark is NOT activity: the
/// turn that called `tm finish` always completes after the mark, so treating
/// any state change as activity unmarked every self-finishing worker on the
/// next sweep and the session stayed live (and listed) until someone ran
/// `tm stop`. `None` when a probe is unreadable — the caller retries next
/// tick rather than deciding on it.
pub(super) fn finish_grace_activity(
    record: &SessionRecord,
    finished_at: u64,
) -> Option<FinishActivity> {
    // an explicit finish acknowledges earlier messages. the automatic
    // backstop still preserves a recent human conversation.
    let conversation_since = finished_at.saturating_sub(crate::events::HUMAN_CONVERSATION_MS);
    if record.finish_backstop
        && crate::events::human_send_since(&record.events_path, conversation_since)
            .ok()?
            .is_some()
    {
        return Some(FinishActivity::Active {
            trigger: "a person messaged it from the app within two hours of the finish",
        });
    }
    if inbound_injection_since(&record.events_path, finished_at)? {
        return Some(FinishActivity::Active {
            trigger: "inbound send/command/answer since the finish mark",
        });
    }
    if record.socket_path.exists() {
        match crate::control::probe_presence(&record.socket_path) {
            Ok(presence) if presence.attached_clients > 0 || presence.unsubmitted_input => {
                return Some(FinishActivity::Active {
                    trigger: "attached terminal or unsubmitted input",
                });
            }
            Err(_) => return None,
            _ => {}
        }
    }
    let pending = crate::mailbox::read_unread(&record.scope, &record.id).ok()?;
    if pending.iter().any(|message| message.ts_ms > finished_at) {
        return Some(FinishActivity::Active {
            trigger: "unread mail since the finish mark",
        });
    }
    Some(FinishActivity::Quiet)
}

/// whether the session's event log holds live-delivered human or operator
/// input newer than the finish mark — the durable proof that someone reached
/// back into the session during the grace window. agent mail and daemon
/// automation delivered after the mark are not input: they must not cancel
/// an explicit finish's close (t-mv07kllo-tcq0, t-mv04ljjj-13xv0). reads
/// leniently: a torn tail line
/// (the harness appending mid-read) is skipped, not fatal, so an actively
/// logging session cannot wedge its own close on a partial row. a missing
/// file reads as no inbound. `None` only on an unreadable file, which the
/// caller retries next tick.
///
/// the sweep asks this every tick of the grace window, so it reads the log
/// backward in chunks and stops at the first row older than the mark (less
/// [`FINISH_MARK_SKEW_MS`], since concurrent writers can append a few rows out
/// of timestamp order). a long-lived coordinator log cost ~500 ms per tick
/// when parsed whole.
pub(super) fn inbound_injection_since(
    events_path: &std::path::Path,
    finished_at: u64,
) -> Option<bool> {
    // turns the harness opened for its own `<task-notification>` (a background
    // command the worker started finishing after it called `tm finish`). the
    // newest-first scan meets a turn's user message before its turn start.
    let mut notification_turns = HashSet::new();
    let mut ended_turns = HashMap::new();
    let mut turn_messages: HashMap<String, HashSet<(String, Option<String>)>> = HashMap::new();
    let mut turns = Vec::new();
    let mut sends = Vec::new();
    let inbound = crate::events::scan_back_since(
        events_path,
        finished_at.saturating_sub(FINISH_MARK_SKEW_MS),
        |event| {
            if event.ts_ms() <= finished_at {
                return false;
            }
            if let crate::events::Event::Activity {
                turn_id: Some(turn_id),
                activity:
                    crate::activity::Activity::UserMessage {
                        text, message_id, ..
                    },
                ..
            } = event
            {
                if text.trim_start().starts_with("<task-notification") {
                    notification_turns.insert(turn_id.clone());
                }
                turn_messages
                    .entry(turn_id.clone())
                    .or_default()
                    .insert((text.clone(), message_id.clone()));
                return false;
            }
            match event {
                crate::events::Event::TurnEnd {
                    turn_id, status, ..
                } => {
                    ended_turns.insert(turn_id.clone(), *status);
                    false
                }
                crate::events::Event::TurnStart { turn_id, .. }
                    if notification_turns.contains(turn_id) =>
                {
                    false
                }
                crate::events::Event::Send {
                    ts_ms,
                    message_id,
                    text,
                    ..
                } => {
                    if event.counts_as_finish_grace_input() {
                        return true;
                    }
                    sends.push((
                        *ts_ms,
                        text.clone(),
                        message_id
                            .as_deref()
                            .is_some_and(|id| id.starts_with("finish:")),
                        message_id.clone(),
                    ));
                    false
                }
                crate::events::Event::Command { .. } | crate::events::Event::Answer { .. } => true,
                crate::events::Event::TurnStart {
                    turn_id,
                    ts_ms,
                    source,
                    ..
                } => {
                    turns.push((turn_id.clone(), *ts_ms, source.clone()));
                    false
                }
                _ => false,
            }
        },
    )
    .ok()?;
    if inbound {
        return Some(true);
    }
    let mut used_sends = HashSet::new();
    for (turn, turn_started, source) in turns {
        let Some(messages) = turn_messages.get(&turn) else {
            // a hook may report the turn before its prompt is logged.
            // muse can synthesize a turn for trailing assistant activity after
            // finish; its ordinary started event emits a prompt alongside the
            // turn start. keep unknown, interrupted and other harness turns.
            if source == crate::activity::MUSE_SESSION_LOG_SOURCE
                && matches!(
                    ended_turns.get(&turn),
                    Some(crate::events::TurnStatus::Completed)
                )
            {
                continue;
            }
            return None;
        };
        if messages.len() != 1 {
            return Some(true);
        }
        let (text, message_id) = messages.iter().next()?;
        let Some((index, (_, _, is_completion, _))) = sends
            .iter()
            .enumerate()
            .filter(|(_, (at, sent, _, sent_id))| {
                sent == text
                    && (*at <= turn_started || (message_id.is_some() && message_id == sent_id))
            })
            .max_by_key(|(_, (at, _, _, _))| *at)
        else {
            // A held notice can record its turn before delivery is
            // acknowledged. Wait for that acknowledgement to identify it.
            return if message_id
                .as_deref()
                .is_some_and(|id| id.starts_with("finish:"))
            {
                None
            } else {
                Some(true)
            };
        };
        if !is_completion || !used_sends.insert(index) {
            return Some(true);
        }
        match ended_turns.get(&turn) {
            Some(crate::events::TurnStatus::Completed) => {}
            Some(_) => return Some(true),
            // let the completion-notice turn finish before closing its parent.
            None => return None,
        }
    }
    // Delivery can precede the harness hook that records the turn. Keep the
    // finish mark until each delivered completion has an identified turn.
    if sends
        .iter()
        .enumerate()
        .any(|(index, (_, _, is_completion, _))| *is_completion && !used_sends.contains(&index))
    {
        return None;
    }
    Some(false)
}

const FINISH_MARK_SKEW_MS: u64 = 5_000;

/// close a finished session past its grace: preserve WIP, revalidate the mark
/// (a concurrent un-finish wins), then hang up the leader like an idle reap.
/// the session stays resumable — this is a stop, not a delete.
/// closing a session hangs up every descendant (`parent exited`), so a finished
/// session with a live worker child stays open until that child ends or is
/// reaped; the lane's workers are never killed by their lead finishing early.
/// a human `tm stop` still cascades. the mark and its grace stay in place.
async fn finish_close_blocked_by_worker_child(id: &str) -> bool {
    let id = id.to_string();
    tokio::task::spawn_blocking(move || crate::commands::finish::has_live_worker_child(&id))
        .await
        // an unread answer holds the close; the cascade it guards sees only local records
        .unwrap_or(true)
}

pub(super) async fn finish_close_session(
    state: &AppState,
    record: &SessionRecord,
    finished_at: u64,
) -> FinishSweep {
    if finish_close_blocked_by_worker_child(&record.id).await {
        return FinishSweep::Retain;
    }
    let preserve_record = record.clone();
    let preserved = tokio::task::spawn_blocking(move || {
        crate::recovery::preserve_worktree(
            &preserve_record.cwd,
            &preserve_record.id,
            "finish grace expired",
            false,
        )
    })
    .await
    .unwrap_or_else(|error| crate::recovery::PreserveOutcome::Error {
        error: format!("recovery task join failed: {error}"),
    });
    if let crate::recovery::PreserveOutcome::Error { error } = &preserved {
        tracing::error!(
            session_id = record.id,
            error,
            "[RECOVERY:ERROR] refusing to close finished session because WIP preservation failed"
        );
        return FinishSweep::Retain;
    }
    let reload_id = record.id.clone();
    let Ok(Ok(current)) =
        tokio::task::spawn_blocking(move || session::load_record(&reload_id)).await
    else {
        return FinishSweep::Closed;
    };
    if current.finished_at_ms != Some(finished_at) {
        // un-finished (and maybe re-marked, restarting its own grace) while
        // the snapshot ran.
        return FinishSweep::Retain;
    }
    if idle_nudge_grace_blocks(&current, finished_at).await {
        return FinishSweep::Retain;
    }
    if current.finish_backstop {
        match finish_descendant_evidence(&current, finished_at, crate::session::now_ms()).await {
            Some(true) => {
                unfinish_session(
                    &current.id,
                    finished_at,
                    "descendant process resumed CPU work",
                )
                .await;
                return FinishSweep::Retain;
            }
            None => return FinishSweep::Retain,
            Some(false) => {}
        }
    }
    let probe_current = current.clone();
    match tokio::task::spawn_blocking(move || finish_grace_activity(&probe_current, finished_at))
        .await
    {
        // activity during the snapshot cancels the close and clears the mark.
        Ok(Some(FinishActivity::Active { trigger })) => {
            unfinish_session(&current.id, finished_at, trigger).await;
            return FinishSweep::Retain;
        }
        Ok(Some(FinishActivity::Quiet)) => {}
        // unreadable: keep the mark and retry next tick.
        Ok(None) | Err(_) => return FinishSweep::Retain,
    }
    if finish_has_daemon_presence(state, &current.id).await {
        unfinish_session(
            &current.id,
            finished_at,
            "daemon presence (viewer/attach/input)",
        )
        .await;
        return FinishSweep::Retain;
    }
    // rechecked after the snapshot work above: a child started meanwhile still
    // holds the close.
    if finish_close_blocked_by_worker_child(&current.id).await {
        return FinishSweep::Retain;
    }
    tracing::info!(
        session_id = record.id,
        "closing finished session past its grace"
    );
    let pid = current.pid;
    let id = current.id.clone();
    let wrapper = crate::process_env::proven_session_wrapper(&current);
    drop(tokio::task::spawn_blocking(move || {
        let reason = if current.finish_backstop {
            "automatic finish grace expired"
        } else {
            "explicit finish grace expired"
        };
        if let Err(error) = crate::events::record_action(
            &id,
            &current.scope,
            &current.events_path,
            crate::events::SessionActionKind::Stop,
            crate::events::ActionActor::system("finish_grace"),
            crate::events::ActionCause::Direct {
                reason: Some(reason.to_string()),
            },
            Some(serde_json::json!({
                "auto": current.finish_backstop,
                "finished_at_ms": finished_at,
                "daemon_pid": std::process::id(),
                "leader_pid": pid,
                "wrapper_pid": wrapper,
            })),
        ) {
            tracing::error!(session_id = id, %error, "refusing finish close without attribution");
            return;
        }
        crate::pty::shutdown_live_session_leader(&id, pid, wrapper);
        if let Err(error) = crate::execution_target::finish(&current) {
            tracing::warn!(
                session_id = id,
                %error,
                "could not finish execution workspace after grace close"
            );
        }
    }));
    FinishSweep::Closed
}

#[allow(clippy::too_many_arguments)]
pub(super) fn revalidated_daemon_reap_reason(
    expected: ReapReason,
    record: &SessionRecord,
    now_ms: u64,
    reap_after_ms: u64,
    agent_pid_state: AgentPidState,
    wedged_wrapper_pid: Option<u32>,
    has_owned_process: bool,
) -> Option<ReapReason> {
    let current = daemon_reap_reason(
        record,
        now_ms,
        reap_after_ms,
        agent_pid_state,
        wedged_wrapper_pid,
    )?;
    if current != expected {
        return None;
    }
    if has_owned_process
        && matches!(
            current,
            ReapReason::DefunctAgent | ReapReason::WedgedWrapper { .. }
        )
    {
        return None;
    }
    Some(current)
}

fn orphan_reap_eligible(record: &SessionRecord) -> bool {
    session::is_auto_reap_eligible(record)
        || (record.lifecycle_managed && matches!(record.kind, session::SessionKind::Worker))
}

pub(super) fn should_probe_wedged_wrapper(
    record: &SessionRecord,
    now_ms: u64,
    agent_pid_state: AgentPidState,
) -> bool {
    orphan_reap_eligible(record)
        && agent_pid_state == AgentPidState::Gone
        && now_ms.saturating_sub(record.last_state_change_ms) >= DEFUNCT_ORPHAN_GRACE_MS
}

#[cfg(unix)]
fn agent_pid_state(record: &SessionRecord) -> AgentPidState {
    if session::pid_is_defunct(record.pid) {
        return AgentPidState::Defunct;
    }
    // proven, not merely present: a recycled pid number reads Gone so the
    // orphan rules archive the record instead of treating a stranger's
    // daemon as the live agent (r32131's pid 598).
    if session::record_session_leader_is_live(record) {
        AgentPidState::Live
    } else {
        AgentPidState::Gone
    }
}

#[cfg(not(unix))]
fn agent_pid_state(_record: &SessionRecord) -> AgentPidState {
    AgentPidState::Live
}

#[cfg(unix)]
fn find_wedged_wrapper_pid(record: &SessionRecord) -> Option<u32> {
    let wrapper_pid = crate::process_env::proven_session_wrapper(record)?;
    if wrapper_pid == record.pid
        || process_has_children(wrapper_pid)
        || session_env_process_exists(record)
    {
        return None;
    }
    Some(wrapper_pid)
}

#[cfg(not(unix))]
fn find_wedged_wrapper_pid(_record: &SessionRecord) -> Option<u32> {
    None
}

#[cfg(target_os = "macos")]
fn process_has_children(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    unsafe { libc::proc_listchildpids(pid, std::ptr::null_mut(), 0) > 0 }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn process_has_children(pid: u32) -> bool {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-axo", "ppid="])
        .output()
    else {
        return true;
    };
    if !out.status.success() {
        return true;
    }
    let needle = pid.to_string();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.trim() == needle)
}

#[cfg(unix)]
fn session_env_process_exists(record: &SessionRecord) -> bool {
    crate::process_env::session_has_live_process(&record.id)
}

/// How often the pty.log disk reaper runs. The scan + deletes are heavy and the
/// retention window moves slowly, so a lazy cadence is plenty.
const PTY_LOG_REAP_INTERVAL_SECS: u64 = 300;
/// How often the daemon checks its own logs for oversize (see [`log_rotation_loop`]).
const LOG_ROTATION_INTERVAL_SECS: u64 = 300;

/// Background loop: continuously refresh the owner-computed plan. Deletion is
/// disabled until one reviewed plan id has been applied; after that one-time
/// arm, subsequent sweeps enforce the same deterministic policy automatically.
/// Keep the daemon's append-forever logs bounded. The sweep is a stat per log
/// and only copies when one is actually oversized, so it is cheap to run often;
/// five minutes bounds how far past the cap a burst of logging can carry a file.
/// Fires immediately at startup, which is also what recovers a log that grew
/// while an older binary was running.
pub(super) async fn log_rotation_loop(isolated: bool) {
    let mut interval = time::interval(Duration::from_secs(LOG_ROTATION_INTERVAL_SECS));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut orphan_lock_scan = None;
    loop {
        interval.tick().await;
        if let Err(err) = tokio::task::spawn_blocking(move || {
            crate::log_rotation::sweep();
            if let Err(error) = crate::home_layout::retire_runtime_aliases(isolated) {
                tracing::warn!(%error, "runtime layout retirement deferred");
            }
            if !isolated && let Err(error) = crate::home_layout::restart_for_live_layout() {
                tracing::warn!(%error, "runtime layout restart deferred");
            }
        })
        .await
        {
            tracing::warn!("log rotation task failed: {err}");
        }
        match tokio::task::spawn_blocking(move || {
            crate::launch_receipt::prune_orphan_locks(&mut orphan_lock_scan);
            (orphan_lock_scan, crate::execution_receipt::prune())
        })
        .await
        {
            Ok((scan, result)) => {
                orphan_lock_scan = scan;
                if let Err(error) = result {
                    tracing::warn!(%error, "execution output retention failed");
                }
            }
            Err(error) => {
                orphan_lock_scan = None;
                tracing::warn!(%error, "execution output retention task failed");
            }
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(super) async fn allocator_trim_loop() {
    // large task/session scans leave free pages inside glibc's thread arenas.
    // ordinary free cannot return those interior pages, so the daemon can
    // retain a scan's peak in RAM or swap long after its objects are gone.
    // trim releases them without evicting live cache or session data.
    let period = Duration::from_secs(60);
    let mut interval = time::interval_at(time::Instant::now() + period, period);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        // walking and locking every arena belongs off the async runtime.
        if let Err(error) = tokio::task::spawn_blocking(|| {
            // safety: malloc_trim is thread-safe and accepts any pad size.
            unsafe { libc::malloc_trim(0) };
        })
        .await
        {
            tracing::warn!("allocator trim task failed: {error}");
        }
    }
}

pub(super) async fn pty_log_reaper_loop() {
    let period = Duration::from_secs(PTY_LOG_REAP_INTERVAL_SECS);
    // A cold daemon already performs durable rehydration before it listens.
    // Delay the archive-wide retention scan so it cannot compete with the
    // first session launch after a restart.
    loop {
        time::sleep(period).await;
        let result = tokio::task::spawn_blocking(crate::retention::apply_armed_plan).await;
        match result {
            Ok(Ok(Some(plan))) if plan.victim_count > 0 => tracing::info!(
                count = plan.victim_count,
                bytes = plan.reclaim_bytes,
                plan_id = %plan.plan_id,
                "pty.log retention: reclaimed ended-session history"
            ),
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                crate::retention::record_error(&err);
                tracing::error!("pty.log retention failed: {err:#}");
            }
            Err(err) => {
                let err = anyhow::anyhow!("pty.log retention task join failed: {err}");
                crate::retention::record_error(&err);
                tracing::error!("{err:#}");
            }
        }
    }
}
