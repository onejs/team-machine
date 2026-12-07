use super::*;

/// What the participant should do after handling one coordinator frame.
pub(super) enum FrameAction {
    /// Keep the session running.
    Continue,
    /// The coordinator revoked us — break the session loop and stop dialing.
    Kicked,
}

/// Route one coordinator → participant frame. Control frames (`kick`,
/// `rotate`) act inline; `command` frames go to the ordered command lane;
/// data reads (`data_request`/`machine_request`/`spawn`/`lifecycle`) each run
/// in their own task, gated by `read_limits`, so no read can block the
/// select loop or another read. large data replies use the bulk outbound lane.
fn spawn_federated_attachment(
    state: &AppState,
    control_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    op: AttachmentOp,
    actor: crate::authorization::Actor,
    request_id: String,
    target: String,
) {
    let out = control_tx.clone();
    let state = state.clone();
    tokio::spawn(async move {
        let result = perform_federated_attachment(state, op, target, actor)
            .await
            .map_err(|error| anyhow::anyhow!(error.message))
            .and_then(|managed| {
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(serde_json::to_value(managed)?),
                })
            });
        send_request_ack(&out, request_id, result).await;
    });
}

pub(super) async fn dispatch_fed_server_frame(
    state: &AppState,
    control_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    bulk_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    cmd_tx: &tokio::sync::mpsc::Sender<FedServerMsg>,
    read_limits: &FederatedReadLimits,
    msg: FedServerMsg,
) -> FrameAction {
    match msg {
        FedServerMsg::AlertAck {
            alert_id,
            delivered,
        } => {
            if delivered {
                match crate::commands::alert::acknowledge_coordinator_delivery(&alert_id) {
                    Ok(()) => {}
                    Err(error)
                        if error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
                    Err(error) => {
                        tracing::warn!(alert_id, "acknowledge coordinator alert: {error:#}")
                    }
                }
            }
            if let Some(waiter) = state
                .participant_alert_results
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&alert_id)
            {
                let _ = waiter.send(delivered);
            }
            FrameAction::Continue
        }
        FedServerMsg::InboxItemAck { item_id, delivered } => {
            if delivered {
                match crate::inbox::acknowledge_coordinator_item(&item_id) {
                    Ok(()) => {}
                    Err(error) => {
                        tracing::warn!(item_id, "acknowledge coordinator inbox item: {error:#}")
                    }
                }
            }
            if let Some(waiter) = state
                .participant_alert_results
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&item_id)
            {
                let _ = waiter.send(delivered);
            }
            FrameAction::Continue
        }
        FedServerMsg::InboxAnswer {
            item_id,
            answer,
            answer_data,
            session_id,
            title,
            ..
        } => {
            let ack_id = item_id.clone();
            let recorded = tokio::task::spawn_blocking(move || {
                crate::inbox::record_federated_answer(
                    &item_id,
                    &answer,
                    answer_data.as_ref(),
                    session_id.as_deref(),
                    title.as_deref(),
                )
            })
            .await;
            if let Err(error) = recorded
                .map_err(|error| anyhow::anyhow!("join: {error}"))
                .and_then(|result| result)
            {
                tracing::warn!(item_id = ack_id, "record federated inbox answer: {error:#}");
                return FrameAction::Continue;
            }
            let out = control_tx.clone();
            tokio::spawn(async move {
                let frame = FedClientMsg::InboxAnswerAck { item_id: ack_id };
                if let Ok(text) = serialize_fed_client_msg(&frame) {
                    let _ = out.send(TungMessage::Text(text.into())).await;
                }
            });
            FrameAction::Continue
        }
        FedServerMsg::InboxRead {
            item_id,
            read_at_ms,
        } => {
            let ack_id = item_id.clone();
            let applied = tokio::task::spawn_blocking(move || {
                crate::inbox::apply_origin_read(&item_id, read_at_ms)
            })
            .await;
            if let Err(error) = applied
                .map_err(|error| anyhow::anyhow!("join: {error}"))
                .and_then(|result| result.map(|_| ()))
            {
                tracing::warn!(item_id = ack_id, "record federated inbox read: {error:#}");
            }
            let out = control_tx.clone();
            tokio::spawn(async move {
                let frame = FedClientMsg::InboxReadAck { item_id: ack_id };
                if let Ok(text) = serialize_fed_client_msg(&frame) {
                    let _ = out.send(TungMessage::Text(text.into())).await;
                }
            });
            FrameAction::Continue
        }
        FedServerMsg::ShareSnapshot { machine_id, shares } => {
            // The coordinator forwards its whole fleet view, so file each
            // item under its owning machine rather than the sender; items
            // without a stamp belong to the sender. Same retained store and
            // Zero publication as `ShareSync` rows, so the local share list
            // carries the fleet view while the link is up and degrades
            // through the same grace window when it drops.
            if !machine_id.is_empty() {
                let now_ms = crate::session::now_ms();
                let mut grouped: HashMap<String, HashMap<String, ShareItem>> = HashMap::new();
                for (share_id, item) in accepted_peer_shares(shares) {
                    grouped
                        .entry(
                            item.machine_id
                                .clone()
                                .unwrap_or_else(|| machine_id.clone()),
                        )
                        .or_default()
                        .insert(share_id, item);
                }
                let mut upserts = Vec::new();
                for (owner, next) in grouped {
                    upserts.extend(
                        next.values()
                            .map(|item| (item.clone(), Some(owner.clone()))),
                    );
                    retain_connected_peer_shares(state, &owner, &next, now_ms).await;
                }
                *state
                    .share_uplink_machine
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(machine_id);
                if !upserts.is_empty() {
                    let sync_writer = Arc::clone(&state.sync_writer);
                    tokio::spawn(async move {
                        sync_writer.write_share_items_upsert(&upserts).await;
                    });
                }
            }
            FrameAction::Continue
        }
        msg @ (FedServerMsg::AuthorizedCommand { .. } | FedServerMsg::AuthorizedTermCtl { .. }) => {
            // Ordered lane — enqueue from the select loop itself so two
            // back-to-back commands can never race into the queue out of
            // order (keystroke order, attach → input → detach). Awaiting a
            // full queue (64 unprocessed commands) is deliberate
            // backpressure; commands themselves are cheap.
            if cmd_tx.send(msg).await.is_err() {
                tracing::warn!("federation client: command lane closed");
            }
            FrameAction::Continue
        }
        FedServerMsg::Spawn { request_id, spec } => {
            // Spawn a new local agent and report its id back in the ack; it
            // mirrors up to the coordinator via the normal SessionStart frame.
            // The attempt is pre-recorded under the caller's launch token
            // before anything that can outlive this frame, the same receipt
            // the local `/api/spawn` path writes: a `SpawnLookup` that lands
            // while this spawn is still resolving must see "preparing", never
            // "absent", and a frame that arrives after the caller settled the
            // attempt as abandoned must refuse to launch a second session.
            let out = control_tx.clone();
            let launch_state = state.clone();
            tokio::spawn(async move {
                let gate = match hold_launch_gate(&launch_state) {
                    Ok(gate) => gate,
                    Err(error) => {
                        send_request_ack(&out, request_id, Err(error)).await;
                        return;
                    }
                };
                let launch_token = spec.launch_token.clone();
                if let Some(token) = launch_token.as_deref()
                    && let Err(error) = crate::launch_attempt::bind_payload(
                        token,
                        &(&spec.cwd, &spec.command, &spec.env, &spec.permissions),
                        spec.stdin_b64.as_deref(),
                    )
                {
                    send_request_ack(&out, request_id, Err(error)).await;
                    return;
                }
                let attempt = match launch_token.as_deref() {
                    Some(token) => match crate::launch_attempt::begin_for_session(
                        token,
                        spec.adopt_session_id.as_deref(),
                    ) {
                        Ok(attempt) => Some(attempt),
                        Err(error) => {
                            if let Some(ack) = duplicate_spawn_receipt(token).await {
                                send_request_ack(&out, request_id, Ok(ack)).await;
                            } else {
                                send_request_ack(
                                    &out,
                                    request_id,
                                    Err(anyhow::anyhow!(used_launch_token_message(token, &error))),
                                )
                                .await;
                            }
                            return;
                        }
                    },
                    None => None,
                };
                let result = start_local_spawn(&launch_state, *spec, attempt, Some(gate)).await;
                // an unsettled launch is no rejection: answer pending so the coordinator
                // reconciles it by token instead of retrying elsewhere.
                let result = match result {
                    Err(error)
                        if error.is::<crate::commands::spawn::SessionPreparationPending>() =>
                    {
                        Ok(RequestAck {
                            session_id: None,
                            payload: Some(
                                serde_json::json!({ "pending": true, "preparing": true }),
                            ),
                        })
                    }
                    Err(error) if error.is::<launch_executor::Unconfirmed>() => Ok(RequestAck {
                        session_id: None,
                        payload: Some(serde_json::json!({ "pending": true })),
                    }),
                    other => other.map(|session_id| RequestAck {
                        session_id: Some(session_id),
                        payload: None,
                    }),
                };
                let result = result.and_then(|ack| match launch_token.as_deref() {
                    Some(token) => execution_lookup_ack(token, ack),
                    None => Ok(ack),
                });
                send_request_ack(&out, request_id, result).await;
            });
            FrameAction::Continue
        }
        FedServerMsg::SpawnLookup {
            request_id,
            launch_token,
            read_only,
        } => {
            // Answer from this machine's own records and attempt receipts: the
            // token is stamped on the session record at spawn, and the
            // coordinator cannot read it back from the mirror because
            // federated session payloads are redacted on the way up.
            // a read-only lookup (tm show) never settles a missing attempt.
            let out = control_tx.clone();
            tokio::spawn(async move {
                let looked_up = tokio::task::spawn_blocking(move || {
                    if read_only {
                        answer_spawn_lookup_readonly(&launch_token)
                    } else {
                        answer_spawn_lookup(&launch_token)
                    }
                })
                .await
                .map_err(|error| anyhow::anyhow!("launch token lookup join: {error}"))
                .and_then(|answered| answered);
                send_request_ack(&out, request_id, looked_up).await;
            });
            FrameAction::Continue
        }
        FedServerMsg::AuthorizedLifecycle {
            actor,
            session_id,
            request_id,
            action,
        } => {
            let out = control_tx.clone();
            let state = state.clone();
            tokio::spawn(async move {
                if let federation::LifecycleAction::Respawn { body } = action {
                    let result = match require_replacement_actor(&state, &session_id, &actor).await
                    {
                        Ok(()) => execute_local_respawn(&state, session_id, *body, actor).await,
                        Err(error) => Err(error),
                    }
                    .map_err(|error| AckStatus::error(error.status, error.message))
                    .and_then(|result| {
                        Ok(RequestAck {
                            session_id: None,
                            payload: Some(serde_json::to_value(result)?),
                        })
                    });
                    send_request_ack(&out, request_id, result).await;
                    return;
                }
                let authorization = crate::authorization::enforce(
                    &actor,
                    match action {
                        federation::LifecycleAction::Stop
                        | federation::LifecycleAction::StopPreservingChildren
                        | federation::LifecycleAction::StopWithIntent { .. } => {
                            crate::authorization::Action::SessionStop
                        }
                        federation::LifecycleAction::Respawn { .. } => unreachable!(),
                        federation::LifecycleAction::Finish { .. } => {
                            crate::authorization::Action::SessionControl
                        }
                        federation::LifecycleAction::Interrupt
                        | federation::LifecycleAction::Continue { .. } => {
                            crate::authorization::Action::SessionInterrupt
                        }
                    },
                    &crate::authorization::Resource::session(&session_id),
                    crate::session::now_ms(),
                )
                .map_err(|decision| AckStatus::error(StatusCode::FORBIDDEN, decision.reason));
                let authority = stop_successor_authority(state.clone());
                let result = match authorization {
                    Ok(()) => tokio::task::spawn_blocking(move || {
                        apply_local_lifecycle(&session_id, action, &actor, Some(&authority))
                    })
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("join: {e}"))),
                    Err(error) => Err(error),
                };
                let result = result.map_err(|error| {
                    if error.is::<crate::commands::control_verbs::StopRefusal>() {
                        AckStatus::error(StatusCode::CONFLICT, error.to_string())
                    } else {
                        error
                    }
                });
                send_request_ack(&out, request_id, result).await;
            });
            FrameAction::Continue
        }
        FedServerMsg::AuthorizedWorktreeAdopt {
            actor,
            request_id,
            target,
        } => {
            spawn_federated_attachment(
                state,
                control_tx,
                AttachmentOp::Adopt,
                actor,
                request_id,
                target,
            );
            FrameAction::Continue
        }
        FedServerMsg::AuthorizedWorktreeRelease {
            actor,
            request_id,
            target,
        } => {
            spawn_federated_attachment(
                state,
                control_tx,
                AttachmentOp::Release,
                actor,
                request_id,
                target,
            );
            FrameAction::Continue
        }
        FedServerMsg::AuthorizedDataRequest {
            actor,
            session_id,
            request_id,
            kind,
            params,
        } => {
            let mutation = federated_mutation_kind(kind);
            let command_output = federated_command_output(kind, &params);
            let out = if mutation || kind == DataRequestKind::SessionView || command_output {
                control_tx.clone()
            } else {
                bulk_tx.clone()
            };
            let (action, resource) = match kind {
                DataRequestKind::SessionList => (
                    crate::authorization::Action::FleetObserve,
                    crate::authorization::Resource::Network,
                ),
                // The metadata view carries no conversation content, and
                // `/api/sessions/{id}` gates on the same action locally.
                DataRequestKind::SessionView => (
                    crate::authorization::Action::FleetObserve,
                    crate::authorization::Resource::session(&session_id),
                ),
                DataRequestKind::MailSend | DataRequestKind::AttachmentUpload => (
                    crate::authorization::Action::SessionSend,
                    crate::authorization::Resource::session(&session_id),
                ),
                DataRequestKind::SessionSettings
                | DataRequestKind::Reparent
                | DataRequestKind::AgentAdopt => (
                    crate::authorization::Action::SessionControl,
                    crate::authorization::Resource::session(&session_id),
                ),
                DataRequestKind::WorkflowStart => (
                    crate::authorization::Action::SessionControl,
                    crate::authorization::Resource::session(&session_id),
                ),
                DataRequestKind::Search
                | DataRequestKind::Drift
                | DataRequestKind::Usage
                | DataRequestKind::SpawnPreview => (
                    crate::authorization::Action::SessionContentRead,
                    crate::authorization::Resource::Network,
                ),
                DataRequestKind::Accounts => (
                    crate::authorization::Action::AccountRead,
                    crate::authorization::Resource::machine(state.machine_id.as_ref()),
                ),
                // one boolean of wait metadata, no conversation content: the
                // same gate as the session metadata view.
                DataRequestKind::WaitsOpen => (
                    crate::authorization::Action::FleetObserve,
                    crate::authorization::Resource::session(&session_id),
                ),
                DataRequestKind::Context => {
                    let tail_lines = params
                        .get("tail_lines")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(120);
                    let action = if tail_lines == 0 {
                        crate::authorization::Action::SessionSummaryRead
                    } else {
                        crate::authorization::Action::SessionContentRead
                    };
                    (action, crate::authorization::Resource::session(&session_id))
                }
                _ => (
                    crate::authorization::Action::SessionContentRead,
                    crate::authorization::Resource::session(&session_id),
                ),
            };
            if let Err(decision) =
                crate::authorization::enforce(&actor, action, &resource, crate::session::now_ms())
            {
                tokio::spawn(async move {
                    send_data_ack(
                        &out,
                        request_id,
                        Err(anyhow::anyhow!(decision.reason)),
                        None,
                    )
                    .await;
                });
                return FrameAction::Continue;
            }
            // Bound concurrent federated reads for this (session, kind) on the
            // OWNER, where the work actually runs. Without this, one slow
            // session's ~1/s poll storm spawns a task per request that queues on
            // the 8-permit FED_DATA_CONCURRENCY semaphore and can occupy every
            // permit, starving other sessions' reads and spawn/lifecycle/machine
            // work. Shed BEFORE spawning so no unbounded waiter queue forms, and
            // hold the lease until the spawned task actually finishes (real
            // completion, not the coordinator's timeout), so the cap reflects
            // live work. Uploads are distinct writes and must all reach the
            // global data semaphore instead of being shed as duplicate polls.
            let inflight = if kind == DataRequestKind::AttachmentUpload || mutation {
                None
            } else {
                let inflight_key = federated_data_inflight_key(&session_id, kind, &params);
                let Some(inflight) =
                    try_acquire_remote_data_slot(&read_limits.inflight, inflight_key)
                else {
                    let busy_out = out.clone();
                    let busy = Err(anyhow::anyhow!(
                        "owner busy: {kind:?} for {session_id} at in-flight cap; retry"
                    ));
                    tokio::spawn(async move {
                        send_data_ack(&busy_out, request_id, busy, None).await;
                    });
                    return FrameAction::Continue;
                };
                Some(inflight)
            };
            // a view takes its pool permit now or is shed: a queued view would
            // pin its per-session in-flight slot while the caller times out and
            // retries, which is the pile-up the separate pool exists to prevent.
            let view_permit = if kind == DataRequestKind::SessionView {
                match Arc::clone(&read_limits.session_view).try_acquire_owned() {
                    Ok(permit) => Some(permit),
                    Err(_) => {
                        let busy_out = out.clone();
                        let busy = Err(anyhow::anyhow!(
                            "owner busy: {kind:?} for {session_id} at view admission cap; retry"
                        ));
                        tokio::spawn(async move {
                            send_data_ack(&busy_out, request_id, busy, None).await;
                        });
                        return FrameAction::Continue;
                    }
                }
            } else {
                None
            };
            let is_view = view_permit.is_some();
            let sem = if mutation || is_view {
                None
            } else if command_output {
                Some(Arc::clone(&read_limits.command_output))
            } else {
                Some(Arc::clone(&read_limits.bulk))
            };
            let compute_state = state.clone();
            let received_at = Instant::now();
            tokio::spawn(async move {
                // Released when this task completes (compute + ack), whatever the
                // outcome — this is the real per-(session, kind) work bound. A
                // view compute that hits its deadline moves both guards into a
                // reaper instead (see below), so they stay held until the
                // still-running blocking read exits.
                let mut _inflight = inflight;
                let mut _permit = if let Some(sem) = sem {
                    let Ok(permit) = sem.acquire_owned().await else {
                        return;
                    };
                    Some(permit)
                } else {
                    view_permit
                };
                let semaphore_wait_us = received_at.elapsed().as_micros();
                let compute_session_id = session_id.clone();
                let compute_started = Instant::now();
                let mut compute = tokio::task::spawn_blocking(move || {
                    apply_local_data_request(
                        &compute_state,
                        &actor,
                        &compute_session_id,
                        kind,
                        params,
                    )
                });
                let result = if is_view {
                    // borrow the handle so a timeout drops only the borrow:
                    // dropping the handle itself would detach the blocking
                    // thread while the guards below are released, letting
                    // stalled reads pile up past the caps.
                    match tokio::time::timeout(FED_SESSION_VIEW_COMPUTE_DEADLINE, &mut compute)
                        .await
                    {
                        Ok(joined) => joined.unwrap_or_else(|e| Err(anyhow::anyhow!("join: {e}"))),
                        Err(_) => {
                            // the blocking read is still running and cannot be
                            // cancelled out from under a stalled volume, so a
                            // reaper holds the guards until it exits. the caps
                            // then count live work: later views shed promptly
                            // instead of spawning unbounded threads.
                            let live_permit = _permit.take();
                            let live_inflight = _inflight.take();
                            tokio::spawn(async move {
                                let _live_permit = live_permit;
                                let _live_inflight = live_inflight;
                                let _ = compute.await;
                            });
                            Err(anyhow::anyhow!(
                                "owner stalled: {kind:?} for {session_id} exceeded {}s reading session files (stalled volume?); abandoned",
                                FED_SESSION_VIEW_COMPUTE_DEADLINE.as_secs()
                            ))
                        }
                    }
                } else {
                    compute
                        .await
                        .unwrap_or_else(|e| Err(anyhow::anyhow!("join: {e}")))
                };
                let compute_us = compute_started.elapsed().as_micros();
                // the view pool permit bounds compute only. the ack enqueue
                // awaits the control channel, which a stalled link keeps full;
                // holding it across that let four wedged acks shed every later
                // view as "at view admission cap". bulk and metadata permits
                // stay held through the enqueue: they are the global bound on
                // completed responses waiting for the channel.
                if is_view {
                    drop(_permit);
                }
                send_data_ack(
                    &out,
                    request_id,
                    result,
                    Some(DataAckTrace {
                        key: format!("{kind:?}:{session_id}"),
                        semaphore_wait_us,
                        compute_us,
                    }),
                )
                .await;
            });
            FrameAction::Continue
        }
        FedServerMsg::MachineRequest {
            actor,
            request_id,
            action,
        } => {
            let out = control_tx.clone();
            let placement_read = matches!(
                &action,
                federation::MachineAction::Inventory { .. } | federation::MachineAction::Endpoints
            );
            let sem = Arc::clone(if placement_read {
                &read_limits.metadata
            } else {
                &read_limits.bulk
            });
            let request_state = state.clone();
            // the action's wire tag, e.g. `Machine:inventory`
            let key = format!(
                "Machine:{}",
                serde_json::to_value(&action)
                    .ok()
                    .and_then(|value| value.get("type")?.as_str().map(str::to_string))
                    .unwrap_or_default()
            );
            // a timed-out caller leaves its real inventory work running.
            // only one inventory may occupy metadata admission: a duplicate
            // must not take the other slot from session and endpoint reads.
            let inventory = if matches!(&action, federation::MachineAction::Inventory { .. }) {
                let Some(inventory) =
                    try_acquire_remote_data_slot_with_limit(&read_limits.inflight, key.clone(), 1)
                else {
                    tokio::spawn(async move {
                        send_data_ack(
                            &out,
                            request_id,
                            Err(anyhow::anyhow!("owner busy: inventory already in flight")),
                            None,
                        )
                        .await;
                    });
                    return FrameAction::Continue;
                };
                Some(inventory)
            } else {
                None
            };
            let received_at = Instant::now();
            tokio::spawn(async move {
                let _inventory = inventory;
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                let semaphore_wait_us = received_at.elapsed().as_micros();
                let compute_started = Instant::now();
                let result =
                    apply_rebound_machine_action_with_state(&request_state, actor, action).await;
                let compute_us = compute_started.elapsed().as_micros();
                if placement_read && semaphore_wait_us + compute_us >= 1_000_000 {
                    tracing::warn!(
                        request_id,
                        key,
                        semaphore_wait_us,
                        compute_us,
                        "federation placement read delayed"
                    );
                }
                send_data_ack(
                    &out,
                    request_id,
                    result.map(|outcome| outcome.payload),
                    Some(DataAckTrace {
                        key,
                        semaphore_wait_us,
                        compute_us,
                    }),
                )
                .await;
            });
            FrameAction::Continue
        }
        FedServerMsg::ContextDeploy {
            actor,
            request_id,
            bundle,
            reviews,
        } => {
            let out = control_tx.clone();
            let sem = Arc::clone(&read_limits.bulk);
            tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                let result = tokio::task::spawn_blocking(move || {
                    let machine_id = crate::machine::this_machine_id()
                        .context("machine identity is unavailable")?;
                    crate::authorization::enforce(
                        &actor,
                        crate::authorization::Action::PolicyWrite,
                        &crate::authorization::Resource::machine(machine_id),
                        crate::session::now_ms(),
                    )
                    .map_err(|decision| anyhow::anyhow!(decision.reason))?;
                    let mut reviews = reviews;
                    for review in &mut reviews {
                        review.authenticated_as = Some(actor.id.clone());
                    }
                    let applied =
                        crate::global_context::apply_bundle_with_review(&bundle, &reviews)?;
                    let _ = crate::commands::cloud_writer::ensure_running();
                    crate::sync::writer::bump_cloud_lifecycle_generation();
                    Ok(applied)
                })
                .await
                .unwrap_or_else(|error| Err(anyhow::anyhow!("join: {error}")));
                send_context_deploy_ack(&out, request_id, result).await;
            });
            FrameAction::Continue
        }
        FedServerMsg::ContextPropose {
            actor,
            request_id,
            proposal,
        } => {
            let out = control_tx.clone();
            let sem = Arc::clone(&read_limits.bulk);
            let notify_state = state.clone();
            tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                let to_store = proposal.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let machine_id = crate::machine::this_machine_id()
                        .context("machine identity is unavailable")?;
                    crate::authorization::enforce(
                        &actor,
                        crate::authorization::Action::PolicyWrite,
                        &crate::authorization::Resource::machine(machine_id),
                        crate::session::now_ms(),
                    )
                    .map_err(|decision| anyhow::anyhow!(decision.reason))?;
                    crate::global_context::store_proposal(&to_store)
                })
                .await
                .unwrap_or_else(|error| Err(anyhow::anyhow!("join: {error}")));
                if result.is_ok() {
                    let _ = notify_inbox_profile_of_proposal(&notify_state, &proposal).await;
                }
                send_context_propose_ack(&out, request_id, result).await;
            });
            FrameAction::Continue
        }
        FedServerMsg::FleetMembership { signed } => {
            tokio::spawn(async move {
                match tokio::task::spawn_blocking(move || {
                    crate::cloud_fleet::install_participant_snapshot(*signed)
                })
                .await
                {
                    Ok(Ok(snapshot)) => tracing::info!(
                        revision = snapshot.revision,
                        "federation client: installed fleet membership"
                    ),
                    Ok(Err(error)) => {
                        tracing::warn!("federation client: rejected fleet membership: {error:#}")
                    }
                    Err(error) => {
                        tracing::warn!("federation client: fleet membership task failed: {error}")
                    }
                }
            });
            FrameAction::Continue
        }
        FedServerMsg::FleetEndpoints { catalog } => {
            cache_pushed_fleet_catalog(state, *catalog).await;
            FrameAction::Continue
        }
        FedServerMsg::FleetPolicies { summary } => {
            match tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                crate::fleet_policies::write_synced_summary(&summary)?;
                crate::owner_status::sync_live_sessions(true)?;
                Ok(())
            })
            .await
            {
                Ok(Ok(())) => {
                    *state.reference_projection_next_reconcile.lock().await = Instant::now();
                }
                Ok(Err(error)) => {
                    tracing::warn!("federation client: fleet policies sync failed: {error:#}")
                }
                Err(error) => {
                    tracing::warn!("federation client: fleet policies task failed: {error}")
                }
            }
            FrameAction::Continue
        }
        FedServerMsg::DirectPeers { generation, peers } => {
            let snapshot = federation::DirectPeerSnapshot { generation, peers };
            match tokio::task::spawn_blocking(move || snapshot.store()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!("federation client: direct peers store failed: {error:#}")
                }
                Err(error) => {
                    tracing::warn!("federation client: direct peers task failed: {error}")
                }
            }
            FrameAction::Continue
        }
        FedServerMsg::Pong { .. }
        | FedServerMsg::HelloAck { .. }
        | FedServerMsg::ContextDeployAck { .. }
        | FedServerMsg::ContextProposeAck { .. }
        | FedServerMsg::CommandAck { .. }
        | FedServerMsg::DataAck { .. } => FrameAction::Continue,
        FedServerMsg::Kick { reason } => {
            // Close this connection. The client loop retries with bounded
            // backoff; every attempt is authenticated, so a revoked peer stays
            // rejected while a restored peer recovers without a daemon restart.
            tracing::warn!("federation client: kicked — {reason}");
            FrameAction::Kicked
        }
        FedServerMsg::Rotate { new_token } => {
            // The coordinator issued a fresh short-lived bearer. Adopt it
            // by rewriting `network.json`; it is used on the next
            // reconnect (R6 — `plans/remote.md` §8).
            match adopt_rotated_token(&new_token) {
                Ok(()) => tracing::info!("federation client: adopted rotated token"),
                Err(e) => tracing::warn!("federation client: failed to adopt rotated token: {e:#}"),
            }
            FrameAction::Continue
        }
    }
}

/// One coordinator-side ws client attached to a local session's terminal
/// through federation. Owns a synthetic conn id in the process-wide viewport
/// registry, a Subscription map (the same machinery a local `/ws` client
/// uses), and the pump that wraps outgoing ws frames into `TermStream`
/// federation frames.
pub(super) struct FedTermClient {
    pub(super) conn_id: u64,
    pub(super) subs: HashMap<String, Subscription>,
    client_out: tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    bulk_out: tokio::sync::mpsc::Sender<BulkWsEvent>,
    pump: tokio::task::JoinHandle<()>,
}

pub(super) type FedTermClientMap = Arc<tokio::sync::Mutex<HashMap<String, FedTermClient>>>;

/// Tear one federated terminal client down: deregister its viewport (so the
/// PTY renegotiates), stop its forwarding tasks, stop its pump.
pub(super) async fn teardown_fed_term_client(client: FedTermClient) {
    for (session, sub) in client.subs {
        stop_wrapper_terminal_stream(&sub);
        if sub
            .term_viewport_registered
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            detach_term(&sub.term, client.conn_id, &session, &client.client_out).await;
        }
        sub.handle.abort();
    }
    client.pump.abort();
}

/// Execute one coordinator `command` / `term_ctl` on the ordered lane.
/// Keystrokes (`term.input`) and sends mutate a session's input stream, so
/// these run strictly in arrival order — one lane, one at a time. Sharing the
/// lane also means attach → input → detach for one terminal can never
/// reorder.
/// Apply one federated command, but only the first time this `command_id` is
/// seen; later deliveries of the same id replay the original result.
///
/// This is what makes the coordinator's retry safe. A federated command is an
/// injection into a live agent, and the ack travels back over a link that flaps,
/// so "the ack timed out" has never meant "the command did not run". Retrying
/// blind therefore typed the same message into an agent two or three times and
/// still reported failure. Keyed on the logical command, a retry now returns the
/// real outcome of the delivery that already landed.
///
/// An empty `command_id` means a pre-idempotency coordinator: apply it, since
/// at-least-once is what that peer already expects.
pub(super) async fn apply_command_once(
    state: &AppState,
    actor: crate::authorization::Actor,
    session_id: &str,
    command: FedCommand,
    command_id: &str,
) -> AppliedCommandResult {
    let sid = session_id.to_string();
    let apply = |command: FedCommand, sid: String| async move {
        // an id that handed off names the same agent: control arrives at its
        // current run, and authorization is re-checked against that run.
        let resolved = tokio::task::spawn_blocking({
            let id = sid.clone();
            move || crate::succession::current(&id)
        })
        .await
        .map_err(|error| format!("join: {error}"))?
        .map_err(|error| format!("{error:#}"))?;
        let sid = resolved;
        let action = match &command {
            FedCommand::Send {
                control_kind: FedSendKind::Send,
                priority,
                ..
            } => priority.required_action(),
            FedCommand::Withdraw { .. } => crate::authorization::Action::SessionSend,
            _ => crate::authorization::Action::SessionControl,
        };
        crate::authorization::enforce(
            &actor,
            action,
            &crate::authorization::Resource::session(&sid),
            crate::session::now_ms(),
        )
        .map_err(|error| error.reason.to_string())?;
        match command {
            FedCommand::Send {
                text,
                enter,
                source_session,
                client_message_id,
                control_kind: FedSendKind::Send,
                priority,
                bypass_attached_human,
                wake_cold,
                hold,
            } => {
                let delivery = safe_send(
                    state,
                    SafeSendRequest {
                        id: &sid,
                        text: &text,
                        enter,
                        source_session,
                        client_message_id,
                        bypass_attached_human,
                        priority,
                        wake_cold,
                        hold,
                        actor: actor.clone(),
                    },
                )
                .await
                .map_err(|error| error.message)?;
                let payload = serde_json::to_value(delivery)
                    .map_err(|error| format!("serialize send delivery: {error}"))?;
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(payload),
                })
            }
            FedCommand::Slug { name } => {
                let record = rename_local_session(state, &sid, &name)
                    .await
                    .map_err(|error| error.message)?;
                let payload = serde_json::to_value(record)
                    .map_err(|error| format!("serialize renamed session: {error}"))?;
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(payload),
                })
            }
            FedCommand::CompactAt { tokens } => {
                let status = tokio::task::spawn_blocking(move || {
                    crate::commands::compact_at::apply(&sid, tokens)
                })
                .await
                .map_err(|error| format!("join: {error}"))?
                .map_err(|error| format!("{error:#}"))?;
                let payload = serde_json::to_value(status)
                    .map_err(|error| format!("serialize compact-at response: {error}"))?;
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(payload),
                })
            }
            FedCommand::Throttle {
                interval_ms,
                off,
                flush,
            } => {
                let status = apply_throttle_local(
                    state,
                    &sid,
                    ThrottleBody {
                        interval_ms,
                        off,
                        flush,
                    },
                    false,
                )
                .await
                .map_err(|error| error.message)?;
                let payload = serde_json::to_value(status)
                    .map_err(|error| format!("serialize throttle response: {error}"))?;
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(payload),
                })
            }
            FedCommand::Pause { op } => {
                let result = apply_pause_local(state, &sid, op, &actor)
                    .await
                    .map_err(|error| error.message)?;
                let payload = serde_json::to_value(result)
                    .map_err(|error| format!("serialize pause response: {error}"))?;
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(payload),
                })
            }
            FedCommand::Withdraw { client_message_id } => {
                let withdrawn = withdraw_local(&sid, client_message_id)
                    .await
                    .map_err(|error| error.message)?;
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(serde_json::json!({ "withdrawn": withdrawn })),
                })
            }
            FedCommand::Detach => {
                let record = detach_local_session(state, &sid, &actor)
                    .await
                    .map_err(|error| error.message)?;
                let payload = serde_json::to_value(record)
                    .map_err(|error| format!("serialize detached session: {error}"))?;
                Ok(RequestAck {
                    session_id: None,
                    payload: Some(payload),
                })
            }
            command => tokio::task::spawn_blocking(move || apply_local_command(&sid, command))
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("join: {e}")))
                .map(|()| RequestAck::default())
                .map_err(|e| format!("{e:#}")),
        }
    };

    if command_id.is_empty() {
        return apply(command, sid).await;
    }

    let (slot, is_first) = state.applied_commands.lock().await.slot(command_id);
    if !is_first {
        // Either the original already finished (replay its result) or it is
        // still injecting on another connection (wait for it) — never a second
        // injection. `get_or_init` is skipped for a settled slot, so the
        // closure below only runs for a slot that was claimed and then dropped.
        if let Some(done) = slot.get() {
            tracing::info!(
                command_id,
                session_id,
                "federation: replaying ack for already-applied command"
            );
            return done.clone();
        }
    }
    slot.get_or_init(|| apply(command, sid)).await.clone()
}

pub(super) async fn handle_fed_command_frame(
    state: &AppState,
    machine_id: &str,
    out_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    stream_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    term_clients: &FedTermClientMap,
    msg: FedServerMsg,
) {
    match msg {
        FedServerMsg::AuthorizedCommand {
            actor,
            session_id,
            request_id,
            command,
            command_id,
        } => {
            let result = apply_command_once(state, actor, &session_id, command, &command_id).await;
            send_request_ack(out_tx, request_id, result.map_err(|e| anyhow::anyhow!(e))).await;
        }
        FedServerMsg::AuthorizedTermCtl {
            actor,
            client_id,
            session_id,
            term_op,
        } => {
            let resource = crate::authorization::Resource::session(&session_id);
            let now_ms = crate::session::now_ms();
            let needs_content = matches!(
                &term_op,
                federation::FedTermOp::Attach { .. }
                    | federation::FedTermOp::Viewport { .. }
                    | federation::FedTermOp::History { .. }
            );
            let needs_control = !matches!(&term_op, federation::FedTermOp::History { .. });
            if (needs_content
                && crate::authorization::enforce(
                    &actor,
                    crate::authorization::Action::SessionContentRead,
                    &resource,
                    now_ms,
                )
                .is_err())
                || (needs_control
                    && crate::authorization::enforce(
                        &actor,
                        crate::authorization::Action::SessionControl,
                        &resource,
                        now_ms,
                    )
                    .is_err())
            {
                return;
            }
            handle_fed_term_ctl(
                state,
                machine_id,
                &actor,
                stream_tx,
                term_clients,
                client_id,
                session_id,
                term_op,
            )
            .await;
        }
        _ => {}
    }
}

/// Drive one federated terminal op against this participant's own terminal
/// engine, impersonating a local ws client (`FedTermClient`). Frames the
/// engine emits for this client are pumped back to the coordinator as
/// `TermStream`, already redacted + machine-stamped.
#[allow(clippy::too_many_arguments)]
async fn handle_fed_term_ctl(
    state: &AppState,
    machine_id: &str,
    actor: &crate::authorization::Actor,
    stream_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    term_clients: &FedTermClientMap,
    client_id: String,
    session_id: String,
    op: federation::FedTermOp,
) {
    use federation::FedTermOp as Op;
    let mut map = term_clients.lock().await;
    // Attach/Viewport create the client on first use; the rest act on an
    // existing one (a stale op after detach is a silent no-op).
    if matches!(op, Op::Attach { .. } | Op::Viewport { .. }) && !map.contains_key(&client_id) {
        let conn_id = next_conn_id();
        let (client_out, client_rx) = tokio::sync::mpsc::channel::<Arc<WsEvent>>(256);
        let (bulk_out, bulk_rx) = tokio::sync::mpsc::channel::<BulkWsEvent>(8);
        let fed_out = stream_tx.clone();
        let pump_client_id = client_id.clone();
        let pump_session_id = session_id.clone();
        let pump_machine_id = machine_id.to_string();
        let pump = tokio::spawn(async move {
            let mut lanes = TerminalLaneMux::new(client_rx, bulk_rx);
            while let Some(ev) = lanes.next_event().await {
                let mut value = match serde_json::to_value(&*ev) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                crate::redaction::redact_json_value(&mut value);
                if let Some(obj) = value.as_object_mut() {
                    obj.entry("machine_id")
                        .or_insert_with(|| Json::String(pump_machine_id.clone()));
                }
                let frame = FedClientMsg::TermStream {
                    client_id: pump_client_id.clone(),
                    session_id: pump_session_id.clone(),
                    frame: value,
                };
                let Ok(text) = serde_json::to_string(&frame) else {
                    continue;
                };
                if fed_out.send(TungMessage::Text(text.into())).await.is_err() {
                    break;
                }
            }
        });
        map.insert(
            client_id.clone(),
            FedTermClient {
                conn_id,
                subs: HashMap::new(),
                client_out,
                bulk_out,
                pump,
            },
        );
    }
    match op {
        Op::Attach {
            cols,
            rows,
            history,
            focus,
        } => {
            let Some(client) = map.get_mut(&client_id) else {
                return;
            };
            let conn_id = client.conn_id;
            let client_out = client.client_out.clone();
            let bulk_out = client.bulk_out.clone();
            term_attach_client(
                state,
                actor,
                &session_id,
                conn_id,
                TermAttachRequest {
                    viewport: Viewport { cols, rows },
                    history,
                    focus,
                },
                TermAttachQueues {
                    out: &client_out,
                    bulk: &bulk_out,
                },
                &mut client.subs,
            )
            .await;
        }
        Op::Viewport { cols, rows, focus } => {
            let Some(client) = map.get_mut(&client_id) else {
                return;
            };
            let conn_id = client.conn_id;
            let client_out = client.client_out.clone();
            term_viewport_client(
                state,
                actor,
                &session_id,
                conn_id,
                Viewport { cols, rows },
                focus,
                &client_out,
                &mut client.subs,
            )
            .await;
        }
        Op::History {
            until_offset,
            max_bytes,
        } => {
            if let Some(client) = map.get(&client_id) {
                term_history_client(
                    &session_id,
                    until_offset,
                    max_bytes,
                    &client.client_out,
                    &client.subs,
                )
                .await;
            }
        }
        Op::Resize { cols, rows } => {
            if let Some(client) = map.get(&client_id) {
                term_resize_client(
                    &session_id,
                    client.conn_id,
                    Viewport { cols, rows },
                    &client.client_out,
                    &client.subs,
                )
                .await;
            }
        }
        Op::Focus => {
            if let Some(client) = map.get(&client_id) {
                term_focus_client(&session_id, client.conn_id, &client.subs).await;
            }
        }
        Op::Input {
            stream_id,
            input_seq,
            bytes_b64,
        } => {
            if let Some(client) = map.get(&client_id) {
                term_input_client(
                    state,
                    &session_id,
                    client.conn_id,
                    TermInputRequest {
                        stream_id,
                        input_seq,
                        bytes_b64,
                    },
                    &client.client_out,
                    &client.subs,
                )
                .await;
            }
        }
        Op::Detach => {
            if let Some(client) = map.remove(&client_id) {
                teardown_fed_term_client(client).await;
            }
        }
    }
}

/// Persist a coordinator-rotated bearer into `network.json`. The new token
/// takes effect on the next federation reconnect — the current connection
/// keeps running on the old token until it cycles. Locked: short-lived CLIs
/// cache LAN URLs in the same file, and an unlocked read-modify-write would
/// drop whichever field it did not load.
fn adopt_rotated_token(new_token: &str) -> Result<()> {
    Network::update_locked(|network| {
        network.machine_token = new_token.to_string().into();
    })
    .context("persist rotated network.json")
}

/// The HTTP status a failed federated request carries to the coordinator, so
/// a refusal that started nothing stays distinct from an outcome that may have.
#[derive(Debug)]
pub(super) struct AckStatus {
    pub(super) status: u16,
    pub(super) message: String,
}

impl AckStatus {
    pub(super) fn error(status: StatusCode, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            status: status.as_u16(),
            message: message.into(),
        })
    }
}

impl std::fmt::Display for AckStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AckStatus {}

/// Send a `CommandAck` for a coordinator request back through the
/// participant's writer channel.
pub(super) async fn send_request_ack(
    out_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    request_id: String,
    result: Result<RequestAck>,
) {
    let ack = match result {
        Ok(result) => FedServerMsg::CommandAck {
            request_id,
            ok: true,
            error: None,
            error_status: None,
            session_id: result.session_id,
            payload: result.payload,
        },
        Err(e) => FedServerMsg::CommandAck {
            request_id,
            ok: false,
            error: Some(crate::redaction::redact(&format!("{e:#}"))),
            error_status: e
                .chain()
                .find_map(|cause| cause.downcast_ref::<AckStatus>())
                .map(|cause| cause.status),
            session_id: None,
            payload: None,
        },
    };
    if let Ok(text) = serde_json::to_string(&ack) {
        let _ = out_tx.send(TungMessage::Text(text.into())).await;
    }
}

static SERVED_DATA_TALLY: std::sync::LazyLock<std::sync::Mutex<federation::RxTally>> =
    std::sync::LazyLock::new(Default::default);

struct DataAckTrace {
    /// `Kind:session` for a data request, `Machine:<action>` for a machine one.
    key: String,
    semaphore_wait_us: u128,
    compute_us: u128,
}

async fn send_data_ack(
    out_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    request_id: String,
    result: Result<Json>,
    trace: Option<DataAckTrace>,
) {
    let trace_request_id = request_id.clone();
    let prepare_started = Instant::now();
    let ack = match result {
        Ok(mut payload) => {
            crate::redaction::redact_json_value(&mut payload);
            FedServerMsg::DataAck {
                request_id,
                ok: true,
                error: None,
                error_code: None,
                payload: Some(payload),
            }
        }
        Err(e) => FedServerMsg::DataAck {
            request_id,
            ok: false,
            error: Some(crate::redaction::redact(&format!("{e:#}"))),
            // Only this daemon holds the session's records, so only it can
            // distinguish "I have no such session" from "I could not read it".
            // Say which, so the coordinator does not have to read the prose.
            error_code: e
                .chain()
                .any(|cause| cause.is::<session::SessionNotFound>())
                .then_some(federation::DataErrorCode::SessionNotFound),
            payload: None,
        },
    };
    let prepare_us = prepare_started.elapsed().as_micros();
    let serialize_started = Instant::now();
    if let Ok(text) = serde_json::to_string(&ack) {
        let serialize_us = serialize_started.elapsed().as_micros();
        let frame_bytes = text.len();
        let enqueue_started = Instant::now();
        let enqueued = out_tx.send(TungMessage::Text(text.into())).await.is_ok();
        if let Some(trace) = trace {
            // which reads cost the link: data replies are most of what a peer
            // sends, and only the owner knows each one's kind and session.
            let served = SERVED_DATA_TALLY
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .note_sized(&trace.key, frame_bytes as u64, crate::session::now_ms());
            if let Some(summary) = served {
                tracing::info!("federation: served {summary}");
            }
            tracing::debug!(
                request_id = trace_request_id,
                key = trace.key,
                semaphore_wait_us = trace.semaphore_wait_us,
                compute_us = trace.compute_us,
                prepare_us,
                serialize_us,
                frame_bytes,
                enqueue_us = enqueue_started.elapsed().as_micros(),
                enqueued,
                "federation data trace: owner ack queued"
            );
        }
    }
}

async fn send_context_deploy_ack(
    out_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    request_id: String,
    result: Result<crate::global_context::AppliedState>,
) {
    let ack = match result {
        Ok(applied) => FedServerMsg::ContextDeployAck {
            request_id,
            ok: true,
            error: None,
            applied: Some(applied),
        },
        Err(error) => FedServerMsg::ContextDeployAck {
            request_id,
            ok: false,
            error: Some(crate::redaction::redact(&format!("{error:#}"))),
            applied: None,
        },
    };
    if let Ok(text) = serde_json::to_string(&ack) {
        let _ = out_tx.send(TungMessage::Text(text.into())).await;
    }
}

async fn send_context_propose_ack(
    out_tx: &tokio::sync::mpsc::Sender<TungMessage>,
    request_id: String,
    result: Result<String>,
) {
    let ack = match result {
        Ok(proposal_id) => FedServerMsg::ContextProposeAck {
            request_id,
            ok: true,
            error: None,
            proposal_id: Some(proposal_id),
        },
        Err(error) => FedServerMsg::ContextProposeAck {
            request_id,
            ok: false,
            error: Some(crate::redaction::redact(&format!("{error:#}"))),
            proposal_id: None,
        },
    };
    if let Ok(text) = serde_json::to_string(&ack) {
        let _ = out_tx.send(TungMessage::Text(text.into())).await;
    }
}

/// Spawn a new local agent for a coordinator `Spawn` request, returning the
/// new session id. The session announces itself via `SessionStart` so it
/// mirrors up to the coordinator like any locally-started one.
/// the independent executor owns preparation and delivery across daemon
/// restarts. a peer's acknowledgement waits for the actual launch outcome.
pub(super) async fn start_local_spawn(
    state: &AppState,
    spec: federation::SpawnSpec,
    attempt: Option<crate::launch_attempt::PendingAttempt>,
    gate: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
) -> Result<String> {
    let early_receipt = spec.early_receipt;
    let gate = match gate {
        Some(gate) => gate,
        None => hold_launch_gate(state)?,
    };
    if let Some(pending) = &attempt {
        pending.attribute(
            &spec.actor,
            "federated_spawn",
            spec.adopt_session_id.as_deref(),
        )?;
    }
    launch_executor::execute(
        launch_executor::Request::Peer(Box::new(spec)),
        attempt,
        gate,
        None,
        if early_receipt {
            launch_executor::LaunchWait::Accepted
        } else {
            launch_executor::LaunchWait::Complete
        },
    )
    .await
}

// both cloud-local and peer launches materialize the carried task after cwd
// mapping, before either resolver can look it up in the target lane.
pub(super) fn materialize_spawn_task(
    request: &crate::commands::spawn::SpawnRequest,
    task_record: Option<&str>,
) -> Result<()> {
    if let (Some(task_id), Some(record_str), Some(cwd)) =
        (request.task.as_deref(), task_record, request.cwd.as_deref())
    {
        crate::commands::spawn::ensure_spawn_task_visible(cwd, task_id, record_str)?;
    }
    Ok(())
}

pub(super) fn resolve_local_spawn(
    spec: federation::SpawnSpec,
) -> Result<crate::commands::spawn::SpawnRequest> {
    let source_blocked_models = spec.source_blocked_models.clone();
    let source_tier_rules = spec.source_tier_rules.clone();
    let source_tier_sizes = spec.source_tier_sizes.clone();
    let source_tier_caller_size = spec.source_tier_caller_size;
    let actor = spec.actor.clone();
    let mut request = spawn_request_from_spec(&spec);
    request.env.remove(crate::agent_holder::SUCCEEDS_ENV);
    if let Some(fence) = spec.env.get(crate::task_slots::SERIES_FENCE_ENV) {
        serde_json::from_str::<crate::task_slots::SeriesFence>(fence)?
            .validate_source(&actor, spec.parent_id.as_deref())?;
        if let Some(slug) = spec.slug.as_deref()
            && let Some(stopped) =
                session::person_stop_holding(&crate::events::ActionActor::from(&actor), slug)
        {
            anyhow::bail!("session {} was stopped by a person", stopped.id);
        }
    }
    let continues_admitted_session = request.continues_admitted_session();
    // Map the caller cwd onto this machine's checkout and validate it with the
    // same helper the read-only preview uses, so a preview and a real launch
    // can never validate different paths.
    let resumed = resolve_launch_cwd_on_target(
        &mut request,
        spec.cwd.clone(),
        spec.source_home.as_deref(),
        spec.project.as_ref(),
        spec.cwd_implicit,
        &actor,
    )?;
    materialize_spawn_task(&request, spec.task_record.as_deref())?;
    let request = resolve_spawn_for_daemon(
        &request,
        &actor,
        crate::machine::this_machine_id().as_deref(),
    )?;
    finish_resume_spawn_preparation(resumed, &request)?;
    let model_env = crate::commands::spawn::spawn_model_environment(&request.env);
    if !actor.launch_kind().is_human() {
        crate::launch_plan::enforce_blocked_models(
            &source_blocked_models,
            &request.command,
            &model_env,
            false,
        )?;
        crate::launch_plan::enforce_tier_rules_for_resolved(
            &source_tier_rules,
            crate::tier_admission::TierCaller {
                sizes: &source_tier_sizes,
                caller_size: source_tier_caller_size,
            },
            &request.command,
            &request.env,
            actor.has_operator_tier_authority() || continues_admitted_session,
            request.tier_authority.as_deref(),
            request.tier_via_named_agent,
        )?;
    }
    crate::commands::spawn_files::materialize_for_spawn(&spec.carried_files, &request)?;
    Ok(request)
}

pub(super) fn resolve_launch_cwd_on_target(
    request: &mut crate::commands::spawn::SpawnRequest,
    cwd: Option<String>,
    source_home: Option<&str>,
    project: Option<&crate::projects::ProjectIdentity>,
    cwd_implicit: bool,
    actor: &crate::authorization::Actor,
) -> Result<Option<(session::SessionRecord, Option<String>)>> {
    if let Some(id) = request.adopt_session_id.as_deref() {
        let mut record = session::load_record_readonly(id)?;
        if record.harness_session_id.is_none() {
            session::enrich_derived_from_events(&mut record);
        }
        let decision = crate::hooks::resume::ResumeDecision::evaluate(&record, actor)?;
        let explicit = cwd
            .as_deref()
            .filter(|cwd| *cwd != record.cwd)
            .map(|path| {
                resolve_spawn_cwd_on_target(
                    Some(path.to_owned()),
                    source_home,
                    project,
                    cwd_implicit,
                    request.exec_explicit_cwd,
                )
            })
            .transpose()?;
        let recovered = decision.workspace(&record, explicit.as_deref())?;
        if request.prompt_override.is_none()
            && let Some(native) = record.harness_session_id.as_deref()
            && let Some(argv) = crate::commands::resume::harness_resume_argv(record.harness, native)
            && argv
                .iter()
                .skip(1)
                .map(|arg| arg.to_string_lossy())
                .eq(if record.harness == crate::harness::Harness::Codex {
                    request
                        .command
                        .strip_suffix(&["--cd".to_string(), record.cwd.clone()])
                        .unwrap_or(&request.command)
                } else {
                    &request.command
                }
                .iter()
                .map(String::as_str))
            && !record.awaiting_answer
            && !crate::pause::is_paused(&record)?
        {
            request.prompt_override = crate::commands::resume::interrupted_work_prompt(&record);
        }
        request.cwd = Some(recovered.cwd);
        return Ok(Some((record, recovered.note)));
    }
    request.cwd = Some(resolve_spawn_cwd_on_target(
        cwd,
        source_home,
        project,
        cwd_implicit,
        request.exec_explicit_cwd,
    )?);
    Ok(None)
}

pub(super) fn finish_resume_spawn_preparation(
    resumed: Option<(session::SessionRecord, Option<String>)>,
    request: &crate::commands::spawn::SpawnRequest,
) -> Result<()> {
    if let Some((record, note)) = resumed {
        let cwd = request
            .cwd
            .as_deref()
            .context("resolved resume has no cwd")?;
        if record.harness_session_id.is_some() {
            crate::session_move::carry_native_thread_to(&record, &request.env, cwd)?;
        }
        crate::commands::resume::stage_resume_note(&record, note.as_deref())?;
    }
    Ok(())
}

/// Map a caller cwd onto this machine's own checkout of the same project and
/// validate it with the same helper the real launch uses. Read-only: no task
/// materialization, worktree, or round-robin state. Shared by
/// `resolve_local_spawn` and the federated preview so a preview and a real
/// launch can never validate different paths.
pub(super) fn resolve_spawn_cwd_on_target(
    cwd: Option<String>,
    source_home: Option<&str>,
    project: Option<&crate::projects::ProjectIdentity>,
    cwd_implicit: bool,
    exec_explicit_cwd: bool,
) -> Result<PathBuf> {
    // An explicit exec cwd names a path on this machine: validate it
    // literally, with no home-relative and no project mapping. A missing
    // directory is refused even when a project identity rode along (an
    // older sender still derives one).
    if exec_explicit_cwd {
        let literal = cwd;
        return crate::commands::spawn::validate_spawn_cwd(
            literal.as_deref().map(std::path::Path::new),
        );
    }
    let own_home = std::env::var("HOME").ok();
    let mapped = cwd.map(|cwd| spawn_cwd_on_this_machine(&cwd, source_home, own_home.as_deref()));
    // An implicit caller cwd outside a project carries no identity to map
    // by: when its home-relative path is missing here, run in this
    // machine's home instead of refusing the launch. An explicit --cwd (or
    // an older caller) keeps exact semantics and fails loudly below, and a
    // caller-given project identity that resolves to no checkout here is
    // still refused in map_spawn_cwd_onto_local_checkout. an implicit exec
    // (cwd_implicit, no --cwd) is the caller that can rerun without a
    // checkout; tm run leaves the flag false and keeps the bare refusal.
    let mapped = match mapped {
        Some(path) if cwd_implicit && project.is_none() && !path.is_dir() => {
            match own_home.filter(|home| std::path::Path::new(home).is_dir()) {
                Some(home) => Some(std::path::PathBuf::from(home)),
                None => Some(path),
            }
        }
        mapped => mapped,
    };
    let mapped = map_spawn_cwd_onto_local_checkout(mapped, project).map_err(|error| {
        if cwd_implicit {
            error.context("To run a command on this machine without a checkout, pass a directory here that is outside the project, for example `--cwd /`")
        } else {
            error
        }
    })?;
    crate::commands::spawn::validate_spawn_cwd(mapped.as_deref())
}

/// A requester's `/Users/alex/project` is this machine's `/Users/macbookpro/project`:
/// home-relative project paths map across machines whose user homes differ.
/// Anything outside the requester's home is already a target path.
fn spawn_cwd_on_this_machine(
    cwd: &str,
    source_home: Option<&str>,
    own_home: Option<&str>,
) -> std::path::PathBuf {
    let cwd = std::path::Path::new(cwd);
    match (source_home, own_home) {
        (_, Some(own)) if cwd == std::path::Path::new("~") => std::path::PathBuf::from(own),
        (Some(source), Some(own)) => match cwd.strip_prefix(source) {
            Ok(rest) => std::path::Path::new(own).join(rest),
            Err(_) => cwd.to_path_buf(),
        },
        _ => cwd.to_path_buf(),
    }
}

#[cfg(test)]
mod spawn_cwd_mapping_tests {
    use super::{
        preview_spawn_spec, reject_forbidden_preview_fields, validate_preview_options_for_spec,
    };

    #[test]
    fn a_home_launch_resolves_on_the_target() {
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let cwd =
            super::resolve_spawn_cwd_on_target(Some("~".into()), None, None, false, false).unwrap();
        assert_eq!(cwd, home.as_path());
    }

    #[test]
    fn preview_validation_allows_only_authorized_launch_selectors() {
        // A plan that carries a secret or write-intent field is refused, not
        // silently stripped, so a malformed caller is told exactly what is wrong.
        {
            let request = crate::commands::spawn::SpawnPreviewRequest {
                who: Vec::new(),
                execution_target: None,
                selection: Default::default(),
                source_cwd: std::env::current_dir()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                task: None,
                compact_at: None,
                tier_authority: None,
                cwd: Some("/tmp/tm-peer-cwd".to_string()),
                source_home: None,
                project: None,
                cwd_implicit: false,
                exec_explicit_cwd: false,
                parent_id: None,
                agent: None,
                runner: Some("shell".to_string()),
                group: None,
                permissions: None,
                options: Default::default(),
                effort_level: None,
                account: None,
                account_strategy: None,
                account_pool: Vec::new(),
                inline_mode: None,
                inline_capture_provider_raw: None,
                in_place: false,
                automated_launch: false,
                carried_paths: Vec::new(),
            };
            let actor = crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::LocalCli,
                "local-cli",
                crate::session::now_ms(),
            );
            let clean = request.into_spec(actor);
            assert!(reject_forbidden_preview_fields(&clean).is_ok());

            let mut with_command = clean.clone();
            with_command.command = vec!["echo".to_string(), "secret".to_string()];
            assert!(reject_forbidden_preview_fields(&with_command).is_err());

            let mut with_env = clean.clone();
            with_env
                .env
                .insert("ANTHROPIC_API_KEY".to_string(), "sk-secret".to_string());
            assert!(reject_forbidden_preview_fields(&with_env).is_err());

            let mut with_task = clean.clone();
            with_task.task = Some("t-1".to_string());
            assert!(reject_forbidden_preview_fields(&with_task).is_ok());
            with_task.task = Some("../task".to_string());
            assert!(reject_forbidden_preview_fields(&with_task).is_err());
            with_task.task = Some("t-1".to_string());
            with_task.task_record = Some("private task contents".into());
            assert!(reject_forbidden_preview_fields(&with_task).is_err());

            let mut with_files = clean.clone();
            with_files
                .carried_files
                .push(crate::commands::spawn_files::CarriedFile {
                    relative_path: "brief.md".into(),
                    content_base64: "YnJpZWY=".into(),
                });
            assert!(reject_forbidden_preview_fields(&with_files).is_err());

            let mut with_worktree = clean.clone();
            with_worktree.worktree = Some("review".to_string());
            assert!(reject_forbidden_preview_fields(&with_worktree).is_err());
        }

        // The shared option validator runs at the daemon boundary too: a
        // hand-built plan carrying a free-form string option is refused before any
        // dispatch, while declared enum/boolean selectors are admitted.
        {
            use crate::config_engine::OptionValue;
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::create_dir_all(home.path().join("config/runners")).unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            // codex encodes model/effort; model is a free-form string option, the
            // exact shape that must never enter the preview request.
            std::fs::write(
            home.path().join("config/runners/free-codex.yaml"),
            "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: string\n    label: Model\n  effort:\n    type: enum\n    label: Effort\n    values:\n      - value: high\n        label: High\npresentation:\n  label: Codex\n",
        )
        .unwrap();
            let repo = tempfile::tempdir().unwrap();

            let admitted = preview_spec(
                repo.path(),
                Some("free-codex"),
                None,
                None,
                Some("global:worker"),
                std::collections::BTreeMap::from([(
                    "effort".to_string(),
                    OptionValue::String("high".to_string()),
                )]),
            );
            validate_preview_options_for_spec(&admitted)
                .expect("a declared enum selector must pass the boundary");

            let free_string = preview_spec(
                repo.path(),
                Some("free-codex"),
                None,
                None,
                Some("global:worker"),
                std::collections::BTreeMap::from([(
                    "model".to_string(),
                    OptionValue::String("sk-live-secret".to_string()),
                )]),
            );
            let error = validate_preview_options_for_spec(&free_string)
                .expect_err("an arbitrary string option must be refused before dispatch");
            assert!(
                error.message.contains("free-form string"),
                "{}",
                error.message
            );
        }

        // A read-only preview must refuse a configured `!command` environment
        // indirection before it runs (no write), while the real resolution may run
        // it. A marker file is the witness: absent after preview, present after the
        // real control.
        {
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::create_dir_all(home.path().join("config/runners")).unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            let marker = home.path().join("preview-indirection-marker");
            std::fs::write(
            home.path().join("config/runners/free-codex.yaml"),
            format!(
                "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\nenvironment:\n  PREVIEW_PROBE: \"!touch {}\"\npresentation:\n  label: Codex\n",
                marker.display()
            ),
        )
        .unwrap();
            let repo = tempfile::tempdir().unwrap();
            let spec = preview_spec(
                repo.path(),
                Some("free-codex"),
                None,
                None,
                Some("global:worker"),
                Default::default(),
            );

            crate::test_loopback::serve_idle_fleet();
            let outcome = preview_spawn_spec(&spec, true);
            assert!(
                outcome.refusal.is_none(),
                "a configured ! indirection previews with a placeholder: {outcome:?}"
            );
            assert!(
                !marker.exists(),
                "a read-only preview must not execute a configured ! command"
            );

            // Real-resolution control: the same configured command is allowed.
            let mut real = super::spawn_request_from_spec(&spec);
            real.cwd = Some(repo.path().to_path_buf());
            real.dry_run = false;
            let _ = crate::commands::spawn::resolved_spawn_request_for_actor_with_commit(
                &real,
                false,
                &preview_test_actor(),
                None,
            );
            assert!(
                marker.exists(),
                "the real resolution runs the configured command"
            );
        }

        {
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::create_dir_all(home.path().join("config/runners")).unwrap();
            std::fs::create_dir_all(home.path().join("accounts")).unwrap();
            let codex_home = home.path().join("codex-work");
            std::fs::create_dir_all(&codex_home).unwrap();
            std::fs::write(
            home.path().join("config/engine.yaml"),
            format!(
                "schema: 1\naccounts:\n  providers:\n    codex:\n      accounts:\n        work:\n          home: {}\n",
                codex_home.display()
            ),
        )
        .unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            std::fs::write(
            home.path().join("config/runners/free-codex.yaml"),
            "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\naccount_provider: codex\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n    - value: gpt-6.1-sol\n      label: Sol\n  effort:\n    type: enum\n    label: Effort\n    values:\n    - value: medium\n      label: Medium\ndefaults:\n  model: gpt-6.1-sol\n  effort: medium\npresentation:\n  label: Codex\n",
        )
        .unwrap();
            std::fs::write(
            home.path().join("accounts/state.json"),
            r#"{"statuses":{"codex:work":{"provider":"codex","account":"work","status":"signed_out","last_success_ms":1,"source":"claude_auth_status"}}}"#,
        )
        .unwrap();
            let repo = tempfile::tempdir().unwrap();
            let mut spec = preview_spec(
                repo.path(),
                Some("free-codex"),
                None,
                Some("work"),
                Some("global:worker"),
                Default::default(),
            );

            // Bare operator launch: a signed-out explicit account is the interactive
            // login path, so the preview admits it.
            crate::test_loopback::serve_idle_fleet();
            let bare = preview_spawn_spec(&spec, false);
            assert!(
                bare.refusal.is_none(),
                "a bare launch may reach the provider login: {:?}",
                bare.refusal
            );
            assert_eq!(bare.runner.as_deref(), Some("free-codex"));
            // the preview reports the model and effort the peer would launch
            assert_eq!(bare.model.as_deref(), Some("gpt-6.1-sol"));
            assert_eq!(bare.effort.as_deref(), Some("medium"));

            let prompted = preview_spawn_spec(&spec, true);
            assert!(
                prompted.refusal.is_none(),
                "a person may launch with a prompt: {:?}",
                prompted.refusal
            );
            spec.actor.kind = crate::authorization::ActorKind::AgentSession;
            spec.actor.id = "session:fixture-agent".into();
            let automated = preview_spawn_spec(&spec, true);
            assert!(
                automated
                    .refusal
                    .as_deref()
                    .is_some_and(|reason| reason.contains("signed in")
                        || reason.contains("refusing explicit")),
                "an agent launch must refuse a signed-out explicit account: {:?}",
                automated.refusal
            );
        }

        {
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::create_dir_all(home.path().join("config/runners")).unwrap();
            std::fs::write(
            home.path().join("config/engine.yaml"),
            "schema: 1\ngroup_permissions:\n  md-private: global:worker\nrunner_groups:\n  md-private: [agy-runner]\n",
        )
        .unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            std::fs::write(
            home.path().join("config/runners/agy-runner.yaml"),
            "schema: 1\nadapter: agy\ncommand: [agy]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Agy\n",
        )
        .unwrap();
            // AGY_HOME is the provider's local login probe input: onboarding done,
            // but no oauth token -> "not signed in". No provider request is made.
            // `TempStateHome` already holds the process env lock, so mutate directly
            // and restore on drop (EnvGuard would try to re-lock and deadlock).
            let agy_home = tempfile::tempdir().unwrap();
            let prior_agy = std::env::var_os("AGY_HOME");
            unsafe {
                std::env::set_var("AGY_HOME", agy_home.path());
            }
            struct AgyHomeRestore(Option<std::ffi::OsString>);
            impl Drop for AgyHomeRestore {
                fn drop(&mut self) {
                    unsafe {
                        match &self.0 {
                            Some(value) => std::env::set_var("AGY_HOME", value),
                            None => std::env::remove_var("AGY_HOME"),
                        }
                    }
                }
            }
            let _agy = AgyHomeRestore(prior_agy);
            std::fs::create_dir_all(agy_home.path().join("cache")).unwrap();
            std::fs::write(
                agy_home.path().join("cache/onboarding.json"),
                r#"{"onboardingComplete":true}"#,
            )
            .unwrap();

            let repo = tempfile::tempdir().unwrap();
            let spec = || {
                let request = crate::commands::spawn::SpawnPreviewRequest {
                    who: Vec::new(),
                    execution_target: None,
                    selection: Default::default(),
                    source_cwd: std::env::current_dir()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    task: None,
                    compact_at: None,
                    tier_authority: None,
                    cwd: Some(repo.path().to_string_lossy().into_owned()),
                    source_home: std::env::var("HOME").ok(),
                    project: None,
                    parent_id: None,
                    agent: None,
                    runner: None,
                    group: Some("md-private".to_string()),
                    permissions: None,
                    cwd_implicit: false,
                    exec_explicit_cwd: false,
                    options: Default::default(),
                    effort_level: None,
                    account: None,
                    account_strategy: None,
                    account_pool: Vec::new(),
                    inline_mode: None,
                    inline_capture_provider_raw: None,
                    in_place: false,
                    automated_launch: true,
                    carried_paths: Vec::new(),
                };
                request.into_spec(preview_actor())
            };

            crate::test_loopback::serve_idle_fleet();
            let mut request = spec();
            let human = preview_spawn_spec(&request, true);
            assert!(
                human.refusal.is_none(),
                "a person can open a signed-out group: {human:?}"
            );
            request.actor.kind = crate::authorization::ActorKind::AgentSession;
            request.actor.id = "fixture-agent".into();
            let refused = preview_spawn_spec(&request, true);
            let refusal = refused
                .refusal
                .as_deref()
                .unwrap_or_else(|| panic!("a signed-out provider must refuse, got {refused:?}"));
            assert!(
                refusal.contains("not signed in") || refusal.contains("no available runner"),
                "refusal must name the signed-out provider: {refusal}"
            );

            // Control: a present credential resolves the same group.
            std::fs::write(
                agy_home.path().join("antigravity-oauth-token"),
                r#"{"token":{"refresh_token":"fixture"}}"#,
            )
            .unwrap();
            let resolved = preview_spawn_spec(&request, true);
            assert!(
                resolved.refusal.is_none(),
                "present-credential control must resolve: {:?}",
                resolved.refusal
            );
            assert_eq!(resolved.runner.as_deref(), Some("agy-runner"));
        }
    }

    fn preview_test_actor() -> crate::authorization::Actor {
        crate::authorization::Actor {
            reply_source_session: None,
            claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind: crate::authorization::ActorKind::LocalCli,
            id: "local-cli".to_string(),
            grants: vec![crate::authorization::ActorGrant {
                action: "session.spawn".to_string(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            }],
            issued_at_ms: crate::session::now_ms(),
            expires_at_ms: crate::session::now_ms() + 60_000,
            machine_id: crate::machine::this_machine_id(),
            project_id: None,
            parent_id: None,
            team_run_id: None,
        }
    }

    fn preview_spec(
        cwd: &std::path::Path,
        runner: Option<&str>,
        group: Option<&str>,
        account: Option<&str>,
        permissions: Option<&str>,
        options: std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    ) -> crate::federation::SpawnSpec {
        let request = crate::commands::spawn::SpawnPreviewRequest {
            who: Vec::new(),
            execution_target: None,
            selection: Default::default(),
            source_cwd: std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            task: None,
            compact_at: None,
            tier_authority: None,
            cwd: Some(cwd.to_string_lossy().into_owned()),
            source_home: std::env::var("HOME").ok(),
            project: None,
            parent_id: None,
            agent: None,
            runner: runner.map(str::to_string),
            group: group.map(str::to_string),
            cwd_implicit: false,
            exec_explicit_cwd: false,
            permissions: permissions.map(str::to_string),
            options,
            effort_level: None,
            account: account.map(str::to_string),
            account_strategy: None,
            account_pool: Vec::new(),
            inline_mode: None,
            inline_capture_provider_raw: None,
            in_place: false,
            automated_launch: false,
            carried_paths: Vec::new(),
        };
        request.into_spec(preview_test_actor())
    }

    fn preview_actor() -> crate::authorization::Actor {
        crate::authorization::Actor {
            reply_source_session: None,
            claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind: crate::authorization::ActorKind::LocalCli,
            id: "local-cli".to_string(),
            grants: vec![crate::authorization::ActorGrant {
                action: "session.spawn".to_string(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            }],
            issued_at_ms: crate::session::now_ms(),
            expires_at_ms: crate::session::now_ms() + 60_000,
            machine_id: crate::machine::this_machine_id(),
            project_id: None,
            parent_id: None,
            team_run_id: None,
        }
    }
}

pub(super) fn spawn_request_from_spec(
    spec: &federation::SpawnSpec,
) -> crate::commands::spawn::SpawnRequest {
    // The origin actor rode along in the spec; name it in the assignment
    // frame the same way a local spawn names its spawner.
    let spawner_id = spec.spawner_id.clone().or_else(|| {
        matches!(
            spec.actor.kind,
            crate::authorization::ActorKind::AgentSession
        )
        .then(|| spec.actor.id.clone())
    });
    crate::commands::spawn::SpawnRequest {
        launch: spec.launch.clone(),
        finish_notice_muted: spec.finish_notice_muted,
        spawner_id,
        cwd: spec.cwd.as_deref().map(|cwd| {
            spawn_cwd_on_this_machine(
                cwd,
                spec.source_home.as_deref(),
                std::env::var("HOME").ok().as_deref(),
            )
        }),
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: spec.exec_explicit_cwd,
        machine: crate::machine::this_machine_id(),
        here: false,
        parent_id: spec.parent_id.clone(),
        adopt_session_id: spec.adopt_session_id.clone(),
        kept_brief: None,
        command: spec.command.clone(),
        inline_mode: spec.inline_mode,
        inline_capture_provider_raw: spec.inline_capture_provider_raw,
        sidecars_off: spec.sidecars_off,
        throttle_interval_ms: None,
        lifecycle_managed: spec.lifecycle_managed,
        dry_run: false,
        json: false,
        quiet: true,
        env: spec.env.clone(),
        stdin_b64: spec.stdin_b64.clone(),
        pty_raw_output: spec.pty_raw_output,
        idle: false,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account: None,
        // attested by the routing daemon over the authenticated peer link;
        // resolution stamps it into the spawned env past any caller value.
        privilege_origin: spec.privilege_origin.clone(),
        launch_token: spec.launch_token.clone(),
    }
}

pub(super) fn stop_successor_authority(
    state: AppState,
) -> impl Fn(
    &crate::git_operations::ManagedWorktree,
    &str,
    &str,
) -> anyhow::Result<crate::authorization::Actor> {
    let runtime = tokio::runtime::Handle::current();
    move |source, owner, machine| owner_authority(&state, &runtime, source, owner, machine)
}

/// Apply a coordinator `Lifecycle` action against a local session.
pub(super) fn apply_local_lifecycle(
    session_id: &str,
    action: federation::LifecycleAction,
    actor: &crate::authorization::Actor,
    authority: Option<&crate::commands::control_verbs::SuccessorAuthority<'_>>,
) -> anyhow::Result<RequestAck> {
    use crate::commands::control_verbs::{self, Target};
    let target = Target::Session(session_id.to_string());
    let action_actor = crate::events::ActionActor::from(actor);
    match action {
        // a plain federated stop carries no intent, so the owner enforces
        // the ordinary-stop guard with empty intent: agent stops of task
        // owners and parents refuse loudly here instead of orphaning them
        // (t-mvf65550-fnq0). `StopWithIntent` carries the caller's
        // --successor/--orphan-ok.
        federation::LifecycleAction::Stop => control_verbs::stop_session_ordinary(
            session_id,
            control_verbs::Cascade::Descendants,
            &action_actor,
            Some(crate::events::ActionCause::ORIGIN_FEDERATED_STOP),
            &control_verbs::OrdinaryStopIntent::default(),
            true,
            None,
        )
        .map(|_| RequestAck::default()),
        federation::LifecycleAction::StopWithIntent {
            reason,
            successor,
            orphan_ok,
        } => control_verbs::stop_session_ordinary(
            session_id,
            control_verbs::Cascade::Descendants,
            &action_actor,
            Some(
                reason
                    .as_deref()
                    .unwrap_or(crate::events::ActionCause::ORIGIN_FEDERATED_STOP),
            ),
            &control_verbs::OrdinaryStopIntent {
                successor,
                orphan_ok,
            },
            true,
            authority,
        )
        .map(|_| RequestAck::default()),
        federation::LifecycleAction::StopPreservingChildren => {
            control_verbs::stop_session_ordinary(
                session_id,
                control_verbs::Cascade::PreserveChildren,
                &action_actor,
                Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
                &control_verbs::OrdinaryStopIntent::default(),
                true,
                None,
            )
            .map(|_| RequestAck::default())
        }
        federation::LifecycleAction::Respawn { .. } => {
            anyhow::bail!("respawn runs through the async lifecycle handler")
        }
        federation::LifecycleAction::Interrupt => control_verbs::interrupt_with_actor(
            &target,
            &action_actor,
            crate::events::ActionCause::ORIGIN_FEDERATED_INTERRUPT,
        )
        .map(|_| RequestAck::default()),
        // the ack carries the owner's own receipt: only a confirmed
        // submission answers continued, parked composer text answers queued
        // with the owner's reason (still a success ack, so the coordinator
        // does not resubmit), and a refusal errors the ack instead.
        federation::LifecycleAction::Continue { text } => {
            control_verbs::resume_single_receipt(session_id, text.as_deref())
                .map(|receipt| RequestAck {
                    session_id: None,
                    payload: Some(control_verbs::continue_receipt_json(&receipt)),
                })
                .map_err(|error| anyhow::anyhow!("{error:#}"))
        }
        federation::LifecycleAction::Finish {
            message,
            handoff,
            grace,
            force,
            caller,
        } => {
            let request = crate::commands::finish::FinishRequest {
                session: Some(session_id.to_string()),
                message,
                handoff,
                grace,
                force,
                caller: crate::commands::finish::caller_actor(actor, caller.as_deref()),
            };
            crate::commands::finish::run_finish(request).map(|_| RequestAck::default())
        }
    }
}

pub(super) struct MachineActionOutcome {
    pub(super) payload: Json,
}

pub(super) fn apply_rebound_local_machine_action(
    actor: &crate::authorization::Actor,
    action: federation::MachineAction,
) -> Result<MachineActionOutcome> {
    if matches!(action, federation::MachineAction::ContextProposal { .. }) {
        return apply_local_machine_action(actor, action);
    }
    let actor =
        refresh_long_lived_principal(actor).map_err(|error| anyhow::anyhow!(error.message))?;
    apply_local_machine_action(&actor, action)
}

async fn apply_rebound_machine_action_with_state(
    state: &AppState,
    actor: crate::authorization::Actor,
    action: federation::MachineAction,
) -> Result<MachineActionOutcome> {
    if let federation::MachineAction::TaskSlotPreview {
        lane,
        rule,
        release_series,
    } = action
    {
        let actor = tokio::task::spawn_blocking(move || refresh_long_lived_principal(&actor))
            .await?
            .map_err(|error| anyhow::anyhow!(error.message))?;
        let payload = local_task_slot_preview(state, &actor, lane, rule, release_series)
            .await
            .map_err(|error| anyhow::anyhow!(error.message))?;
        return Ok(MachineActionOutcome { payload });
    }
    if matches!(&action, federation::MachineAction::Endpoints) {
        let machine_id = state.machine_id.to_string();
        let action_for_auth = action.clone();
        tokio::task::spawn_blocking(move || {
            let actor = refresh_long_lived_principal(&actor)
                .map_err(|error| anyhow::anyhow!(error.message))?;
            authorize_local_machine_action(&actor, &action_for_auth, &machine_id)
        })
        .await
        .map_err(|error| anyhow::anyhow!("authorize endpoint request: {error}"))??;
        return Ok(MachineActionOutcome {
            payload: serde_json::to_value(cached_machine_endpoints(state).await?)?,
        });
    }
    if let federation::MachineAction::SessionMove { action } = action {
        let actor = if action.replacement_predecessor().is_some() {
            actor
        } else {
            tokio::task::spawn_blocking(move || refresh_long_lived_principal(&actor))
                .await?
                .map_err(|error| anyhow::anyhow!(error.message))?
        };
        return Ok(MachineActionOutcome {
            payload: apply_session_move(state, actor, action).await?,
        });
    }
    let version = matches!(action, federation::MachineAction::Version);
    let mirror_accounts = matches!(
        action,
        federation::MachineAction::SetAccountStatus { .. }
            | federation::MachineAction::RecordAccountMeasurement { .. }
    );
    let mut outcome =
        tokio::task::spawn_blocking(move || apply_rebound_local_machine_action(&actor, action))
            .await
            .map_err(|error| anyhow::anyhow!("apply machine request: {error}"))??;
    if mirror_accounts {
        mirror_accounts_to_sync(state).await;
    }
    if version {
        outcome.payload["started_at"] = state.boot_started_at_ms.into();
    }
    Ok(outcome)
}

pub(super) fn apply_local_machine_action(
    actor: &crate::authorization::Actor,
    action: federation::MachineAction,
) -> Result<MachineActionOutcome> {
    if let federation::MachineAction::AttachmentRead { attachment_id } = &action {
        let attachment = read_authorized_attachment(actor, attachment_id)
            .map_err(|error| anyhow::anyhow!(error.message))?;
        return Ok(MachineActionOutcome {
            payload: serde_json::to_value(FederatedAttachmentRead {
                content_type: attachment.image_type.mime.to_string(),
                bytes_b64: base64::engine::general_purpose::STANDARD.encode(attachment.bytes),
            })?,
        });
    }
    let machine_id =
        crate::machine::this_machine_id().context("machine identity is unavailable")?;
    authorize_local_machine_action(actor, &action, &machine_id)?;
    match action {
        federation::MachineAction::Version => {
            let current_exe = crate::tcc::cli_executable()
                .ok()
                .map(|path| path.display().to_string());
            let sha256 = crate::tcc::cli_executable()
                .ok()
                .and_then(|path| fs::read(path).ok())
                .map(|bytes| federation::sha256_hex(&bytes));
            let promotion = crate::commands::daemon::promotion_preflight()
                .context("inspect daemon promotion safety")?;
            let agent_sha256 = crate::commands::daemon::installed_peer_agent_sha256()
                .context("inspect installed peer agent binary")?;
            Ok(MachineActionOutcome {
                payload: serde_json::json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "build": crate::build_info::current(),
                    "current_exe": std::env::current_exe().ok().map(|path| path.display().to_string()),
                    "cli_exe": current_exe,
                    "sha256": sha256,
                    "agent_sha256": agent_sha256,
                    "agent_promotion_supported": cfg!(target_os = "macos"),
                    "os": crate::federation::native_target_os(),
                    "arch": crate::federation::native_target_arch(),
                    "pid": std::process::id(),
                    "update_protocol": crate::commands::daemon::PEER_UPDATE_PROTOCOL_CURRENT,
                    "managed_lwcr": promotion.managed_lwcr,
                    "registration_current": promotion.registration_current,
                    "can_refresh_gui_registration": promotion.can_refresh_gui_registration,
                    "promotion_mode": promotion.mode,
                    "upgrade": crate::commands::daemon::peer_upgrade_state()
                        .map_err(|error| anyhow::anyhow!("read peer upgrade state: {error:#}"))?,
                }),
            })
        }
        federation::MachineAction::RestartDaemon => {
            crate::commands::daemon::validate_restartable()?;
            let helper_pid = spawn_delayed_daemon_restart()?;
            Ok(MachineActionOutcome {
                payload: serde_json::json!({
                    "restart_scheduled": true,
                    "restart_helper_pid": helper_pid,
                    "version": env!("CARGO_PKG_VERSION"),
                }),
            })
        }
        federation::MachineAction::SetAccountStatus {
            provider,
            account,
            status,
            all,
            issued_at_ms,
            disabled_agents,
        } => {
            let change = crate::commands::account::apply_peer_account_status(
                provider.as_deref(),
                account.as_deref(),
                status.as_deref(),
                disabled_agents.as_deref(),
                all,
                issued_at_ms,
            )?;
            Ok(MachineActionOutcome {
                payload: serde_json::to_value(change)?,
            })
        }
        federation::MachineAction::RecordQuotaRefusal {
            provider,
            account,
            refusal,
        } => {
            let fresh =
                crate::commands::account::apply_quota_refusal(&provider, &account, refusal)?;
            Ok(MachineActionOutcome {
                payload: serde_json::json!({ "fresh": fresh }),
            })
        }
        federation::MachineAction::SyncRunnerBalance { quota } => {
            crate::accounts::merge_quota_state(*quota)?;
            Ok(MachineActionOutcome {
                payload: serde_json::to_value(crate::accounts::quota_state_table()?)?,
            })
        }
        federation::MachineAction::AccountCredentialSave { change } => {
            let commit = crate::account_credentials::apply_change(*change)?;
            Ok(MachineActionOutcome {
                payload: serde_json::json!({ "saved": true, "commit": commit }),
            })
        }
        federation::MachineAction::CodexRefresh { request } => {
            // two machines that each think they are the writer would each
            // refresh the same head upstream.
            let writer = crate::global_context::credential_writer()?;
            if writer != crate::machine::Machine::load_or_init()?.id() {
                bail!("codex refreshes go to the context writer {writer}");
            }
            let outcome = crate::codex_refresh::writer_refresh(
                &request,
                &crate::codex_refresh::upstream_http,
            )?;
            Ok(MachineActionOutcome {
                payload: serde_json::to_value(outcome)?,
            })
        }
        federation::MachineAction::SyncAccountPauses { decisions } => {
            let decisions = crate::commands::account::apply_account_pauses(decisions)?;
            Ok(MachineActionOutcome {
                payload: serde_json::json!({ "decisions": decisions }),
            })
        }
        federation::MachineAction::RecordAccountMeasurement {
            provider,
            account,
            snapshot,
        } => {
            let stored = crate::commands::account::apply_account_measurement(
                &provider, &account, *snapshot,
            )?;
            Ok(MachineActionOutcome {
                payload: serde_json::json!({ "stored": stored }),
            })
        }
        federation::MachineAction::Inventory {
            known_catalogs_digest,
        } => Ok(MachineActionOutcome {
            payload: local_inventory_answer(known_catalogs_digest.as_deref())?,
        }),
        federation::MachineAction::Endpoints => {
            bail!("endpoint requests require the running daemon state")
        }
        federation::MachineAction::ConfigStatus { cwd, path } => {
            let cwd = config_catalog_cwd(cwd).map_err(|error| anyhow::anyhow!(error.message))?;
            let _ = crate::config_engine::refresh_runtime_snapshot(&cwd);
            Ok(MachineActionOutcome {
                payload: serde_json::to_value(crate::config_engine::runtime_status(
                    &cwd,
                    path.as_deref(),
                )?)?,
            })
        }
        federation::MachineAction::Runners { cwd } => Ok(MachineActionOutcome {
            payload: serde_json::to_value(
                crate::config_engine::runtime_snapshot(
                    &config_catalog_cwd(cwd).map_err(|error| anyhow::anyhow!(error.message))?,
                )?
                .public_runner_catalog(),
            )?,
        }),
        federation::MachineAction::Agents { cwd } => Ok(MachineActionOutcome {
            payload: serde_json::to_value(crate::agents::catalog(
                &config_catalog_cwd(cwd).map_err(|error| anyhow::anyhow!(error.message))?,
            )?)?,
        }),
        federation::MachineAction::ContextState => Ok(MachineActionOutcome {
            payload: serde_json::to_value(crate::global_context::status(None)?)?,
        }),
        federation::MachineAction::ContextProposal { target } => Ok(MachineActionOutcome {
            payload: serde_json::to_value(crate::global_context::proposal_for_target(&target)?)?,
        }),
        federation::MachineAction::InstallBinaryUpdate {
            transfer_id,
            sha256,
            bytes,
            git_sha,
            runtime_sha256,
            runtime_bytes,
        } => {
            let staged = crate::commands::daemon::install_peer_update_from_coordinator(
                &transfer_id,
                &sha256,
                bytes,
                &git_sha,
                &runtime_sha256,
                runtime_bytes,
            )?;
            Ok(MachineActionOutcome {
                payload: serde_json::json!({
                    "updated": true,
                    "restart_scheduled": true,
                    "restart_helper_pid": staged.helper_pid,
                    "sha256": staged.sha256,
                    "path": staged.path.display().to_string(),
                    "previous_sha256": staged.previous_sha256,
                    "previous_version": env!("CARGO_PKG_VERSION"),
                }),
            })
        }
        federation::MachineAction::AttachmentRead { .. } => unreachable!(
            "attachment reads return after resolving their authoritative owner session"
        ),
        federation::MachineAction::SessionMove { .. } => {
            bail!("session moves require the running daemon state")
        }
        federation::MachineAction::TaskSlotPreview { .. } => {
            bail!("slot preview requires the running daemon state")
        }
    }
}

pub(super) fn authorize_local_machine_action(
    actor: &crate::authorization::Actor,
    action: &federation::MachineAction,
    machine_id: &str,
) -> Result<()> {
    let required = match action {
        federation::MachineAction::RestartDaemon
        | federation::MachineAction::InstallBinaryUpdate { .. }
        // writes routing state on the target machine, so it needs the same
        // admin rights as a restart rather than mere fleet observation.
        | federation::MachineAction::SetAccountStatus { .. }
        | federation::MachineAction::RecordQuotaRefusal { .. }
        | federation::MachineAction::SyncRunnerBalance { .. }
        | federation::MachineAction::SyncAccountPauses { .. }
        | federation::MachineAction::RecordAccountMeasurement { .. }
        | federation::MachineAction::CodexRefresh { .. } => {
            crate::authorization::Action::MachineAdmin
        }
        federation::MachineAction::Version
        | federation::MachineAction::Inventory { .. }
        | federation::MachineAction::Endpoints
        | federation::MachineAction::ConfigStatus { .. }
        | federation::MachineAction::Runners { .. }
        | federation::MachineAction::Agents { .. }
        | federation::MachineAction::ContextState => crate::authorization::Action::FleetObserve,
        federation::MachineAction::ContextProposal { .. } => crate::authorization::Action::PolicyWrite,
        federation::MachineAction::AccountCredentialSave { .. } => {
            crate::authorization::Action::AccountWrite
        }
        federation::MachineAction::AttachmentRead { .. } => {
            bail!("attachment reads require their persisted owner session")
        }
        federation::MachineAction::TaskSlotPreview { .. } => {
            bail!("slot previews require their task's project")
        }
        // stopping a session here and relaunching it elsewhere is a spawn.
        federation::MachineAction::SessionMove { .. } => {
            crate::authorization::Action::SessionSpawn
        }
    };
    crate::authorization::enforce(
        actor,
        required,
        &crate::authorization::Resource::machine(machine_id),
        crate::session::now_ms(),
    )
    .map_err(|decision| anyhow::anyhow!(decision.reason))
}

/// This machine's configured project + worktree inventory. The participant
/// answer to `MachineAction::Inventory` uses the same configured paths as
/// the coordinator, so session history and temporary worktrees never become
/// project rows on either machine.
fn build_local_inventory() -> Result<MachineInventoryPayload> {
    let machine = crate::machine::Machine::load_or_init()?;
    let machine_id = machine.id().to_string();
    let mut sessions = session::list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .unwrap_or_default();
    sessions.retain(|record| SessionKindFilter::Worker.matches(record.kind));
    for record in &mut sessions {
        record.machine_id = Some(machine_id.clone());
        record.project_id = None;
        record.worktree_id = None;
    }

    let projects = crate::projects::configured_projects(Some(&machine_id));
    let mut worktrees = Vec::new();
    // placement matches a literal cwd against these paths, so an idle task
    // tree stays launchable in place; list readers drop it again.
    for project in &projects {
        worktrees.extend(crate::worktrees::list_for_project_projection(
            project, &sessions, true,
        ));
    }
    let (agent_catalogs, agent_catalogs_error) =
        match crate::agents::catalogs_for_projects(&projects) {
            Ok(catalogs) => (Some(catalogs), None),
            Err(error) => {
                let detail = format!("{error:#}");
                tracing::warn!(
                    "machine inventory: agent catalog is unavailable, reporting checkouts \
                     without it: {detail}"
                );
                (None, Some(detail))
            }
        };
    let catalogs_digest = agent_catalogs.as_deref().map(catalogs_digest).transpose()?;
    let fleet_configuration =
        crate::fleet_policies::configuration(machine.label(), &machine_id, true);
    Ok(MachineInventoryPayload {
        machine_id,
        projects,
        worktrees,
        agent_catalogs,
        fleet_configuration: Some(fleet_configuration),
        agent_catalogs_error,
        catalogs_digest,
        catalogs_unchanged: false,
    })
}

/// A built inventory answers requests for this long before a rebuild starts.
const LOCAL_INVENTORY_FRESH: Duration = Duration::from_secs(10);
/// A snapshot older than this is refused with a verdict instead of served.
const LOCAL_INVENTORY_MAX_AGE: Duration = Duration::from_secs(300);
/// How long a request without a usable snapshot waits for the rebuild before
/// refusing. Under the coordinator's 15s inventory timeout, so the refusal
/// arrives as a verdict rather than a timeout.
const LOCAL_INVENTORY_BUILD_WAIT: Duration = Duration::from_secs(8);
/// A rebuild slower than this is logged: a starved host otherwise looks idle.
const LOCAL_INVENTORY_SLOW_BUILD: Duration = Duration::from_secs(5);

struct LocalInventoryCache {
    snapshot: Option<(Instant, MachineInventoryPayload)>,
    refreshing: bool,
    last_error: Option<String>,
}

static LOCAL_INVENTORY: StdMutex<LocalInventoryCache> = StdMutex::new(LocalInventoryCache {
    snapshot: None,
    refreshing: false,
    last_error: None,
});
static LOCAL_INVENTORY_BUILT: std::sync::Condvar = std::sync::Condvar::new();

/// The inventory answer from the last build, never from a build on the request
/// path. Session records, `git worktree list` and the agent catalogs all read
/// disk and spawn processes, which took up to 107s on a saturated host while
/// the coordinator gave up after 15s and the abandoned build kept running. A
/// background build refreshes the snapshot; requests copy it. A request with
/// no snapshot or only an expired one waits once for the rebuild, and refuses
/// with a verdict if it is not done in time.
fn local_inventory_answer(known_catalogs_digest: Option<&str>) -> Result<Json> {
    inventory_answer(local_inventory_snapshot()?, known_catalogs_digest)
}

/// This machine's inventory as of the last background build, shared by the
/// federation answer and the placement read so neither rebuilds it on a
/// request.
pub(super) fn local_inventory_snapshot() -> Result<MachineInventoryPayload> {
    let mut cache = LOCAL_INVENTORY.lock().unwrap_or_else(|e| e.into_inner());
    let stale = cache
        .snapshot
        .as_ref()
        .is_none_or(|(built_at, _)| built_at.elapsed() > LOCAL_INVENTORY_FRESH);
    if stale && !cache.refreshing {
        // marked only once the build thread exists; it cannot clear the mark
        // before this returns, since it takes this lock to publish.
        std::thread::Builder::new()
            .name("local-inventory".into())
            .spawn(refresh_local_inventory)
            .context("start machine inventory build")?;
        cache.refreshing = true;
    }
    // an expired snapshot waits once for its rebuild like a missing one. it
    // previously refused immediately here even as it started a build that
    // usually finishes well under the wait, so the first request after expiry
    // always failed and a retry seconds later succeeded.
    let unusable = cache
        .snapshot
        .as_ref()
        .is_none_or(|(built_at, _)| built_at.elapsed() > LOCAL_INVENTORY_MAX_AGE);
    if unusable && cache.refreshing {
        let (waited, _) = LOCAL_INVENTORY_BUILT
            .wait_timeout_while(cache, LOCAL_INVENTORY_BUILD_WAIT, |cache| {
                cache.refreshing
                    && cache
                        .snapshot
                        .as_ref()
                        .is_none_or(|(built_at, _)| built_at.elapsed() > LOCAL_INVENTORY_MAX_AGE)
            })
            .unwrap_or_else(|e| e.into_inner());
        cache = waited;
    }
    match &cache.snapshot {
        Some((built_at, payload)) if built_at.elapsed() <= LOCAL_INVENTORY_MAX_AGE => {
            Ok(payload.clone())
        }
        Some((built_at, _)) => bail!(
            "owner inventory is {}s old and its rebuild has not finished{}",
            built_at.elapsed().as_secs(),
            cache
                .last_error
                .as_deref()
                .map(|error| format!(": {error}"))
                .unwrap_or_default()
        ),
        None => bail!(
            "owner inventory is still being built{}",
            cache
                .last_error
                .as_deref()
                .map(|error| format!(": {error}"))
                .unwrap_or_default()
        ),
    }
}

fn refresh_local_inventory() {
    let started = Instant::now();
    // a panicking build still has to clear `refreshing`, or every later pull
    // is refused once the snapshot ages out.
    let built = std::panic::catch_unwind(build_local_inventory)
        .unwrap_or_else(|_| Err(anyhow::anyhow!("machine inventory build panicked")));
    if started.elapsed() >= LOCAL_INVENTORY_SLOW_BUILD {
        tracing::warn!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            "machine inventory build was slow"
        );
    }
    let mut cache = LOCAL_INVENTORY.lock().unwrap_or_else(|e| e.into_inner());
    match built {
        Ok(payload) => {
            cache.snapshot = Some((Instant::now(), payload));
            cache.last_error = None;
        }
        Err(error) => {
            tracing::warn!("machine inventory build failed: {error:#}");
            cache.last_error = Some(format!("{error:#}"));
        }
    }
    cache.refreshing = false;
    LOCAL_INVENTORY_BUILT.notify_all();
}

pub(super) fn catalogs_digest(catalogs: &[crate::agents::AgentCatalogContext]) -> Result<String> {
    let bytes = serde_json::to_vec(catalogs).context("serialize machine agent catalogs")?;
    Ok(crate::crypto::sha256_hex(&bytes))
}

/// The inventory with its catalogs' digest, leaving the catalogs out when the
/// coordinator already holds exactly these.
pub(super) fn inventory_answer(
    mut payload: MachineInventoryPayload,
    known_catalogs_digest: Option<&str>,
) -> Result<Json> {
    let digest = match (&payload.catalogs_digest, &payload.agent_catalogs) {
        (Some(digest), Some(_)) => Some(digest.clone()),
        (_, Some(catalogs)) => Some(catalogs_digest(catalogs)?),
        (_, None) => None,
    };
    if let Some(digest_str) = &digest
        && known_catalogs_digest == Some(digest_str.as_str())
    {
        payload.agent_catalogs = None;
        payload.catalogs_unchanged = true;
    }
    payload.catalogs_digest = digest;
    serde_json::to_value(payload).context("serialize machine inventory")
}

pub(super) fn machine_agent_projections(
    machine_id: &str,
    context: &crate::agents::AgentCatalogContext,
) -> Vec<MachineAgentProjection> {
    let catalog = &context.catalog;
    let availability = catalog
        .runners
        .runners
        .iter()
        .map(|runner| {
            (
                runner.id.clone(),
                (runner.available, runner.adapter.clone()),
            )
        })
        .collect::<HashMap<_, _>>();
    catalog
        .agents
        .iter()
        .filter_map(|agent| {
            let selected = agent
                .runners
                .iter()
                .filter_map(|runner| availability.get(runner).map(|status| (runner, status)))
                .find(|(_, (available, _))| *available)
                .or_else(|| {
                    agent
                        .runners
                        .iter()
                        .find_map(|runner| availability.get(runner).map(|status| (runner, status)))
                })?;
            Some(MachineAgentProjection {
                machine_agent_id: machine_agent_id(
                    machine_id,
                    context.project_id.as_deref(),
                    &agent.id,
                ),
                machine_id: machine_id.to_string(),
                project_id: context.project_id.clone(),
                agent_key: agent.id.clone(),
                label: agent.presentation.label.clone(),
                adapter: selected.1.1.clone(),
                available: selected.1.0,
                runners: agent.runners.clone(),
                config_revision: catalog.revision.clone(),
            })
        })
        .collect()
}

pub(super) async fn combined_machine_agent_projections(
    state: &AppState,
    projects: &[ProjectRecord],
) -> (
    Vec<MachineAgentProjection>,
    Vec<MachineConfigCatalogProjection>,
    bool,
    Vec<String>,
) {
    let self_machine_id = state.machine.id().to_string();
    let local_projects = projects
        .iter()
        .filter(|project| {
            project
                .machine_id
                .as_deref()
                .is_none_or(|machine_id| machine_id == self_machine_id)
                && !project.is_unreadable_checkout()
        })
        .cloned()
        .collect::<Vec<_>>();
    let local_catalogs =
        tokio::task::spawn_blocking(move || crate::agents::catalogs_for_projects(&local_projects))
            .await
            .ok()
            .and_then(Result::ok);
    let mut projections = local_catalogs
        .as_ref()
        .map(|catalogs| {
            catalogs
                .iter()
                .flat_map(|catalog| machine_agent_projections(&self_machine_id, catalog))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut catalog_projections = local_catalogs
        .as_ref()
        .map(|catalogs| {
            catalogs
                .iter()
                .map(|context| machine_config_catalog_projection(&self_machine_id, context))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let complete = local_catalogs.is_some();
    let mut missing_catalogs = Vec::new();
    let inventories = state.peer_inventories.read().await;
    for (machine_id, inventory) in inventories.iter() {
        match &inventory.agent_catalogs {
            Some(catalogs) => {
                projections.extend(
                    catalogs
                        .iter()
                        .flat_map(|catalog| machine_agent_projections(machine_id, catalog)),
                );
                catalog_projections.extend(catalogs.iter().map(|context| {
                    let mut projection = machine_config_catalog_projection(machine_id, context);
                    if projection.project_id.is_none() {
                        projection.fleet_configuration = inventory.fleet_configuration.clone();
                    }
                    projection
                }));
            }
            // a peer that answered without a catalog keeps the one it had.
            None => missing_catalogs.push(machine_id.clone()),
        }
    }
    drop(inventories);
    (projections, catalog_projections, complete, missing_catalogs)
}

/// Paired peers whose mirrored rows a coordinator must keep while pruning:
/// those it has no successful inventory from since it started. Its project,
/// worktree and catalog tables carry its peers' rows, and each tick prunes
/// them to what it derived. Right after a restart no peer has reported, so
/// that prune emptied every peer's rows from this daemon's store, which the
/// daemon-paired app reads (the edge refuses deletes of rows another machine
/// owns). Silence is not an empty inventory. A participant derives no peer
/// rows, so it preserves none.
pub(super) async fn unreported_peers(state: &AppState) -> Vec<String> {
    if !state.coordinator {
        return Vec::new();
    }
    let paired = tokio::task::spawn_blocking(crate::federation::PeerRecord::load_all)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let inventories = state.peer_inventories.read().await;
    paired
        .into_iter()
        .map(|peer| peer.machine_id)
        .filter(|id| {
            !inventories
                .get(id)
                .is_some_and(|inventory| inventory.reported)
        })
        .collect()
}

pub(super) fn machine_config_catalog_projection(
    machine_id: &str,
    context: &crate::agents::AgentCatalogContext,
) -> MachineConfigCatalogProjection {
    MachineConfigCatalogProjection {
        machine_config_catalog_id: machine_config_catalog_id(
            machine_id,
            context.project_id.as_deref(),
        ),
        machine_id: machine_id.to_string(),
        project_id: context.project_id.clone(),
        agent_catalog: context.catalog.clone(),
        workflow_catalog: context.workflow_catalog.clone(),
        fleet_configuration: None,
    }
}

pub(super) fn machine_agent_id(
    machine_id: &str,
    project_id: Option<&str>,
    agent_key: &str,
) -> String {
    format!(
        "{machine_id}:{}:{agent_key}",
        project_id.unwrap_or("global")
    )
}

pub(super) fn machine_config_catalog_id(machine_id: &str, project_id: Option<&str>) -> String {
    format!("{machine_id}:{}", project_id.unwrap_or("global"))
}

fn spawn_delayed_daemon_restart() -> Result<u32> {
    let exe = crate::tcc::cli_executable().context("resolve current Team Machine binary")?;
    let mut command = Command::new(exe);
    command
        .args(["daemon", "restart-after-delay", "--millis", "750"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // launchd terminates descendants in the daemon's process group when it
    // exits. this helper must survive that exit long enough to ask launchd for
    // the replacement daemon.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .context("spawn delayed daemon restart helper")?;
    let pid = child.id();
    crate::reaper::reap_detached(child);
    Ok(pid)
}

pub(super) fn apply_local_data_request(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
    kind: DataRequestKind,
    params: Json,
) -> Result<Json> {
    match kind {
        DataRequestKind::Context => {
            let tail_lines = params
                .get("tail_lines")
                .and_then(Json::as_u64)
                .unwrap_or(120) as usize;
            let since_seq = params.get("since_seq").and_then(Json::as_u64).unwrap_or(0);
            let chunk_limit = params
                .get("chunk_limit")
                .and_then(Json::as_u64)
                .map(|n| n as usize);
            let response = build_context_response(session_id, tail_lines, since_seq, chunk_limit)?;
            serde_json::to_value(response).context("serialize context response")
        }
        DataRequestKind::SessionView => {
            let mut record = session::load_record(session_id)?;
            // match local views: decode only complete appended rows and reuse
            // the immutable event snapshot, never an actor's projected view.
            let events = crate::events::read_all_shared(&record.events_path)?;
            let receipts = crate::events::read_receipts(&record.events_path)?;
            let last_state_event = events
                .iter()
                .rev()
                .find(|event| matches!(event, Event::State { .. }))
                .map(serde_json::to_value)
                .transpose()
                .context("serialize last state event")?;
            let live = session::is_record_live(&record);
            normalize_local_record_identity(&mut record, state);
            session::enrich_session_detail(&mut record, &events);
            // rendered as a local view because this daemon owns the session;
            // the coordinator marks it remote for its own caller.
            let mut views = vec![session_view(record, live, true, last_state_event)];
            if let Some(view) = views.first_mut() {
                view.inbox_task = crate::tasks::board::inbox_task(&view.record)?;
                view.paused = Some(crate::pause::is_paused(&view.record)?);
                let last_state_change_ms = view.record.last_state_change_ms;
                view.last_interrupt = receipts.last_interrupt;
                view.termination = receipts.termination.or_else(|| {
                    (!live).then(|| {
                        crate::events::TerminationAttribution::unknown_origin(last_state_change_ms)
                    })
                });
            }
            project_session_views_for_actor(actor, &mut views);
            serde_json::to_value(views.pop().expect("one projected session view"))
                .context("serialize session view response")
        }
        DataRequestKind::SessionList => {
            let query: FederatedSessionListRequest =
                serde_json::from_value(params).context("decode session list request")?;
            if query.history_page.is_some() {
                return serde_json::to_value(local_history_page(state, actor, query)?)
                    .context("serialize history page response");
            }
            let records = load_local_session_records(&query)?;
            let mut views = records
                .into_iter()
                .map(|mut record| {
                    normalize_local_record_identity(&mut record, state);
                    session::enrich_latest_summary_read_only(&mut record);
                    session::enrich_derived_from_events(&mut record);
                    let live = session::is_record_live(&record);
                    session_view(record, live, true, None)
                })
                .collect::<Vec<_>>();
            project_session_views_for_actor(actor, &mut views);
            if query.complete {
                serde_json::to_value(CompleteSessionViews { sessions: views })
                    .context("serialize session census response")
            } else {
                serde_json::to_value(views).context("serialize session list response")
            }
        }
        DataRequestKind::Search => {
            let mut request: crate::cli::SearchRequest =
                serde_json::from_value(params).context("decode search request")?;
            request.machine = None;
            request.all_machines = false;
            request.limit = request.limit.min(crate::commands::search::MAX_LIMIT);
            let result =
                crate::commands::search::execute_local(&request, state.sync_writer.search_index())?;
            serde_json::to_value(result).context("serialize bounded search result")
        }
        DataRequestKind::Drift => {
            let mut request: crate::cli::DriftRequest =
                serde_json::from_value(params).context("decode drift request")?;
            request.machine = None;
            request.all_machines = false;
            request.paths.clear();
            request.path_limit = request.path_limit.clamp(1, 500);
            let result = crate::drift::scan_local_cached(&[], request.path_limit, request.refresh)?;
            serde_json::to_value(result).context("serialize bounded drift result")
        }
        DataRequestKind::Usage => {
            let query = serde_json::from_value(params).context("decode usage window")?;
            serde_json::from_slice(&usage::owner_body(query)?).context("encode owner usage")
        }
        DataRequestKind::Accounts => {
            let local = local_account_status(&state.machine)?;
            serde_json::to_value(local).context("serialize local account status")
        }
        DataRequestKind::Transcript => {
            let query: TranscriptQuery =
                serde_json::from_value(params).context("decode transcript query")?;
            let response = build_transcript_response(session_id, query)?;
            serde_json::to_value(response).context("serialize transcript response")
        }
        DataRequestKind::Turns => {
            let record = session::load_record(session_id)?;
            let events = crate::events::read_all_shared(&record.events_path)?;
            let mut turns = crate::turns::build_turns(&events);
            let window: crate::turns::TurnsWindow = if params.is_null() {
                Default::default()
            } else {
                serde_json::from_value(params).context("decode turns window")?
            };
            window.apply(&mut turns);
            serde_json::to_value(turns).context("serialize turns")
        }
        DataRequestKind::Output => {
            let record = session::load_record(session_id)?;
            let events = crate::events::read_all_shared(&record.events_path)?;
            let turns = crate::turns::build_turns(&events);
            serde_json::to_value(crate::turns::extract_final_output(session_id, &turns))
                .context("serialize final output")
        }
        DataRequestKind::Changes => {
            let record = session::load_record(session_id)?;
            let events = crate::events::read_all(&record.events_path)?;
            serde_json::to_value(crate::turns::collect_changes(&events))
                .context("serialize changes")
        }
        DataRequestKind::Handoff => {
            let lines = params
                .get("lines")
                .and_then(Json::as_u64)
                .unwrap_or_else(|| default_handoff_lines() as u64) as usize;
            let full = params.get("fidelity").and_then(Json::as_str) == Some("full");
            let message = params
                .get("message")
                .and_then(Json::as_str)
                .map(str::to_string);
            serde_json::to_value(build_handoff_prompt_response(
                session_id, lines, full, message,
            )?)
            .context("serialize handoff response")
        }
        DataRequestKind::WorkflowCatalog => {
            let record = session::load_record(session_id)?;
            let catalog = crate::config_engine::runtime_snapshot(FsPath::new(&record.cwd))?
                .workflow_catalog();
            serde_json::to_value(catalog).context("serialize workflow catalog")
        }
        DataRequestKind::WorkflowStart => {
            crate::authorization::enforce(
                actor,
                crate::authorization::Action::SessionContentRead,
                &crate::authorization::Resource::session(session_id),
                crate::session::now_ms(),
            )
            .map_err(|decision| anyhow::anyhow!(decision.reason))?;
            let mut request: crate::commands::workflow::WorkflowRunStartRequest =
                serde_json::from_value(params).context("decode workflow start request")?;
            request.source_session_id = session_id.to_string();
            serde_json::to_value(crate::commands::workflow::start_configured_workflow(
                request,
            )?)
            .context("serialize workflow run")
        }
        DataRequestKind::WorkflowStatus => {
            let run_id = params
                .get("run_id")
                .and_then(Json::as_str)
                .context("workflow status request is missing run_id")?;
            serde_json::to_value(crate::commands::workflow::load_workflow_run(
                session_id, run_id,
            )?)
            .context("serialize workflow run")
        }
        DataRequestKind::SessionSettings => {
            let request =
                serde_json::from_value(params).context("decode session settings request")?;
            serde_json::to_value(crate::commands::session_settings::apply(
                session_id, request, actor,
            )?)
            .context("serialize session settings")
        }
        DataRequestKind::AgentAdopt => {
            let request: crate::agents::AgentAdoptionRequest =
                serde_json::from_value(params).context("decode agent adoption request")?;
            let mut record = crate::agents::adopt_local_session(session_id, &request.agent, actor)?;
            state.participant_identity_notify.notify_waiters();
            session::clear_authorization_fields_for_output(&mut record);
            serde_json::to_value(record).context("serialize adopted owner")
        }
        DataRequestKind::Reparent => {
            let parent_id = params
                .get("parent_id")
                .and_then(Json::as_str)
                .context("reparent request is missing parent_id")?;
            let action_actor = crate::events::ActionActor::from(actor);
            let result = crate::commands::control_verbs::reparent_local_with_actor(
                session_id,
                parent_id,
                &action_actor,
            )?;
            state.participant_identity_notify.notify_waiters();
            serde_json::to_value(result).context("serialize reparent response")
        }
        DataRequestKind::MailSend => {
            // internal durable-write: `handoff`'s remote path records the
            // canonical handoff copy on the peer owning the recipient.
            let record = session::load_record(session_id)?;
            let from = params.get("from").and_then(Json::as_str).unwrap_or("cli");
            crate::service_sender::validate_source(from, actor)?;
            let body = params
                .get("body")
                .and_then(Json::as_str)
                .context("mail send missing body")?;
            let client_message_id = params.get("client_message_id").and_then(Json::as_str);
            let notice = params
                .get("notice")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            let message = crate::mailbox::deliver_session_mail(
                &record,
                from,
                body,
                client_message_id,
                notice,
            )?;
            serde_json::to_value(message).context("serialize delivered mail")
        }
        DataRequestKind::AttachmentUpload => {
            let chunk = params.get("chunk").and_then(Json::as_str);
            let bytes_key = if chunk.is_some() {
                "chunk_bytes_b64"
            } else {
                "bytes_b64"
            };
            let bytes_b64 = params
                .get(bytes_key)
                .and_then(Json::as_str)
                .context("attachment upload missing bytes")?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(bytes_b64)
                .context("decode attachment upload bytes")?;
            let name = params
                .get("name")
                .and_then(Json::as_str)
                .map(str::to_string);
            let response = store_attachment_part(
                actor,
                session_id,
                name,
                params.get("mime_type").and_then(Json::as_str),
                &bytes,
                chunk,
            )?;
            serde_json::to_value(response).context("serialize attachment upload response")
        }
        DataRequestKind::Timeline => {
            let since_seq = params.get("since_seq").and_then(Json::as_u64).unwrap_or(0);
            let limit = params
                .get("limit")
                .and_then(Json::as_u64)
                .map(|value| value as usize);
            let response = build_timeline_response(
                session_id,
                since_seq,
                limit,
                None,
                params.get("aux_cursor").and_then(Json::as_str),
            )?;
            serde_json::to_value(response).context("serialize timeline")
        }
        DataRequestKind::TranscriptDetail => {
            let first = params
                .get("source_first_seq")
                .and_then(Json::as_u64)
                .context("transcript detail is missing source_first_seq")?;
            let last = params
                .get("source_last_seq")
                .and_then(Json::as_u64)
                .context("transcript detail is missing source_last_seq")?;
            let max_bytes = params
                .get("max_bytes")
                .and_then(Json::as_u64)
                .map(|value| value as usize)
                .unwrap_or(crate::conversation::DETAIL_DEFAULT_MAX_BYTES)
                .clamp(
                    crate::conversation::DETAIL_MIN_BYTES,
                    crate::conversation::DETAIL_MAX_BYTES,
                );
            let record = session::load_record(session_id)?;
            serde_json::to_value(crate::conversation::detail_for_range(
                &record, first, last, max_bytes,
            )?)
            .context("serialize transcript detail")
        }
        DataRequestKind::ConversationExport => {
            let format = crate::conversation::ExportFormat::parse(
                params
                    .get("format")
                    .and_then(Json::as_str)
                    .unwrap_or("markdown"),
            )?;
            let record = session::load_record(session_id)?;
            let body = crate::conversation::export(&record, format)?;
            serde_json::to_value(FederatedConversationExport {
                content_type: format.content_type().to_string(),
                body_b64: base64::engine::general_purpose::STANDARD.encode(body),
            })
            .context("serialize conversation export")
        }
        DataRequestKind::SessionGit => {
            let limit = params
                .get("limit")
                .and_then(Json::as_u64)
                .map_or(default_commit_scan(), |limit| limit.min(500) as usize);
            let self_only = params
                .get("self_only")
                .and_then(Json::as_bool)
                .unwrap_or(false);
            let cache_key = format!("session-git:{session_id}:{limit}:{self_only}");
            let session_id_owned = session_id.to_string();
            let sync_writer = state.sync_writer.clone();
            let machine_id = state.machine_id.clone();
            let activity = tokio::runtime::Handle::current()
                .block_on(
                    state
                        .session_git_cache
                        .get_or_try(&cache_key, move || async move {
                            let descendants = if self_only {
                                Vec::new()
                            } else {
                                sync_writer
                                    .session_descendant_depths(&session_id_owned, &machine_id)
                                    .await
                                    .map_err(|error| {
                                        ApiError::internal(format!(
                                            "reading session descendants: {error:#}"
                                        ))
                                    })?
                            };
                            tokio::task::spawn_blocking(move || {
                                crate::attribution::git_activity_for_descendants(
                                    &session_id_owned,
                                    limit,
                                    descendants,
                                )
                            })
                            .await
                            .map_err(|error| {
                                ApiError::internal(format!("blocking task join: {error}"))
                            })?
                            .map_err(|error| ApiError::not_found(format!("{error:#}")))
                        }),
                )
                .map_err(|error| anyhow::anyhow!("{}", error.message))?;
            serde_json::to_value(activity.as_ref()).context("serialize session git activity")
        }
        DataRequestKind::Diff => {
            let response =
                build_session_diff_response(session_id, serde_json::from_value(params)?)?;
            serde_json::to_value(response).context("serialize diff")
        }
        DataRequestKind::TerminalSnapshot => {
            let record = session::load_record(session_id)?;
            serde_json::to_value(terminal_snapshot_response_for_record(&record))
                .context("serialize terminal snapshot")
        }
        DataRequestKind::ShareBrowse => {
            let share_id = params
                .get("share_id")
                .and_then(Json::as_str)
                .context("share browse missing share_id")?;
            let record = share::find_explicit_for_session(session_id, share_id)
                .or_else(|| share::find_explicit(share_id))
                .with_context(|| format!("share {share_id} not found on this machine"))?;
            let relative_path = params.get("path").and_then(Json::as_str).unwrap_or("");
            let items = share::scan_explicit_folder(&record, relative_path)?;
            serde_json::to_value(items).context("serialize share folder listing")
        }
        DataRequestKind::ShareView => {
            let share_id = params
                .get("share_id")
                .and_then(Json::as_str)
                .context("share view missing share_id")?;
            let record = share::find_explicit_for_session(session_id, share_id)
                .or_else(|| {
                    share::find_explicit_for_file_read(share_id).filter(|record| {
                        record.pending_attachment.is_none() || record.session_id == session_id
                    })
                })
                .with_context(|| format!("share {share_id} not found on this machine"))?;
            let relative_path = params.get("path").and_then(Json::as_str);
            let offset = params.get("offset").and_then(Json::as_u64).unwrap_or(0);
            let max_bytes = params
                .get("max_bytes")
                .and_then(Json::as_u64)
                .map(|value| value.clamp(1, REMOTE_SHARE_CHUNK_BYTES as u64) as usize);
            let chunk = if let Some(max_bytes) = max_bytes {
                share::read_explicit_file_chunk(&record, relative_path, offset, max_bytes)?
            } else {
                let content = share::read_explicit_file(&record, relative_path)?;
                let total_bytes = content.bytes.len() as u64;
                let start = offset.min(total_bytes) as usize;
                share::ShareFileChunk {
                    mime_type: content.mime_type,
                    bytes: content.bytes[start..].to_vec(),
                    offset: start as u64,
                    total_bytes,
                }
            };
            serde_json::to_value(FederatedShareChunk {
                mime_type: chunk.mime_type,
                bytes_b64: base64::engine::general_purpose::STANDARD.encode(chunk.bytes),
                offset: chunk.offset,
                total_bytes: Some(chunk.total_bytes),
            })
            .context("serialize share file")
        }
        DataRequestKind::SpawnPreview => {
            let body: SpawnPreviewBody =
                serde_json::from_value(params).context("decode spawn preview request")?;
            let outcome =
                preview_spawn_target(body).map_err(|error| anyhow::anyhow!(error.message))?;
            serde_json::to_value(outcome).context("serialize spawn preview")
        }
        DataRequestKind::WaitsOpen => {
            // the subject session need not live here: a wait runs where its
            // command runs, addressed at whatever session sleeps through it.
            // this is the one boolean the finish backstop fans out for.
            let now = crate::session::now_ms();
            let open = crate::commands::wait::waiting_on_purpose(session_id, now);
            let jobs = crate::commands::wait::open_waits_shown(session_id, now);
            Ok(serde_json::json!({ "open": open, "jobs": jobs }))
        }
    }
}

/// Execute one federation `command` against a local session via the
/// per-session control socket.
fn apply_local_command(session_id: &str, command: FedCommand) -> Result<()> {
    let socket = session::live_socket_path(session_id)?;
    match command {
        FedCommand::Send {
            text,
            enter,
            control_kind: FedSendKind::Command,
            ..
        } => {
            if enter {
                crate::share::validate_attachment_send(session_id, &text)?;
            }
            crate::control::command(crate::cli::CommandRequest {
                session: session_id.to_string(),
                machine: None,
                text,
                enter,
                wake_cold: false,
            })?;
        }
        FedCommand::Send {
            control_kind: FedSendKind::Send,
            ..
        } => bail!("federated send bypassed the canonical safe_send path"),
        FedCommand::Answer {
            text,
            enter,
            request_id,
        } => {
            if enter {
                crate::share::validate_attachment_send(session_id, &text)?;
            }
            crate::control::answer_with_request(
                crate::cli::AnswerRequest {
                    session: session_id.to_string(),
                    machine: None,
                    selection: AnswerSelection::Text(text),
                    enter,
                    wake_cold: false,
                },
                request_id,
            )?;
        }
        FedCommand::TermInput { bytes_b64 } => {
            crate::control::term_input(&socket, bytes_b64)?;
        }
        FedCommand::Slug { .. } => bail!("federated slug bypassed the canonical rename path"),
        FedCommand::CompactAt { .. } => {
            bail!("federated compact-at bypassed the canonical compact-at path")
        }
        FedCommand::Throttle { .. } => {
            bail!("federated throttle bypassed the canonical throttle path")
        }
        FedCommand::Pause { .. } => bail!("federated pause bypassed the canonical pause path"),
        FedCommand::Detach => bail!("federated detach bypassed the canonical detach path"),
        FedCommand::Withdraw { .. } => {
            bail!("federated withdraw bypassed the canonical withdraw path")
        }
    }
    Ok(())
}

/// What a coordinator takes from a `SessionSync`: which sessions are live and
/// their identity fields. A snapshot is due again only when this moves.
pub(super) fn session_sync_key(records: &[SessionRecord]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut identities: Vec<_> = records
        .iter()
        .map(|record| {
            (
                &record.id,
                &record.slug,
                &record.title,
                record.slug_pinned,
                &record.parent_id,
            )
        })
        .collect();
    identities.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    identities.hash(&mut hasher);
    hasher.finish()
}
