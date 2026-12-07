use super::*;

// --- WS /federation (coordinator side) -------------------------------------

pub(super) const FEDERATION_WS_MAX_BYTES: usize = 128 * 1024 * 1024;

/// How many coordinator data reads (`DataRequest`/`MachineRequest`/`Spawn`/
/// `Lifecycle`) a participant executes concurrently. Reads used to run inline
/// in the federation select loop, so one slow transcript render stalled every
/// other request AND the outbound live-event stream (head-of-line blocking —
/// the "remote machine feels frozen" failure). Bounded so a request storm
/// can't exhaust the blocking pool.
pub(super) const FED_DATA_CONCURRENCY: usize = 8;
// observation and placement need metadata while large transcript and share
// reads fill the bulk pool.
pub(super) const FED_METADATA_CONCURRENCY: usize = 2;
// raw exec output used to take a metadata permit. inventory builds hold those
// two slots for seconds, and the finished command then hit the federation
// timeout before the client could report the exit.
pub(super) const FED_COMMAND_OUTPUT_CONCURRENCY: usize = 8;
// one session's view is a bounded read of that session's own log. it gets its
// own pool so a slow fleet inventory or endpoints refresh holding the metadata
// permits cannot queue it behind them: queued views hold their per-session
// in-flight slots while the coordinator times out and retries, which fills the
// cap and turns every later read of a completed session into a busy refusal.
pub(super) const FED_SESSION_VIEW_CONCURRENCY: usize = 4;
/// a view compute reads the session's worktree policy and state; a stalled
/// volume under that path blocks the read forever and, with it, a view permit.
/// the compute wait is abandoned past this deadline so the caller gets a typed
/// error, but the permit and the per-session in-flight slot move to a reaper
/// that holds them until the still-running blocking read exits. releasing them
/// at the deadline lets timed-out reads accumulate past the caps and exhaust
/// the blocking pool, so the caps keep counting live work instead.
pub(super) const FED_SESSION_VIEW_COMPUTE_DEADLINE: Duration = Duration::from_secs(20);

pub(super) struct FederatedReadLimits {
    pub(super) bulk: Arc<tokio::sync::Semaphore>,
    pub(super) metadata: Arc<tokio::sync::Semaphore>,
    pub(super) command_output: Arc<tokio::sync::Semaphore>,
    pub(super) session_view: Arc<tokio::sync::Semaphore>,
    pub(super) inflight: Arc<std::sync::Mutex<HashMap<String, u32>>>,
}

/// How many frames from a peer the coordinator may have read but not yet
/// handled. Acks are routed on the read task itself, so this only bounds how
/// far the (heavier, ordered) mirroring worker may fall behind before the read
/// task applies backpressure. Mirrored events are idempotent per
/// (session, seq), so a queue is safe: nothing is lost, only delayed — and a
/// bounded one is what keeps a wedged mirror write from growing memory
/// without limit.
const FED_INBOUND_QUEUE: usize = 256;

/// How often a peer connection flushes its resume cursor. The cursor only has
/// to be durable enough to replay from, and replay is idempotent, so ten
/// seconds of coalescing costs ten seconds of re-delivery on a hard crash. each
/// flush rewrites the peer's whole cursor map (200+ KB on a busy peer), so a
/// 1s flush on a steady event stream was that much disk every second.
const CURSOR_FLUSH_INTERVAL: Duration = Duration::from_secs(10);

/// How long a remote session's chat rows may wait for their Zero write, the
/// same window a local session's live mirror uses. A busy remote session sends
/// one frame per tool call, and writing each one rewrote its activity row (and
/// that row's transcript part) hundreds of times in a few minutes, most of the
/// coordinator's Zero change log. Live views never wait on this: they read the
/// forwarded frames.
pub(super) const FEDERATED_MIRROR_INTERVAL: Duration = Duration::from_secs(10);

/// Remote sessions' chat rows between Zero writes, owned by one peer's ordered
/// frame worker. The resume cursor only moves past rows that were written, so
/// a crash or a dropped link replays what was still waiting.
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

    /// Queue one event's rows, writing at once when the session has not been
    /// written within the interval. `false` means a write failed.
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
            // nothing earlier is waiting, so the cursor may move now.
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

    /// Write one session's waiting rows, then advance its cursor.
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

    /// Write every session whose window has passed.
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

/// Max concurrent federated reads the coordinator will hold open for a single
/// (remote session, data kind) pair. Mobile + GUI poll a remote terminal ~once
/// a second; when the owning peer is slow each poll would otherwise stack and
/// pin a client HTTP connection, starving the shared :7777 pool. Beyond this we
/// shed the redundant read immediately — it is an idempotent poll, so the next
/// tick (or a healthier path) picks it up. Paired with the tighter
/// TerminalSnapshot timeout in `peer_data_request`.
pub(super) const MAX_INFLIGHT_REMOTE_DATA_PER_SESSION: u32 = 4;

/// Decrements the per-(session, kind) in-flight count when a federated read
/// finishes, whatever the outcome (success, timeout, peer drop, or shed).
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

/// Reserve one in-flight slot for `key`, or `None` if the pair is already at
/// `MAX_INFLIGHT_REMOTE_DATA_PER_SESSION`. The returned guard releases the slot
/// on drop.
pub(super) fn try_acquire_remote_data_slot(
    map: &Arc<std::sync::Mutex<HashMap<String, u32>>>,
    key: String,
) -> Option<RemoteDataInflightGuard> {
    try_acquire_remote_data_slot_with_limit(map, key, MAX_INFLIGHT_REMOTE_DATA_PER_SESSION)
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

/// How long a single outbound federation frame may take to flush before the
/// participant treats the coordinator link as dead and reconnects. A coordinator
/// whose read side stalls (its process alive, the TCP socket still ESTABLISHED,
/// but no longer draining our writes) fills our OS send buffer; `tx.send` then
/// pends forever, the writer never errors, the connection is never torn down,
/// and every federated spawn/command to this machine times out at the
/// coordinator (surfacing in the app as a "Creating…" that never resolves).
/// Bounding the flush turns that silent half-open stall into a reconnect. Set
/// above the 15s heartbeat so a merely-slow-but-alive link is never torn down.
pub(super) const FED_WRITE_STALL: Duration = Duration::from_secs(20);
const FED_WRITE_MIN_BYTES_PER_SECOND: usize = 512 * 1024;

/// How long a participant waits for a dial, and then for `hello_ack`, before
/// it abandons the attempt and redials. The write bound above never covers a
/// connection that has nothing left to write: a hello the coordinator's kernel
/// acked, answered by a `hello_ack` that Wi-Fi loss never delivered, leaves the
/// socket ESTABLISHED with empty queues on this side while the coordinator has
/// already timed out and forgotten it. Unbounded, these waits held primary-64 off
/// the fleet for hours at a time.
pub(super) const FED_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a connected participant tolerates hearing nothing from the
/// coordinator. The coordinator answers every 15s heartbeat with a pong, so
/// silence this long means the coordinator side is gone (half-open), which the
/// kernel alone would not report for hours. Same bound the coordinator uses to
/// call a silent peer offline.
pub(super) const FED_COORDINATOR_SILENCE: Duration =
    Duration::from_millis(federation::PEER_OFFLINE_MS);

fn federation_write_stall(frame_bytes: usize) -> Duration {
    let transfer_seconds = frame_bytes.div_ceil(FED_WRITE_MIN_BYTES_PER_SECOND) as u64;
    FED_WRITE_STALL.max(Duration::from_secs(transfer_seconds))
}

/// Which way one bounded federation flush failed. A reset socket and a
/// stalled drain both used to surface as the same generic close reason, which
/// hid whether the peer went away or just stopped reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FedFlushFault {
    /// The sink rejected the frame: reset, closed, or otherwise broken.
    SendError,
    /// The sink stayed open but never accepted the frame inside its
    /// [`federation_write_stall`] budget: the far side stopped draining.
    Stalled,
}

/// Metadata for one failed bounded federation flush. Built only on the
/// failure path, so the success path allocates nothing: no payloads, headers,
/// credentials, tokens, or frame bytes are ever recorded — only the frame's
/// size, kind, timing, and (for send errors) the sink's own error text,
/// truncated to a bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FedWriteFault {
    fault: FedFlushFault,
    pub(super) frame_kind: &'static str,
    pub(super) frame_bytes: usize,
    pub(super) elapsed: Duration,
    pub(super) budget: Duration,
    /// Sink error text, truncated; empty for stalls, which have no error.
    pub(super) error: String,
}

impl FedWriteFault {
    /// Stable machine-readable class for logs: `send-error` vs `write-timeout`.
    pub(super) fn label(&self) -> &'static str {
        match self.fault {
            FedFlushFault::SendError => "send-error",
            FedFlushFault::Stalled => "write-timeout",
        }
    }

    /// Human close reason for the connection teardown. Carries only the
    /// metadata above, never frame contents.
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

/// Why a federation socket writer task ended. The connection loops use this to
/// name the teardown instead of collapsing every end into one string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FedWriterClose {
    /// Both queues closed with nothing left to flush.
    Drained,
    /// A frame could not be serialized; nothing reached the socket.
    EncodeFailed,
    /// One bounded flush failed; carries which way plus its metadata.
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

/// Bound a transport error for diagnostics. Failure path only.
fn bound_fed_transport_error(text: &str) -> String {
    const MAX_CHARS: usize = 256;
    if text.chars().count() <= MAX_CHARS {
        return text.to_string();
    }
    text.chars().take(MAX_CHARS).collect()
}

/// Flush one frame to a federation socket under its
/// [`federation_write_stall`] budget. Shared by the coordinator-to-peer and
/// participant-to-coordinator writer loops so both classify the same way:
/// `Ok` carries the flush latency, `Err` names send-error vs write-timeout
/// with the frame's size/kind, the elapsed/budget timing, and (send errors
/// only) the sink's truncated error text.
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

/// How long the coordinator waits for a `CommandAck` before retrying.
///
/// Deliberately shorter than [`FED_WRITE_STALL`]: the transport keeps a
/// merely-slow-but-alive link for 20s, so an ack can legitimately arrive long
/// after this fires. That used to manufacture a false failure *and* a duplicate
/// injection, because the retry was a second side effect. Retries now carry the
/// original `command_id` and the owning peer replays the first ack instead of
/// re-applying, so expiring early is free: the retry collects the real result
/// of the delivery that already landed rather than causing another one.
pub(super) const REMOTE_COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// How many recently applied federated commands a participant remembers for
/// [`AppliedCommands`]. Commands are rare next to events and terminal traffic,
/// and an entry is a few dozen bytes, so this holds far more history than the
/// seconds-long window a retry actually needs.
const APPLIED_COMMAND_HISTORY: usize = 1024;

/// Structured success fields carried by a federated `CommandAck`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RequestAck {
    pub(super) session_id: Option<String>,
    pub(super) payload: Option<Json>,
}

/// Why a federated request did not return an ack. The peer answering
/// `ok: false` is a different thing from never reaching the peer: the first is
/// the caller's request being refused (a wrong account name, an account that is
/// signed out), the second is a transport failure. Collapsing both into one
/// string made every refusal surface as `502 Bad Gateway`, which reads as an
/// infrastructure outage and sends the operator looking in the wrong place.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum PeerRequestError {
    /// The peer received the request, processed it, and refused it.
    Rejected(String),
    /// The peer answered a failed request with its handler's HTTP status. A
    /// 4xx started nothing; a 5xx may have, so it is never resent or dropped.
    Answered { status: u16, message: String },
    /// The peer could not be reached, answered malformed, or timed out.
    Unreachable(String),
    /// The target accepted the spawn and is still preparing after the
    /// reconcile window. This is a terminal pending receipt, not a refusal
    /// and not a transport failure: retrying would duplicate the launch.
    StillPreparing {
        machine_id: String,
        launch_token: String,
    },
}

impl PeerRequestError {
    /// Only a transport failure is worth resending; a refusal is deterministic
    /// and would be refused identically on every attempt. A launch that is
    /// still preparing must not be sent again.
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

/// The result of applying one federated command, in the shape
/// [`send_request_ack`] needs. The error is already rendered because later
/// retries replay it verbatim.
pub(super) type AppliedCommandResult = Result<RequestAck, String>;

/// Participant-side memory of federated commands already applied, keyed by the
/// coordinator's stable `command_id`.
///
/// Every federated command is a side effect, so a retry must never re-apply
/// one. This lives on `AppState` rather than on a connection because the case
/// it exists for *is* the reconnect: the command lands, the link drops before
/// its ack, and the coordinator redelivers on a brand new connection. Per
/// connection, this would forget exactly when it is needed.
///
/// Each slot is a `OnceCell`, which makes the map single-flight: if a retry
/// arrives while the original is still injecting (two connections can overlap
/// mid-reconnect), the second waits for the first's result instead of racing it
/// into a second injection.
#[derive(Default)]
pub(super) struct AppliedCommands {
    pub(super) slots: HashMap<String, Arc<tokio::sync::OnceCell<AppliedCommandResult>>>,
    pub(super) order: VecDeque<String>,
}

impl AppliedCommands {
    /// The slot for `command_id`, plus whether this caller is the first to
    /// claim it (and so the one that must actually apply the command).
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
    // Authenticate here rather than inheriting the actor `auth_middleware`
    // minted. This route is exempt from the UI bearer precisely because it
    // carries its own credential, but omitting that credential was not a
    // refusal: with no paired-machine headers the middleware falls through to
    // the tokenless-loopback branch and mints a `daemon-client@` actor holding
    // machine-owner capabilities, which passes the check below. Any reverse
    // proxy in front of the daemon connects from 127.0.0.1, so that made the
    // route anonymous to whatever the proxy is exposed to. Measured through the
    // named tunnel on 2026-08-04: an unauthenticated `curl` from the public
    // internet answered `101 Switching Protocols` on this path, which is a
    // terminal socket into any session on the fleet. The gate belongs in the
    // handler so it cannot be undone by a routing change somewhere else.
    let actor = terminal_paired_actor(&headers).await?;
    Ok(ws.on_upgrade(move |socket| ws_connection(state, actor, socket, WebSocketScope::Terminal)))
}

/// Terminal-socket credential. A sibling published in `direct-peers.json`
/// may open this socket and nothing else: the general paired-machine path
/// still requires a `peers/` record, so a direct dial cannot become a
/// federation peer or a REST caller.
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

/// Verify the paired-machine credential in `headers` and mint its actor.
///
/// `request_actor` and `federation_terminal_ws_handler` both route through
/// here, so a caller can never end up trusting an unverified machine identity.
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

/// Handle one inbound `/federation` peer connection. The first frame must
/// be a `hello`; it authenticates the peer (machine_token hash match),
/// registers a [`PeerFanout`], then forwards every `event` into the
/// coordinator's `RemoteFanout` bus and routes outbound `command` frames.
async fn federation_connection(state: AppState, socket: WebSocket) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    // --- handshake: the first frame must be `hello` -----------------------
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
        }) => (
            machine,
            token,
            protocol_version,
            protocol_min_supported,
            signed_at_ms,
            signature,
            event_seq_mode,
            resume_from,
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

    // Authenticate against the peers directory: verify the ed25519
    // signature over the canonical challenge, the timestamp window, and
    // the bearer hash (R6 — `federation::authenticate_hello`).
    let machine_id = machine.id.clone();
    // Keep authentication and live registration in one per-peer transaction.
    // Otherwise rotation can invalidate the authenticated bearer before this
    // connection becomes current, or a stale prefix snapshot can overwrite a
    // concurrent rename/re-pair.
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
    // still under the per-peer lock: confirm a rotation, or re-arm it when
    // the peer came back with the bearer the lost `rotate` should have replaced
    if let Err(error) = peer_record.settle_presented_token(&token) {
        tracing::warn!("federation: settle presented token for {machine_id} failed: {error:#}");
    }

    // prefix ownership is negotiated once per machine, never once per spawn.
    // older peers omit it and keep minting legacy ids; a compact-id peer must
    // match the permanent coordinator registry before any session is mirrored.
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

    // Build the PeerFanout + split outbound lanes. Control (stop/move/spawn)
    // must not sit behind bulk data reads: a single FIFO made remote stop wait
    // on the current bulk flush, so the CLI hung past its ack timeout while
    // the owner had not even received the frame.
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
    if register_peer_connection(&state, Arc::clone(&peer))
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

    // ACK with the coordinator's authoritative resume cursors. The peer's
    // own `resume_from` is advisory; the coordinator's stored cursors win.
    let coord_cursors = peer.cursors.lock().await.sessions.clone();
    let _ = peer_resume; // peer's view is informational for R5.
    let network_id = federation::sha256_hex(state.machine.id().as_bytes());
    let _ = send_fed(
        &mut ws_tx,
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
    .await;
    if peer.supports_fleet_endpoints() {
        // Send the last complete snapshot immediately after hello_ack. Do not
        // query this just-registered peer yet: its outbound pump starts below.
        // The immediate refresh after the pump starts will add/update it and
        // publish the changed catalog to every v3 participant.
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
        // Every sibling has to learn a newly paired machine, and this peer
        // has to learn the machines that paired before it.
        broadcast_direct_peers(&state).await;
    }
    issue_and_broadcast_fleet_membership(&state).await;

    // --- outbound pump: PeerFanout -> peer WS -----------------------------
    // Bound each flush (FED_WRITE_STALL) like the participant side: a peer that
    // stops draining our writes fills the OS send buffer, after which `send_fed`
    // pends forever on an ESTABLISHED-but-dead socket. Without the bound the
    // coordinator holds a dead peer — its acks never arrive and federated
    // spawns/commands to it time out — and (unlike the participant→coordinator
    // direction) the peer can't detect this itself, since its own writes still
    // flush. On the stall the writer returns and the inbound loop below tears the
    // connection down so a reconnect replaces it.
    let mut writer = tokio::spawn(federation_peer_writer_loop(control_rx, bulk_rx, ws_tx));
    if peer.supports_fleet_endpoints() && !state.participant {
        tokio::spawn({
            let endpoint_state = state.clone();
            async move {
                refresh_fleet_endpoint_catalog(&endpoint_state).await;
            }
        });
    }

    // --- token rotation: issue a fresh bearer when this one ages out ------
    // The coordinator owns the bearer lifecycle (R6). While the peer is
    // connected, periodically check whether its stored token is stale; if
    // so mint a new one, persist its hash, and push a `rotate` frame. The
    // peer adopts it and presents it on its next reconnect, which retires
    // the old bearer (`PeerRecord::settle_presented_token`).
    let rotation = tokio::spawn(token_rotation_loop(state.clone(), Arc::clone(&peer)));

    // --- inbound loop: peer WS -> coordinator bus -------------------------
    // Reading this socket and routing the peer's acks must never wait on frame
    // *handling*. Every frame used to run `handle_fed_client_frame` inline, and
    // that path awaits durable work per event (the Zero chat projection, the
    // resume-cursor write). While it was busy, this same loop was the only
    // place a peer's `CommandAck`/`DataAck` could be routed — so a send, stop,
    // or read to this peer missed its ack budget and surfaced as "remote
    // request timed out" even though the peer was healthy and still looked
    // online (`touch()` runs at read time, not at handle time). Read on this
    // task, hand acks straight to their waiter, and let one ordered worker do
    // the mirroring; `frame_tx` bounds how far behind it may fall.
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
                // `false` means this connection can no longer be trusted to
                // advance safely (a mirror write failed): tear it down and
                // replay from the last durable cursor.
                if !handle_fed_client_frame(&state, &peer, &mut mirror, frame).await {
                    let _ = handler_failed_tx.send(()).await;
                    break;
                }
            }
        }
    });

    // The resume cursor is a hint, not a record: peers replay from the last
    // value they see, and the mirror is idempotent per (session, seq). Writing
    // the whole per-peer map on every event put a synchronous fs::write of the
    // entire 10k-session map inside the read loop for every frame; batch it.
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

    let mut rx_tally = federation::RxTally::default();
    let mut shutdown_rx = state.shutdown_rx.clone();
    // every requester waiting on this peer fails with "peer connection closed"
    // when the link goes; name why, or the failure leaves no trace.
    let closed_because: String = loop {
        if *shutdown_rx.borrow() {
            break "daemon shutdown".into();
        }
        let msg = tokio::select! {
            // Prefer teardown: if the outbound pump gave up (send error or a
            // stalled flush) the peer socket is dead, so break instead of
            // blocking on inbound that may never arrive.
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
        // classify the envelope before decoding the body: probing the tagged
        // server enum buffered every event and session sync before rejecting it.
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
        // the pong is the participant's only proof this side is alive, so it
        // answers from the read loop on the control lane. behind the ordered
        // mirror worker and bulk snapshots it could miss the participant's
        // silence deadline on a busy coordinator and cause the drop it guards.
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
    peer.flush_cursors().await;

    let peer_record_guard = lock_peer_record(&state, &peer.machine_id).await;
    let was_current = deregister_peer_connection(&state, &peer).await;
    drop(peer_record_guard);
    // drop the remote fanouts owned by this peer, but only when this connection
    // is still the active registry entry. reconnects can overlap: if an older
    // socket finally closes after a newer one has registered, removing by
    // machine id would orphan the live peer from /api/machines and zero.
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
    let supports_share_snapshot = peer.supports_share_snapshot();
    let previous = peers.insert(machine_id.clone(), peer);
    state
        .share_generation
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    drop(peers);
    state.peer_registered.notify_waiters();
    clear_retained_peer_shares_disconnected(state, &machine_id).await;
    if supports_share_snapshot {
        state.share_snapshot_pending.lock().await.insert(machine_id);
    }
    previous
}

/// A peer that connects missed every routing hold and clear shared while it
/// was away, and may hold ones the fleet never heard. Exchange tables with it;
/// anything new to this machine goes on to the other peers.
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

/// A peer that connects missed every pause and unpause broadcast while it was
/// offline. Exchange decisions with it; the newest per account wins.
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
        // the peer processed the bundle and refused it. leaving it pending
        // would re-push megabytes it will refuse identically on every single
        // connect (this loop stalled one peer's link past its write bound and
        // dropped it hourly), so park it; the next publish retries once.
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
    // The live entry is gone but the shares stay: the list reflects what the
    // fleet shared, not which links are up. The grace TTL bounds the stale.
    mark_retained_peer_shares_disconnected(state, &machine_id, crate::session::now_ms()).await;
    true
}

/// While a peer is connected, rotate its short-lived bearer once it ages
/// past its configured rotation age (`plans/remote.md` §8, R6).
///
/// On each tick it reloads the on-disk `PeerRecord` (the source of truth —
/// a `kick` may have deleted it, in which case the loop ends), and if the
/// token is stale mints a fresh one, persists the new hash via
/// `rotate_token`, and pushes a `rotate` frame to the peer. The peer
/// adopts the new token and presents it on its next reconnect.
async fn token_rotation_loop(state: AppState, peer: Arc<PeerFanout>) {
    let rotate_after_ms = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snapshot| snapshot.engine.as_ref()?.value.network.token_rotate_ms)
        .map_or(federation::MAX_PEER_TOKEN_AGE_MS, |age| {
            age.get().min(federation::MAX_PEER_TOKEN_AGE_MS)
        });
    // Check often enough that a short test rotation window still fires;
    // the rotation *decision* is gated on `token_is_stale`, not the tick.
    let mut interval = time::interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        // Reserve delivery capacity before changing the only bearer that can
        // authenticate this peer. The per-peer lock also covers reconnect,
        // rename, re-pair, prefix persistence, and revoke, so no stale record
        // snapshot can overwrite the new hash.
        let Ok(permit) = peer.control.reserve().await else {
            return;
        };
        let peer_record_guard = lock_peer_record(&state, &peer.machine_id).await;
        if !peer_connection_is_current(&state, &peer).await {
            return;
        }
        let machine_id = peer.machine_id.clone();
        let new_token = federation::random_hex(32);
        let token_for_disk = new_token.clone();
        let rotated = tokio::task::spawn_blocking(move || -> Result<Option<bool>> {
            // only a due rotation loads the labelled record.
            match PeerRecord::stored_token_is_stale(&machine_id, events::now_ms(), rotate_after_ms)?
            {
                None => return Ok(None),
                Some(false) => return Ok(Some(false)),
                Some(true) => {}
            }
            let Some(mut record) = PeerRecord::load(&machine_id)? else {
                return Ok(None);
            };
            record.rotate_token(&token_for_disk)?;
            Ok(Some(true))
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
        if !rotated {
            drop(peer_record_guard);
            continue;
        }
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
    let peers = state.peers.read().await;
    for peer in peers.values() {
        let _ = peer.outbound.send(frame.clone()).await;
    }
}

/// Retire a mirrored peer session locally: flip its record to `Exited` and
/// broadcast a synthetic `session_end` to UI subscribers, so the next Zero
/// mirror tick writes `state=exited` and the overview card drops. Idempotent and
/// no-op when the session is unknown.
///
/// Two callers, one path (DRY): the owning peer's `SessionExit` frame carries a
/// real exit `code`; a user-initiated stop of a remote session (`stop_handler`)
/// passes `None` — the coordinator's stop is authoritative and must retire the
/// mirror even when the peer's agent is already dead and never sends its own
/// `SessionExit` (the "peer session stuck forever" bug). `None` leaves the
/// existing `exit_code` untouched, mirroring the peer-offline force path.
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
    // The session's shares deliberately survive it. The owner retires them on
    // its own retention clock and resends the snapshot; dropping them here
    // made every artifact a session produced unreadable the moment it exited.
    // Broadcast a synthetic exit event to any UI subscriber.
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
        // Mirror liveness is owner-reported state, never the control socket:
        // the socket probe always fails on a peer's path and made every
        // failed remote stop answer 204 for a session that was still up.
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

/// How long a lost Spawn reply waits for its launch token to be confirmed on
/// the target before the coordinator admits it does not know the outcome.
const SPAWN_RECONCILE_TIMEOUT: Duration = Duration::from_secs(30);
/// Poll cadence while waiting for a peer to come back so it can be asked.
const SPAWN_RECONCILE_POLL: Duration = Duration::from_millis(500);
/// Budget for one launch-token lookup. A peer that answers at all answers from
/// its own session directory, so this only has to outlast a slow disk.
pub(super) const SPAWN_LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Budget for an operator-requested `tm show <launch-token>` lookup. The
/// absence proof walks the session archive, which took 20-30s on a primary-64 at
/// load 170, so the 10s reconcile budget answered "timed out" for a token the
/// target had simply not finished scanning. The client waits slightly longer.
pub(crate) const MACHINE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the target may take to ack a Spawn: the peer acks once the start
/// resolves, which a slow boot stretches to the start ceiling.
pub(super) const REMOTE_SPAWN_ACK_BUDGET: Duration =
    Duration::from_secs(crate::commands::spawn::SESSION_START_CEILING.as_secs() + 30);
/// The longest `POST /api/machines/<id>/spawn` can take to answer: the ack
/// budget, then a reconcile window whose last lookup may start just before it
/// closes. A caller that gives up sooner turns a reconciled verdict into a
/// bare transport timeout.
pub(crate) const REMOTE_SPAWN_ANSWER_WORST_CASE: Duration = Duration::from_secs(
    REMOTE_SPAWN_ACK_BUDGET.as_secs()
        + SPAWN_RECONCILE_TIMEOUT.as_secs()
        + SPAWN_LOOKUP_TIMEOUT.as_secs(),
);

/// a known respawn request answers from its operation receipt before any
/// generic attempt, which a request id never has. `None` means no receipt.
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
            // an abandoned request never continues, so its caller settles like
            // a failure; the message keeps its outcome unknown.
            RespawnRequestOutcome::Absent { error }
            | RespawnRequestOutcome::Abandoned { error } => RequestAck {
                session_id: None,
                payload: Some(serde_json::json!({ "found": false, "failed": error })),
            },
            RespawnRequestOutcome::Unknown { error } => anyhow::bail!(error),
        },
    ))
}

/// Answer a federated launch-token lookup from this machine's own session
/// records and launch-attempt receipts.
///
/// A session record is authoritative when it exists, but a spawn that is
/// still resolving has none yet: the `Spawn` handler pre-records its attempt
/// under the same token, so the receipt answers for the window before the
/// record lands. Only an abandoned attempt (which the handler can no longer
/// begin) proves the spawn never landed; a pending one answers "preparing"
/// so the coordinator keeps asking instead of retrying into a duplicate.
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
        // only this authorized settling path may establish target custody.
        // reserve also refuses missing or corrupt prior reservation evidence.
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

// inspecting a token never creates or ages an attempt.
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
        // the executor owns the outcome until it completes. a history scan
        // cannot establish absence while that owner can still publish.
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
        // an older target may have settled this after pruning the original
        // receipt. that fence cannot prove the logical request never launched.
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

/// The truthful receipt for a federated `Spawn` whose launch token already
/// has a receipt: when its session already exists, hand back that session
/// instead of refusing, so a retried spawn resolves instead of reporting a
/// false failure (t-mv6dh40j-1l9b0). A pending attempt acknowledges the
/// original launch without inventing a session or refusing a duplicate frame.
/// Returns `None` for failed, abandoned, unknown, or startup-failed outcomes.
/// A terminal command that finished has no start-failure reason and is
/// still that session. A canonical started identity may carry pending delivery;
/// callers must reconcile that delivery before acknowledging startup.
pub(super) async fn duplicate_spawn_receipt(launch_token: &str) -> Option<RequestAck> {
    let owned = launch_token.to_owned();
    tokio::task::spawn_blocking(move || already_used_spawn_receipt(&owned))
        .await
        .ok()
        .flatten()
}

/// the refusal for a launch token that already has a receipt and no session
/// to hand back. a saved failure is replayed as the original failure, so the
/// caller sees why the one launch failed; the token stays spent, so no second
/// launch ever starts under it.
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
        // identity is already canonical; delivery remains pending in the payload.
        ack.session_id = Some(session_id);
    }
    if ack.session_id.is_none() || startup_failure_receipt(&ack) {
        return None;
    }
    Some(ack)
}

/// The record exists because the process started, then the startup failed.
/// `startup_failed` is the record's own startup outcome; `exit_reason` also
/// carries post-start notes (daemon restart, closed terminal window) that
/// leave the session a started one.
fn startup_failure_receipt(ack: &RequestAck) -> bool {
    ack.payload
        .as_ref()
        .and_then(|payload| payload.get("startup_failed"))
        .and_then(Json::as_bool)
        .unwrap_or(false)
}

/// The authoritative answer for a launch token whose session record exists.
/// Owner state, not a socket probe: the caller only needs to tell a spawn
/// that is up from one that failed, and a socket that is not listening yet
/// must not read as failure. Carries the redacted record so an HTTP caller
/// renders the session without rediscovering it through the fleet view;
/// reconcile only reads the verdict keys.
fn record_lookup_ack(record: &crate::session::SessionRecord) -> anyhow::Result<RequestAck> {
    // read delivery ownership before the outcome, as normal spawn acknowledgement does.
    // an exited session's leftover first-prompt gate (its delivery worker died
    // with it, so nothing will ever clear it) must not hold the launch pending
    // forever: release it and report the exit. a live delivery worker still
    // owns the outcome and keeps the lookup pending.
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

/// Resolve what a Spawn actually did after its reply was lost, before answering.
///
/// A transport failure after the frame went out means "unknown", and answering
/// 502 for a spawn that landed makes the caller retry into a duplicate session.
/// The target stamped our launch token on the record it started, so ask the
/// target: the mirror cannot answer, because a federated session payload is
/// redacted and arrives without the token. Only an answer from the machine that
/// ran the spawn may say the session does not exist there — a target that never
/// comes back stays "could not confirm" rather than inviting a retry.
///
/// `exit_completes` is set for a terminal-mode command (`tm exec`): its exit is
/// how it finishes, so a record that already exited without a start failure is
/// the command having run, and the caller reads its output and exit code from
/// the session instead of hearing that it failed to start.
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

/// one authenticated target lookup; no peer is distinct from a target answer.
pub(super) async fn remote_spawn_token_lookup(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    launch_token: &str,
    deadline: tokio::time::Instant,
) -> Option<Result<RequestAck, PeerRequestError>> {
    if let Some(peer) = state
        .peers
        .read()
        .await
        .get(machine_id)
        .cloned()
        .filter(|peer| peer.is_online())
    {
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

/// the verdict text of a spawn the target fenced as never received; the
/// spawning CLI re-submits on it with a fresh token.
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
            // The flap that lost the reply usually takes the link with it: wait
            // for the reconnect the lookup needs instead of guessing.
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
                // The target accepted the spawn but has not resolved it to a
                // session yet: keep asking inside the reconcile window. This
                // is never absence, and answering it as such would retry into
                // a duplicate session.
                if payload.get("pending").and_then(Json::as_bool) == Some(true) {
                    saw_pending = true;
                    let sleep_until =
                        std::cmp::min(deadline, tokio::time::Instant::now() + SPAWN_RECONCILE_POLL);
                    tokio::time::sleep_until(sleep_until).await;
                    continue;
                }
                // record-only negatives from old peers cannot prove absence.
                // only a settled receipt also prevents a late spawn beginning;
                // an attempt failure still carries its own verdict.
                // an unproved negative also races a slow start: the record
                // lands after the lookup, so keep asking inside the window
                // instead of failing immediately and retrying into a duplicate.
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
            // The target refused to look (a failed read of its session
            // directory, a build that does not know the frame): that is not an
            // answer about the token, so the outcome stays unknown and the
            // refusal's own reason is what the caller sees.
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
            // The lookup itself was lost — the peer may be flapping. Take the
            // next connection and ask again, but never spin on a dead one.
            Err(PeerRequestError::Unreachable(_) | PeerRequestError::StillPreparing { .. }) => {
                let sleep_until =
                    std::cmp::min(deadline, tokio::time::Instant::now() + SPAWN_RECONCILE_POLL);
                tokio::time::sleep_until(sleep_until).await;
            }
        }
    }
}

/// Pick the sessions from a peer's `SessionSync` snapshot that the coordinator
/// should mirror: the ones it is missing entirely.
///
/// Backfill only, never overwrite. A session already in the mirror can carry
/// coordinator-authoritative state the peer's snapshot cannot know about —
/// `mark_remote_session_exited` retires a mirror on a coordinator-driven stop
/// even when the peer never sends its own `SessionExit`, and inbound `Event`
/// frames mutate mirrored records in place. Overwriting from a snapshot would
/// revive those retired mirrors ("peer session stuck forever") and regress
/// event-applied state, trading one bug for two.
pub(super) fn sessions_to_backfill(
    snapshot: Vec<SessionRecord>,
    mirrored: &HashMap<String, SessionRecord>,
) -> Vec<SessionRecord> {
    snapshot
        .into_iter()
        .filter(|record| !mirrored.contains_key(&record.id))
        .collect()
}

/// Mirror one peer session into the coordinator's map, attributing it to the
/// peer and making it subscribable. Shared by the `SessionStart` fast path and
/// the `SessionSync` backfill so both enforce the same id validation and
/// ownership checks. Returns whether the session is now mirrored.
/// what only a session's owner sets on its record and the coordinator projects
/// from its mirror: pause, chat controls and the runner settings. events never
/// carry these, so the owner announces any change and the mirror takes it whole.
/// the model and effort resolve at runtime and travel as runtime identity.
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
    // a session `tm session respawn --resume --machine` carried here keeps the id its first owner
    // minted; the coordinator's move record is the proof this peer owns it.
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
    // Make sure the mirror is attributed to the peer machine.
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
    // Ensure a RemoteFanout exists so `/ws` can subscribe.
    state
        .remote_fanouts
        .write()
        .await
        .entry(id)
        .or_insert_with(|| Arc::new(RemoteFanout::new()));
    true
}

/// Process one inbound federation frame from a connected peer.
/// Minimum gap between `Detach` nudges for the same streaming client.
/// One nudge tells a well-behaved peer to stop; repeats inside the gap are
/// a peer that missed it (or never will), and each one used to cost a full
/// config refresh plus a send — milliseconds per `TermStream` frame.
const TERM_DETACH_RESEND_GAP: Duration = Duration::from_secs(30);

/// True when a `Detach` for this client is due: first sighting, or the last
/// nudge is older than the gap. Records the send time on true, so frames
/// inside the gap drop without an actor rebuild or a send. Prunes entries
/// that can never suppress again, so ids from authenticated peers cannot
/// grow the map without bound.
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
        // Just before expiry neither resends, whatever the other did.
        let almost = start + TERM_DETACH_RESEND_GAP - Duration::from_secs(1);
        assert!(!term_detach_due(&mut sent, "tc-1", almost));
        assert!(!term_detach_due(&mut sent, "tc-2", almost));
        // At expiry the gap lapses and the client resends.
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
        FedClientMsg::Hello { .. } => {
            // A second hello mid-stream is ignored — the handshake is done.
        }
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
                            // snapshots refresh identity without undoing event-applied state.
                            let mut inc = existing.clone();
                            inc.slug = incoming.slug.clone();
                            inc.title = incoming.title.clone();
                            inc.slug_pinned = incoming.slug_pinned;
                            inc.parent_id = incoming.parent_id.clone();
                            mirrored.insert(inc.id.clone(), inc.clone());
                            updated_identities.push(inc);
                        }
                    }
                    // only the owner sets its settings, so its snapshot is current.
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
            // the session's last rows land before it reads as exited.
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
            // Forward into the coordinator's broadcast bus tagged with the
            // peer machine id (remote.md §7 — `machine_id != self`).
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
            // the cursor moves only once this event's chat rows are written,
            // so a failed or pending write replays after a reconnect.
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
                // The participant stamped the origin where the session record
                // and machine label actually live, so re-deriving it here would
                // only relabel alpha-24's alert with the coordinator's own name.
                let digest = request.content_digest();
                // A peer's alert becomes an item in the reader's inbox and
                // obeys the reader's policy, exactly like a local one. It used
                // to be addressed straight to whichever agent managed the lane,
                // on every single occurrence, and that agent had no say in
                // becoming the fleet's mailbox.
                let (posted, decided) = record_then_decide(state, &request).await;
                let repeat = match decided {
                    AlertDecision::Suppress => {
                        // Identical content already reached the owner. Ack it so
                        // the participant drops its pending copy instead of
                        // retrying content nobody needs to see twice. The ack
                        // means "durably in the inbox", so a failed write is
                        // rolled back and left for the retry rather than acked.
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
                // Broadcast first, then sound/notify on a blocking thread: this
                // loop owns every other frame on the peer's connection, and
                // `afplay` runs for the length of the sound. Blocking here held
                // up the alerts' own acks AND every other frame behind them —
                // including the inbox ack a parked `tm session inbox ask` was waiting on.
                if let Some(repeat) = repeat {
                    let request = annotate_suppressed(&request, repeat);
                    let local_delivery = request.clone();
                    broadcast_alert(state, request, None);
                    tokio::task::spawn_blocking(move || {
                        crate::commands::alert::deliver_on_this_machine(&local_delivery);
                    });
                }
                // Delivered now means it is durably in the inbox, which is what
                // the participant needs to know to drop its copy. Tying the ack
                // to a live listener would make a silent alert look lost and
                // the participant would retry it until it gave up.
                let delivered = posted.is_some();
                if !delivered {
                    state.seen_federated_alerts.lock().await.remove(&dedupe_key);
                    // The digest was recorded before we knew this would fail.
                    // Leaving it would mark content "recently delivered" that
                    // nobody actually saw, so every retry would suppress and be
                    // acked — losing the alert instead of redelivering it.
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
            // Ack on the durable write alone, before the reader's local sound
            // and notification run. The origin's `tm session inbox ask` is parked on this
            // confirmation, and those two can take seconds (afplay plays the
            // whole file). Confirming late is what made a federated ask look
            // like a broken route.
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
        FedClientMsg::ShareSync { machine_id, shares } => {
            if machine_id != peer.machine_id {
                return true;
            }
            let next = accepted_peer_shares(shares);
            // Name the owning machine on the row. Without it the app has only
            // the share's session to resolve a read against, and that session
            // is usually gone long before the share is opened.
            let upserts: Vec<(ShareItem, Option<String>)> = next
                .values()
                .cloned()
                .map(|item| (item, Some(peer.machine_id.clone())))
                .collect();
            retain_connected_peer_shares(state, &peer.machine_id, &next, crate::session::now_ms())
                .await;
            {
                let mut shares = peer.shares.write().await;
                if *shares != next {
                    *shares = next;
                    state
                        .share_generation
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
            // Make newly shared metadata visible through Zero immediately.
            // The periodic full reconcile below owns pruning and reconnect /
            // disconnect convergence.
            let sync_writer = Arc::clone(&state.sync_writer);
            tokio::spawn(async move {
                sync_writer.write_share_items_upsert(&upserts).await;
            });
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
                // No such client (already detached) — tell the peer to stop
                // streaming for it, at most once per resend gap. Without
                // the gap every frame of a peer that never stops costs a
                // full config refresh plus a send.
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
                // The ws client is gone or drowning — same policy as a local
                // subscription: drop this client, never the stream source.
                state.remote_term_clients.write().await.remove(&client_id);
                // Same resend gap as the detached arm above: a drowning
                // client is gone, and the peer's following frames must not
                // each rebuild the actor.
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
        // applied at read time (`apply_peer_ping`): a load sample and health
        // reports are snapshots with no ordering against the mirror.
        FedClientMsg::Ping { .. } => {}
    }
    true
}

/// A peer's ping carries its load sample and health reports. Placement reads
/// the load, so it is applied where the frame is read, never behind the
/// ordered mirror worker: when Zero writes back that worker up, every peer's
/// load went stale past placement's cutoff and no launch could place.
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

/// A share outlives the session that created it. The owner keeps file and
/// folder records for the configured retention window past session exit
/// and its own reconcile is the only thing that retires them, so the
/// coordinator mirrors the peer's snapshot as sent. Gating this on session
/// liveness made a peer's share unresolvable as soon as its session ended,
/// which is within hours, while the `share_item` row lived on in Zero — the
/// app listed a share nothing could serve. Session-kind rows are still
/// dropped: those are a live pointer at the session itself, not an artifact.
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
    // the machine a session moved from still holds it until the move
    // finalizes; the coordinator's move record settles who owns it.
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
            // the rolling summary is live status, not identity — it updates
            // `latest_summary` only and never touches the pinned title/slug.
            if let Some(value) = event.get("latest_summary") {
                record.latest_summary = if value.is_null() {
                    None
                } else {
                    serde_json::from_value(value.clone()).ok()
                };
            }
        }
        "activity" if event.get("type").and_then(Json::as_str) == Some("assistant_message") => {
            // Models can change while a session is live (for example after a
            // harness capacity downgrade or /model switch). Keep the mirrored
            // record current from the same event the local read path uses, and
            // never erase the last known value on model-less assistant rows.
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
            // pin remote identity from the first forwarded prompt that yields a
            // title — the same first-substantive rule local sessions derive from
            // their event-log head, applied incrementally as rows arrive.
            if let Some(text) = event.get("text").and_then(Json::as_str)
                && let Some(title) = crate::title::title_from_prompt(text)
            {
                // an explicit `--slug` is pinned identity — never let a forwarded
                // prompt's derived slug overwrite it.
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

/// Serialize + send one `FedServerMsg` over a peer WS.
async fn send_fed(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    msg: &FedServerMsg,
) -> Result<(), ()> {
    let text = serde_json::to_string(msg).map_err(|_| ())?;
    ws_tx.send(Message::Text(text.into())).await.map_err(|_| ())
}
