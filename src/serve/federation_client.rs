use super::*;

pub(super) fn server_frame_text(frame: &TungMessage) -> Result<std::borrow::Cow<'_, str>> {
    use std::io::Read;
    if let TungMessage::Binary(bytes) = frame {
        let mut text = String::new();
        flate2::read::GzDecoder::new(bytes.as_ref())
            .take(FEDERATION_WS_MAX_BYTES as u64 + 1)
            .read_to_string(&mut text)?;
        anyhow::ensure!(
            text.len() <= FEDERATION_WS_MAX_BYTES,
            "oversized federation snapshot"
        );
        return Ok(text.into());
    }
    Ok(frame.to_text()?.into())
}

/// drains outbound federation frames to the coordinator socket, bounding each flush by
/// FED_WRITE_STALL.
/// a coordinator that stops draining fills the OS send buffer, after which `tx.send` pends forever
/// on an
/// ESTABLISHED-but-dead socket; returning on the stall drops both receivers so
/// `participant_client_loop`
/// reconnects. control frames have priority at each frame boundary.
fn tung_frame_kind(msg: &TungMessage) -> &'static str {
    match msg {
        TungMessage::Text(_) => "text",
        TungMessage::Binary(_) => "binary",
        TungMessage::Ping(_) => "ping",
        TungMessage::Pong(_) => "pong",
        TungMessage::Close(_) => "close",
        TungMessage::Frame(_) => "frame",
    }
}

pub(super) async fn federation_writer_loop<S>(
    mut control_rx: tokio::sync::mpsc::Receiver<TungMessage>,
    mut bulk_rx: tokio::sync::mpsc::Receiver<TungMessage>,
    mut tx: S,
) -> FedWriterClose
where
    S: futures::Sink<TungMessage> + Unpin,
    S::Error: std::fmt::Display,
{
    loop {
        // sends, acknowledgements and heartbeats must not sit behind terminal snapshots or the
        // event stream;
        // one completed bulk write always yields back to this biased select.
        let msg = tokio::select! {
            biased;
            Some(msg) = control_rx.recv() => msg,
            Some(msg) = bulk_rx.recv() => msg,
            else => break,
        };
        let data_ack = if tracing::enabled!(tracing::Level::DEBUG) {
            match &msg {
                TungMessage::Text(text) => serde_json::from_str::<FedServerMsg>(text)
                    .ok()
                    .and_then(|frame| match frame {
                        FedServerMsg::DataAck { request_id, .. } => Some((request_id, text.len())),
                        _ => None,
                    }),
                _ => None,
            }
        } else {
            None
        };
        let frame_kind = tung_frame_kind(&msg);
        let frame_bytes = match &msg {
            TungMessage::Text(text) => text.len(),
            TungMessage::Binary(bytes) | TungMessage::Ping(bytes) | TungMessage::Pong(bytes) => {
                bytes.len()
            }
            TungMessage::Close(_) | TungMessage::Frame(_) => 0,
        };
        match federation_sink_send(&mut tx, msg, frame_bytes, frame_kind).await {
            Ok(elapsed) => {
                if let Some((request_id, frame_bytes)) = data_ack {
                    tracing::debug!(
                        request_id,
                        frame_bytes,
                        flush_us = elapsed.as_micros(),
                        "federation data trace: owner frame flushed"
                    );
                }
            }
            Err(fault) => return FedWriterClose::Flush(fault),
        }
    }
    FedWriterClose::Drained
}

enum SessionOutcome {
    Ended,
    /// authentication still gates every retry, but the peer record may be restored without a daemon
    /// restart.
    Kicked,
}

// filesystem capacity and owner records can block on an unhealthy volume: one sampler survives
// reconnects and
// the socket loop reads its latest completed sample.
fn participant_load_samples(
    state: AppState,
) -> watch::Receiver<Option<crate::machine::MachineLoad>> {
    let (sender, receiver) = watch::channel::<Option<crate::machine::MachineLoad>>(None);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(machine_sample::WINDOW_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_full: Option<Instant> = None;
        let mut last_stamp: Option<crate::windows::StateStamp> = None;
        loop {
            tokio::select! {
                _ = sender.closed() => return,
                _ = interval.tick() => {}
            }
            let full_due = last_full.is_none_or(|at| at.elapsed() >= machine_sample::INTERVAL);
            if full_due {
                let stamp = crate::windows::current_state_stamp();
                let load = tokio::select! {
                    _ = sender.closed() => return,
                    load = current_machine_load(&state) => load,
                };
                last_full = Some(Instant::now());
                last_stamp = stamp;
                // a failed sample keeps the last good one, whose age reports it stale; a published
                // None read as "no load".
                if let Some(load) = load {
                    sender.send_if_modified(|latest| {
                        if latest.as_ref().is_some_and(|previous| {
                            previous.sampled_at_ms == load.sampled_at_ms
                                && previous.windows == load.windows
                        }) {
                            return false;
                        }
                        *latest = Some(load);
                        true
                    });
                }
                continue;
            }
            let stamp = crate::windows::current_state_stamp();
            if stamp == last_stamp {
                continue;
            }
            last_stamp = stamp;
            let Some(mut latest) = sender.borrow().clone() else {
                continue;
            };
            let fresh = tokio::select! {
                _ = sender.closed() => return,
                fresh = current_local_windows(&state, stamp) => fresh,
            };
            if fresh != latest.windows {
                latest.windows = fresh;
                latest.sampled_at_ms = Some(events::now_ms());
                state.fleet_samples.invalidate();
                sender.send_replace(Some(latest));
            }
        }
    });
    receiver
}

/// dials the coordinator's `/federation`, sends a signed hello, streams local events, adopts
/// rotated tokens,
/// drains the offline queue and reconnects with backoff (60s cap). `network.json` is reloaded each
/// cycle.
pub(super) async fn participant_client_loop(
    state: AppState,
    network: Network,
    machine: Arc<crate::machine::Machine>,
) {
    let mut backoff = Backoff::new();
    let load_samples = participant_load_samples(state.clone());
    let mut current = network;
    // owner-side federated-read bounds live outside the reconnect cycle: detached DataRequest tasks
    // outlive a
    // coordinator restart, and a replacement connection must share their semaphore and in-flight
    // map or every
    // reconnect would admit fresh permits on top of the old work.
    let read_limits = FederatedReadLimits {
        bulk: Arc::new(tokio::sync::Semaphore::new(FED_DATA_CONCURRENCY)),
        metadata: Arc::new(tokio::sync::Semaphore::new(FED_METADATA_CONCURRENCY)),
        command_output: Arc::new(tokio::sync::Semaphore::new(FED_COMMAND_OUTPUT_CONCURRENCY)),
        session_view: Arc::new(tokio::sync::Semaphore::new(FED_SESSION_VIEW_CONCURRENCY)),
        inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
    };
    loop {
        match run_participant_session(
            &state,
            &current,
            &machine,
            &read_limits,
            &mut backoff,
            &load_samples,
        )
        .await
        {
            Ok(SessionOutcome::Ended) => {
                tracing::info!("federation client: session ended, reconnecting");
                backoff.reset();
            }
            Ok(SessionOutcome::Kicked) => {
                tracing::warn!(
                    "federation client: rejected by coordinator — reconnecting with backoff"
                );
            }
            Err(e) => {
                tracing::warn!("federation client: {e:#}");
            }
        }
        let was_connected = state.coordinator_link.borrow().0;
        if was_connected {
            state
                .coordinator_link
                .send_replace((false, crate::commands::federated::coordinator_link_now()));
        }
        // the uplink dropped: coordinator-pushed shares start their retained grace window now.
        let uplink = state
            .share_uplink_machine
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(uplink) = uplink {
            mark_retained_peer_shares_disconnected(&state, &uplink, crate::session::now_ms()).await;
        }
        let delay = backoff.next();
        tracing::info!("federation client: reconnecting in {:?}", delay);
        tokio::time::sleep(delay).await;
        match Network::load() {
            Ok(Some(net)) => current = net,
            Ok(None) => {
                tracing::info!("federation client: network.json gone — stopping");
                return;
            }
            Err(e) => tracing::warn!("federation client: reload network.json failed: {e:#}"),
        }
    }
}

async fn run_participant_session(
    state: &AppState,
    network: &Network,
    machine: &Arc<crate::machine::Machine>,
    read_limits: &FederatedReadLimits,
    reconnect_backoff: &mut Backoff,
    load_samples: &watch::Receiver<Option<crate::machine::MachineLoad>>,
) -> Result<SessionOutcome> {
    let retained = Arc::clone(&state.retained_peer_shares);
    let share_digests = tokio::task::spawn_blocking(move || {
        // a retained list with a running grace period may disappear during the handshake.
        let expires = disconnected_share_retention_ms().is_some();
        retained
            .blocking_read()
            .iter()
            .filter(|(_, entry)| !expires || entry.disconnected_at_ms.is_none())
            .map(|(owner, entry)| (owner.clone(), share_digest(entry.shares.values())))
            .collect::<ShareDigests>()
    })
    .await?;
    // prefer a cached LAN route with a short dial budget; the tailnet URL is the final fallback.
    let mut candidates: Vec<(String, Duration)> = network
        .coordinator_lan_routes()
        .iter()
        .map(|base| (federation_ws_url(base), federation::LAN_DIAL_TIMEOUT))
        .collect();
    candidates.push((
        federation_ws_url(&network.coordinator_url),
        FED_HANDSHAKE_TIMEOUT,
    ));
    let mut dial_error = String::from("no coordinator route available");
    let mut ws = None;
    for (ws_url, budget) in &candidates {
        let mut ws_config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
        ws_config.max_message_size = Some(FEDERATION_WS_MAX_BYTES);
        ws_config.max_frame_size = Some(FEDERATION_WS_MAX_BYTES);
        // disable Nagle: federation carries terminal keystrokes.
        let attempt = tokio_tungstenite::connect_async_with_config(ws_url, Some(ws_config), true);
        match tokio::time::timeout(*budget, attempt).await {
            Ok(Ok((socket, _))) => {
                ws = Some(socket);
                break;
            }
            Ok(Err(error)) => dial_error = format!("dial {ws_url}: {error}"),
            Err(_) => dial_error = format!("dial {ws_url}: timed out"),
        }
    }
    let Some(ws) = ws else {
        bail!("{dial_error}");
    };
    let (mut tx, mut rx) = ws.split();

    // the hello carries this machine's identity, the bearer and local resume cursors, signed over
    // the
    // canonical challenge (machine_id:token:signed_at_ms) with this machine's ed25519 key.
    let resume = participant_resume_cursors().unwrap_or_default();
    let signed_at_ms = events::now_ms();
    let signature = machine
        .keypair
        .sign(&federation::hello_signing_payload(
            machine.id(),
            network.machine_token.expose(),
            signed_at_ms,
        ))
        .context("sign federation hello")?;
    let mut load_rx = load_samples.clone();
    let hello = FedClientMsg::Hello {
        machine: Box::new(MachineSummary {
            id: machine.id().to_string(),
            label: machine.label().to_string(),
            hostname: machine.hostname.clone(),
            pubkey: machine.keypair.public.clone(),
            session_prefix: machine.session_prefix().to_string(),
            session_prefix_locked: crate::session_id::sequence_started(machine.session_prefix())?,
            team_machine_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            load: load_rx.borrow_and_update().clone(),
            retention: Some(crate::retention::report_snapshot()),
        }),
        token: network.machine_token.expose().to_string(),
        protocol_version: federation::FEDERATION_PROTOCOL_CURRENT,
        protocol_min_supported: federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
        signed_at_ms,
        signature,
        event_seq_mode: FedEventSeqMode::RawEventLine,
        resume_from: resume,
        share_digests,
    };
    tx.send(TungMessage::Text(serde_json::to_string(&hello)?.into()))
        .await
        .context("send hello")?;

    // a kick rejects this connection; the reconnect loop keeps authenticating with bounded backoff
    // so an
    // operator can restore the peer without restarting its daemon.
    let Ok(ack) = tokio::time::timeout(FED_HANDSHAKE_TIMEOUT, rx.next()).await else {
        bail!("no hello_ack from coordinator within {FED_HANDSHAKE_TIMEOUT:?}");
    };
    let mut resume_from = match ack {
        Some(Ok(frame)) => {
            match serde_json::from_str::<FedServerMsg>(&server_frame_text(&frame)?) {
                Ok(FedServerMsg::HelloAck {
                    network_id,
                    protocol_version,
                    protocol_min_supported,
                    resume_from,
                    coordinator_lan,
                }) => {
                    if !federation::federation_protocols_overlap(
                        federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
                        federation::FEDERATION_PROTOCOL_CURRENT,
                        protocol_min_supported,
                        protocol_version,
                    ) {
                        tracing::warn!(
                            "federation client: incompatible protocol: peer supports v{}..=v{}, coordinator supports v{}..=v{}",
                            federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
                            federation::FEDERATION_PROTOCOL_CURRENT,
                            protocol_min_supported,
                            protocol_version,
                        );
                        return Ok(SessionOutcome::Kicked);
                    }
                    if let Err(error) = federation::note_coordinator_lan_advertisement(
                        &network.coordinator_url,
                        &coordinator_lan,
                    ) {
                        tracing::warn!(
                            "federation client: cache coordinator LAN failed: {error:#}"
                        );
                    }
                    tracing::info!("federation client: joined network {network_id}");
                    state
                        .coordinator_link
                        .send_replace((true, crate::commands::federated::coordinator_link_now()));
                    // reaching hello_ack proves the route and credentials work; forget older failures
                    // so a transient reset
                    // reconnects in 1s instead of the stale 60s cap.
                    reconnect_backoff.reset();
                    resume_from
                }
                Ok(FedServerMsg::Kick { reason }) => {
                    tracing::warn!("federation client: coordinator rejected hello — {reason}");
                    return Ok(SessionOutcome::Kicked);
                }
                other => bail!("expected hello_ack, got {other:?}"),
            }
        }
        other => bail!("no hello_ack from coordinator: {other:?}"),
    };

    let queued = OfflineQueue::drain_all().unwrap_or_default();
    for ev in queued {
        if ev.seq <= resume_from.get(&ev.session_id).copied().unwrap_or(0) {
            let _ = OfflineQueue::ack(&ev.session_id, ev.seq);
            continue;
        }
        let frame = FedClientMsg::Event {
            machine_id: machine.id().to_string(),
            session_id: ev.session_id.clone(),
            seq: ev.seq,
            event: ev.event.clone(),
        };
        tx.send(TungMessage::Text(serialize_fed_client_msg(&frame)?.into()))
            .await
            .context("flush queued event")?;
        resume_from
            .entry(ev.session_id.clone())
            .and_modify(|seq| *seq = (*seq).max(ev.seq))
            .or_insert(ev.seq);
        let _ = OfflineQueue::ack(&ev.session_id, ev.seq);
    }

    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<FedClientMsg>(256);
    let plugin_feed = tokio::spawn({
        let writer = Arc::clone(&state.sync_writer);
        let machine = Arc::clone(machine);
        let link = event_tx.clone();
        async move {
            writer
                .feed_plugins(
                    link,
                    |row| row.machine_id == machine.id(),
                    |row| FedClientMsg::PluginValue { row: Box::new(row) },
                )
                .await;
        }
    });
    let tailer_machine = Arc::clone(machine);
    let tailer = tokio::spawn(participant_event_tailer(
        tailer_machine,
        event_tx,
        resume_from,
        state.participant_identity_notify.clone(),
    ));

    // keep command traffic independent from terminal snapshots and event replication.
    let (control_tx, control_rx) = tokio::sync::mpsc::channel::<TungMessage>(64);
    let (bulk_tx, bulk_rx) = tokio::sync::mpsc::channel::<TungMessage>(256);
    let mut writer = tokio::spawn(federation_writer_loop(control_rx, bulk_rx, tx));
    let mut sent_alerts = HashMap::new();
    flush_pending_coordinator_alerts(&control_tx, machine.id(), &mut sent_alerts).await?;
    flush_pending_coordinator_inbox(&control_tx, machine.id()).await?;

    // awaiting bulk backpressure here preserves event order without blocking the receive loop.
    let event_out = bulk_tx.clone();
    let mut event_writer = tokio::spawn(async move {
        while let Some(frame) = event_rx.recv().await {
            if let Ok(text) = serialize_fed_client_msg(&frame)
                && event_out
                    .send(TungMessage::Text(text.into()))
                    .await
                    .is_err()
            {
                break;
            }
        }
    });

    // commands execute on one ordered lane (shared with TermCtl, so attach, input and detach never
    // reorder);
    // data operations run concurrently under a bound so a slow transcript cannot
    // head-of-line-block.
    let fed_term_clients: FedTermClientMap = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel::<FedServerMsg>(64);
    let cmd_out = control_tx.clone();
    // a terminal's byte stream is the highest-volume thing this machine sends: ordering belongs to
    // the ops on the
    // command lane, but the bytes an attached client receives ride the bulk lane so acks never
    // queue behind them.
    let cmd_stream = bulk_tx.clone();
    let cmd_state = state.clone();
    let cmd_terms = Arc::clone(&fed_term_clients);
    let cmd_machine_id = machine.id().to_string();
    let command_worker = tokio::spawn(async move {
        while let Some(msg) = cmd_rx.recv().await {
            handle_fed_command_frame(
                &cmd_state,
                &cmd_machine_id,
                &cmd_out,
                &cmd_stream,
                &cmd_terms,
                msg,
            )
            .await;
        }
    });

    let mut last_inbound = Instant::now();
    // a sleep inside select restarts on every inbound frame, so a busy link could starve load
    // samples.
    let heartbeat_budget_ms = federation::PEER_OFFLINE_MS / 3;
    let heartbeat_ms = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snapshot| snapshot.engine.as_ref()?.value.network.heartbeat_ms)
        .map_or(heartbeat_budget_ms, |ms| {
            u64::from(ms.get()).min(heartbeat_budget_ms)
        });
    let heartbeat_period = Duration::from_millis(heartbeat_ms);
    let mut heartbeat = tokio::time::interval(heartbeat_period);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.reset();
    let mut load_stream_open = true;
    let result: Result<SessionOutcome> = loop {
        tokio::select! {
            msg = rx.next() => {
                if matches!(msg, Some(Ok(_))) {
                    last_inbound = Instant::now();
                }
                match msg {
                    Some(Ok(frame @ (TungMessage::Text(_) | TungMessage::Binary(_)))) => {
                        let t = match server_frame_text(&frame) {
                            Ok(text) => text,
                            Err(error) => break Err(error),
                        };
                        let parse_started = Instant::now();
                        if let Ok(server_msg) = serde_json::from_str::<FedServerMsg>(&t) {
                            if let FedServerMsg::AuthorizedDataRequest {
                                request_id,
                                session_id,
                                kind,
                                ..
                            } = &server_msg
                            {
                                tracing::debug!(
                                    request_id,
                                    session_id,
                                    kind = ?kind,
                                    frame_bytes = t.len(),
                                    deserialize_us = parse_started.elapsed().as_micros(),
                                    "federation data trace: owner request deserialized"
                                );
                            }
                            let frame_action = dispatch_fed_server_frame(
                                state,
                                &control_tx,
                                &bulk_tx,
                                &cmd_tx,
                                read_limits,
                                server_msg,
                            )
                            .await;
                            match frame_action {
                                FrameAction::Continue => {}
                                FrameAction::Kicked => break Ok(SessionOutcome::Kicked),
                            }
                        }
                    }
                    Some(Ok(TungMessage::Close(_))) | None => break Ok(SessionOutcome::Ended),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break Err(anyhow::anyhow!("federation recv: {e}")),
                }
            }
            writer_close = &mut writer => {
                break match writer_close {
                    Ok(close) => {
                        if let FedWriterClose::Flush(fault) = &close {
                            tracing::warn!(
                                direction = "participant-to-coordinator",
                                local_machine = %machine.id(),
                                coordinator_origin = ?reqwest::Url::parse(&network.coordinator_url)
                                    .ok()
                                    .map(|url| url.origin().ascii_serialization()),
                                fault = fault.label(),
                                frame_kind = fault.frame_kind,
                                frame_bytes = fault.frame_bytes,
                                elapsed_ms = fault.elapsed.as_millis(),
                                budget_ms = fault.budget.as_millis(),
                                error = %fault.error,
                                "federation writer: outbound flush failed"
                            );
                        }
                        Err(anyhow::anyhow!("{}", close.close_reason("federation writer")))
                    }
                    Err(_) => Err(anyhow::anyhow!("federation writer task failed")),
                };
            }
            _ = &mut event_writer => {
                break Err(anyhow::anyhow!("federation event writer closed"));
            }
            _ = tokio::time::sleep(FED_COORDINATOR_SILENCE.saturating_sub(last_inbound.elapsed())) => {
                break Err(anyhow::anyhow!(
                    "coordinator silent for {FED_COORDINATOR_SILENCE:?}"
                ));
            }
            _ = state.participant_alert_notify.notified() => {
                if let Err(error) = flush_pending_coordinator_alerts(
                    &control_tx,
                    machine.id(),
                    &mut sent_alerts,
                ).await {
                    break Err(error.context("flush newly queued coordinator alert"));
                }
                if let Err(error) = flush_pending_coordinator_inbox(
                    &control_tx,
                    machine.id(),
                ).await {
                    break Err(error.context("flush newly queued coordinator inbox item"));
                }
            }
            _ = async {
                tokio::select! {
                    _ = heartbeat.tick() => {}
                    changed = load_rx.changed(), if load_stream_open => {
                        load_stream_open = changed.is_ok();
                        if load_stream_open {
                            heartbeat.reset();
                        } else {
                            heartbeat.tick().await;
                        }
                    }
                }
            } => {
                if let Err(error) = flush_pending_coordinator_alerts(
                    &control_tx,
                    machine.id(),
                    &mut sent_alerts,
                ).await {
                    break Err(error.context("flush pending coordinator alerts"));
                }
                if let Err(error) = flush_pending_coordinator_inbox(
                    &control_tx,
                    machine.id(),
                ).await {
                    break Err(error.context("flush pending coordinator inbox item"));
                }
                let ping = FedClientMsg::Ping {
                    ts_ms: events::now_ms(),
                    load: load_rx.borrow_and_update().clone().map(Box::new),
                    retention: Some(Box::new(crate::retention::report_snapshot())),
                };
                if let Ok(text) = serde_json::to_string(&ping)
                    && control_tx.send(TungMessage::Text(text.into())).await.is_err()
                {
                    break Err(anyhow::anyhow!("federation ping failed"));
                }
            }
        }
    };
    tailer.abort();
    plugin_feed.abort();
    event_writer.abort();
    command_worker.abort();
    writer.abort();
    // the coordinator connection is gone: detach every federated terminal client's viewport so
    // local PTYs renegotiate;
    // clients re-attach through the coordinator's watchdog.
    {
        let mut map = fed_term_clients.lock().await;
        for (_client_id, client) in map.drain() {
            teardown_fed_term_client(client).await;
        }
    }
    result
}

pub(super) fn serialize_fed_client_msg(frame: &FedClientMsg) -> serde_json::Result<String> {
    let mut value = serde_json::to_value(frame)?;
    if matches!(
        frame,
        FedClientMsg::SessionStart { .. }
            | FedClientMsg::SessionSync { .. }
            | FedClientMsg::Event { .. }
            | FedClientMsg::Alert { .. }
            | FedClientMsg::ShareSync { .. }
            | FedClientMsg::PluginValue { .. }
            | FedClientMsg::InboxItem { .. }
    ) {
        crate::redaction::redact_json_value(&mut value);
    }
    Ok(value.to_string())
}

async fn flush_pending_coordinator_alerts(
    outbound: &tokio::sync::mpsc::Sender<TungMessage>,
    machine_id: &str,
    sent: &mut HashMap<String, Instant>,
) -> Result<()> {
    for pending in crate::commands::alert::pending_for_coordinator()? {
        // the attempt bound is read from disk, so a reconnect cannot hand this alert a fresh
        // budget.
        if sent
            .get(&pending.id)
            .is_some_and(|sent_at| sent_at.elapsed() < Duration::from_secs(5 * 60))
        {
            continue;
        }
        let count = pending.attempts;
        // an alert never confirmed after this many tries is a broken route: keep a durable marker,
        // say so once, stop.
        if count >= crate::commands::alert::MAX_COORDINATOR_ATTEMPTS {
            let marker = crate::commands::alert::abandon_coordinator_delivery(
                &pending.id,
                &pending.request,
            )?;
            tracing::error!(
                alert_id = pending.id,
                attempts = count,
                "gave up delivering an alert to the coordinator; kept at {}",
                marker.display()
            );
            let local = crate::commands::alert::AlertRequest {
                require_coordinator: false,
                title: "Team Machine alert undelivered".to_string(),
                message: format!(
                    "An alert could not be confirmed by the coordinator after {count} attempts and has been kept at {}. Original: {}",
                    marker.display(),
                    pending.request.message.trim(),
                ),
                tier: crate::commands::alert::AlertTier::Strong,
                // delivered straight to this machine; never re-enters the coordinator queue it
                // reports a failure to reach.
                severity: None,
                reference: None,
                session_id: pending.request.session_id.clone(),
                session_label: pending.request.session_label.clone(),
                machine: pending.request.machine.clone(),
                project: pending.request.project.clone(),
            };
            // a blocking sound would stop the heartbeats that keep the coordinator connection
            // alive.
            tokio::task::spawn_blocking(move || {
                crate::commands::alert::deliver_on_this_machine(&local);
            });
            sent.remove(&pending.id);
            continue;
        }
        // count the attempt before sending: crediting only success would let an always-failing send
        // loop for free.
        crate::commands::alert::record_coordinator_attempt(&pending.id)?;
        let frame = FedClientMsg::Alert {
            machine_id: machine_id.to_string(),
            alert_id: pending.id.clone(),
            request: pending.request,
        };
        outbound
            .send(TungMessage::Text(serialize_fed_client_msg(&frame)?.into()))
            .await
            .context("send supervisor alert to coordinator")?;
        sent.insert(pending.id, Instant::now());
    }
    Ok(())
}

async fn flush_pending_coordinator_inbox(
    outbound: &tokio::sync::mpsc::Sender<TungMessage>,
    machine_id: &str,
) -> Result<()> {
    for item in crate::inbox::pending_for_coordinator()? {
        let frame = FedClientMsg::InboxItem {
            machine_id: machine_id.to_string(),
            item: Box::new(item),
        };
        outbound
            .send(TungMessage::Text(serialize_fed_client_msg(&frame)?.into()))
            .await
            .context("send inbox item to coordinator")?;
    }
    Ok(())
}

/// watches every live session's `events.jsonl` and pushes each new row to `event_tx`; when the
/// channel is closed
/// events go to the offline queue instead.
async fn participant_event_tailer(
    machine: Arc<crate::machine::Machine>,
    event_tx: tokio::sync::mpsc::Sender<FedClientMsg>,
    resume_from: HashMap<String, u64>,
    identity_notify: Arc<tokio::sync::Notify>,
) {
    let mut offsets: HashMap<String, u64> = HashMap::new();
    let mut event_line_seqs: HashMap<String, u64> = HashMap::new();
    let mut summary_offsets: HashMap<String, u64> = HashMap::new();
    let mut item_sources = HashMap::new();
    let mut summary_previews: HashMap<String, Option<SummaryPreview>> = HashMap::new();
    let mut announced: HashSet<String> = HashSet::new();
    let mut announced_models: HashMap<String, Option<String>> = HashMap::new();
    let mut announced_retained_starts: HashMap<String, u64> = HashMap::new();
    let mut announced_slugs: HashMap<String, Option<String>> = HashMap::new();
    let mut announced_titles: HashMap<String, Option<String>> = HashMap::new();
    let mut announced_slug_pinned: HashMap<String, bool> = HashMap::new();
    let mut announced_parent_ids: HashMap<String, Option<String>> = HashMap::new();
    let mut announced_settings: HashMap<String, OwnerSettings> = HashMap::new();
    let mut identity_refresh_due: HashMap<String, Instant> = HashMap::new();
    let mut last_shares: Option<Vec<ShareItem>> = None;
    // the store directory's mtime moves on every share write, so an unchanged generation skips
    // re-reading.
    let mut last_share_generation: Option<u128> = None;
    // the share list goes out on connect and on change only: a frame on a live link is never lost
    // and this tailer is
    // rebuilt per connection.
    let mut next_share_sync = Instant::now();
    // a fresh connection announces every session anyway.
    let mut next_session_sync = Instant::now() + SESSION_SYNC_GAP;
    let mut last_session_sync_key: Option<u64> = None;
    let mut next_periodic_session_sync = Instant::now() + UNCHANGED_RESYNC_GAP;
    let mut interval = time::interval(Duration::from_millis(1000));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = identity_notify.notified() => {}
        }
        let records = match tokio::task::spawn_blocking(|| {
            session::list_stored_live_records(ScopeFilter {
                scope: None,
                all_scopes: true,
                include_exited: false,
            })
            .map(|mut records| {
                crate::pause::enrich_owned(&mut records);
                records
            })
        })
        .await
        {
            Ok(Ok(r)) => r,
            _ => continue,
        };
        let live_ids: HashSet<String> = records.iter().map(|record| record.id.clone()).collect();
        for session_id in ended_announced_sessions(&mut announced, &live_ids) {
            offsets.remove(&session_id);
            event_line_seqs.remove(&session_id);
            summary_offsets.remove(&session_id);
            summary_previews.remove(&session_id);
            announced_models.remove(&session_id);
            announced_retained_starts.remove(&session_id);
            announced_slugs.remove(&session_id);
            announced_titles.remove(&session_id);
            announced_slug_pinned.remove(&session_id);
            announced_parent_ids.remove(&session_id);
            announced_settings.remove(&session_id);
            identity_refresh_due.remove(&session_id);
            item_sources.remove(&session_id);
            let exit_record = session::load_record_readonly(&session_id).ok();
            if let Some(record) = exit_record.as_ref()
                && !forward_participant_timeline_items(machine.id(), &event_tx, record).await
            {
                return;
            }
            let code = participant_session_exit_code(&session_id).await;
            let frame = FedClientMsg::SessionExit {
                machine_id: machine.id().to_string(),
                session_id,
                code,
            };
            if event_tx.send(frame).await.is_err() {
                return;
            }
        }
        // repair pass: re-offer every live session so a `SessionStart` the coordinator never
        // accepted is not a permanent
        // disappearance. not gated on the set changing: the lost frames look identical from the
        // peer's side.
        let session_sync_due = Instant::now() >= next_session_sync && {
            next_session_sync = Instant::now() + SESSION_SYNC_GAP;
            let key = session_sync_key(&records);
            let due =
                last_session_sync_key != Some(key) || Instant::now() >= next_periodic_session_sync;
            if due {
                last_session_sync_key = Some(key);
                next_periodic_session_sync = Instant::now() + UNCHANGED_RESYNC_GAP;
            }
            due
        };
        if session_sync_due {
            let snapshot = records.clone();
            let sessions = tokio::task::spawn_blocking(move || {
                snapshot
                    .into_iter()
                    .map(|mut session| {
                        // enrich like the announce path: a backfilled mirror must not be degraded.
                        session::enrich_latest_summary(&mut session);
                        session::enrich_session_list_from_events(&mut session);
                        session::enrich_pty_retention(&mut session);
                        session
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            let frame = FedClientMsg::SessionSync {
                machine_id: machine.id().to_string(),
                sessions,
            };
            if event_tx.send(frame).await.is_err() {
                return;
            }
        }
        for record in records {
            // announce new sessions, then periodically refresh their runtime identity: retry
            // unknowns quickly and known
            // identities cheaply, and never publish a known -> unknown regression.
            let first_announcement = announced.insert(record.id.clone());
            let slug_changed = announced_slugs
                .get(&record.id)
                .map(|s| s != &record.slug)
                .unwrap_or(true);
            let title_changed = announced_titles
                .get(&record.id)
                .map(|t| t != &record.title)
                .unwrap_or(true);
            let pinned_changed = announced_slug_pinned
                .get(&record.id)
                .map(|p| p != &record.slug_pinned)
                .unwrap_or(true);
            let parent_changed = announced_parent_ids
                .get(&record.id)
                .map(|parent| parent != &record.parent_id)
                .unwrap_or(true);
            let settings_changed = announced_settings
                .get(&record.id)
                .is_none_or(|settings| *settings != OwnerSettings::of(&record));
            let identity_changed = slug_changed
                || title_changed
                || pinned_changed
                || parent_changed
                || settings_changed;
            let refresh_due = identity_refresh_due
                .get(&record.id)
                .is_none_or(|due| Instant::now() >= *due);
            if first_announcement || identity_changed || refresh_due {
                let mut session = record.clone();
                session::enrich_latest_summary(&mut session);
                // durable records omit read-time identity such as the current model; enrich like
                // local list views or every
                // peer model stays blank until a later event carries one.
                session::enrich_session_list_from_events(&mut session);
                session::enrich_pty_retention(&mut session);
                if first_announcement {
                    summary_previews.insert(record.id.clone(), session.latest_summary.clone());
                }
                let previous_model = announced_models.get(&record.id);
                let retention_changed = announced_retained_starts
                    .get(&record.id)
                    .is_none_or(|start| *start != session.pty_retained_start_offset);
                let enriched_identity_changed = announced_slugs
                    .get(&record.id)
                    .map(|s| s != &session.slug)
                    .unwrap_or(true)
                    || announced_titles
                        .get(&record.id)
                        .map(|t| t != &session.title)
                        .unwrap_or(true)
                    || announced_slug_pinned
                        .get(&record.id)
                        .map(|p| p != &session.slug_pinned)
                        .unwrap_or(true)
                    || announced_parent_ids
                        .get(&record.id)
                        .map(|parent| parent != &session.parent_id)
                        .unwrap_or(true);
                if first_announcement
                    || identity_changed
                    || enriched_identity_changed
                    || retention_changed
                    || should_publish_runtime_identity(
                        first_announcement,
                        previous_model,
                        session.model.as_deref(),
                    )
                {
                    announced_models.insert(record.id.clone(), session.model.clone());
                    announced_retained_starts
                        .insert(record.id.clone(), session.pty_retained_start_offset);
                    announced_slugs.insert(record.id.clone(), session.slug.clone());
                    announced_titles.insert(record.id.clone(), session.title.clone());
                    announced_slug_pinned.insert(record.id.clone(), session.slug_pinned);
                    announced_parent_ids.insert(record.id.clone(), session.parent_id.clone());
                    announced_settings.insert(record.id.clone(), OwnerSettings::of(&record));
                    let frame = FedClientMsg::SessionStart {
                        machine_id: machine.id().to_string(),
                        session: Box::new(session.clone()),
                    };
                    if event_tx.send(frame).await.is_err() {
                        return;
                    }
                }
                let retry_after = if session::is_resolved_runtime_model(session.model.as_deref()) {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(3)
                };
                identity_refresh_due.insert(record.id.clone(), Instant::now() + retry_after);
            }
            if let Ok(path) = chunks::chunks_path(&record.scope, &record.id) {
                let offset = summary_offsets.entry(record.id.clone()).or_insert(0);
                if let Some((next_offset, latest)) = read_new_summary_preview(&path, *offset).await
                {
                    *offset = next_offset;
                    if let Some(latest_summary) = latest {
                        let summary_changed = match summary_previews.get(&record.id) {
                            Some(previous) => previous.as_ref() != Some(&latest_summary),
                            None => true,
                        };
                        summary_previews.insert(record.id.clone(), Some(latest_summary.clone()));
                        if summary_changed {
                            let event = serde_json::json!({
                                "kind": "summary_preview",
                                "ts_ms": latest_summary.ts_ms,
                                "latest_summary": latest_summary,
                            });
                            if !forward_participant_event(
                                machine.id(),
                                &event_tx,
                                &record.id,
                                0,
                                event,
                            )
                            .await
                            {
                                return;
                            }
                        }
                    }
                }
            }
            let offset = offsets.entry(record.id.clone()).or_insert(0);
            let line_seq = event_line_seqs.entry(record.id.clone()).or_insert(0);
            let resume_seq = resume_from.get(&record.id).copied().unwrap_or(0);
            let new_rows = read_new_event_rows(
                &record.events_path,
                *offset,
                *line_seq,
                parse_federated_event,
            )
            .await;
            if let Some((next_offset, next_line_seq, rows)) = new_rows {
                *offset = next_offset;
                *line_seq = next_line_seq;
                for (event_seq, mut row) in rows {
                    if event_seq <= resume_seq {
                        continue;
                    }
                    if record.harness.has_conversation_turns()
                        && row.get("kind").and_then(Json::as_str) == Some("activity")
                        && row.get("type").and_then(Json::as_str) == Some("assistant_message")
                        && row.get("ts_ms").and_then(Json::as_u64).is_some()
                        && row
                            .get("text")
                            .and_then(Json::as_str)
                            .is_some_and(crate::projection::has_markdown_attachment_candidate)
                    {
                        let owner = record.clone();
                        let mut value = row.clone();
                        if let Ok(projected) = tokio::task::spawn_blocking(move || {
                            project_participant_event_row(&owner, event_seq, &mut value);
                            value
                        })
                        .await
                        {
                            row = projected;
                        }
                    }
                    if !forward_participant_event(
                        machine.id(),
                        &event_tx,
                        &record.id,
                        event_seq,
                        row,
                    )
                    .await
                    {
                        return;
                    }
                }
            }
            let source = crate::projection::TimelineItemSources::of(&record);
            let previous = item_sources.insert(record.id.clone(), source);
            if (previous.is_some() || source != Default::default())
                && previous != Some(source)
                && !forward_participant_timeline_items(machine.id(), &event_tx, &record).await
            {
                return;
            }
        }
        if Instant::now() >= next_share_sync {
            next_share_sync = Instant::now() + SITES_RECONCILE_GAP;
            let observed = tokio::task::spawn_blocking(share::explicit_store_generation)
                .await
                .unwrap_or_default();
            if last_shares.is_some() && observed.is_some() && observed == last_share_generation {
                continue;
            }
            let (shares, generation) = tokio::task::spawn_blocking(|| {
                let generation = share::explicit_store_generation();
                let mut items: Vec<ShareItem> = share::read_all_explicit()
                    .into_iter()
                    .map(|record| record.as_item())
                    .collect();
                items.sort_by(|a, b| a.share_id.cmp(&b.share_id));
                (items, generation)
            })
            .await
            .unwrap_or_default();
            last_share_generation = generation;
            if last_shares.as_ref() != Some(&shares) {
                last_shares = Some(shares.clone());
                if event_tx
                    .send(FedClientMsg::ShareSync {
                        machine_id: machine.id().to_string(),
                        shares,
                    })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

fn should_publish_runtime_identity(
    first_announcement: bool,
    previous_model: Option<&Option<String>>,
    incoming_model: Option<&str>,
) -> bool {
    if first_announcement {
        return true;
    }
    if !session::is_resolved_runtime_model(incoming_model) {
        return false;
    }
    previous_model.and_then(|model| model.as_deref()) != incoming_model
}

fn ended_announced_sessions(
    announced: &mut HashSet<String>,
    live_ids: &HashSet<String>,
) -> Vec<String> {
    let mut ended = announced
        .iter()
        .filter(|session_id| !live_ids.contains(*session_id))
        .cloned()
        .collect::<Vec<_>>();
    ended.sort();
    for session_id in &ended {
        announced.remove(session_id);
    }
    ended
}

async fn participant_session_exit_code(session_id: &str) -> i32 {
    let id = session_id.to_string();
    tokio::task::spawn_blocking(move || {
        session::load_record(&id)
            .map(|record| participant_record_exit_code(&record))
            .unwrap_or(1)
    })
    .await
    .unwrap_or(1)
}

fn participant_record_exit_code(record: &SessionRecord) -> i32 {
    record
        .exit_code
        .or_else(|| session_end_code_from_events(&record.events_path))
        .unwrap_or(1)
}

fn session_end_code_from_events(path: &FsPath) -> Option<i32> {
    events::read_all(path).ok().and_then(|events| {
        events.into_iter().rev().find_map(|event| match event {
            Event::SessionEnd { exit_code, .. } => Some(exit_code),
            _ => None,
        })
    })
}

pub(super) async fn read_new_summary_preview(
    path: &FsPath,
    offset: u64,
) -> Option<(u64, Option<SummaryPreview>)> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    let size = meta.len();
    let truncated = size < offset;
    let start = if truncated { 0 } else { offset };
    if size <= start {
        return truncated.then_some((size, None));
    }
    let slice = read_range(path, start, size).await.ok()?;
    let text = String::from_utf8_lossy(&slice);
    let mut consumed = start;
    let mut saw_complete_line = false;
    let mut latest = None;
    for (idx, line) in split_lines(&text) {
        saw_complete_line = true;
        consumed = start + idx as u64;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(chunk) = serde_json::from_str::<SummaryChunk>(line) {
            latest = Some(SummaryPreview::from_chunk(&chunk));
        }
    }
    saw_complete_line.then_some((consumed, latest))
}

async fn forward_participant_timeline_items(
    machine_id: &str,
    event_tx: &tokio::sync::mpsc::Sender<FedClientMsg>,
    record: &SessionRecord,
) -> bool {
    let record = record.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let mut items = crate::projection::read_timeline_items(&record)?;
        if !items.is_empty() {
            let cursor = resolve_event_file_cursor(&record.events_path, None)?;
            let rows = events::read_indexed_tail_through(
                &record.events_path,
                cursor.offset,
                cursor.line_seq,
                TIMELINE_MAX_TAIL_LINES,
                TIMELINE_MAX_TAIL_BYTES,
            )?;
            crate::projection::anchor_timeline_items(&mut items, &rows);
            items.sort_by(crate::projection::compare_timeline_entries);
        }
        Ok((record.id, items))
    })
    .await;
    let (session_id, mut items) = match result {
        Ok(Ok(result)) => result,
        error => {
            tracing::warn!("cannot forward chat timeline items: {error:?}");
            return false;
        }
    };
    let first = items
        .len()
        .saturating_sub(crate::projection::MESSAGE_MIRROR_WINDOW as usize);
    items.drain(..first);
    let frame = FedClientMsg::Event {
        machine_id: machine_id.to_string(),
        session_id,
        seq: 0,
        event: serde_json::json!({ "kind": "timeline_items", "items": items }),
    };
    event_tx.send(frame).await.is_ok()
}

pub(super) fn project_participant_event_row(
    record: &SessionRecord,
    event_seq: u64,
    row: &mut Json,
) {
    if !record.harness.has_conversation_turns()
        || row.get("kind").and_then(Json::as_str) != Some("activity")
        || row.get("type").and_then(Json::as_str) != Some("assistant_message")
    {
        return;
    }
    let Some(ts_ms) = row.get("ts_ms").and_then(Json::as_u64) else {
        return;
    };
    let Some(text) = row.get("text").and_then(Json::as_str) else {
        return;
    };
    if !crate::projection::has_markdown_attachment_candidate(text) {
        return;
    }
    let mut projected = text.to_string();
    crate::projection::project_markdown_attachments(record, event_seq, ts_ms, &mut projected);
    row["text"] = Json::String(projected);
}

async fn forward_participant_event(
    machine_id: &str,
    event_tx: &tokio::sync::mpsc::Sender<FedClientMsg>,
    session_id: &str,
    seq: u64,
    event: Json,
) -> bool {
    let mut event = event;
    crate::redaction::redact_json_value(&mut event);
    let queued_event = event.clone();
    let frame = FedClientMsg::Event {
        machine_id: machine_id.to_string(),
        session_id: session_id.to_string(),
        seq,
        event,
    };
    if event_tx.send(frame.clone()).await.is_ok() {
        return true;
    }
    let _ = OfflineQueue::push(&QueuedEvent {
        seq,
        session_id: session_id.to_string(),
        event: queued_event,
    });
    false
}

pub(super) fn parse_federated_event(line: &str) -> Option<Json> {
    let value = serde_json::from_str::<Json>(line).ok()?;
    Event::deserialize(&value).ok()?;
    Some(value)
}

pub(crate) async fn read_new_event_rows<T>(
    path: &FsPath,
    offset: u64,
    last_line_seq: u64,
    parse: impl Fn(&str) -> Option<T>,
) -> Option<(u64, u64, Vec<(u64, T)>)> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    let size = meta.len();
    let truncated = size < offset;
    let start = if truncated { 0 } else { offset };
    let mut line_seq = if truncated { 0 } else { last_line_seq };
    if size <= start {
        return truncated.then_some((size, line_seq, Vec::new()));
    }
    let pb = path.to_path_buf();
    let slice = read_range(&pb, start, size).await.ok()?;
    let text = String::from_utf8_lossy(&slice);
    let mut rows = Vec::new();
    let mut consumed = start;
    for (idx, line) in split_lines(&text) {
        line_seq += 1;
        consumed = start + idx as u64;
        if let Some(row) = parse(line) {
            rows.push((line_seq, row));
        }
    }
    Some((consumed, line_seq, rows))
}

/// the coordinator's per-peer cursor file is authoritative, so the participant starts with no local
/// opinion.
fn participant_resume_cursors() -> Result<HashMap<String, u64>> {
    Ok(HashMap::new())
}

fn federation_ws_url(coordinator_url: &str) -> String {
    let trimmed = coordinator_url.trim_end_matches('/');
    let ws = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        format!("ws://{trimmed}")
    };
    format!("{ws}/federation")
}
