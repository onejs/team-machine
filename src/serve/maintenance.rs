use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReapReason {
    /// a finished headless one-shot idling forever with no terminal to close; its recorded pid is the live agent.
    IdleHeadless,
    /// the recorded agent process is defunct (zombie or macOS `P_WEXIT`), so the wedged wrapper never reaped it and the control socket lingers, reading "live" forever (closed-lid / closed-terminal case).
    DefunctAgent,
    /// the agent pid is gone but an older `tm _session` wrapper still serves the socket with no child to wait on. narrower than "pid gone": real shell/sandbox handoffs keep a process alive with `TM_SESSION=<id>` in env.
    WedgedWrapper { wrapper_pid: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentPidState {
    Live,
    Gone,
    Defunct,
}

/// long enough for a just-exited session to finalize itself first, so the daemon only steps in for wedged wrappers.
pub(super) const DEFUNCT_ORPHAN_GRACE_MS: u64 = 120_000;

/// lifecycle paths unlink their own sockets promptly; this only mops up killed sessions' leftovers, so it can be lazy.
const ORPHAN_SOCKET_SWEEP_SECS: u64 = 300;
/// never unlink a socket younger than this: covers the startup race between binding the socket and writing `<id>.json` (mirrors `session::STARTUP_GRACE_MS` with slack).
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

/// keeps launch briefs: archived sessions still read them for respawn and handoff regardless of age. best-effort; returns the count removed.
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

/// backstop for sockets a killed session never unlinked. the keep-set comes from surviving record filenames, so no record bodies are read and no liveness probes run. a socket younger than `grace` is left alone (startup race). best-effort; returns the count removed.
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
    // ownership oracles for the finish lifecycle: live sessions (resource attribution) and those with live worker children (a parent is never finished out from under them).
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
        // a live agent with fresh unread mail is nudged, not reaped; stale unread mail is no permanent pin, or a detached agent that ignored a nudge would stay active for days. a defunct agent never reads mail, so the guard does not apply.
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
        // preserve-first: snapshot uncommitted work so an automatic reap never destroys work-in-progress.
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

        // preservation can take seconds: reload every mutable decision input before signalling, since the agent may have resumed, received mail or exited meanwhile.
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
            // hang up the live agent so `run`'s `child.wait()` returns and the normal finalize path archives the session.
            ReapReason::IdleHeadless => {
                let pid = record.pid;
                let id = record.id.clone();
                let wrapper = crate::process_env::proven_session_wrapper(&record);
                drop(tokio::task::spawn_blocking(move || {
                    crate::pty::shutdown_live_session_leader(&id, pid, wrapper)
                }));
            }
            // the defunct leader has no live owned processes: unlink its control socket so `list_records` archives the record; never signal the defunct pid.
            ReapReason::DefunctAgent => {
                let _ = std::fs::remove_file(&record.socket_path);
                // no wrapper exit runs for these two reasons, so free their sims and browsers here (live-leader reaps are covered by the wrapper exit).
                let cleanup_record = record.clone();
                let cleanup_live = live_ids.clone();
                drop(tokio::task::spawn_blocking(move || {
                    crate::session_resources::cleanup_session_resources(
                        &cleanup_record,
                        &cleanup_live,
                    )
                }));
            }
            // terminate the wrapper only while its command still proves the wrapper identity.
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

/// the process probes are threaded in so this stays a pure predicate. managed workers still reconcile dead processes when idle cleanup is disabled; idle cleanup needs its own consent and a detached/headless worker.
pub(super) fn daemon_reap_reason(
    record: &SessionRecord,
    now_ms: u64,
    reap_after_ms: u64,
    agent_pid_state: AgentPidState,
    wedged_wrapper_pid: Option<u32>,
) -> Option<ReapReason> {
    let idle_for = now_ms.saturating_sub(record.last_state_change_ms);
    if orphan_reap_eligible(record) {
        // orphan: the recorded agent is defunct and the wrapper never finalized (also the interactive closed-lid case).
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

/// fresh mail is work arriving, so the session is kept and nudged; `None` for reasons whose leader is gone and will never read anything.
pub(super) fn mail_stale_after_ms(reason: ReapReason, reap_after_ms: u64) -> Option<u64> {
    match reason {
        ReapReason::IdleHeadless => Some(reap_after_ms),
        ReapReason::DefunctAgent | ReapReason::WedgedWrapper { .. } => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinishSweep {
    /// still decided by the finish lifecycle (in grace, or just marked).
    Retain,
    Closed,
    FallThrough,
}

/// close finished sessions past their grace and backstop-finish abandoned children that never called `tm finish`. runs before the reap reasons because a finished session only waits out its grace.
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
    // an ignored delivered nudge finishes through the same backstop; fleet and process probes run only once the cheap predicate is due.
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
    // a child idle while its processes burn CPU has delivered and costs the machine: take it after the idle-burn window; a runner with `idle_finish` is taken that long after going idle, burning or not.
    let burn_window = crate::process_hygiene::burned_while_idle(&record.id, now_ms);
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
    // configured deadlines use the completed-turn clock below, not a mutable state-change clock.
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
    // an early take also needs the agent to have spoken last and no job of its own running: a quiet terminal can be a long tool call, a model request or a background script. once the ordinary window elapses, only recent CPU work keeps a helper alive, so an idle language server cannot pin the session.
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
    // local probes only see this machine's waits; a wait runs where its command runs, so ask the fleet first.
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

/// the ignored-nudge predicate plus guards touching the fleet or this machine's processes; `None` keeps the worker on its current path.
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
        // waits, owner questions and mail only veto a finish and the wait scan reads every job on disk, so ask only once the nudge is due.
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

/// the transcript ends with the agent speaking and no tool call running. an open call is a harness-backgrounded command (agy replies while it runs), so only the ordinary window may take it. blocking IO.
fn session_turn_settled(record: &SessionRecord) -> bool {
    crate::events::read_all(&record.events_path).is_ok_and(|events| {
        let turns = crate::turns::build_turns(&events);
        crate::turns::last_activity_is_reply(&turns) && !crate::turns::has_open_tool_call(&turns)
    })
}

/// the shared turn-data predicate, excluding empty/setup-only turns and provider refusal; the latest turn must be settled.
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
        // agy closes a turn only when the next prompt arrives, so a finished reply stays open and idle_finish never fired: an open turn whose agent spoke last with no tool running, in an idle session, ended at that reply.
        None if record.state == crate::state::State::Idle => {
            latest.activities.iter().map(|row| row.ts_ms).max()
        }
        _ => None,
    };
    ended.filter(|ended| *ended >= record.started_at_ms)
}

/// the agent opted in to reaping, or its runner sets `idle_finish` and the agent did not opt out. routers, the coordinator, standing owners and bare workers never consent. every step re-asks, so a mark made before consent changed is withdrawn. blocking IO.
pub(super) fn finish_backstop_consented(record: &SessionRecord) -> bool {
    session::is_auto_reap_eligible(record)
        || (session::agent_auto_reap_optin(record) != Some(false)
            && runner_idle_finish_ms(record).is_some())
}

/// from the cached config snapshot its launch resolved against; no runner, setting, renamed runner or unreadable config means none. blocking IO.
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

/// this daemon asks its own online peers (coordinator role) and, when joined to a network, its coordinator over the paired route, whose answer covers its jobs and all its peers. either yes vetoes. unreachable means unvetoed (local probes already ran).
async fn session_has_fleet_open_wait(state: &AppState, session_id: &str) -> bool {
    if direct_fleet_open_wait(state, session_id).await {
        return true;
    }
    coordinator_route_open_wait(session_id).await
}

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

/// daemons outside a network skip this: there is no coordinator to ask.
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

/// a child session (has a parent) idle past the window with no children and no pending question; top-level sessions a human started never qualify.
pub(super) fn is_finish_backstop_candidate(
    record: &SessionRecord,
    now_ms: u64,
    backstop_ms: u64,
    has_live_worker_child: &HashSet<String>,
) -> bool {
    matches!(record.kind, session::SessionKind::Worker)
        && record.parent_id.is_some()
        && record.finished_at_ms.is_none()
        // an errored worker is parked at its prompt like an idle one; leaving it out meant a failed model call never reached the parent.
        && matches!(
            record.state,
            crate::state::State::Idle | crate::state::State::Errored
        )
        && !record.awaiting_answer
        && record.pending_question.is_none()
        && now_ms.saturating_sub(record.last_state_change_ms) >= backstop_ms
        && !has_live_worker_child.contains(&record.id)
}

/// the expensive half of the backstop, on the blocking pool: no recent descendant CPU work, human attachment, fresh mail or owned listening service. any unreadable answer pins the session; it may only fire on proven-idle.
fn finish_backstop_probes_quiet(record: &SessionRecord, now_ms: u64, backstop_ms: u64) -> bool {
    if crate::windows::quiet_active() {
        return false;
    }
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
    Consented,
    IgnoredNudge { handoff: Option<String> },
}

/// the durable mark and its Finish action. the grace closer confirms on a later tick (`confirm_backstop_finish`) or activity inside the grace withdraws it with nothing destroyed.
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
    // the durable mark keys the parent notice and the retry sweep reads it from a fresh record: when it already exists this tick's snapshot was stale, so bow out and let their notify path own the notice (never a second mark or notice).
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
    // only the mark and its action here: a mark on a turn that was waiting on a background command is withdrawn on resume, and a parent acting on an early notice would already have removed the child's worktree.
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

/// the CLI never reported one, the mark is old enough that its notify is not in flight (the CLI cleans up sims and browsers between marking and notifying), and a fresh read still shows the same un-notified mark.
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

/// harness idle burn is never descendant work; configured deadlines use an on-demand own-job scan during grace.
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

/// `true` when this tick must keep the finish mark or has just withdrawn it. an ignored-nudge mark skips ordinary consent and withdraws when the worker starts another turn or the nudge may no longer finish it.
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
    if !record.finish_backstop
        && record.finish_notified_at_ms.is_none()
        && let Some(delay_ms) = finish_settings.finish_notify_retry_ms
        && finish_notify_retry_due(record, now_ms, finished_at, delay_ms).await
    {
        // the CLI died between marking and notifying; a failed notify retries next tick and never blocks the close.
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
    // a human watching or typing through the daemon cancels the close like a terminal attach.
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
        // unreadable is neither provably quiet nor a reason to hold the record back: fall through so the reap reasons still see it.
        Ok(None) | Err(_) => return FinishSweep::FallThrough,
    }
    let Some(grace_ms) = record.finish_grace_ms.or(finish_settings.finish_grace_ms) else {
        return FinishSweep::Retain;
    };
    if now_ms.saturating_sub(finished_at) < grace_ms {
        return FinishSweep::Retain;
    }
    // a backstop close waits for its notice; after twice the grace it closes anyway with an error logged, so a broken mailbox cannot pin the session open.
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

/// tell the parent once, then cancel waits and free resources. `false` when the notice was not delivered; nothing else has run, so the caller retries.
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

/// unlike `session_has_daemon_presence` this excludes the board bridge's permanent subscription (`fanout_real_subscribers`): the raw receiver count reads true for every fanned-out session and would veto every backstop.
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

/// a human attached or a message landed inside the grace window; the backstop re-marks after the next idle window if still abandoned.
async fn unfinish_session(session_id: &str, finished_at: u64, trigger: &str) {
    let id = session_id.to_string();
    let cleared = tokio::task::spawn_blocking(move || {
        session::mutate_record(&id, |current| {
            if current.finished_at_ms != Some(finished_at) {
                return None;
            }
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

/// inbound activity since the mark: live-delivered human/operator input (durably logged by [`crate::control::record_injection`]), an attached terminal or unsubmitted input, or unread mail newer than the mark. agent mail and daemon automation are not activity.
/// the session's own state churn after the mark is not activity: the turn that called `tm finish` always completes after it, so counting it unmarked every self-finishing worker. `None` when a probe is unreadable; the caller retries.
pub(super) fn finish_grace_activity(
    record: &SessionRecord,
    finished_at: u64,
) -> Option<FinishActivity> {
    // an explicit finish acknowledges earlier messages; the automatic backstop still preserves a recent human conversation.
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

/// the durable proof that someone reached into the session during grace. agent mail and daemon automation are not input (t-mv07kllo-tcq0, t-mv04ljjj-13xv0). a torn tail line is skipped, a missing file reads as no inbound, `None` only on an unreadable file.
/// the sweep asks every grace tick, so it reads backward in chunks and stops at the first row older than the mark (less [`FINISH_MARK_SKEW_MS`], since writers append slightly out of order); parsing a coordinator log whole cost ~500 ms per tick.
pub(super) fn inbound_injection_since(
    events_path: &std::path::Path,
    finished_at: u64,
) -> Option<bool> {
    // turns the harness opened for its own `<task-notification>`; the newest-first scan meets a turn's user message before its turn start.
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
            // a hook may report the turn before its prompt is logged. muse can synthesize a turn for trailing assistant activity after finish; keep unknown, interrupted and other harness turns.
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
            // a held notice can record its turn before delivery is acknowledged.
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
            None => return None,
        }
    }
    // delivery can precede the harness hook that records the turn; keep the mark until each delivered notice has an identified turn.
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

/// preserve WIP, revalidate the mark (a concurrent un-finish wins), then hang up the leader like an idle reap; the session stays resumable.
/// closing hangs up every descendant, so a finished session with a live worker child stays open until the child ends; a lead finishing early never kills its workers. a human `tm stop` still cascades.
async fn finish_close_blocked_by_worker_child(id: &str) -> bool {
    let id = id.to_string();
    tokio::task::spawn_blocking(move || crate::commands::finish::has_live_worker_child(&id))
        .await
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
        Ok(Some(FinishActivity::Active { trigger })) => {
            unfinish_session(&current.id, finished_at, trigger).await;
            return FinishSweep::Retain;
        }
        Ok(Some(FinishActivity::Quiet)) => {}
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
    // proven, not merely present: a recycled pid reads Gone so the orphan rules archive the record instead of treating a stranger's process as the live agent.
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

const PTY_LOG_REAP_INTERVAL_SECS: u64 = 300;
const LOG_ROTATION_INTERVAL_SECS: u64 = 300;

/// deletion stays disabled until one reviewed plan id has been applied; after that one-time arm, sweeps enforce the same policy automatically.
/// keeps the daemon's append-forever logs bounded: a stat per log, copying only when oversized, so five minutes bounds how far a logging burst can pass the cap. fires at startup, which recovers a log that grew under an older binary.
pub(super) async fn log_rotation_loop() {
    let mut interval = time::interval(Duration::from_secs(LOG_ROTATION_INTERVAL_SECS));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut orphan_lock_scan = None;
    loop {
        interval.tick().await;
        if let Err(err) = tokio::task::spawn_blocking(crate::log_rotation::sweep).await {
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
    // large scans leave free pages inside glibc's thread arenas that ordinary free cannot return; trim releases them without evicting live cache or session data.
    let period = Duration::from_secs(60);
    let mut interval = time::interval_at(time::Instant::now() + period, period);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = tokio::task::spawn_blocking(|| {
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
    // a cold daemon rehydrates before it listens; delay the retention scan so it cannot compete with the first launch after a restart.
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
