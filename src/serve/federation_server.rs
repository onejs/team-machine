use super::*;

pub(super) const FEDERATION_WS_MAX_BYTES: usize = 128 * 1024 * 1024;

/// caps concurrent coordinator reads per participant to avoid head-of-line blocking and pool exhaustion
pub(super) const FED_DATA_CONCURRENCY: usize = 8;
pub(super) const FED_METADATA_CONCURRENCY: usize = 2;
/// separate permit pools isolate fast command outputs and session views from slower metadata inventory scans
pub(super) const FED_COMMAND_OUTPUT_CONCURRENCY: usize = 8;
pub(super) const FED_SESSION_VIEW_CONCURRENCY: usize = 4;
/// view permits move to a reaper on timeout rather than releasing early to bound stuck volume reads
pub(super) const FED_SESSION_VIEW_COMPUTE_DEADLINE: Duration = Duration::from_secs(20);

pub(super) struct FederatedReadLimits {
    pub(super) bulk: Arc<tokio::sync::Semaphore>,
    pub(super) metadata: Arc<tokio::sync::Semaphore>,
    pub(super) command_output: Arc<tokio::sync::Semaphore>,
    pub(super) session_view: Arc<tokio::sync::Semaphore>,
    pub(super) inflight: Arc<std::sync::Mutex<HashMap<String, u32>>>,
}

/// backpressure bound between the socket read task and the ordered mirror worker
const FED_INBOUND_QUEUE: usize = 256;

/// coalesces peer cursor disk rewrites; replay is idempotent across reconnects
const CURSOR_FLUSH_INTERVAL: Duration = Duration::from_secs(10);

/// coalescing window before writing remote session chat rows to Zero
pub(super) const FEDERATED_MIRROR_INTERVAL: Duration = Duration::from_secs(10);

/// per-peer batched remote chat rows awaiting Zero write before cursor advances
#[derive(Default)]
pub(super) struct FederatedMirrorBatch {
    pending: HashMap<String, PendingFederatedMirror>,
    written_at: HashMap<String, Instant>,
}

struct PendingFederatedMirror {
    entries: Vec<crate::turns::TimelineEntry>,
    through_seq: u64,
    due_at: Instant,
}

impl FederatedMirrorBatch {
    fn next_due(&self) -> Option<Instant> {
        self.pending.values().map(|pending| pending.due_at).min()
    }

    /// queues event rows and writes immediately when the session's interval has elapsed
    async fn stage(
        &mut self,
        state: &AppState,
        peer: &PeerFanout,
        session_id: &str,
        seq: u64,
        event: &Json,
    ) -> bool {
        let entries = timeline_entries_for_federated_event(seq, event);
        if entries.is_empty() && !self.pending.contains_key(session_id) {
            peer.note_seq(session_id, seq).await;
            return true;
        }
        let now = Instant::now();
        let due_at = self
            .written_at
            .get(session_id)
            .map_or(now, |at| *at + FEDERATED_MIRROR_INTERVAL);
        let pending = self
            .pending
            .entry(session_id.to_string())
            .or_insert_with(|| PendingFederatedMirror {
                entries: Vec::new(),
                through_seq: 0,
                due_at,
            });
        pending.entries.extend(entries);
        pending.through_seq = pending.through_seq.max(seq);
        if pending.due_at <= now {
            return self.write(state, peer, session_id).await;
        }
        true
    }

    pub(super) async fn write(
        &mut self,
        state: &AppState,
        peer: &PeerFanout,
        session_id: &str,
    ) -> bool {
        self.write_with_items(state, peer, session_id, None).await
    }

    async fn write_with_items(
        &mut self,
        state: &AppState,
        peer: &PeerFanout,
        session_id: &str,
        items: Option<&[crate::turns::TimelineEntry]>,
    ) -> bool {
        let pending = self.pending.remove(session_id);
        let entries = pending
            .as_ref()
            .map_or(&[][..], |pending| pending.entries.as_slice());
        if !entries.is_empty() || items.is_some() {
            if !state
                .sync_writer
                .write_timeline_entries_for_session(session_id, entries, items)
                .await
            {
                tracing::error!(
                    peer = %peer.machine_id,
                    session_id,
                    seq = pending.as_ref().map(|pending| pending.through_seq),
                    "federation event mirror failed; reconnecting before advancing its cursor"
                );
                return false;
            }
            self.written_at
                .insert(session_id.to_string(), Instant::now());
        }
        if let Some(pending) = pending {
            peer.note_seq(session_id, pending.through_seq).await;
        }
        true
    }

    async fn write_due(&mut self, state: &AppState, peer: &PeerFanout) -> bool {
        let now = Instant::now();
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.due_at <= now)
            .map(|(session_id, _)| session_id.clone())
            .collect();
        for session_id in due {
            if !self.write(state, peer, &session_id).await {
                return false;
            }
        }
        self.written_at
            .retain(|_, at| now.duration_since(*at) < FEDERATED_MIRROR_INTERVAL);
        true
    }
}

pub(super) struct RemoteDataInflightGuard {
    pub(super) map: Arc<std::sync::Mutex<HashMap<String, u32>>>,
    pub(super) key: String,
}

impl Drop for RemoteDataInflightGuard {
    fn drop(&mut self) {
        let mut map = self
            .map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = map.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.key);
            }
        }
    }
}

pub(super) fn try_acquire_remote_data_slot(
    map: &Arc<std::sync::Mutex<HashMap<String, u32>>>,
    key: String,
) -> Option<RemoteDataInflightGuard> {
    try_acquire_remote_data_slot_with_limit(
        map,
        key,
        federation::MAX_INFLIGHT_REMOTE_DATA_PER_SESSION,
    )
}

pub(super) fn try_acquire_remote_data_slot_with_limit(
    map: &Arc<std::sync::Mutex<HashMap<String, u32>>>,
    key: String,
    limit: u32,
) -> Option<RemoteDataInflightGuard> {
    let mut guarded = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let count = guarded.entry(key.clone()).or_insert(0);
    if *count >= limit {
        return None;
    }
    *count += 1;
    Some(RemoteDataInflightGuard {
        map: Arc::clone(map),
        key,
    })
}

/// exceeds the 15s heartbeat so half-open silent links reconnect without dropping slow ones
pub(super) const FED_WRITE_STALL: Duration = Duration::from_secs(20);
const FED_WRITE_MIN_BYTES_PER_SECOND: usize = 512 * 1024;

/// caps dial and `hello_ack` wait so lost Wi-Fi handshake packets still reconnect
pub(super) const FED_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// half-open silence cutoff matching the coordinator's offline peer timeout
pub(super) const FED_COORDINATOR_SILENCE: Duration =
    Duration::from_millis(federation::PEER_OFFLINE_MS);

fn federation_write_stall(frame_bytes: usize) -> Duration {
    let transfer_seconds = frame_bytes.div_ceil(FED_WRITE_MIN_BYTES_PER_SECOND) as u64;
    FED_WRITE_STALL.max(Duration::from_secs(transfer_seconds))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FedFlushFault {
    SendError,
    Stalled,
}

/// metadata only for failed bounded flushes (never records payloads or credentials)
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FedWriteFault {
    fault: FedFlushFault,
    pub(super) frame_kind: &'static str,
    pub(super) frame_bytes: usize,
    pub(super) elapsed: Duration,
    pub(super) budget: Duration,
    pub(super) error: String,
}

impl FedWriteFault {
    pub(super) fn label(&self) -> &'static str {
        match self.fault {
            FedFlushFault::SendError => "send-error",
            FedFlushFault::Stalled => "write-timeout",
        }
    }

    pub(super) fn close_reason(&self, prefix: &str) -> String {
        match self.fault {
            FedFlushFault::SendError => format!(
                "{prefix} send failed after {:?} of {:?} budget ({}B {}): {}",
                self.elapsed, self.budget, self.frame_bytes, self.frame_kind, self.error
            ),
            FedFlushFault::Stalled => format!(
                "{prefix} write stalled after {:?} budget ({}B {})",
                self.budget, self.frame_bytes, self.frame_kind
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FedWriterClose {
    Drained,
    EncodeFailed,
    Flush(FedWriteFault),
}

impl FedWriterClose {
    pub(super) fn close_reason(&self, prefix: &str) -> String {
        match self {
            Self::Drained => format!("{prefix} drained"),
            Self::EncodeFailed => format!("{prefix} frame encode failed"),
            Self::Flush(fault) => fault.close_reason(prefix),
        }
    }
}

fn bound_fed_transport_error(text: &str) -> String {
    const MAX_CHARS: usize = 256;
    if text.chars().count() <= MAX_CHARS {
        return text.to_string();
    }
    text.chars().take(MAX_CHARS).collect()
}

/// flushes one federation frame within `federation_write_stall`
pub(super) async fn federation_sink_send<S, Item>(
    sink: &mut S,
    frame: Item,
    frame_bytes: usize,
    frame_kind: &'static str,
) -> Result<Duration, FedWriteFault>
where
    S: futures::Sink<Item> + Unpin,
    S::Error: std::fmt::Display,
{
    let budget = federation_write_stall(frame_bytes);
    let started = Instant::now();
    match tokio::time::timeout(budget, sink.send(frame)).await {
        Ok(Ok(())) => Ok(started.elapsed()),
        Ok(Err(error)) => Err(FedWriteFault {
            fault: FedFlushFault::SendError,
            frame_kind,
            frame_bytes,
            elapsed: started.elapsed(),
            budget,
            error: bound_fed_transport_error(&error.to_string()),
        }),
        Err(_) => Err(FedWriteFault {
            fault: FedFlushFault::Stalled,
            frame_kind,
            frame_bytes,
            elapsed: started.elapsed(),
            budget,
            error: String::new(),
        }),
    }
}

/// shorter than `FED_WRITE_STALL`; retries keep the same `command_id` so peers replay the first ack
pub(super) const REMOTE_COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(10);

const APPLIED_COMMAND_HISTORY: usize = 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RequestAck {
    pub(super) session_id: Option<String>,
    pub(super) payload: Option<Json>,
}

/// distinguishes peer refusals (non-retryable) from transport failures (retryable)
#[derive(Clone, Debug, PartialEq)]
pub(super) enum PeerRequestError {
    Rejected(String),
    /// 4xx started nothing; 5xx may have started work
    Answered {
        status: u16,
        message: String,
    },
    Unreachable(String),
    /// accepted spawn still preparing; retrying would duplicate the launch
    StillPreparing {
        machine_id: String,
        launch_token: String,
    },
}

impl PeerRequestError {
    pub(super) fn is_retryable(&self) -> bool {
        matches!(self, Self::Unreachable(_))
    }
}

impl std::fmt::Display for PeerRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Unreachable(message) => formatter.write_str(message),
            Self::Answered { message, .. } => formatter.write_str(message),
            Self::StillPreparing {
                machine_id,
                launch_token,
            } => {
                let receipt = crate::launch_receipt::PendingLaunchReceipt::preparing(
                    launch_token,
                    machine_id,
                    None,
                );
                formatter.write_str(&receipt.to_string())
            }
        }
    }
}

impl From<PeerRequestError> for String {
    fn from(error: PeerRequestError) -> Self {
        error.to_string()
    }
}

pub(super) type AppliedCommandResult = Result<RequestAck, String>;

/// single-flight participant dedupe table across reconnects, keyed by `command_id`
#[derive(Default)]
pub(super) struct AppliedCommands {
    pub(super) slots: HashMap<String, Arc<tokio::sync::OnceCell<AppliedCommandResult>>>,
    pub(super) order: VecDeque<String>,
}

impl AppliedCommands {
    pub(super) fn slot(
        &mut self,
        command_id: &str,
    ) -> (Arc<tokio::sync::OnceCell<AppliedCommandResult>>, bool) {
        if let Some(existing) = self.slots.get(command_id) {
            return (Arc::clone(existing), false);
        }
        let slot = Arc::new(tokio::sync::OnceCell::new());
        self.slots.insert(command_id.to_string(), Arc::clone(&slot));
        self.order.push_back(command_id.to_string());
        while self.order.len() > APPLIED_COMMAND_HISTORY {
            if let Some(oldest) = self.order.pop_front() {
                self.slots.remove(&oldest);
            }
        }
        (slot, true)
    }
}

pub(super) async fn federation_ws_handler(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.max_message_size(FEDERATION_WS_MAX_BYTES)
        .max_frame_size(FEDERATION_WS_MAX_BYTES)
        .on_upgrade(move |socket| federation_connection(state, socket))
}

pub(super) async fn federation_terminal_ws_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    // authenticate paired machine here; this route is exempt from UI bearer so auth_middleware cannot fall back to loopback actor
    let actor = terminal_paired_actor(&headers).await?;
    Ok(ws.on_upgrade(move |socket| ws_connection(state, actor, socket, WebSocketScope::Terminal)))
}

/// allows direct-peers siblings to open terminal sockets without granting REST/federation access
async fn terminal_paired_actor(
    headers: &HeaderMap,
) -> Result<crate::authorization::Actor, ApiError> {
    let machine_id = actor_header(headers, federation::MACHINE_ID_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine identity"))?
        .to_string();
    let machine_token = actor_header(headers, federation::MACHINE_TOKEN_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine bearer"))?
        .to_string();
    let signed_at_ms = actor_header(headers, federation::MACHINE_SIGNED_AT_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine timestamp"))?
        .parse::<u64>()
        .map_err(|_| ApiError::unauthorized("invalid paired-machine timestamp"))?;
    let signature = actor_header(headers, federation::MACHINE_SIGNATURE_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine signature"))?
        .to_string();
    let auth_machine_id = machine_id.clone();
    let accepted = tokio::task::spawn_blocking(move || {
        match federation::authenticate_hello(
            &auth_machine_id,
            &machine_token,
            signed_at_ms,
            &signature,
        ) {
            federation::HelloAuth::Ok(_) => true,
            federation::HelloAuth::Unknown => federation::direct_peer_hello_ok(
                &auth_machine_id,
                &machine_token,
                signed_at_ms,
                &signature,
            ),
            _ => false,
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("paired-machine auth join: {error}")))?;
    if !accepted {
        return Err(ApiError::unauthorized("invalid paired-machine credential"));
    }
    let mut actor = configured_principal_actor(
        crate::config_engine::PrincipalKind::Service,
        &machine_id,
        crate::session::now_ms(),
    )?;
    actor.machine_id = Some(machine_id);
    Ok(actor)
}

/// verifies paired-machine credential in `headers` and mints its actor
pub(super) async fn paired_machine_actor(
    headers: &HeaderMap,
) -> Result<crate::authorization::Actor, ApiError> {
    let machine_id = authenticate_paired_machine_headers(headers).await?;
    let mut actor = configured_principal_actor(
        crate::config_engine::PrincipalKind::Service,
        &machine_id,
        crate::session::now_ms(),
    )?;
    actor.machine_id = Some(machine_id);
    Ok(actor)
}

pub(super) async fn authenticate_paired_machine_headers(
    headers: &HeaderMap,
) -> Result<String, ApiError> {
    let machine_id = actor_header(headers, federation::MACHINE_ID_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine identity"))?
        .to_string();
    let machine_token = actor_header(headers, federation::MACHINE_TOKEN_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine bearer"))?
        .to_string();
    let signed_at_ms = actor_header(headers, federation::MACHINE_SIGNED_AT_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine timestamp"))?
        .parse::<u64>()
        .map_err(|_| ApiError::unauthorized("invalid paired-machine timestamp"))?;
    let signature = actor_header(headers, federation::MACHINE_SIGNATURE_HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing paired-machine signature"))?
        .to_string();
    let auth_machine_id = machine_id.clone();
    let auth = tokio::task::spawn_blocking(move || {
        federation::authenticate_hello(&auth_machine_id, &machine_token, signed_at_ms, &signature)
    })
    .await
    .map_err(|error| ApiError::internal(format!("paired-machine auth join: {error}")))?;
    if !matches!(auth, federation::HelloAuth::Ok(_)) {
        return Err(ApiError::unauthorized("invalid paired-machine credential"));
    }
    Ok(machine_id)
}

async fn federation_connection(state: AppState, socket: WebSocket) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    let hello = match ws_rx.next().await {
        Some(Ok(Message::Text(t))) => serde_json::from_str::<FedClientMsg>(&t),
        _ => {
            tracing::warn!("federation: peer disconnected before hello");
            return;
        }
    };
    let (
        machine,
        token,
        protocol_version,
        protocol_min_supported,
        signed_at_ms,
        signature,
        event_seq_mode,
        peer_resume,
        share_digests,
    ) = match hello {
        Ok(FedClientMsg::Hello {
            machine,
            token,
            protocol_version,
            protocol_min_supported,
            signed_at_ms,
            signature,
            event_seq_mode,
            resume_from,
            share_digests,
        }) => (
            machine,
            token,
            protocol_version,
            protocol_min_supported,
            signed_at_ms,
            signature,
            event_seq_mode,
            resume_from,
            share_digests,
        ),
        Ok(_) => {
            let _ = send_fed(
                &mut ws_tx,
                &FedServerMsg::Kick {
                    reason: "first frame must be `hello`".into(),
                },
            )
            .await;
            return;
        }
        Err(e) => {
            tracing::warn!("federation: bad hello frame: {e}");
            return;
        }
    };
    if !federation::federation_protocols_overlap(
        federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
        federation::FEDERATION_PROTOCOL_CURRENT,
        protocol_min_supported,
        protocol_version,
    ) {
        let _ = send_fed(
            &mut ws_tx,
            &FedServerMsg::Kick {
                reason: format!(
                    "incompatible federation protocol: coordinator supports v{}..=v{}, peer supports v{}..=v{}",
                    federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
                    federation::FEDERATION_PROTOCOL_CURRENT,
                    protocol_min_supported,
                    protocol_version,
                ),
            },
        )
        .await;
        return;
    }

    let machine_id = machine.id.clone();
    // keep auth, registration, token rotation settle, and prefix checks in one per-peer transaction
    let peer_record_guard = lock_peer_record(&state, &machine_id).await;
    let mid = machine_id.clone();
    let tok = token.clone();
    let sig = signature.clone();
    let auth = tokio::task::spawn_blocking(move || {
        federation::authenticate_hello(&mid, &tok, signed_at_ms, &sig)
    })
    .await
    .unwrap_or(HelloAuth::Unknown);
    let mut peer_record = match auth {
        HelloAuth::Ok(rec) => rec,
        rejected => {
            tracing::warn!(
                "federation: rejected peer {machine_id} ({})",
                rejected.reject_reason()
            );
            let _ = send_fed(
                &mut ws_tx,
                &FedServerMsg::Kick {
                    reason: rejected.reject_reason().into(),
                },
            )
            .await;
            return;
        }
    };
    if let Err(error) = peer_record.settle_presented_token(&token) {
        tracing::warn!("federation: settle presented token for {machine_id} failed: {error:#}");
    }

    // verify compact session prefix matches permanent registry before mirroring
    if !machine.session_prefix.is_empty() {
        if let Err(error) = crate::session_id::claim_machine_prefix(
            state.machine.id(),
            state.machine.session_prefix(),
            true,
        ) {
            tracing::error!("federation: failed to claim local session prefix: {error:#}");
            return;
        }
        let assignment = crate::session_id::claim_machine_prefix(
            &machine_id,
            &machine.session_prefix,
            machine.session_prefix_locked,
        );
        let assigned = match assignment {
            Ok(prefix) => prefix,
            Err(error) => {
                let reason = format!("session prefix rejected: {error:#}");
                tracing::warn!("federation: rejected peer {machine_id}: {reason}");
                let _ = send_fed(&mut ws_tx, &FedServerMsg::Kick { reason }).await;
                return;
            }
        };
        if assigned != machine.session_prefix {
            let reason = format!(
                "session prefix `{}` is unavailable; re-pair to adopt `{assigned}` before minting compact ids",
                machine.session_prefix
            );
            tracing::warn!("federation: rejected peer {machine_id}: {reason}");
            let _ = send_fed(&mut ws_tx, &FedServerMsg::Kick { reason }).await;
            return;
        }
        if !peer_record.session_prefix.is_empty()
            && peer_record.session_prefix != machine.session_prefix
        {
            let reason = format!(
                "session prefix `{}` does not match paired assignment `{}`",
                machine.session_prefix, peer_record.session_prefix
            );
            tracing::warn!("federation: rejected peer {machine_id}: {reason}");
            let _ = send_fed(&mut ws_tx, &FedServerMsg::Kick { reason }).await;
            return;
        }
        if peer_record.session_prefix.is_empty() {
            peer_record.session_prefix = assigned;
            let record = peer_record;
            peer_record = match tokio::task::spawn_blocking(move || {
                record.persist()?;
                Ok::<_, anyhow::Error>(record)
            })
            .await
            {
                Ok(Ok(record)) => record,
                Ok(Err(error)) => {
                    tracing::warn!("federation: failed to persist peer prefix: {error:#}");
                    return;
                }
                Err(error) => {
                    tracing::warn!("federation: peer prefix task failed: {error}");
                    return;
                }
            };
        }
    }

    // separate control lane keeps stop/move/spawn ahead of bulk data traffic
    let (bulk_tx, bulk_rx) = tokio::sync::mpsc::channel::<FedServerMsg>(256);
    let (control_tx, control_rx) = tokio::sync::mpsc::channel::<FedServerMsg>(64);
    let peer = Arc::new(PeerFanout::with_lanes(
        machine_id.clone(),
        peer_record.session_prefix.clone(),
        peer_record.label.clone(),
        machine.team_machine_version.clone(),
        crate::federation::PeerHealth {
            load: machine.load.clone(),
            retention: machine.retention.clone(),
        },
        event_seq_mode,
        bulk_tx,
        control_tx,
    ));
    peer.set_protocol_version(protocol_version);
    if let Some(report) = machine.retention.as_ref()
        && (report.over_budget() || report.has_error())
    {
        tracing::error!(
            peer = %machine_id,
            over_budget_bytes = report.over_budget_bytes,
            armed = report.armed,
            last_error = report.last_error.as_deref().unwrap_or(""),
            "federation peer connected with unhealthy PTY retention"
        );
    }
    if register_peer_connection(&state, Arc::clone(&peer), share_digests)
        .await
        .is_some()
    {
        tracing::info!("federation: peer {machine_id} replaced an existing connection");
    }
    if state.coordinator {
        tokio::spawn(reconcile_pending_context_for_peer(
            state.clone(),
            Arc::clone(&peer),
        ));
        tokio::spawn(reconcile_quota_state_for_peer(
            state.clone(),
            Arc::clone(&peer),
        ));
        tokio::spawn(reconcile_account_pauses_for_peer(
            state.clone(),
            Arc::clone(&peer),
        ));
        tokio::spawn(flush_pending_inbox_answers(
            state.clone(),
            Arc::clone(&peer),
        ));
        tokio::spawn(flush_pending_inbox_reads(Arc::clone(&peer)));
    }
    drop(peer_record_guard);
    tracing::info!(
        "federation: peer {machine_id} ({}) connected",
        machine.label
    );

    // coordinator's stored resume cursors win over the peer's advisory resume_from
    let coord_cursors = peer.cursors.lock().await.sessions.clone();
    let _ = peer_resume;
    let network_id = federation::sha256_hex(state.machine.id().as_bytes());
    if let Err(error) = send_server_frame(
        &mut ws_tx,
        protocol_version,
        &FedServerMsg::HelloAck {
            network_id: format!("net-{}", &network_id[..16]),
            protocol_version: federation::FEDERATION_PROTOCOL_CURRENT,
            protocol_min_supported: federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
            resume_from: coord_cursors,
            coordinator_lan: federation::current_lan_ips()
                .iter()
                .map(std::string::ToString::to_string)
                .collect(),
        },
    )
    .await
    {
        tracing::warn!(
            "federation: peer {machine_id} failed handshake: {}",
            error.close_reason("hello_ack")
        );
        let _guard = lock_peer_record(&state, &machine_id).await;
        deregister_peer_connection(&state, &peer).await;
        return;
    }
    if peer.supports_fleet_endpoints() {
        // send last cached snapshot before querying the newly connected peer whose outbound pump starts below
        let catalog = cached_or_local_fleet_catalog(&state).await;
        let _ = send_fed(
            &mut ws_tx,
            &FedServerMsg::FleetEndpoints {
                catalog: Box::new(catalog),
            },
        )
        .await;
    }
    if !state.participant
        && peer.supports_fleet_policies()
        && let Ok(Ok(summary)) = tokio::task::spawn_blocking(crate::fleet_policies::summary).await
    {
        let _ = send_fed(&mut ws_tx, &FedServerMsg::FleetPolicies { summary }).await;
    }
    if state.coordinator && !state.participant {
        broadcast_direct_peers(&state).await;
    }
    issue_and_broadcast_fleet_membership(&state).await;

    // bound each flush (FED_WRITE_STALL) so dead peer readers trigger teardown and reconnect
    let mut writer = tokio::spawn(federation_peer_writer_loop(
        control_rx,
        bulk_rx,
        ws_tx,
        protocol_version,
    ));
    if peer.supports_fleet_endpoints() && !state.participant {
        tokio::spawn({
            let endpoint_state = state.clone();
            async move {
                refresh_fleet_endpoint_catalog(&endpoint_state).await;
            }
        });
    }

    let rotation = tokio::spawn(token_rotation_loop(state.clone(), Arc::clone(&peer)));

    // dispatch peer acks on the socket read task so slow mirror writes never stall ack delivery
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<FedClientMsg>(FED_INBOUND_QUEUE);
    let (handler_failed_tx, mut handler_failed_rx) = tokio::sync::mpsc::channel::<()>(1);
    let handler = tokio::spawn({
        let state = state.clone();
        let peer = Arc::clone(&peer);
        async move {
            let mut mirror = FederatedMirrorBatch::default();
            loop {
                let frame = match mirror.next_due() {
                    Some(due) => tokio::select! {
                        frame = frame_rx.recv() => frame,
                        _ = tokio::time::sleep_until(due.into()) => {
                            if !mirror.write_due(&state, &peer).await {
                                let _ = handler_failed_tx.send(()).await;
                                break;
                            }
                            continue;
                        }
                    },
                    None => frame_rx.recv().await,
                };
                let Some(frame) = frame else { break };
                // tear down on mirror write failure so reconnect replays from last durable cursor
                if !handle_fed_client_frame(&state, &peer, &mut mirror, frame).await {
                    let _ = handler_failed_tx.send(()).await;
                    break;
                }
            }
        }
    });

    // batch resume-cursor writes off the frame hot path; replay is idempotent
    let cursor_flush = tokio::spawn({
        let peer = Arc::clone(&peer);
        async move {
            let mut tick = tokio::time::interval(CURSOR_FLUSH_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                peer.flush_cursors().await;
            }
        }
    });

    let plugin_feed = tokio::spawn({
        let writer = Arc::clone(&state.sync_writer);
        let peer = Arc::clone(&peer);
        async move {
            writer
                .feed_plugins(
                    peer.outbound.clone(),
                    |row| row.machine_id != peer.machine_id,
                    |row| FedServerMsg::PluginValue { row: Box::new(row) },
                )
                .await;
        }
    });

    let mut rx_tally = federation::RxTally::default();
    let mut shutdown_rx = state.shutdown_rx.clone();
    let closed_because: String = loop {
        if *shutdown_rx.borrow() {
            break "daemon shutdown".into();
        }
        let msg = tokio::select! {
            // exit promptly when the outbound pump stops
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break "daemon shutdown".into();
                }
                continue;
            }
            writer_close = &mut writer => {
                break match writer_close {
                    Ok(FedWriterClose::Flush(fault)) => {
                        tracing::warn!(
                            direction = "coordinator-to-peer",
                            peer = %machine_id,
                            fault = fault.label(),
                            frame_kind = fault.frame_kind,
                            frame_bytes = fault.frame_bytes,
                            elapsed_ms = fault.elapsed.as_millis(),
                            budget_ms = fault.budget.as_millis(),
                            error = %fault.error,
                            "federation writer: outbound flush failed"
                        );
                        fault.close_reason("outbound")
                    }
                    Ok(close) => close.close_reason("outbound"),
                    Err(_) => "outbound writer task failed".into(),
                };
            }
            _ = handler_failed_rx.recv() => break "mirror write failed".into(),
            incoming = ws_rx.next() => match incoming {
                Some(Ok(Message::Text(t))) => t,
                Some(Ok(Message::Close(_))) | None => break "peer closed the socket".into(),
                Some(Ok(_)) => continue,
                Some(Err(e)) => {
                    break format!("receive error: {e}");
                }
            },
        };
        peer.touch();
        if let Some(summary) = rx_tally.note(&msg, crate::session::now_ms()) {
            tracing::info!("federation: peer {machine_id} sent {summary}");
        }
        if !peer_connection_is_current(&state, &peer).await {
            break "a newer connection replaced it".into();
        }
        // classify ack envelopes before full enum decode to avoid buffering large event payloads
        if federation::is_peer_ack(&msg) {
            let ack_parse_started = Instant::now();
            let ack: FedServerMsg = match serde_json::from_str(&msg) {
                Ok(ack) => ack,
                Err(e) => {
                    tracing::warn!("federation: peer {machine_id} bad acknowledgement: {e}");
                    continue;
                }
            };
            let request_id = match &ack {
                FedServerMsg::CommandAck { request_id, .. }
                | FedServerMsg::DataAck { request_id, .. }
                | FedServerMsg::ContextDeployAck { request_id, .. }
                | FedServerMsg::ContextProposeAck { request_id, .. } => request_id,
                _ => continue,
            };
            if matches!(&ack, FedServerMsg::DataAck { .. }) {
                tracing::debug!(
                    request_id,
                    frame_bytes = msg.len(),
                    deserialize_us = ack_parse_started.elapsed().as_micros(),
                    "federation data trace: coordinator frame deserialized"
                );
            }
            if let Some(ack_tx) = peer.pending.lock().await.remove(request_id) {
                let _ = ack_tx.send(ack);
            }
            continue;
        }
        let frame: FedClientMsg = match serde_json::from_str(&msg) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("federation: peer {machine_id} bad frame: {e}");
                continue;
            }
        };
        // answer ping from the read loop on the control lane so mirror backpressure never trips silence timeouts
        if let FedClientMsg::Ping {
            ts_ms,
            load,
            retention,
        } = frame
        {
            let _ = peer.control.try_send(FedServerMsg::Pong { ts_ms });
            apply_peer_ping(
                &peer,
                &state.fleet_samples,
                load.map(|load| *load),
                retention,
            );
            continue;
        }
        if frame_tx.send(frame).await.is_err() {
            break "frame handler stopped".into();
        }
    };
    tracing::warn!("federation: peer {machine_id} link closed: {closed_because}");
    handler.abort();
    cursor_flush.abort();
    plugin_feed.abort();
    peer.flush_cursors().await;

    let peer_record_guard = lock_peer_record(&state, &peer.machine_id).await;
    let was_current = deregister_peer_connection(&state, &peer).await;
    drop(peer_record_guard);
    // only drop remote fanouts if a newer connection has not already replaced this entry
    if was_current {
        let mirror = peer.sessions.read().await;
        let ids: Vec<String> = mirror.keys().cloned().collect();
        drop(mirror);
        let mut rf = state.remote_fanouts.write().await;
        for id in ids {
            rf.remove(&id);
        }
    }
    writer.abort();
    rotation.abort();
    if was_current {
        tracing::info!("federation: peer {machine_id} disconnected");
        if !state.participant {
            tokio::spawn({
                let endpoint_state = state.clone();
                async move {
                    refresh_fleet_endpoint_catalog(&endpoint_state).await;
                }
            });
        }
    } else {
        tracing::debug!("federation: stale peer {machine_id} disconnected");
    }
}

pub(super) async fn register_peer_connection(
    state: &AppState,
    peer: Arc<PeerFanout>,
    share_digests: ShareDigests,
) -> Option<Arc<PeerFanout>> {
    let machine_id = peer.machine_id.clone();
    let mut peers = state.peers.write().await;
    if let Some(old_peer) = peers.get(&machine_id) {
        let old_shares = old_peer.shares.read().await.clone();
        if !old_shares.is_empty() {
            let mut new_shares = peer.shares.write().await;
            if new_shares.is_empty() {
                *new_shares = old_shares;
            }
        }
    }
    if peer.supports_share_snapshot() {
        state
            .share_snapshot_pending
            .lock()
            .await
            .insert(machine_id.clone(), share_digests);
    }
    let previous = peers.insert(machine_id.clone(), peer);
    state
        .share_generation
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    drop(peers);
    state.peer_registered.notify_waiters();
    clear_retained_peer_shares_disconnected(state, &machine_id).await;
    previous
}

/// exchanges routing holds/clears with a newly connected peer and propagates updates
async fn reconcile_quota_state_for_peer(state: AppState, peer: Arc<PeerFanout>) {
    let machine_id = peer.machine_id.clone();
    let actor = match configured_principal_actor(
        crate::config_engine::PrincipalKind::Service,
        &format!("daemon-client@{}", state.machine_id),
        crate::session::now_ms(),
    ) {
        Ok(actor) => actor,
        Err(error) => {
            tracing::warn!(peer = %machine_id, ?error, "resolve quota state principal failed");
            return;
        }
    };
    let ours = match tokio::task::spawn_blocking(crate::accounts::quota_state_table).await {
        Ok(Ok(table)) => table,
        Ok(Err(error)) => {
            tracing::warn!(peer = %machine_id, ?error, "read quota state failed");
            return;
        }
        Err(_) => return,
    };
    let theirs = match peer_machine_request(
        &peer,
        &actor,
        federation::MachineAction::SyncRunnerBalance {
            quota: Box::new(ours),
        },
    )
    .await
    {
        Ok(payload) => payload,
        Err(reason) => {
            tracing::warn!(peer = %machine_id, "quota state exchange failed: {reason}");
            return;
        }
    };
    let Ok(quota) = serde_json::from_value(theirs) else {
        return;
    };
    match tokio::task::spawn_blocking(move || crate::accounts::merge_quota_state(quota)).await {
        Ok(Ok(true)) => {
            if let Ok(Ok(table)) =
                tokio::task::spawn_blocking(crate::accounts::quota_state_table).await
            {
                crate::commands::account::share_quota_state(table);
            }
        }
        Ok(Ok(false)) | Err(_) => {}
        Ok(Err(error)) => tracing::warn!(peer = %machine_id, ?error, "merge quota state failed"),
    }
}

/// exchanges pause/unpause decisions with a newly connected peer (newest per account wins)
async fn reconcile_account_pauses_for_peer(state: AppState, peer: Arc<PeerFanout>) {
    let machine_id = peer.machine_id.clone();
    let actor = match configured_principal_actor(
        crate::config_engine::PrincipalKind::Service,
        &format!("daemon-client@{}", state.machine_id),
        crate::session::now_ms(),
    ) {
        Ok(actor) => actor,
        Err(error) => {
            tracing::warn!(peer = %machine_id, ?error, "resolve account pause principal failed");
            return;
        }
    };
    let ours = match tokio::task::spawn_blocking(crate::accounts::pause_decision_table).await {
        Ok(Ok(table)) => table,
        Ok(Err(error)) => {
            tracing::warn!(peer = %machine_id, ?error, "read account pauses failed");
            return;
        }
        Err(_) => return,
    };
    let theirs = match peer_machine_request(
        &peer,
        &actor,
        federation::MachineAction::SyncAccountPauses { decisions: ours },
    )
    .await
    {
        Ok(payload) => payload,
        Err(reason) => {
            tracing::warn!(peer = %machine_id, "account pause exchange failed: {reason}");
            return;
        }
    };
    let Some(decisions) = theirs
        .get("decisions")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
    else {
        return;
    };
    match tokio::task::spawn_blocking(move || {
        crate::commands::account::apply_account_pauses(decisions)
    })
    .await
    {
        Ok(Ok(_)) | Err(_) => {}
        Ok(Err(error)) => tracing::warn!(peer = %machine_id, ?error, "merge account pauses failed"),
    }
}

pub(super) async fn reconcile_pending_context_for_peer(state: AppState, peer: Arc<PeerFanout>) {
    let machine_id = peer.machine_id.clone();
    let peer_lock = context_peer_lock(&machine_id);
    let _guard = peer_lock.lock().await;
    let bundle = match tokio::task::spawn_blocking({
        let machine_id = machine_id.clone();
        move || crate::global_context::load_pending_bundle(&machine_id)
    })
    .await
    {
        Ok(Ok(Some(bundle))) => bundle,
        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => return,
    };
    let actor = match configured_principal_actor(
        crate::config_engine::PrincipalKind::Service,
        &format!("daemon-client@{}", state.machine_id),
        crate::session::now_ms(),
    ) {
        Ok(actor) => actor,
        Err(error) => {
            tracing::warn!(peer = %machine_id, ?error, "resolve pending context principal failed");
            return;
        }
    };
    if require_actor(
        &actor,
        crate::authorization::Action::PolicyWrite,
        &crate::authorization::Resource::machine(&machine_id),
    )
    .is_err()
    {
        tracing::warn!(peer = %machine_id, "pending context principal is not authorized");
        return;
    }
    match peer_context_deploy_inner(&peer, &actor, bundle.clone(), Vec::new()).await {
        Ok(_) => {
            let _ = tokio::task::spawn_blocking(move || {
                crate::global_context::clear_pending_bundle_if(&bundle)
            })
            .await;
        }
        // park rejected bundles instead of re-pushing on every reconnect; next publish retries once
        Err(
            PeerRequestError::Rejected(reason)
            | PeerRequestError::Answered {
                message: reason, ..
            },
        ) => {
            let label = peer.label();
            match tokio::task::spawn_blocking(move || -> Result<()> {
                if !crate::global_context::refuse_pending_bundle_if(&bundle, &reason)? {
                    return Ok(());
                }
                tracing::warn!(peer = %bundle.machine_id, "pending context deployment refused, parked: {reason}");
                if let Some(drift) = reason.lines().find(|line| line.starts_with("target drifted:")) {
                    let request = crate::commands::alert::AlertRequest {
                        require_coordinator: false,
                        title: "Context deployment blocked by a local edit".into(),
                        message: format!(
                            "{drift}\nOn the context writer, run `tm context deploy --machine {}` for recovery instructions.",
                            bundle.machine_id,
                        ),
                        tier: crate::commands::alert::AlertTier::Strong,
                        severity: Some(crate::commands::alert::AlertSeverity::Warn),
                        session_id: None,
                        session_label: None,
                        machine: Some(label),
                        project: None,
                        reference: None,
                    };
                    let key = format!(
                        "context-deploy-drift:{}:{}",
                        bundle.machine_id,
                        crate::crypto::sha256_hex(&reason),
                    );
                    crate::commands::alert::mail_machine_agent_keyed(
                        &request, "context-deploy", Some(&key),
                    )?;
                }
                Ok(())
            }).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(peer = %machine_id, "report context refusal: {error:#}"),
                Err(error) => tracing::warn!(peer = %machine_id, "report context refusal task failed: {error}"),
            }
        }
        Err(PeerRequestError::Unreachable(reason)) => {
            tracing::warn!(peer = %machine_id, "pending context deployment failed: {reason}");
        }
        Err(PeerRequestError::StillPreparing { .. }) => {
            tracing::warn!(peer = %machine_id, "pending context deployment failed: still preparing");
        }
    }
}

pub(super) async fn lock_peer_record(
    state: &AppState,
    machine_id: &str,
) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut locks = state
            .peer_record_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(machine_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    };
    lock.lock_owned().await
}

pub(super) async fn peer_connection_is_current(state: &AppState, peer: &Arc<PeerFanout>) -> bool {
    state
        .peers
        .read()
        .await
        .get(&peer.machine_id)
        .is_some_and(|current| Arc::ptr_eq(current, peer))
}

pub(super) async fn deregister_peer_connection(state: &AppState, peer: &Arc<PeerFanout>) -> bool {
    peer.close_connection().await;
    let machine_id = peer.machine_id.clone();
    let mut peers = state.peers.write().await;
    let Some(current) = peers.get(&machine_id) else {
        return false;
    };
    if !Arc::ptr_eq(current, peer) {
        return false;
    }
    peers.remove(&machine_id);
    state
        .share_generation
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    drop(peers);
    if let Ok(mut drops) = state.peer_drops.lock() {
        drops.insert(
            machine_id.clone(),
            (peer.session_prefix.clone(), crate::session::now_ms()),
        );
    }
    // preserve shared metadata across peer disconnects until retention TTL expires
    mark_retained_peer_shares_disconnected(state, &machine_id, crate::session::now_ms()).await;
    true
}

/// rotates a connected peer's short-lived bearer token when past rotation age
async fn token_rotation_loop(state: AppState, peer: Arc<PeerFanout>) {
    let rotate_after_ms = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snapshot| snapshot.engine.as_ref()?.value.network.token_rotate_ms)
        .map_or(federation::MAX_PEER_TOKEN_AGE_MS, |age| {
            age.get().min(federation::MAX_PEER_TOKEN_AGE_MS)
        });
    // scale poll cadence with the rotation window (bounded to [2s, 60s]) so short test
    // windows fire promptly without hammering disk + spawn_blocking every 2s per peer.
    let poll_ms = (rotate_after_ms / 10).clamp(2_000, 60_000);
    let mut interval = time::interval(Duration::from_millis(poll_ms));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let Ok(permit) = peer.control.reserve().await else {
            return;
        };
        let peer_record_guard = lock_peer_record(&state, &peer.machine_id).await;
        if !peer_connection_is_current(&state, &peer).await {
            return;
        }
        let machine_id = peer.machine_id.clone();
        let rotated = tokio::task::spawn_blocking(move || -> Result<Option<Option<String>>> {
            match PeerRecord::stored_token_is_stale(&machine_id, events::now_ms(), rotate_after_ms)?
            {
                None => return Ok(None),
                Some(false) => return Ok(Some(None)),
                Some(true) => {}
            }
            let Some(mut record) = PeerRecord::load(&machine_id)? else {
                return Ok(None);
            };
            let new_token = federation::random_hex(32);
            record.rotate_token(&new_token)?;
            Ok(Some(Some(new_token)))
        })
        .await;
        let rotated = match rotated {
            Ok(Ok(rotated)) => rotated,
            Ok(Err(e)) => {
                tracing::warn!("federation: token rotation persist failed: {e:#}");
                continue;
            }
            Err(e) => {
                tracing::warn!("federation: token rotation task failed: {e}");
                continue;
            }
        };
        let Some(rotated) = rotated else {
            return;
        };
        let Some(new_token) = rotated else {
            drop(peer_record_guard);
            continue;
        };
        tracing::info!("federation: rotated bearer for peer {}", peer.machine_id);
        permit.send(FedServerMsg::Rotate { new_token });
        drop(peer_record_guard);
        if state.coordinator && !state.participant {
            broadcast_direct_peers(&state).await;
        }
    }
}

fn direct_peer_message(records: &[federation::PeerRecord]) -> FedServerMsg {
    let generation = records
        .iter()
        .map(|record| record.token_issued_at_ms)
        .max()
        .unwrap_or(0);
    FedServerMsg::DirectPeers {
        generation,
        peers: records
            .iter()
            .map(|record| federation::DirectPeerView {
                machine_id: record.machine_id.clone(),
                label: record.label.clone(),
                session_prefix: record.session_prefix.clone(),
                pubkey: record.pubkey.clone(),
                token_hash: record.token_hash.clone(),
                previous_token_hash: record.previous_token_hash.clone(),
            })
            .collect(),
    }
}

async fn broadcast_direct_peers(state: &AppState) {
    let records = match tokio::task::spawn_blocking(federation::PeerRecord::load_all).await {
        Ok(Ok(records)) => records,
        Ok(Err(error)) => {
            tracing::warn!("direct peers: load failed: {error:#}");
            return;
        }
        Err(error) => {
            tracing::warn!("direct peers: load task failed: {error}");
            return;
        }
    };
    let frame = direct_peer_message(&records);
    let peers: Vec<_> = state.peers.read().await.values().cloned().collect();
    for peer in peers {
        let _ = peer.outbound.send(frame.clone()).await;
    }
}

/// marks a mirrored peer session Exited and broadcasts a synthetic `session_end` (`exit_code: None` preserves prior code)
pub(super) async fn mark_remote_session_exited(
    state: &AppState,
    peer: &Arc<PeerFanout>,
    session_id: &str,
    code: Option<i32>,
) {
    let now = events::now_ms();
    {
        let mut sessions = peer.sessions.write().await;
        let Some(rec) = sessions.get_mut(session_id) else {
            return;
        };
        rec.state = crate::state::State::Exited;
        rec.awaiting_answer = false;
        rec.pending_question = None;
        if code.is_some() {
            rec.exit_code = code;
        }
        rec.exited_at_ms = Some(now);
        rec.last_state_change_ms = now;
    }
    // shares outlive the session and are retired by the owner's retention clock
    if let Some(rf) = state.remote_fanouts.read().await.get(session_id) {
        rf.publish(Arc::new(WsEvent::Event {
            seq: 0,
            session_id: session_id.to_string(),
            event: serde_json::json!({
                "kind": "session_end",
                "ts_ms": events::now_ms(),
                "exit_code": code,
                "machine_id": peer.machine_id,
            }),
        }));
    }
    state.sync_writer.forget_session_mirror(session_id).await;
}

pub(super) fn dismiss_session_in_background(state: &AppState, session_id: String) {
    let writer = state.sync_writer.clone();
    tokio::spawn(async move {
        if let Err(error) = writer.write_session_dismiss(&session_id).await {
            tracing::error!("sync writer: {error:#}");
        }
    });
}

pub(super) async fn remote_session_already_stopped(peer: &PeerFanout, session_id: &str) -> bool {
    let sessions = peer.sessions.read().await;
    match sessions.get(session_id) {
        // use owner-reported state because local probes cannot reach peer sockets
        Some(record) => !session::is_mirror_record_live(record),
        None => false,
    }
}

pub(super) async fn mirrored_parent_is(
    state: &AppState,
    session_id: &str,
    parent_id: &str,
) -> bool {
    let Some((record, _)) = remote_session_record(state, session_id).await else {
        return false;
    };
    record.parent_id.as_deref() == Some(parent_id)
}

const SPAWN_RECONCILE_TIMEOUT: Duration = Duration::from_secs(30);
const SPAWN_RECONCILE_POLL: Duration = Duration::from_millis(500);
pub(super) const SPAWN_LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// longer than reconcile timeout because absence proof scans the session archive
pub(crate) const MACHINE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const REMOTE_SPAWN_ACK_BUDGET: Duration =
    Duration::from_secs(crate::commands::spawn::SESSION_START_CEILING.as_secs() + 30);
/// worst-case ack budget plus reconcile window and final lookup
pub(crate) const REMOTE_SPAWN_ANSWER_WORST_CASE: Duration = Duration::from_secs(
    REMOTE_SPAWN_ACK_BUDGET.as_secs()
        + SPAWN_RECONCILE_TIMEOUT.as_secs()
        + SPAWN_LOOKUP_TIMEOUT.as_secs(),
);

/// answers a respawn request from its operation receipt before any generic launch attempt
fn respawn_request_ack(launch_token: &str) -> anyhow::Result<Option<RequestAck>> {
    use crate::commands::respawn::RespawnRequestOutcome;
    Ok(Some(
        match crate::commands::respawn::respawn_request_outcome(launch_token) {
            RespawnRequestOutcome::None => return Ok(None),
            RespawnRequestOutcome::Found(record) => return record_lookup_ack(&record).map(Some),
            RespawnRequestOutcome::Pending { .. } => RequestAck {
                session_id: None,
                payload: Some(serde_json::json!({ "pending": true })),
            },
            // abandoned requests keep their unknown message so callers settle like a failure
            RespawnRequestOutcome::Absent { error }
            | RespawnRequestOutcome::Abandoned { error } => RequestAck {
                session_id: None,
                payload: Some(serde_json::json!({ "found": false, "failed": error })),
            },
            RespawnRequestOutcome::Unknown { error } => anyhow::bail!(error),
        },
    ))
}

/// answers a launch-token lookup from local records or in-flight attempt receipts
pub(super) fn answer_spawn_lookup(launch_token: &str) -> anyhow::Result<RequestAck> {
    execution_lookup_ack(launch_token, answer_spawn_lookup_inner(launch_token)?)
}

pub(super) fn execution_lookup_ack(
    launch_token: &str,
    mut ack: RequestAck,
) -> anyhow::Result<RequestAck> {
    if let Some(receipt) = crate::execution_receipt::read(launch_token)? {
        let payload = ack.payload.get_or_insert_with(|| serde_json::json!({}));
        if let Some(session_id) = &receipt.session_id {
            ack.session_id = Some(session_id.clone());
            payload["found"] = true.into();
            payload["settled_absent"] = false.into();
        }
        payload["execution"] = serde_json::to_value(receipt)?;
    }
    Ok(ack)
}

fn answer_spawn_lookup_inner(launch_token: &str) -> anyhow::Result<RequestAck> {
    if crate::launch_attempt::requires_reservation(launch_token) {
        let attempt = crate::launch_attempt::settle(launch_token, Duration::ZERO)?;
        if crate::launch_attempt::is_reserved(launch_token)? {
            return attempt_lookup_ack(launch_token, Some(attempt));
        }
    }
    if let Some(ack) = active_launch_lookup_ack(launch_token)? {
        return Ok(ack);
    }
    if matches!(
        crate::launch_attempt::peek(launch_token)?,
        Some(crate::launch_attempt::Attempt::Failed {
            session_absent: false,
            ..
        })
    ) {
        crate::launch_attempt::repair(launch_token)?;
    }
    if let Some(record) = crate::session::find_by_launch_token(launch_token)? {
        return record_lookup_ack(&record);
    }
    if let Some(ack) = respawn_request_ack(launch_token)? {
        return Ok(ack);
    }
    let attempt = crate::launch_attempt::settle(launch_token, Duration::ZERO)?;
    attempt_lookup_ack(launch_token, Some(attempt))
}

pub(super) fn answer_spawn_lookup_readonly(launch_token: &str) -> anyhow::Result<RequestAck> {
    execution_lookup_ack(
        launch_token,
        answer_spawn_lookup_readonly_inner(launch_token)?,
    )
}

fn answer_spawn_lookup_readonly_inner(launch_token: &str) -> anyhow::Result<RequestAck> {
    if let Some(ack) = active_launch_lookup_ack(launch_token)? {
        return Ok(ack);
    }
    if let Some(record) = crate::session::find_by_launch_token(launch_token)? {
        return record_lookup_ack(&record);
    }
    if let Some(ack) = respawn_request_ack(launch_token)? {
        return Ok(ack);
    }
    attempt_lookup_ack(launch_token, crate::launch_attempt::peek(launch_token)?)
}

fn active_launch_lookup_ack(launch_token: &str) -> anyhow::Result<Option<RequestAck>> {
    if let Some(attempt) = crate::launch_attempt::peek(launch_token)?
        && (crate::launch_attempt::is_reserved(launch_token)?
            || attempt.may_still_start(launch_token)?)
    {
        if let Some(record) = crate::session::find_live_by_launch_token(launch_token)? {
            return record_lookup_ack(&record).map(Some);
        }
        // executor still owns the outcome; history scans cannot prove absence yet
        return attempt_lookup_ack(launch_token, Some(attempt)).map(Some);
    }
    Ok(None)
}

fn attempt_lookup_ack(
    launch_token: &str,
    attempt: Option<crate::launch_attempt::Attempt>,
) -> anyhow::Result<RequestAck> {
    use crate::launch_attempt::Attempt;
    match attempt {
        // pruned request fences cannot prove the logical request never launched
        Some(Attempt::Abandoned) if crate::launch_attempt::is_request_token(launch_token) => {
            anyhow::bail!(
                "launch request `{launch_token}` outcome is unknown: its target receipt may have expired"
            )
        }
        None => Ok(RequestAck {
            session_id: None,
            payload: Some(serde_json::json!({ "found": false })),
        }),
        Some(Attempt::Pending { .. }) => Ok(RequestAck {
            session_id: None,
            payload: Some(serde_json::json!({
                "pending": true,
                "reserved": crate::launch_attempt::is_reserved(launch_token)?,
                "progress": crate::launch_attempt::progress(launch_token)?,
            })),
        }),
        Some(Attempt::Started { session_id }) => {
            if let Some(record) = crate::session::find_by_launch_token(launch_token)? {
                return record_lookup_ack(&record);
            }
            Ok(RequestAck {
                session_id: Some(session_id),
                payload: Some(serde_json::json!({})),
            })
        }
        Some(Attempt::Failed { error, .. }) => {
            crate::launch_attempt::mark_failure_read(launch_token)?;
            Ok(RequestAck {
                session_id: None,
                payload: Some(serde_json::json!({ "found": false, "failed": error })),
            })
        }
        Some(Attempt::Abandoned) => Ok(RequestAck {
            session_id: None,
            payload: Some(serde_json::json!({ "found": false, "settled_absent": true })),
        }),
    }
}

/// returns an existing receipt for started/pending retried spawns, or None for terminal failures
pub(super) async fn duplicate_spawn_receipt(launch_token: &str) -> Option<RequestAck> {
    let owned = launch_token.to_owned();
    tokio::task::spawn_blocking(move || already_used_spawn_receipt(&owned))
        .await
        .ok()
        .flatten()
}

/// builds refusal message for a spent launch token, replaying any saved failure
pub(super) fn used_launch_token_message(token: &str, begin_error: &anyhow::Error) -> String {
    match crate::launch_attempt::peek(token) {
        Ok(Some(crate::launch_attempt::Attempt::Failed { error, .. })) => format!(
            "launch under token `{token}` already failed: {error}; the token is spent, relaunch with a new token"
        ),
        _ => format!(
            "launch token `{token}` was already used; refusing a second launch: {begin_error:#}"
        ),
    }
}

pub(super) fn already_used_spawn_receipt(launch_token: &str) -> Option<RequestAck> {
    let attempt = crate::launch_attempt::peek(launch_token).ok()?;
    let mut ack = answer_spawn_lookup(launch_token).ok()?;
    if ack.session_id.is_none() {
        let session_id = match attempt {
            Some(crate::launch_attempt::Attempt::Pending { .. })
                if ack
                    .payload
                    .as_ref()
                    .and_then(|payload| payload.get("pending"))
                    .and_then(Json::as_bool)
                    == Some(true) =>
            {
                return Some(ack);
            }
            Some(crate::launch_attempt::Attempt::Started { session_id }) => session_id,
            _ => return None,
        };
        let record = crate::session::find_by_launch_token(launch_token).ok()??;
        if record.id != session_id || record.failed_to_start() {
            return None;
        }
        ack.session_id = Some(session_id);
    }
    if ack.session_id.is_none() || startup_failure_receipt(&ack) {
        return None;
    }
    Some(ack)
}

/// distinguishes startup failures from post-start `exit_reason` notes
fn startup_failure_receipt(ack: &RequestAck) -> bool {
    ack.payload
        .as_ref()
        .and_then(|payload| payload.get("startup_failed"))
        .and_then(Json::as_bool)
        .unwrap_or(false)
}

/// builds an authoritative lookup ack from a session record's owner state (not socket probes)
fn record_lookup_ack(record: &crate::session::SessionRecord) -> anyhow::Result<RequestAck> {
    // release leftover first-prompt gate on exited sessions so lookups do not stay pending forever
    let exited = record.state == crate::state::State::Exited;
    if exited && !crate::session::spawn_delivery_pending(&record.id)? {
        crate::session::clear_startup_prompt(&record.id)?;
    }
    if crate::commands::spawn::initial_delivery_pending(&record.id)? {
        return Ok(RequestAck {
            session_id: None,
            payload: Some(serde_json::json!({ "pending": true })),
        });
    }
    let token = record
        .launch_token
        .as_deref()
        .context("lookup record lacks launch token")?;
    let refreshed = crate::session::load_record_readonly(&record.id)?;
    if refreshed.launch_token.as_deref() != Some(token) {
        anyhow::bail!("launch record changed during delivery lookup");
    }
    let record = refreshed;
    let mut view = serde_json::to_value(&record)?;
    crate::redaction::redact_json_value(&mut view);
    Ok(RequestAck {
        session_id: Some(record.id.clone()),
        payload: Some(serde_json::json!({
            "live": !matches!(record.state, crate::state::State::Exited),
            "exit_reason": record.exit_reason,
            "startup_failed": record.failed_to_start(),
            "record": view,
        })),
    })
}

/// reconciles a spawn outcome with the target machine after its reply is lost (`exit_completes` treats non-failed exits as started)
pub(super) async fn reconcile_lost_spawn_token(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    launch_token: &str,
    exit_completes: bool,
) -> Result<String, PeerRequestError> {
    reconcile_lost_spawn_token_until(
        state,
        actor,
        machine_id,
        launch_token,
        exit_completes,
        tokio::time::Instant::now() + SPAWN_RECONCILE_TIMEOUT,
    )
    .await
}

pub(super) async fn remote_spawn_token_lookup(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    launch_token: &str,
    deadline: tokio::time::Instant,
) -> Option<Result<RequestAck, PeerRequestError>> {
    // the coordinator is never its own peer, so a launch it ran itself is read from its records.
    if machine_id == state.machine_id.as_ref() {
        let launch_token = launch_token.to_string();
        return Some(
            tokio::task::spawn_blocking(move || answer_spawn_lookup(&launch_token))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|answered| answered)
                .map_err(|error| PeerRequestError::Unreachable(format!("{error:#}"))),
        );
    }
    if let Some(peer) = online_peer(state, machine_id).await {
        Some(
            peer_request(&peer, SPAWN_LOOKUP_TIMEOUT, {
                let launch_token = launch_token.to_string();
                move |request_id| FedServerMsg::SpawnLookup {
                    request_id,
                    launch_token,
                    read_only: false,
                }
            })
            .await,
        )
    } else if crate::commands::cloud_writer::command_transport_available() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let lookup_deadline = crate::session::now_ms()
            .saturating_add(remaining.min(SPAWN_LOOKUP_TIMEOUT).as_millis() as u64);
        Some(
            fetch_remote_launch_until(
                state,
                actor,
                machine_id,
                launch_token,
                true,
                lookup_deadline,
            )
            .await
            .map(|lookup| RequestAck {
                session_id: lookup.session_id.clone(),
                payload: Some(serde_json::to_value(lookup).expect("launch lookup response")),
            })
            .map_err(|error| PeerRequestError::Unreachable(error.message)),
        )
    } else {
        None
    }
}

pub(crate) const SPAWN_NEVER_REACHED: &str = "the spawn never reached";

pub(super) async fn reconcile_lost_spawn_token_until(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    launch_token: &str,
    exit_completes: bool,
    deadline: tokio::time::Instant,
) -> Result<String, PeerRequestError> {
    let mut saw_unproved_absence = false;
    let mut saw_pending = false;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            if saw_pending {
                return Err(PeerRequestError::StillPreparing {
                    machine_id: machine_id.to_string(),
                    launch_token: launch_token.to_string(),
                });
            }
            if saw_unproved_absence {
                return Err(PeerRequestError::Unreachable(format!(
                    "spawn reply from `{machine_id}` was lost and its negative lookups \
                     for launch token `{launch_token}` did not prove receipt settlement; \
                     the target may predate launch receipts, so update it and retry with a fresh token"
                )));
            }
            return Err(PeerRequestError::Unreachable(format!(
                "spawn reply from `{machine_id}` was lost and launch token \
                 `{launch_token}` could not be confirmed there"
            )));
        }
        let Some(lookup) =
            remote_spawn_token_lookup(state, actor, machine_id, launch_token, deadline).await
        else {
            // wait for peer reconnect instead of guessing when link flapped
            let registered = state.peer_registered.notified();
            tokio::pin!(registered);
            registered.as_mut().enable();
            let sleep_until = std::cmp::min(deadline, now + SPAWN_RECONCILE_POLL);
            tokio::select! {
                _ = &mut registered => {}
                _ = tokio::time::sleep_until(sleep_until) => {}
            }
            continue;
        };
        match lookup {
            Ok(ack) => {
                let payload = ack.payload.unwrap_or(Json::Null);
                // keep polling while target reports pending preparation
                if payload.get("pending").and_then(Json::as_bool) == Some(true) {
                    saw_pending = true;
                    let sleep_until =
                        std::cmp::min(deadline, tokio::time::Instant::now() + SPAWN_RECONCILE_POLL);
                    tokio::time::sleep_until(sleep_until).await;
                    continue;
                }
                // keep polling on unproved negatives (record may still be racing) unless an attempt failure is authoritative
                if payload.get("found").and_then(Json::as_bool) == Some(false) {
                    if let Some(reason) = payload.get("failed").and_then(Json::as_str) {
                        return Err(PeerRequestError::Rejected(format!(
                            "the spawn failed on `{machine_id}`: {reason}; nothing is \
                             running there, so a fresh retry is safe"
                        )));
                    }
                    if payload.get("settled_absent").and_then(Json::as_bool) != Some(true) {
                        saw_unproved_absence = true;
                        let sleep_until = std::cmp::min(
                            deadline,
                            tokio::time::Instant::now() + SPAWN_RECONCILE_POLL,
                        );
                        tokio::time::sleep_until(sleep_until).await;
                        continue;
                    }
                    return Err(PeerRequestError::Rejected(format!(
                        "{SPAWN_NEVER_REACHED} `{machine_id}`: its reply was lost and no \
                         session there carries launch token `{launch_token}`, so a retry is safe"
                    )));
                }
                let session_id = ack.session_id.ok_or_else(|| {
                    PeerRequestError::Unreachable(
                        "launch token lookup ack carried no session id".into(),
                    )
                })?;
                if payload.get("startup_failed").and_then(Json::as_bool) == Some(true) {
                    let reason = payload
                        .get("exit_reason")
                        .and_then(Json::as_str)
                        .unwrap_or("no reason recorded");
                    return Err(PeerRequestError::Rejected(format!(
                        "spawned session `{session_id}` failed to start: {reason}"
                    )));
                }
                if !exit_completes && payload.get("live").and_then(Json::as_bool) == Some(false) {
                    return Err(PeerRequestError::Rejected(format!(
                        "spawned session `{session_id}` exited while it was starting"
                    )));
                }
                tracing::info!(
                    session_id,
                    launch_token = %launch_token,
                    "federation: lost spawn reply resolved from the target's launch token"
                );
                return Ok(session_id);
            }
            // target refusal to inspect leaves outcome unknown rather than absent
            Err(
                PeerRequestError::Rejected(reason)
                | PeerRequestError::Answered {
                    message: reason, ..
                },
            ) => {
                return Err(PeerRequestError::Unreachable(format!(
                    "spawn reply from `{machine_id}` was lost and it could not look up launch \
                     token `{launch_token}`: {reason}"
                )));
            }
            // wait briefly on transient link drop without busy-spinning
            Err(PeerRequestError::Unreachable(_) | PeerRequestError::StillPreparing { .. }) => {
                let sleep_until =
                    std::cmp::min(deadline, tokio::time::Instant::now() + SPAWN_RECONCILE_POLL);
                tokio::time::sleep_until(sleep_until).await;
            }
        }
    }
}

/// selects missing sessions from a `SessionSync` snapshot (backfill only, never overwrites live/retired mirror state)
pub(super) fn sessions_to_backfill(
    snapshot: Vec<SessionRecord>,
    mirrored: &HashMap<String, SessionRecord>,
) -> Vec<SessionRecord> {
    snapshot
        .into_iter()
        .filter(|record| !mirrored.contains_key(&record.id))
        .collect()
}

/// owner-set settings synced whole across snapshots because events never carry them
#[derive(PartialEq)]
pub(super) struct OwnerSettings {
    pub(super) pause: Option<crate::pause::PauseState>,
    pub(super) chat_controls: session::ChatControls,
    pub(super) runner: Option<String>,
    pub(super) runner_mode: Option<crate::config_engine::RunnerMode>,
    pub(super) runner_options:
        std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    pub(super) runner_schema: Option<crate::config_engine::ResolvedRunnerSchema>,
    pub(super) config_revision: Option<String>,
    pub(super) launch_account: Option<crate::accounts::LaunchAccountMetadata>,
}

impl OwnerSettings {
    pub(super) fn of(record: &SessionRecord) -> Self {
        Self {
            pause: record.pause,
            chat_controls: record.chat_controls,
            runner: record.runner.clone(),
            runner_mode: record.runner_mode,
            runner_options: record.runner_options.clone(),
            runner_schema: record.runner_schema.clone(),
            config_revision: record.config_revision.clone(),
            launch_account: record.launch_account.clone(),
        }
    }

    pub(super) fn apply(self, record: &mut SessionRecord) {
        record.pause = self.pause;
        record.chat_controls = self.chat_controls;
        record.runner = self.runner;
        record.runner_mode = self.runner_mode;
        record.runner_options = self.runner_options;
        record.runner_schema = self.runner_schema;
        record.config_revision = self.config_revision;
        record.launch_account = self.launch_account;
    }
}

pub(super) async fn mirror_remote_session(
    state: &AppState,
    peer: &Arc<PeerFanout>,
    mut record: SessionRecord,
) -> bool {
    if paths::validate_session_id(&record.id).is_err() {
        return false;
    }
    // migrated sessions keep their original owner's prefix; move record proves ownership
    if let Some(compact) = crate::session_id::parse(&record.id)
        && compact.machine_prefix != peer.session_prefix
        && crate::session_move::moved_owner(&record.id).as_deref() != Some(peer.machine_id.as_str())
    {
        tracing::warn!(
            peer = %peer.machine_id,
            session = %record.id,
            assigned_prefix = %peer.session_prefix,
            "federation: rejected compact session id outside peer namespace"
        );
        return false;
    }
    if !remote_session_id_available_for_peer(state, peer, &record.id).await {
        return false;
    }
    record.machine_id = Some(peer.machine_id.clone());
    let id = record.id.clone();
    let (identity_changed, published_record) = {
        let mut sessions = peer.sessions.write().await;
        let identity_changed = if let Some(existing) = sessions.get(&id) {
            preserve_resolved_runtime_identity(existing, &mut record);
            existing.slug != record.slug
                || existing.title != record.title
                || existing.slug_pinned != record.slug_pinned
                || existing.parent_id != record.parent_id
        } else {
            true
        };
        sessions.insert(id.clone(), record.clone());
        (identity_changed, record)
    };
    if identity_changed {
        publish_session_identity(state, &published_record, Some(peer.machine_id.clone())).await;
    }
    state
        .remote_fanouts
        .write()
        .await
        .entry(id)
        .or_insert_with(|| Arc::new(RemoteFanout::new()));
    true
}

/// minimum gap between redundant `Detach` nudges per client
const TERM_DETACH_RESEND_GAP: Duration = Duration::from_secs(30);

/// throttles `Detach` nudges per client and prunes stale ids so peer maps stay bounded
fn term_detach_due(sent: &mut HashMap<String, Instant>, client_id: &str, now: Instant) -> bool {
    if let Some(last) = sent.get(client_id)
        && now.duration_since(*last) < TERM_DETACH_RESEND_GAP
    {
        return false;
    }
    sent.insert(client_id.to_string(), now);
    sent.retain(|_, last| now.duration_since(*last) < TERM_DETACH_RESEND_GAP);
    true
}

#[cfg(test)]
mod term_detach_tests {
    use super::{TERM_DETACH_RESEND_GAP, term_detach_due};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    #[test]
    fn gap_expiry_sends_again_and_other_clients_are_independent() {
        let mut sent = HashMap::new();
        let start = Instant::now();
        assert!(term_detach_due(&mut sent, "tc-1", start));
        assert!(term_detach_due(&mut sent, "tc-2", start));
        let almost = start + TERM_DETACH_RESEND_GAP - Duration::from_secs(1);
        assert!(!term_detach_due(&mut sent, "tc-1", almost));
        assert!(!term_detach_due(&mut sent, "tc-2", almost));
        assert!(term_detach_due(
            &mut sent,
            "tc-1",
            start + TERM_DETACH_RESEND_GAP,
        ));
    }
}

pub(super) async fn handle_fed_client_frame(
    state: &AppState,
    peer: &Arc<PeerFanout>,
    mirror: &mut FederatedMirrorBatch,
    frame: FedClientMsg,
) -> bool {
    match frame {
        FedClientMsg::Hello { .. } => {}
        FedClientMsg::SessionStart { session, .. } => {
            mirror_remote_session(state, peer, *session).await;
        }
        FedClientMsg::SessionSync {
            machine_id,
            sessions,
        } => {
            if machine_id != peer.machine_id {
                return true;
            }
            let mut updated_identities = Vec::new();
            let backfill = {
                let mut mirrored = peer.sessions.write().await;
                for incoming in &sessions {
                    if let Some(existing) = mirrored.get(&incoming.id) {
                        let changed = existing.slug != incoming.slug
                            || existing.title != incoming.title
                            || existing.slug_pinned != incoming.slug_pinned
                            || existing.parent_id != incoming.parent_id;
                        if changed {
                            // refresh identity without clobbering event-applied state
                            let mut inc = existing.clone();
                            inc.slug = incoming.slug.clone();
                            inc.title = incoming.title.clone();
                            inc.slug_pinned = incoming.slug_pinned;
                            inc.parent_id = incoming.parent_id.clone();
                            mirrored.insert(inc.id.clone(), inc.clone());
                            updated_identities.push(inc);
                        }
                    }
                    if let Some(existing) = mirrored.get_mut(&incoming.id) {
                        OwnerSettings::of(incoming).apply(existing);
                    }
                }
                sessions_to_backfill(sessions, &mirrored)
            };
            for record in backfill {
                mirror_remote_session(state, peer, record).await;
            }
            for record in updated_identities {
                publish_session_identity(state, &record, Some(peer.machine_id.clone())).await;
            }
            peer.mark_synced();
        }
        FedClientMsg::SessionExit {
            session_id, code, ..
        } => {
            if paths::validate_session_id(&session_id).is_err() {
                return true;
            }
            if !peer.sessions.read().await.contains_key(&session_id) {
                return true;
            }
            // flush remaining chat rows before marking exited
            if !mirror.write(state, peer, &session_id).await {
                return false;
            }
            mark_remote_session_exited(state, peer, &session_id, Some(code)).await;
        }
        FedClientMsg::Event {
            session_id,
            seq,
            event,
            ..
        } => {
            if paths::validate_session_id(&session_id).is_err() {
                return true;
            }
            if !peer.sessions.read().await.contains_key(&session_id)
                && !remote_session_id_available_for_peer(state, peer, &session_id).await
            {
                return true;
            }
            // tag forwarded events with peer machine_id
            let mut tagged = event;
            if let Some(obj) = tagged.as_object_mut() {
                obj.entry("machine_id")
                    .or_insert_with(|| Json::String(peer.machine_id.clone()));
            }
            if seq == 0 && tagged.get("kind").and_then(Json::as_str) == Some("timeline_items") {
                let Some(items) = tagged.get("items").cloned().and_then(|items| {
                    serde_json::from_value::<Vec<crate::turns::TimelineEntry>>(items).ok()
                }) else {
                    return true;
                };
                if items.iter().any(|item| {
                    !crate::projection::is_timeline_item(item.kind)
                        || !item.id.starts_with(&format!("{session_id}:"))
                }) {
                    return true;
                }
                return mirror
                    .write_with_items(state, peer, &session_id, Some(&items))
                    .await;
            }
            let is_summary_preview =
                tagged.get("kind").and_then(Json::as_str) == Some("summary_preview");
            let advances_cursor = peer.event_seq_mode == FedEventSeqMode::RawEventLine
                && seq > 0
                && !is_summary_preview;
            // advance cursor only after rows commit so disconnects replay safely
            if advances_cursor && !mirror.stage(state, peer, &session_id, seq, &tagged).await {
                return false;
            }
            update_remote_session_record_from_event(peer, &session_id, &tagged).await;
            let rf = {
                let map = state.remote_fanouts.read().await;
                map.get(&session_id).cloned()
            };
            let rf = match rf {
                Some(rf) => rf,
                None => {
                    let rf = Arc::new(RemoteFanout::new());
                    state
                        .remote_fanouts
                        .write()
                        .await
                        .insert(session_id.clone(), Arc::clone(&rf));
                    rf
                }
            };
            let remote_record = {
                let sessions = peer.sessions.read().await;
                sessions.get(&session_id).cloned()
            };
            let context = remote_record.as_ref().map(|record| SessionFrameContext {
                record,
                live: peer.is_online() && !matches!(record.state, crate::state::State::Exited),
                local: false,
            });
            if let Some(event) =
                ws_event_for_row_with_context(seq, &session_id, tagged, context, None)
            {
                rf.publish(Arc::new(event));
            }
        }
        FedClientMsg::Alert {
            machine_id,
            alert_id,
            request,
        } => {
            if machine_id != peer.machine_id
                || alert_id.is_empty()
                || alert_id.len() > 128
                || !alert_id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'-')
                || validate_alert(&request).is_err()
            {
                return true;
            }
            let dedupe_key = format!("{machine_id}:{alert_id}");
            let first_delivery = state
                .seen_federated_alerts
                .lock()
                .await
                .insert(dedupe_key.clone());
            let delivered = if first_delivery {
                // keep participant-stamped origin instead of overwriting with coordinator identity
                let digest = request.content_digest();
                let (posted, decided) = record_then_decide(state, &request).await;
                let repeat = match decided {
                    AlertDecision::Suppress => {
                        // ack duplicate only after durable inbox write succeeds
                        let stored = posted.is_some();
                        if !stored {
                            state.seen_federated_alerts.lock().await.remove(&dedupe_key);
                            state.recent_alerts.lock().await.remove(&digest);
                        }
                        let _ = peer
                            .outbound
                            .send(FedServerMsg::AlertAck {
                                alert_id,
                                delivered: stored,
                            })
                            .await;
                        return true;
                    }
                    AlertDecision::Muted => None,
                    AlertDecision::Deliver { suppressed_since } => Some(suppressed_since),
                };
                let decision = inbox_delivery_for(posted.as_ref());
                if let (Some(item), Some(target)) = (&posted, decision.escalate_to) {
                    let item = item.clone();
                    tokio::task::spawn_blocking(move || {
                        match crate::inbox::escalate(&item, &target) {
                            Ok(Some(session_id)) => tracing::info!(
                                session_id,
                                "escalated a federated inbox item to its agent"
                            ),
                            Ok(None) => {}
                            Err(error) => {
                                tracing::warn!("federated inbox escalation failed: {error:#}")
                            }
                        }
                    });
                }
                // sound/notify off-loop so afplay does not block acks for other frames
                if let Some(repeat) = repeat {
                    let request = annotate_suppressed(&request, repeat);
                    let local_delivery = request.clone();
                    broadcast_alert(state, request, None);
                    tokio::task::spawn_blocking(move || {
                        crate::commands::alert::deliver_on_this_machine(&local_delivery);
                    });
                }
                // durable inbox write satisfies delivery even if no UI listener is attached
                let delivered = posted.is_some();
                if !delivered {
                    state.seen_federated_alerts.lock().await.remove(&dedupe_key);
                    // roll back digest so retries are not suppressed by a failed write
                    state.recent_alerts.lock().await.remove(&digest);
                }
                delivered
            } else {
                true
            };
            let _ = peer
                .outbound
                .send(FedServerMsg::AlertAck {
                    alert_id,
                    delivered,
                })
                .await;
        }
        FedClientMsg::InboxItem { machine_id, item } => {
            if machine_id != peer.machine_id
                || item.machine_id.as_deref() != Some(peer.machine_id.as_str())
            {
                return true;
            }
            let item_id = item.item_id.clone();
            let posted = tokio::task::spawn_blocking(move || crate::inbox::accept_federated(*item))
                .await
                .ok()
                .and_then(|result| result.ok());
            let delivered = posted.is_some();
            // ack on durable write before afplay/notification so asks do not wait seconds
            let _ = peer
                .outbound
                .send(FedServerMsg::InboxItemAck {
                    item_id: item_id.clone(),
                    delivered,
                })
                .await;
            if let Some(item) = posted {
                let decision = inbox_delivery_for(Some(&item));
                if decision.notify == crate::config::InboxNotify::Push && !item.muted {
                    let request = crate::commands::alert::AlertRequest {
                        require_coordinator: false,
                        title: item.title.clone(),
                        message: if item.body.is_empty() {
                            item.title.clone()
                        } else {
                            item.body.clone()
                        },
                        tier: crate::commands::alert::AlertTier::Strong,
                        severity: Some(crate::commands::alert::AlertSeverity::Info),
                        reference: None,
                        session_id: item.session_id.clone(),
                        session_label: Some(item.thread_title.clone()),
                        machine: None,
                        project: item.project_id.clone(),
                    };
                    let local_delivery = request.clone();
                    let presented = matches!(
                        item.kind,
                        crate::inbox::InboxKind::Share
                            | crate::inbox::InboxKind::Question
                            | crate::inbox::InboxKind::Update
                    )
                    .then(|| item.item_id.clone());
                    broadcast_alert(state, request, presented);
                    tokio::task::spawn_blocking(move || {
                        crate::commands::alert::deliver_on_this_machine(&local_delivery);
                    });
                }
                if let Some(target) = decision.escalate_to {
                    tokio::task::spawn_blocking(move || {
                        match crate::inbox::escalate(&item, &target) {
                            Ok(Some(session_id)) => tracing::info!(
                                session_id,
                                "escalated a federated inbox item to its agent"
                            ),
                            Ok(None) => {}
                            Err(error) => {
                                tracing::warn!("federated inbox item escalation failed: {error:#}")
                            }
                        }
                    });
                }
            }
        }
        FedClientMsg::InboxAnswerAck { item_id } => {
            let machine_id = peer.machine_id.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                crate::inbox::acknowledge_origin_answer_for(&item_id, &machine_id)
            })
            .await
            .unwrap_or_else(|error| Err(anyhow::anyhow!("join: {error}")))
            {
                tracing::warn!("acknowledge origin inbox answer: {error:#}");
            }
        }
        FedClientMsg::InboxReadAck { item_id } => {
            if let Err(error) =
                tokio::task::spawn_blocking(move || crate::inbox::acknowledge_origin_read(&item_id))
                    .await
                    .unwrap_or_else(|error| Err(anyhow::anyhow!("join: {error}")))
            {
                tracing::warn!("acknowledge origin inbox read: {error:#}");
            }
        }
        FedClientMsg::PluginValue { row } => {
            if row.machine_id == peer.machine_id {
                state.sync_writer.copy_plugin(*row).await;
            }
        }
        FedClientMsg::ShareSync { machine_id, shares } => {
            if machine_id != peer.machine_id {
                return true;
            }
            let next = accepted_peer_shares(shares);
            retain_connected_peer_shares(state, &peer.machine_id, &next, crate::session::now_ms())
                .await;
            let upserts: Vec<(ShareItem, Option<String>)> = {
                let mut shares = peer.shares.write().await;
                if *shares != next {
                    // stamp machine_id so shares remain readable after their session exits
                    let changed = next
                        .iter()
                        .filter(|(share_id, item)| shares.get(*share_id) != Some(*item))
                        .map(|(_, item)| (item.clone(), Some(peer.machine_id.clone())))
                        .collect();
                    *shares = next;
                    state
                        .share_generation
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    changed
                } else {
                    Vec::new()
                }
            };
            if !upserts.is_empty() {
                let sync_writer = Arc::clone(&state.sync_writer);
                tokio::spawn(async move {
                    sync_writer.write_share_items_upsert(&upserts).await;
                });
            }
        }
        FedClientMsg::TermStream {
            client_id,
            session_id,
            frame,
        } => {
            let sender = state
                .remote_term_clients
                .read()
                .await
                .get(&client_id)
                .cloned();
            let Some(sender) = sender else {
                // rate-limit detach nudges per client so redundant frames do not rebuild actors
                if !term_detach_due(
                    &mut state
                        .term_detach_sent
                        .lock()
                        .expect("term detach map poisoned"),
                    &client_id,
                    Instant::now(),
                ) {
                    return true;
                }
                let Ok(actor) = configured_principal_actor(
                    crate::config_engine::PrincipalKind::Service,
                    "federation-term-cleanup",
                    crate::session::now_ms(),
                ) else {
                    return true;
                };
                let _ = peer
                    .outbound
                    .send(FedServerMsg::AuthorizedTermCtl {
                        actor,
                        client_id,
                        session_id,
                        term_op: federation::FedTermOp::Detach,
                    })
                    .await;
                return true;
            };
            if sender.try_send(Arc::new(WsEvent::Raw(frame))).is_err() {
                // drop slow client without tearing down the stream source
                state.remote_term_clients.write().await.remove(&client_id);
                if !term_detach_due(
                    &mut state
                        .term_detach_sent
                        .lock()
                        .expect("term detach map poisoned"),
                    &client_id,
                    Instant::now(),
                ) {
                    return true;
                }
                let Ok(actor) = configured_principal_actor(
                    crate::config_engine::PrincipalKind::Service,
                    "federation-term-cleanup",
                    crate::session::now_ms(),
                ) else {
                    return true;
                };
                let _ = peer
                    .outbound
                    .send(FedServerMsg::AuthorizedTermCtl {
                        actor,
                        client_id,
                        session_id,
                        term_op: federation::FedTermOp::Detach,
                    })
                    .await;
            }
        }
        // applied at read time in `apply_peer_ping` to stay ahead of mirror backpressure
        FedClientMsg::Ping { .. } => {}
    }
    true
}

/// updates peer load/health snapshots at read time instead of queueing behind ordered mirror writes
pub(super) fn apply_peer_ping(
    peer: &Arc<federation::PeerFanout>,
    fleet_samples: &machine_sample::FleetSamples,
    load: Option<crate::machine::MachineLoad>,
    retention: Option<Box<crate::retention::RetentionReport>>,
) {
    if peer.set_load(load) {
        fleet_samples.invalidate();
    }
    let retention_changed = peer.set_retention_report(retention.as_deref().cloned());
    if retention_changed
        && let Some(report) = retention.as_ref()
        && (report.over_budget() || report.has_error())
    {
        tracing::error!(
            peer = %peer.machine_id,
            over_budget_bytes = report.over_budget_bytes,
            armed = report.armed,
            last_error = report.last_error.as_deref().unwrap_or(""),
            "federation peer PTY retention became unhealthy"
        );
    }
}

pub(super) fn preserve_resolved_runtime_identity(
    existing: &SessionRecord,
    incoming: &mut SessionRecord,
) {
    if !session::is_resolved_runtime_model(incoming.model.as_deref())
        && session::is_resolved_runtime_model(existing.model.as_deref())
    {
        incoming.model.clone_from(&existing.model);
    }
    if incoming.effort.as_deref().is_none_or(str::is_empty) {
        incoming.effort.clone_from(&existing.effort);
    }
}

/// mirrors peer file/folder shares across session exits; drops session-kind pointers
pub(super) fn accepted_peer_shares(shares: Vec<ShareItem>) -> HashMap<String, ShareItem> {
    shares
        .into_iter()
        .filter(|item| item.session_id.is_some() && !matches!(item.kind, share::ShareKind::Session))
        .map(|item| (item.share_id.clone(), item))
        .collect()
}

pub(super) fn timeline_entries_for_federated_event(
    seq: u64,
    event: &Json,
) -> Vec<crate::turns::TimelineEntry> {
    let Ok(event) = serde_json::from_value::<Event>(event.clone()) else {
        return Vec::new();
    };
    crate::turns::build_timeline(&[(seq, event)], 0)
}

pub(super) async fn remote_session_id_available_for_peer(
    state: &AppState,
    peer: &Arc<PeerFanout>,
    session_id: &str,
) -> bool {
    // source machine retains ownership until move finalizes
    if crate::session_move::moved_owner(session_id).as_deref() == Some(peer.machine_id.as_str()) {
        return true;
    }
    if local_session_exists(session_id).await {
        return false;
    }
    let peers = {
        let guard = state.peers.read().await;
        guard.values().cloned().collect::<Vec<_>>()
    };
    for other in peers {
        if other.machine_id != peer.machine_id
            && other.sessions.read().await.contains_key(session_id)
        {
            return false;
        }
    }
    true
}

async fn update_remote_session_record_from_event(
    peer: &Arc<PeerFanout>,
    session_id: &str,
    event: &Json,
) {
    let mut sessions = peer.sessions.write().await;
    if let Some(record) = sessions.get_mut(session_id) {
        apply_event_to_session_record(record, event);
    }
}

pub(super) fn apply_event_to_session_record(record: &mut SessionRecord, event: &Json) {
    let Some(kind) = event.get("kind").and_then(Json::as_str) else {
        return;
    };
    let ts_ms = event
        .get("ts_ms")
        .and_then(Json::as_u64)
        .unwrap_or_else(events::now_ms);
    match kind {
        "state" => {
            if let Some(state) = event
                .get("state")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok())
            {
                record.state = state;
            }
            if let Some(awaiting) = event.get("awaiting_answer").and_then(Json::as_bool) {
                record.awaiting_answer = awaiting;
            }
            record.pending_question = if record.awaiting_answer {
                event
                    .get("pending_question")
                    .and_then(|value| serde_json::from_value::<PendingQuestion>(value.clone()).ok())
                    .or_else(|| {
                        let prompt = event.get("question").and_then(Json::as_str)?;
                        if prompt.trim().is_empty() {
                            return None;
                        }
                        Some(
                            record
                                .pending_question
                                .as_ref()
                                .filter(|question| question.prompt == prompt)
                                .cloned()
                                .unwrap_or_else(|| PendingQuestion {
                                    prompt: prompt.to_string(),
                                    ..Default::default()
                                }),
                        )
                    })
            } else {
                None
            };
            record.last_state_change_ms = ts_ms;
        }
        "activity" if event.get("type").and_then(Json::as_str) == Some("question") => {
            let Some(prompt) = event
                .get("prompt")
                .and_then(Json::as_str)
                .filter(|prompt| !prompt.trim().is_empty())
            else {
                return;
            };
            record.state = crate::state::State::Idle;
            record.awaiting_answer = true;
            record.pending_question = Some(PendingQuestion {
                prompt: prompt.to_string(),
                options: question_options_from_json(event.get("options")),
                approval: event
                    .get("approval")
                    .and_then(Json::as_bool)
                    .unwrap_or(false),
                ..Default::default()
            });
            record.last_state_change_ms = ts_ms;
        }
        "summary_preview" => {
            // rolling summary never modifies pinned title or slug
            if let Some(value) = event.get("latest_summary") {
                record.latest_summary = if value.is_null() {
                    None
                } else {
                    serde_json::from_value(value.clone()).ok()
                };
            }
        }
        "activity" if event.get("type").and_then(Json::as_str) == Some("assistant_message") => {
            // update live model switches while preserving last known model on model-less rows
            if let Some(model) = event
                .get("model")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                record.model = Some(model.to_string());
            }
            if let Some(effort) = event
                .get("effort")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|effort| !effort.is_empty())
            {
                record.effort = Some(effort.to_string());
            }
        }
        "activity"
            if event.get("type").and_then(Json::as_str) == Some("user_message")
                && record.title.is_none() =>
        {
            if let Some(text) = event.get("text").and_then(Json::as_str)
                && let Some(title) = crate::title::title_from_prompt(text)
            {
                if !record.slug_pinned {
                    record.slug = crate::title::session_slug_from_prompt_title(&title);
                    record.slug_pinned = record.slug.is_some();
                }
                record.title = Some(title);
            }
        }
        _ => {}
    }
}

// only compress replicated metadata. commands and terminal traffic stay on the text path.
pub(super) fn server_frame(version: u32, msg: &FedServerMsg) -> Result<Message> {
    let text = serde_json::to_string(msg)?;
    if version >= federation::FEDERATION_PROTOCOL_GZIP_SNAPSHOTS
        && matches!(
            msg,
            FedServerMsg::ShareSnapshot { .. } | FedServerMsg::HelloAck { .. }
        )
    {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(text.as_bytes())?;
        return Ok(Message::Binary(gzip.finish()?.into()));
    }
    Ok(Message::Text(text.into()))
}

pub(super) async fn send_server_frame<S>(
    sink: &mut S,
    version: u32,
    msg: &FedServerMsg,
) -> Result<(), FedWriterClose>
where
    S: futures::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    let frame = server_frame(version, msg).map_err(|_| FedWriterClose::EncodeFailed)?;
    let (len, kind) = match &frame {
        Message::Text(text) => (text.len(), "text"),
        Message::Binary(bytes) => (bytes.len(), "gzip"),
        _ => unreachable!(),
    };
    federation_sink_send(sink, frame, len, kind)
        .await
        .map(|_| ())
        .map_err(FedWriterClose::Flush)
}

async fn send_fed(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    msg: &FedServerMsg,
) -> Result<(), ()> {
    send_server_frame(ws_tx, federation::FEDERATION_PROTOCOL_LEGACY, msg)
        .await
        .map_err(|_| ())
}
