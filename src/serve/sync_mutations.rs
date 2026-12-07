use super::*;

pub(super) async fn sync_mutation_loop(state: AppState, mut wake: mpsc::Receiver<()>) {
    use sync_core::SqlValue;
    // a row still running when the daemon stopped may have applied. replay
    // only what cannot repeat its effect; report the rest instead of guessing.
    let interrupted = match state
        .sync_engine
        .sql(
            crate::sync::NAMESPACE,
            &format!("SELECT id, actor, name, args FROM _tm_mutation_journal WHERE state = 'running' AND {GENERIC_JOURNAL_FILTER} ORDER BY seq"),
            &[],
        )
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::error!("cannot read action journal: {error}");
            return;
        }
    };
    for row in interrupted {
        let Some((id, mutation)) = parse_journal_row(&row) else {
            continue;
        };
        if mutation.1.replay_safe() {
            if let Err(error) = state
                .sync_engine
                .sql(
                    crate::sync::NAMESPACE,
                    "UPDATE _tm_mutation_journal SET state = 'queued' WHERE id = ?",
                    &[SqlValue::Text(id)],
                )
                .await
            {
                tracing::error!("cannot requeue interrupted action: {error}");
            }
            continue;
        }
        let subject = mutation.1.subject();
        report_failed_mutation(
            &state,
            subject,
            None,
            "interrupted by a daemon restart and may have applied; check before retrying".into(),
        )
        .await;
        delete_journal_row(&state, id).await;
    }

    let mut jobs = tokio::task::JoinSet::new();
    loop {
        if jobs.len() < 64 {
            let rows = match state
                .sync_engine
                .sql(
                    crate::sync::NAMESPACE,
                    &format!("SELECT id, actor, name, args FROM _tm_mutation_journal WHERE state = 'queued' AND {GENERIC_JOURNAL_FILTER} ORDER BY seq LIMIT 64"),
                    &[],
                )
                .await
            {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!("cannot read action journal: {error}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            for row in rows {
                let Some(id) = row["id"].as_str().map(str::to_string) else {
                    continue;
                };
                // committed before the apply starts, so a restart can tell an
                // attempted mutation from one that never ran.
                if let Err(error) = state
                    .sync_engine
                    .sql(
                        crate::sync::NAMESPACE,
                        "UPDATE _tm_mutation_journal SET state = 'running' WHERE id = ?",
                        &[SqlValue::Text(id.clone())],
                    )
                    .await
                {
                    tracing::error!("cannot start action: {error}");
                    break;
                }
                let Some((_, (actor, mutation))) = parse_journal_row(&row) else {
                    delete_journal_row(&state, id).await;
                    continue;
                };
                let state = state.clone();
                jobs.spawn(async move {
                    apply_journaled_mutation(&state, actor, mutation).await;
                    delete_journal_row(&state, id).await;
                });
            }
        }
        if jobs.is_empty() {
            // a push cancelled after commit but before its wake still leaves a
            // committed row, so the journal is also scanned while idle.
            tokio::select! {
                result = wake.recv() => if result.is_none() { break; },
                _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            }
            continue;
        }
        tokio::select! {
            Some(result) = jobs.join_next() => if let Err(error) = result {
                tracing::error!("action worker failed: {error}");
            },
            Some(()) = wake.recv() => {},
        }
    }
}

/// Rows that cannot be parsed were written by a build that understood them;
/// they are dropped with a log, since nothing here can apply them.
fn parse_journal_row(
    row: &serde_json::Value,
) -> Option<(
    String,
    (
        crate::authorization::Actor,
        crate::sync::mutation::DaemonMutation,
    ),
)> {
    let id = row["id"].as_str()?.to_string();
    let parsed = (|| {
        let actor = serde_json::from_str(row["actor"].as_str()?).ok()?;
        let args: serde_json::Value = serde_json::from_str(row["args"].as_str()?).ok()?;
        crate::sync::mutation::parse(row["name"].as_str()?, &args)
            .ok()
            .map(|mutation| (actor, mutation))
    })();
    if parsed.is_none() {
        tracing::error!(id, "unreadable action journal row");
    }
    parsed.map(|parsed| (id, parsed))
}

async fn delete_journal_row(state: &AppState, id: String) {
    if let Err(error) = state
        .sync_engine
        .sql(
            crate::sync::NAMESPACE,
            "DELETE FROM _tm_mutation_journal WHERE id = ?",
            &[sync_core::SqlValue::Text(id)],
        )
        .await
    {
        tracing::error!("cannot clear finished action: {error}");
    }
}

async fn apply_journaled_mutation(
    state: &AppState,
    actor: crate::authorization::Actor,
    mutation: crate::sync::mutation::DaemonMutation,
) {
    // The subject is read before the mutation moves into the apply: it is what
    // makes a failure addressable.
    let subject = mutation.subject();
    let send_attempt_ts_ms = match &mutation {
        crate::sync::mutation::DaemonMutation::SessionSend(input) => Some(input.ts_ms),
        _ => None,
    };
    if let Err(error) = apply_sync_mutation(state.clone(), actor, mutation).await {
        tracing::error!(
            status = %error.status,
            mutation = subject.name,
            "embedded sync mutation failed after acknowledgement: {}",
            error.message
        );
        report_failed_mutation(state, subject, send_attempt_ts_ms, error.client_message()).await;
    }
}

/// The client committed its optimistic row on a success ack the push already
/// sent. Nothing else revisits that, so settle the row the push seeded and tell
/// every listener, or the write is lost with the user's text still in it.
async fn report_failed_mutation(
    state: &AppState,
    subject: crate::sync::mutation::MutationSubject,
    send_attempt_ts_ms: Option<u64>,
    message: String,
) {
    if let (Some(session_id), Some(client_id), Some(ts_ms)) = (
        subject.session_id.as_deref(),
        subject.client_id.as_deref(),
        send_attempt_ts_ms,
    ) && subject.name == "message|send"
    {
        state
            .sync_writer
            .write_message_send_status(session_id, client_id, ts_ms, "failed")
            .await;
    }
    if subject.name == "session|stop"
        && let Some(session_id) = subject.session_id.as_deref()
    {
        restore_session_after_failed_stop(state, session_id).await;
    }
    if subject.name == "session|setChatControls"
        && let Some(session_id) = subject.session_id.as_deref()
    {
        restore_session_after_failed_chat_controls(state, session_id).await;
    }
    if subject.name == "inbox_item|answer"
        && let Some(item_id) = subject.client_id.clone()
        && let Ok(Ok(item)) =
            tokio::task::spawn_blocking(move || crate::inbox::load(&item_id)).await
        && item.withdrawn.is_none()
    {
        state.sync_writer.write_inbox_item_upsert(&item).await;
    }
    // these seeds are projections the mirrors dedupe against their last write, so
    // a refused apply would otherwise leave the optimistic value standing.
    if subject.name == "task|setSlots"
        && let Some(id) = subject.client_id.as_deref()
    {
        state.task_projection_fingerprints.lock().await.remove(id);
    }
    if matches!(subject.name, "inbox_item|read" | "inbox_item|mute") {
        let items = tokio::task::spawn_blocking(crate::inbox::snapshot)
            .await
            .unwrap_or_default();
        for item in items.iter().filter(|item| item.withdrawn.is_none()) {
            state.sync_writer.write_inbox_item_upsert(item).await;
        }
    }
    if subject.name == "machine|appendFleetPolicy" {
        *state.reference_projection_next_reconcile.lock().await = Instant::now();
    }
    let _ = state.global_tx.send(Arc::new(WsEvent::MutationFailed {
        seq: 0,
        session_id: subject.session_id,
        client_message_id: subject.client_id,
        mutation: subject.name.to_string(),
        message,
    }));
}

pub(super) async fn sync_account_mutation_loop(state: AppState, mut wake: mpsc::Receiver<()>) {
    // timestamped pause decisions stay ordered even if peer replies do not.
    let mut running = std::collections::HashSet::new();
    let mut jobs = tokio::task::JoinSet::new();
    let mut cursor = 0;
    loop {
        if running.len() < 32 {
            let rows = match state
                .sync_engine
                .sql(
                    crate::sync::NAMESPACE,
                    "SELECT seq, id, actor, args FROM _tm_mutation_journal WHERE name = 'machine|setAccountStatus' AND seq > ? ORDER BY seq LIMIT 64",
                    &[sync_core::SqlValue::Integer(cursor)],
                )
                .await
            {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!("cannot read account action journal: {error}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            if rows.is_empty() && cursor != 0 {
                cursor = 0;
                continue;
            }
            for row in rows {
                let Some(seq) = row["seq"].as_i64() else {
                    tracing::error!("account action journal has no sequence");
                    return;
                };
                cursor = seq;
                let Some(id) = row["id"].as_str() else {
                    tracing::error!("account action journal has no id");
                    return;
                };
                let id = id.to_string();
                if running.insert(id.clone()) {
                    let state = state.clone();
                    jobs.spawn(async move {
                        let result = apply_account_journal_row(state, row).await;
                        if result.is_err() {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                        (id, result)
                    });
                }
                if running.len() == 32 {
                    break;
                }
            }
        }
        if jobs.is_empty() {
            // A disconnected push can be cancelled after commit but before its
            // wake reaches us, so the committed journal is also scanned while idle.
            tokio::select! {
                result = wake.recv() => if result.is_none() { break; },
                _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            }
            continue;
        }
        tokio::select! {
            Some(result) = jobs.join_next() => match result {
                Ok((id, Ok(()))) => { running.remove(&id); }
                Ok((id, Err(()))) => { running.remove(&id); }
                Err(error) => {
                    tracing::error!("account action worker failed: {error}");
                    return;
                }
            },
            Some(()) = wake.recv() => {},
        }
    }
}

async fn apply_account_journal_row(state: AppState, row: serde_json::Value) -> Result<(), ()> {
    use sync_core::SqlValue;
    let Some((id, actor, args)) = row["id"]
        .as_str()
        .zip(row["actor"].as_str())
        .zip(row["args"].as_str())
        .map(|((id, actor), args)| (id, actor, args))
    else {
        tracing::error!("invalid account action journal row");
        return Err(());
    };
    let parsed = serde_json::from_str::<crate::authorization::Actor>(actor).and_then(|actor| {
        serde_json::from_str::<serde_json::Value>(args).map(|args| (actor, args))
    });
    let Ok((actor, args)) = parsed else {
        tracing::error!("invalid account action journal data");
        return Err(());
    };
    let Some(operation_id) = args.get("operationId").and_then(serde_json::Value::as_str) else {
        tracing::error!("account action journal has no receipt id");
        return Err(());
    };
    let mutation = match crate::sync::mutation::parse("machine|setAccountStatus", &args) {
        Ok(mutation) => mutation,
        Err(error) => {
            tracing::error!("invalid account action: {error}");
            return Err(());
        }
    };
    let outcome = apply_sync_mutation(state.clone(), actor, mutation).await;
    let (status, error) = match outcome {
        Ok(()) => ("applied", SqlValue::Null),
        Err(error) if error.status.is_server_error() => {
            tracing::warn!(
                "account action result is unconfirmed: {}",
                error.client_message()
            );
            return Err(());
        }
        Err(error) => ("failed", SqlValue::Text(error.client_message())),
    };
    let settle = async {
        let mut batch = crate::sync::SyncBatch::default();
        batch.push(
            "UPDATE mutation_receipt SET state = ?, error = ? WHERE id = ?",
            &[
                SqlValue::Text(status.to_string()),
                error,
                SqlValue::Text(operation_id.to_string()),
            ],
        )?;
        batch.push(
            "DELETE FROM _tm_mutation_journal WHERE id = ?",
            &[SqlValue::Text(id.to_string())],
        )?;
        state
            .sync_engine
            .commit(crate::sync::NAMESPACE, batch)
            .await
            .map(drop)
    }
    .await;
    if let Err(error) = settle {
        tracing::error!("cannot settle account action: {error}");
        return Err(());
    }
    Ok(())
}

pub(super) async fn sync_worktree_spawn_loop(state: AppState, mut wake: mpsc::Receiver<()>) {
    let mut running = std::collections::HashSet::new();
    let mut jobs = tokio::task::JoinSet::new();
    let mut cursor = 0;
    loop {
        if running.len() < 32 {
            let rows = match state.sync_engine.sql(
                crate::sync::NAMESPACE,
                "SELECT j.seq, j.id, j.actor, j.args FROM _tm_mutation_journal j \
                 WHERE j.name = 'worktree|spawn' AND j.seq > ? AND NOT EXISTS (\
                   SELECT 1 FROM _tm_mutation_journal earlier WHERE earlier.name = j.name \
                   AND earlier.seq < j.seq AND json_extract(earlier.args, '$.treeId') = json_extract(j.args, '$.treeId')\
                 ) ORDER BY j.seq LIMIT 64",
                &[sync_core::SqlValue::Integer(cursor)],
            ).await {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!("cannot read worktree action journal: {error}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            if rows.is_empty() && cursor != 0 {
                cursor = 0;
                continue;
            }
            for row in rows {
                let (Some(seq), Some(id)) = (row["seq"].as_i64(), row["id"].as_str()) else {
                    tracing::error!("invalid worktree action journal identity");
                    return;
                };
                cursor = seq;
                let id = id.to_owned();
                if running.insert(id.clone()) {
                    let state = state.clone();
                    jobs.spawn(async move {
                        let result = apply_worktree_spawn_journal_row(state, row).await;
                        if result.is_err() {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                        (id, result)
                    });
                }
                if running.len() == 32 {
                    break;
                }
            }
        }
        if jobs.is_empty() {
            tokio::select! {
                result = wake.recv() => if result.is_none() { break; },
                _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            }
            continue;
        }
        tokio::select! {
            Some(result) = jobs.join_next() => match result {
                Ok((id, _)) => { running.remove(&id); }
                Err(error) => { tracing::error!("worktree action worker failed: {error}"); return; }
            },
            Some(()) = wake.recv() => {},
        }
    }
}

async fn apply_worktree_spawn_journal_row(
    state: AppState,
    row: serde_json::Value,
) -> Result<(), ()> {
    use sync_core::SqlValue;
    let mut laps = crate::commands::spawn::Laps::new("worktree spawn journal", None);
    let Some((id, actor, args)) = row["id"]
        .as_str()
        .zip(row["actor"].as_str())
        .zip(row["args"].as_str())
        .map(|((id, actor), args)| (id, actor, args))
    else {
        tracing::error!("invalid worktree action journal row");
        return Err(());
    };
    let parsed = serde_json::from_str::<crate::authorization::Actor>(actor).and_then(|actor| {
        serde_json::from_str::<serde_json::Value>(args).map(|args| (actor, args))
    });
    let Ok((actor, args)) = parsed else {
        tracing::error!("invalid worktree action journal data");
        return Err(());
    };
    let Ok(crate::sync::mutation::DaemonMutation::WorktreeSpawn(input)) =
        crate::sync::mutation::parse("worktree|spawn", &args)
    else {
        tracing::error!("invalid worktree action");
        return Err(());
    };
    let body = serde_json::from_str::<WorktreeSpawnBody>(&input.body_json)
        .map_err(|error| ApiError::bad_request(format!("invalid worktree spawn: {error}")));
    let outcome = match body {
        Ok(body) => {
            worktree_spawn_handler(
                State(state.clone()),
                Extension(actor),
                Path(input.tree_id),
                axum::Json(body),
            )
            .await
        }
        Err(error) => Err(error),
    };
    let (status, error, result) = match outcome {
        Ok(axum::Json(response)) => {
            laps.identify(&response.session_id);
            ("applied", SqlValue::Null, SqlValue::Text(response.session_id))
        }
        Err(error) if error.status.is_server_error() => {
            tracing::warn!("worktree action result is unconfirmed: {}", error.client_message());
            return Err(());
        }
        Err(error) => ("failed", SqlValue::Text(serde_json::json!({"status":error.status.as_u16(), "message":error.client_message()}).to_string()), SqlValue::Null),
    };
    laps.lap("worktree_spawn");
    let settle = async {
        let mut batch = crate::sync::SyncBatch::default();
        batch.push(
            "UPDATE mutation_receipt SET state = ?, error = ?, result = ? WHERE id = ?",
            &[
                SqlValue::Text(status.into()),
                error,
                result,
                SqlValue::Text(input.operation_id),
            ],
        )?;
        batch.push(
            "DELETE FROM _tm_mutation_journal WHERE id = ?",
            &[SqlValue::Text(id.into())],
        )?;
        state
            .sync_engine
            .commit(crate::sync::NAMESPACE, batch)
            .await
            .map(drop)
    }
    .await;
    if let Err(error) = settle {
        tracing::error!("cannot settle worktree action: {error}");
        return Err(());
    }
    laps.lap("zero_receipt_commit");
    Ok(())
}

/// A stop that failed after its push was acknowledged leaves the row on the
/// `stopping` mark the push seeded. Put the recorded lifecycle back, then drop
/// the projection fingerprint so the next tick rewrites the rest of the row. A
/// session no record knows any more is gone, so it reads as exited.
async fn restore_session_after_failed_stop(state: &AppState, session_id: &str) {
    let id = session_id.to_string();
    let local = tokio::task::spawn_blocking(move || session::load_record(&id).ok())
        .await
        .ok()
        .flatten();
    let record = match local {
        Some(record) => Some(record),
        None => remote_session_record(state, session_id)
            .await
            .map(|(record, _)| record),
    };
    let (lifecycle, changed_at) = match &record {
        Some(record) => (record.state.as_str(), record.last_state_change_ms),
        None => (
            crate::state::State::Exited.as_str(),
            crate::events::now_ms(),
        ),
    };
    state
        .sync_writer
        .write_session_stop_failed(session_id, lifecycle, changed_at)
        .await;
    state
        .session_projection_fingerprints
        .lock()
        .await
        .remove(session_id);
}

async fn restore_session_after_failed_chat_controls(state: &AppState, session_id: &str) {
    let id = session_id.to_string();
    let local = tokio::task::spawn_blocking(move || session::load_record(&id).ok())
        .await
        .ok()
        .flatten();
    if let Some(record) = local {
        publish_session_identity(state, &record, None).await;
    } else if let Some((record, _)) = remote_session_record(state, session_id).await {
        let origin_machine_id = record.machine_id.clone();
        publish_session_identity(state, &record, origin_machine_id).await;
    }
    state
        .session_projection_fingerprints
        .lock()
        .await
        .remove(session_id);
}

pub(super) async fn apply_sync_mutation(
    state: AppState,
    actor: crate::authorization::Actor,
    mutation: crate::sync::mutation::DaemonMutation,
) -> Result<(), ApiError> {
    use crate::sync::mutation::DaemonMutation;

    match mutation {
        DaemonMutation::MachineAccountStatus(input) => {
            let _ = machine_account_status_handler(
                State(state),
                Extension(actor),
                Path(input.machine_id),
                axum::Json(MachineAccountStatusReq {
                    provider: Some(input.provider),
                    account: Some(input.account),
                    status: input
                        .paused
                        .map(|paused| if paused { "paused" } else { "unknown" }.into()),
                    all: false,
                    issued_at_ms: Some(input.issued_at_ms),
                    disabled_agents: input.disabled_agents,
                }),
            )
            .await?;
        }
        DaemonMutation::MachineAppendFleetPolicy(input) => {
            let _ = fleet_policy_append_handler(
                State(state),
                Extension(actor),
                axum::Json(input.draft),
            )
            .await?;
        }
        DaemonMutation::WorktreeSpawn(_) => unreachable!("worktree actions use the journal worker"),
        // the row itself was deleted inside the push transaction
        // (`sync::mutation::seed_rows`). a queued send also comes back out of
        // the mailbox; one already on its way lands and its row returns.
        // a failed row was deleted inside the push transaction
        // (`sync::mutation::seed_rows`). a queued app send comes back out of
        // the mailbox first and only then leaves the feed; one already on its
        // way lands and settles as sent.
        DaemonMutation::MessageDiscard(input) => {
            let Some(session_id) = input.session_id else {
                return Ok(());
            };
            if !crate::delivery::is_app_composer_row(Some(&input.id)) {
                return Ok(());
            }
            require_actor(
                &actor,
                crate::authorization::Action::SessionSend,
                &session_authorization_resource(&state, &session_id).await,
            )?;
            let withdrawn = if is_remote_session(&state, &session_id).await {
                require_held_send_peer(&state, &session_id).await?;
                route_remote_command(
                    &state,
                    &session_id,
                    &actor,
                    FedCommand::Withdraw {
                        client_message_id: input.id.clone(),
                    },
                )
                .await
                .map_err(|message| ApiError {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    message: format!("remote withdraw failed: {message}"),
                })?
                .and_then(|payload| payload.get("withdrawn").and_then(Json::as_bool))
                .unwrap_or(false)
            } else {
                withdraw_local(&session_id, input.id.clone()).await?
            };
            if withdrawn {
                state
                    .sync_writer
                    .write_message_withdrawn(&session_id, &input.id)
                    .await;
            }
        }
        DaemonMutation::SessionSend(input) => {
            let session_id = input.session_id.clone();
            let message_id = input.id.clone();
            let attempt_ts_ms = input.ts_ms;
            let axum::Json(delivery) = send_handler(
                State(state.clone()),
                Extension(actor),
                Path(input.session_id),
                HeaderMap::new(),
                None,
                axum::Json(ControlBody {
                    text: input.text,
                    enter: true,
                    source_session: None,
                    client_message_id: Some(input.id),
                    bypass_attached_human: true,
                    priority: input.priority,
                    hold: input.hold,
                    wake_cold: false,
                    cloud_service_sender: None,
                }),
            )
            .await?;
            // the origin owns the optimistic row; a remote owner's event fold
            // cannot settle it here. mirror the actual receipt, including a
            // durable hold, without waiting for another projection tick.
            state
                .sync_writer
                .write_message_send_status(
                    &session_id,
                    &message_id,
                    attempt_ts_ms,
                    delivery.row_status(),
                )
                .await;
        }
        DaemonMutation::SessionStop(input) => {
            stop_handler(
                State(state),
                Extension(actor),
                Path(input.id),
                Query(StopQuery {
                    reason: Some("app stop".into()),
                    ..Default::default()
                }),
            )
            .await?;
        }
        DaemonMutation::SessionChatControls(input) => {
            if let Some(ms) = input.throttle_ms {
                let _ = throttle_handler(
                    State(state.clone()),
                    Extension(actor.clone()),
                    Path(input.id.clone()),
                    axum::Json(ThrottleBody {
                        interval_ms: (ms > 0).then_some(ms),
                        off: ms == 0,
                        flush: false,
                    }),
                )
                .await?;
            }
            if let Some(restart_policy) = input.restart_policy {
                let _ = session_settings_handler(
                    State(state.clone()),
                    Extension(actor.clone()),
                    Path(input.id.clone()),
                    axum::Json(crate::commands::session_settings::SessionSettings::Restart(
                        crate::commands::session_settings::RestartSettings { restart_policy },
                    )),
                )
                .await?;
            }
            if input.attention_settled_ms.is_some() || input.attention_snooze_until_ms.is_some() {
                let _ = session_settings_handler(
                    State(state.clone()),
                    Extension(actor.clone()),
                    Path(input.id.clone()),
                    axum::Json(
                        crate::commands::session_settings::SessionSettings::Attention(
                            crate::commands::session_settings::AttentionSettings {
                                attention_settled_ms: input.attention_settled_ms,
                                attention_snooze_until_ms: input.attention_snooze_until_ms,
                            },
                        ),
                    ),
                )
                .await?;
            }
            if let Some(final_updates) = input.final_updates {
                let _ = session_settings_handler(
                    State(state),
                    Extension(actor),
                    Path(input.id),
                    axum::Json(
                        crate::commands::session_settings::SessionSettings::FinalUpdates(
                            crate::commands::session_settings::FinalUpdatesSettings {
                                final_updates,
                            },
                        ),
                    ),
                )
                .await?;
            }
        }
        DaemonMutation::SessionAnswer(input) => {
            let _ = answer_handler(
                State(state),
                Extension(actor),
                Path(input.id),
                axum::Json(AnswerBody {
                    request_id: None,
                    text: input.text,
                    option_index: input.option_index,
                    option_label: input.option_label,
                    enter: true,
                }),
            )
            .await?;
        }
        DaemonMutation::SessionCommand(input) => {
            let _ = command_handler(
                State(state),
                Extension(actor),
                Path(input.id),
                axum::Json(CommandBody {
                    text: input.text,
                    enter: true,
                }),
            )
            .await?;
        }
        DaemonMutation::TaskCreate(input) => {
            let _ = task_create_handler(
                State(state),
                Extension(actor),
                axum::Json(TaskCreateBody {
                    request_id: input.request_id,
                    creator_origin: None,
                    global: false,
                    title: input.title,
                    body: input.body,
                    status: input.status,
                    assignees: input.assignees.unwrap_or_default(),
                    labels: input.labels.unwrap_or_default(),
                    priority: input.priority,
                    placement: input.placement,
                    parent_id: input.parent_id,
                    blocked_by: Vec::new(),
                    queue_order: input.queue_order,
                    cwd: input.cwd,
                    cwd_bytes: None,
                    project: input.project,
                    receipt: false,
                }),
            )
            .await?;
        }
        DaemonMutation::TaskUpdate(input) => {
            let _ = task_update_handler(
                State(state),
                Extension(actor),
                Path(input.id),
                axum::Json(TaskUpdateBody {
                    request_id: None,
                    title: input.title,
                    status: input.status,
                    owner_status: input.owner_status,
                    placement: input.placement,
                    slot_park: input.slot_park,
                    body: input.body,
                    cwd: None,
                    cwd_bytes: None,
                    append: None,
                    note: None,
                    priority: input.priority,
                    assignees: input.assignees.unwrap_or_default(),
                    unassign: input.unassign,
                    labels: input.labels.unwrap_or_default(),
                    remove_labels: input.remove_labels,
                    parent_id: input.parent_id,
                    blocked_by: input.blocked_by,
                    remove_blockers: input.remove_blockers,
                    queue_order: input.queue_order,
                    claim: input.claim,
                    release: input.release.unwrap_or(false),
                    receipt: false,
                }),
            )
            .await?;
        }
        DaemonMutation::TaskLink(input) => {
            let _ = task_link_handler(
                State(state),
                Extension(actor),
                Path(input.id),
                axum::Json(TaskLinkBody {
                    session: input.session,
                    commit: input.commit,
                    cwd: None,
                    cwd_bytes: None,
                    sessions: Vec::new(),
                    commits: Vec::new(),
                    unlink_commits: Vec::new(),
                    receipt: false,
                }),
            )
            .await?;
        }
        DaemonMutation::TaskSetSlots(input) => {
            let (dir, project) = locate_task(&state, &input.id)
                .await
                .ok_or_else(|| ApiError::not_found(format!("no such task `{}`", input.id)))?;
            require_actor(
                &actor,
                crate::authorization::Action::TaskWrite,
                &crate::authorization::Resource::task(
                    &input.id,
                    project.clone(),
                    Some(state.machine_id.to_string()),
                ),
            )?;
            let lane_id = input.id.clone();
            let record =
                tokio::task::spawn_blocking(move || -> anyhow::Result<crate::tasks::TaskRecord> {
                    let hook_cwd = task_hook_cwd(&dir)?;
                    crate::task_slots::set_rule(
                        hook_cwd.as_deref(),
                        &dir,
                        &lane_id,
                        &actor,
                        crate::task_slots::RuleInput {
                            limit: input.limit,
                            group: input.group,
                            effort: input.effort,
                            permissions: input.permissions,
                            execution_target: input.execution_target,
                            placement: input.placement,
                            staffing: input.workflow,
                            max: input.max,
                            ..Default::default()
                        },
                    )?;
                    crate::tasks::load_record(&dir, &lane_id)
                })
                .await
                .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
                .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
            let _ = persist_task_project(record, project, &state).await;
        }
        DaemonMutation::InboxRead(input) => {
            require_actor(
                &actor,
                crate::authorization::Action::InboxWrite,
                &crate::authorization::Resource::machine(state.machine_id.as_ref()),
            )?;
            let ids = input.ids.clone();
            let read = input.read;
            let write_ids = ids.clone();
            tokio::task::spawn_blocking(move || crate::inbox::set_read_many(&write_ids, read))
                .await
                .map_err(|error| ApiError::internal(format!("inbox read task failed: {error}")))?
                .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
            if read {
                forward_inbox_reads(&state, &ids).await;
            }
        }
        DaemonMutation::InboxAnswer(input) => {
            require_actor(
                &actor,
                crate::authorization::Action::InboxWrite,
                &crate::authorization::Resource::machine(state.machine_id.as_ref()),
            )?;
            let answered = tokio::task::spawn_blocking(move || apply_inbox_answer(&input))
                .await
                .map_err(|error| ApiError::internal(format!("inbox answer task failed: {error}")))?
                .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
            forward_inbox_answer(&state, &answered).await;
        }
        DaemonMutation::InboxMute(input) => {
            require_actor(
                &actor,
                crate::authorization::Action::InboxWrite,
                &crate::authorization::Resource::machine(state.machine_id.as_ref()),
            )?;
            tokio::task::spawn_blocking(move || {
                crate::inbox::set_thread_muted(&input.thread_key, input.muted)
            })
            .await
            .map_err(|error| ApiError::internal(format!("inbox mute task failed: {error}")))?
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        }
    }
    Ok(())
}

/// Resolve an app-side answer and record it. Option index resolution routes
/// through the same code the CLI uses, so "option 1" cannot mean two things.
/// A question that originated on a peer is also queued for the origin waiter.
pub(super) fn apply_inbox_answer(
    input: &crate::sync::mutation::InboxAnswer,
) -> anyhow::Result<crate::inbox::InboxItem> {
    let item = crate::inbox::load(&input.id)?;
    let answer =
        crate::commands::inbox::resolve_answer(&item, input.text.clone(), input.option_index)?;
    let answered =
        crate::inbox::record_answer_with_data(&input.id, &answer, input.answer_data.as_ref())?;
    crate::inbox::queue_answer_for_origin(&answered)?;
    Ok(answered)
}

async fn resolve_session_owner_machine(state: &AppState, session_id: &str) -> Option<String> {
    if let Some(moved) = crate::session_move::moved_owner(session_id) {
        return Some(moved);
    }
    if let Some(compact) = crate::session_id::parse(session_id) {
        if let Ok(peers) = crate::federation::PeerRecord::load_all()
            && let Some(peer) = peers
                .into_iter()
                .find(|peer| peer.session_prefix == compact.machine_prefix)
        {
            return Some(peer.machine_id);
        }
        if let Ok(local) = crate::machine::Machine::load_or_init()
            && local.session_prefix() == compact.machine_prefix
        {
            return Some(state.machine_id.as_ref().to_string());
        }
    }
    if let Some(context) = state
        .fleet_session_authorization
        .read()
        .await
        .get(session_id)
    {
        return Some(context.machine_id.clone());
    }
    let peers = state.peers.read().await;
    for peer in peers.values() {
        if peer.sessions.read().await.contains_key(session_id) {
            return Some(peer.machine_id.clone());
        }
    }
    None
}

pub(super) async fn forward_inbox_answer(state: &AppState, item: &crate::inbox::InboxItem) {
    let Some(answer) = item.answer.clone() else {
        return;
    };
    let answered_at_ms = item.answered_at_ms.unwrap_or_else(session::now_ms);
    // bind peers before sending: an `if let` scrutinee would hold the peers
    // read guard across a full bulk queue.
    let origin_peer = match item.machine_id.as_deref() {
        Some(machine_id) if machine_id != state.machine_id.as_ref() => {
            state.peers.read().await.get(machine_id).cloned()
        }
        _ => None,
    };
    if let Some(peer) = origin_peer {
        let _ = peer
            .outbound
            .send(FedServerMsg::InboxAnswer {
                item_id: item.item_id.clone(),
                answer: answer.clone(),
                answer_data: item.answer_data.clone(),
                answered_at_ms,
                session_id: None,
                title: None,
            })
            .await;
    }

    // When a session ran with a remote `--execution-target` (e.g. a Mac
    // session running commands on a remote Linux host), `item.machine_id` is the remote
    // shell host rather than the session's owning machine. Deliver directly
    // to the session's owning machine too so the reply always reaches the agent.
    if !crate::inbox::wants_session_answer_delivery(item) {
        return;
    }
    let Some(session_id) = item.session_id.as_deref() else {
        return;
    };
    let Some(owner_machine_id) = resolve_session_owner_machine(state, session_id).await else {
        return;
    };
    if item.machine_id.as_deref() == Some(owner_machine_id.as_str()) {
        return;
    }
    if owner_machine_id == state.machine_id.as_ref() {
        let item_id = item.item_id.clone();
        let title = item.title.clone();
        let sid = session_id.to_string();
        let answer_data = item.answer_data.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            crate::inbox::deliver_answer_to_local_session(
                &item_id,
                &title,
                &sid,
                &answer,
                answer_data.as_ref(),
            )
        })
        .await
        .unwrap_or_else(|error| Err(anyhow::anyhow!("join: {error}")))
        {
            tracing::warn!(
                item_id = item.item_id,
                session_id,
                "deliver remote-exec inbox answer to local session: {error:#}"
            );
        }
        return;
    }

    let item_for_queue = item.clone();
    let owner_for_queue = owner_machine_id.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || {
        crate::inbox::queue_answer_for_session_owner(&item_for_queue, &owner_for_queue)
    })
    .await
    .unwrap_or_else(|error| Err(anyhow::anyhow!("join: {error}")))
    {
        tracing::warn!(
            item_id = item.item_id,
            owner = owner_machine_id,
            "queue inbox answer for session owner: {error:#}"
        );
    }
    let owner_peer = state.peers.read().await.get(&owner_machine_id).cloned();
    if let Some(peer) = owner_peer {
        let _ = peer
            .outbound
            .send(FedServerMsg::InboxAnswer {
                item_id: item.item_id.clone(),
                answer,
                answer_data: item.answer_data.clone(),
                answered_at_ms,
                session_id: Some(session_id.to_string()),
                title: Some(item.title.clone()),
            })
            .await;
    }
}

/// Queue read receipts for remote-origin rows and live-forward them. The
/// reader's app reads one inbox on the coordinator; without this the origin's
/// row stays unread forever and no sender can tell whether the reader saw a share.
async fn forward_inbox_reads(state: &AppState, ids: &[String]) {
    for id in ids {
        let item_id = id.clone();
        let loaded = tokio::task::spawn_blocking(move || crate::inbox::load(&item_id)).await;
        let Ok(Ok(item)) = loaded else {
            continue;
        };
        if crate::inbox::queue_read_for_origin(&item).is_err() {
            continue;
        }
        forward_inbox_read(state, &item).await;
    }
}

async fn forward_inbox_read(state: &AppState, item: &crate::inbox::InboxItem) {
    let Some(machine_id) = item.machine_id.as_deref() else {
        return;
    };
    if machine_id == state.machine_id.as_ref() {
        return;
    }
    let Some(read_at_ms) = item.read_at_ms else {
        return;
    };
    let Some(peer) = state.peers.read().await.get(machine_id).cloned() else {
        return;
    };
    let _ = peer
        .outbound
        .send(FedServerMsg::InboxRead {
            item_id: item.item_id.clone(),
            read_at_ms,
        })
        .await;
}

/// Note that a share was viewed (PiP opened, preview loaded) by marking its
/// inbox deliveries read and forwarding the receipt to the origin. Opening
/// IS reading: the PiP bridge never marked read, which is why no share had
/// ever carried `read_at_ms`. Best-effort: a view that served fine must not
/// fail because the receipt write did.
pub(super) async fn note_share_viewed(state: &AppState, share_id: &str) {
    let share_id = share_id.to_string();
    // one scan: the mark helper returns the items this view marked, so only
    // those are queued and forwarded. re-listing the share's read rows would
    // re-send receipts an earlier view already reported, forever.
    let marked = tokio::task::spawn_blocking(move || {
        crate::inbox::mark_read_by_share_id(&share_id).unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    for item in marked {
        if crate::inbox::queue_read_for_origin(&item).is_err() {
            continue;
        }
        forward_inbox_read(state, &item).await;
    }
}

/// A share view counts as the human reading its inbox delivery. The phone and
/// desktop apps arrive as service actors (`daemon-client@<machine>`), so the
/// gate excludes only non-views: agent fetches (agent CLI `tm share get` and
/// agent HTTP fetches) and local terminal fetches, which must not clear the
/// unread pin the approval flow keeps visible. A plain-terminal `tm share get`
/// never reaches this gate anyway: it runs in-process via `fetch_share` with
/// `open_after=false`, which does not mark read.
pub(super) fn share_view_marks_read(actor: &crate::authorization::Actor) -> bool {
    !matches!(
        actor.kind,
        crate::authorization::ActorKind::AgentSession | crate::authorization::ActorKind::LocalCli
    )
}

pub(super) async fn flush_pending_inbox_answers(state: AppState, peer: Arc<PeerFanout>) {
    let machine_id = peer.machine_id.clone();
    let all_pending = tokio::task::spawn_blocking(crate::inbox::all_pending_answers)
        .await
        .unwrap_or_else(|_| Ok(Vec::new()))
        .unwrap_or_default();
    let mut to_send: Vec<crate::inbox::PendingPeerAnswer> = Vec::new();
    let mut sent_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for pending in &all_pending {
        if pending.machine_id == machine_id {
            sent_ids.insert(pending.item_id.clone());
            to_send.push(pending.clone());
        }
    }
    // Backfill session-owner delivery for any pending origin answer whose
    // asking session lives on this peer (e.g. posted from a remote shell host).
    for pending in all_pending {
        if pending.machine_id == machine_id
            || pending.session_id.is_some()
            || sent_ids.contains(&pending.item_id)
        {
            continue;
        }
        let item_id = pending.item_id.clone();
        let Ok(Ok(item)) = tokio::task::spawn_blocking(move || crate::inbox::load(&item_id)).await
        else {
            continue;
        };
        if !crate::inbox::wants_session_answer_delivery(&item) {
            continue;
        }
        let Some(session_id) = item.session_id.as_deref() else {
            continue;
        };
        if resolve_session_owner_machine(&state, session_id)
            .await
            .as_deref()
            == Some(machine_id.as_str())
        {
            let owner = machine_id.clone();
            let item_for_queue = item.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::inbox::queue_answer_for_session_owner(&item_for_queue, &owner)
            })
            .await;
            sent_ids.insert(item.item_id.clone());
            to_send.push(crate::inbox::PendingPeerAnswer {
                item_id: item.item_id,
                machine_id: machine_id.clone(),
                answer: pending.answer,
                answer_data: pending.answer_data,
                answered_at_ms: pending.answered_at_ms,
                session_id: item.session_id,
                title: Some(item.title),
            });
        }
    }
    for pending in to_send {
        if peer
            .outbound
            .send(FedServerMsg::InboxAnswer {
                item_id: pending.item_id,
                answer: pending.answer,
                answer_data: pending.answer_data,
                answered_at_ms: pending.answered_at_ms,
                session_id: pending.session_id,
                title: pending.title,
            })
            .await
            .is_err()
        {
            return;
        }
    }
}

pub(super) async fn flush_pending_inbox_reads(peer: Arc<PeerFanout>) {
    let machine_id = peer.machine_id.clone();
    let pending = tokio::task::spawn_blocking(move || crate::inbox::pending_reads_for(&machine_id))
        .await
        .unwrap_or_else(|_| Ok(Vec::new()))
        .unwrap_or_default();
    for pending in pending {
        if peer
            .outbound
            .send(FedServerMsg::InboxRead {
                item_id: pending.item_id,
                read_at_ms: pending.read_at_ms,
            })
            .await
            .is_err()
        {
            return;
        }
    }
}
