use super::*;

/// Route a UI command targeting a remote session to its peer over
/// `/federation`. Returns `Ok` once the peer acks, an error otherwise.
/// Coordinator-only — `proxy_control` calls this when the session id is
/// not local.
/// Find the connected, online peer that owns `session_id`.
///
/// Ownership is a property of the id, not of the session's liveness. A compact
/// id carries the machine prefix the coordinator permanently assigned to the
/// machine that minted it, and `mirror_remote_session` refuses any id outside
/// its peer's namespace, so the prefix names exactly one owner. Routing on it
/// keeps a session reachable over its owner's federation link after it ends and
/// drops out of the live mirror — the mirror is a liveness cache, never the
/// record of who owns an id. Legacy `ab-` ids carry no prefix, so for those the
/// mirror is the only ownership evidence that exists.
///
/// A link that closed in the last minute is reconnecting (a daemon restart, a
/// stalled write torn down), so a command for a session there waits up to
/// [`PEER_RECONNECT_GRACE`] for it instead of failing: r47318's `tm send` and
/// s939's `tm stop` both failed inside a reconnect that finished seconds later.
/// A machine gone longer fails at once.
pub(super) async fn peer_for_session(
    state: &AppState,
    session_id: &str,
) -> Result<Arc<federation::PeerFanout>, String> {
    let deadline = tokio::time::Instant::now() + PEER_RECONNECT_GRACE;
    loop {
        let registered = state.peer_registered.notified();
        tokio::pin!(registered);
        registered.as_mut().enable();
        let error = match owning_peer(state, session_id).await {
            Ok(peer) => return Ok(peer),
            Err(error) => error,
        };
        if tokio::time::Instant::now() >= deadline
            || !owner_link_dropped_recently(state, session_id)
        {
            return Err(error);
        }
        let _ = tokio::time::timeout_at(deadline, registered).await;
    }
}

pub(super) const PEER_RECONNECT_GRACE: Duration = Duration::from_secs(15);
pub(crate) const PEER_RECENT_DROP_MS: u64 = 60_000;

/// The online peer for a machine id. A link that closed in the last minute is
/// reconnecting, so a launch there waits up to [`PEER_RECONNECT_GRACE`] for it
/// instead of failing with "no connected machine" inside a reconnect that
/// finishes seconds later. A machine gone longer fails at once.
async fn online_peer_within_reconnect_grace(
    state: &AppState,
    machine_id: &str,
) -> Option<Arc<federation::PeerFanout>> {
    let deadline = tokio::time::Instant::now() + PEER_RECONNECT_GRACE;
    loop {
        let registered = state.peer_registered.notified();
        tokio::pin!(registered);
        registered.as_mut().enable();
        let peer = state
            .peers
            .read()
            .await
            .get(machine_id)
            .filter(|peer| peer.is_online())
            .map(Arc::clone);
        if peer.is_some()
            || tokio::time::Instant::now() >= deadline
            || !peer_link_dropped_recently(state, machine_id)
        {
            return peer;
        }
        let _ = tokio::time::timeout_at(deadline, registered).await;
    }
}

/// A coordinator that just booted has seen no peer drop, yet every peer link
/// is reconnecting to it, so its first minute counts as a recent drop for all.
/// Only a coordinator accepts peer links; any other daemon waiting here would
/// stall every peer lookup for the full grace after each restart.
pub(super) fn booted_recently(state: &AppState) -> bool {
    state.coordinator
        && crate::session::now_ms().saturating_sub(
            state
                .peer_reconnect_started_at_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        ) < PEER_RECENT_DROP_MS
}

fn owner_link_dropped_recently(state: &AppState, session_id: &str) -> bool {
    let owner_prefix = crate::session_id::parse(session_id).map(|compact| compact.machine_prefix);
    let moved_to = crate::session_move::moved_owner(session_id);
    // only a session a paired peer owns waits out a fresh coordinator's
    // reconnects; a local or ownerless id would stall every read for the grace.
    if booted_recently(state) {
        return match (&moved_to, owner_prefix) {
            (Some(owner), _) => owner.as_str() != state.machine_id.as_ref(),
            (None, Some(prefix)) => crate::federation::PeerRecord::load_all()
                .is_ok_and(|peers| peers.iter().any(|peer| peer.session_prefix == prefix)),
            (None, None) => false,
        };
    }
    let now = crate::session::now_ms();
    let Ok(drops) = state.peer_drops.lock() else {
        return false;
    };
    drops.iter().any(|(machine_id, (prefix, at_ms))| {
        let owns = match (&moved_to, owner_prefix) {
            (Some(owner), _) => machine_id == owner,
            (None, Some(owner_prefix)) => prefix.as_str() == owner_prefix,
            (None, None) => false,
        };
        owns && now.saturating_sub(*at_ms) < PEER_RECENT_DROP_MS
    })
}

pub(super) async fn owning_peer(
    state: &AppState,
    session_id: &str,
) -> Result<Arc<federation::PeerFanout>, String> {
    let owner_prefix = crate::session_id::parse(session_id).map(|compact| compact.machine_prefix);
    let moved_to = crate::session_move::moved_owner(session_id);
    // resolved unprefixed ids have no machine namespace; use the verified owner
    // binding instead of requiring that session in the peer's live mirror.
    let resolved_owner = if owner_prefix.is_none() {
        state
            .fleet_session_authorization
            .read()
            .await
            .get(session_id)
            .map(|context| context.machine_id.clone())
    } else {
        None
    };
    let owner_machine = moved_to.or(resolved_owner);
    let peer = {
        let peers = state.peers.read().await;
        let mut found = None;
        for p in peers.values() {
            let owns = match (&owner_machine, owner_prefix) {
                (Some(owner), _) => &p.machine_id == owner,
                (None, Some(prefix)) => p.session_prefix == prefix,
                (None, None) => p.sessions.read().await.contains_key(session_id),
            };
            if owns {
                found = Some(Arc::clone(p));
                break;
            }
        }
        found
    };
    let Some(peer) = peer else {
        return Err(format!("no connected peer owns session `{session_id}`"));
    };
    if !peer.is_online() {
        return Err(format!("peer {} is offline", peer.machine_id));
    }
    Ok(peer)
}

/// Coordinator → peer writer. Control frames (stop/move/spawn) go first at
/// each frame boundary so a bulk snapshot flush cannot stall a lifecycle
/// request the CLI is waiting on.
pub(super) async fn federation_peer_writer_loop<S>(
    mut control_rx: tokio::sync::mpsc::Receiver<FedServerMsg>,
    mut bulk_rx: tokio::sync::mpsc::Receiver<FedServerMsg>,
    mut ws_tx: S,
) -> FedWriterClose
where
    S: futures::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    loop {
        let msg = tokio::select! {
            biased;
            Some(msg) = control_rx.recv() => msg,
            Some(msg) = bulk_rx.recv() => msg,
            else => break,
        };
        let Ok(text) = serde_json::to_string(&msg) else {
            return FedWriterClose::EncodeFailed;
        };
        let frame_bytes = text.len();
        if let Err(fault) =
            federation_sink_send(&mut ws_tx, Message::Text(text.into()), frame_bytes, "text").await
        {
            return FedWriterClose::Flush(fault);
        }
    }
    FedWriterClose::Drained
}

/// Send one request frame to a peer and await its `CommandAck`. `make_frame`
/// is handed the fresh request id and returns the frame to send. Bounded by
/// `timeout` — a 503-shaped failure if the peer never answers (remote.md §7
/// offline semantics). On success returns the ack's structured result fields.
///
/// The deadline covers enqueue as well as the ack. A full bulk queue used to
/// block `outbound.send` for tens of seconds *before* the ack timer started,
/// so `tm stop` of a remote session hung past 45s with no output while the
/// owner never received the frame.
pub(super) async fn peer_request(
    peer: &Arc<federation::PeerFanout>,
    timeout: Duration,
    make_frame: impl FnOnce(String) -> FedServerMsg,
) -> Result<RequestAck, PeerRequestError> {
    let request_id = federation::random_hex(8);
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    if !peer.register_pending(request_id.clone(), ack_tx).await {
        return Err(PeerRequestError::Unreachable(
            "peer connection closed".into(),
        ));
    }
    let frame = make_frame(request_id.clone());
    let send_and_recv = async {
        if peer.control.send(frame).await.is_err() {
            return Err(PeerRequestError::Unreachable(
                "peer connection closed".into(),
            ));
        }
        match ack_rx.await {
            Ok(ack) => Ok(ack),
            Err(_) => Err(PeerRequestError::Unreachable(
                "peer connection closed".into(),
            )),
        }
    };
    match tokio::time::timeout(timeout, send_and_recv).await {
        Ok(Ok(FedServerMsg::CommandAck {
            ok: true,
            session_id,
            payload,
            ..
        })) => Ok(RequestAck {
            session_id,
            payload,
        }),
        Ok(Ok(FedServerMsg::CommandAck {
            ok: false,
            error,
            error_status,
            ..
        })) => {
            let message = error.unwrap_or_else(|| "remote command failed".into());
            Err(match error_status {
                Some(status) => PeerRequestError::Answered { status, message },
                None => PeerRequestError::Rejected(message),
            })
        }
        Ok(Ok(_)) => Err(PeerRequestError::Unreachable(
            "malformed command ack".into(),
        )),
        Ok(Err(error)) => {
            peer.pending.lock().await.remove(&request_id);
            Err(error)
        }
        Err(_) => {
            peer.pending.lock().await.remove(&request_id);
            Err(PeerRequestError::Unreachable(
                "remote request timed out".into(),
            ))
        }
    }
}

static CONTEXT_PEER_LOCKS: std::sync::LazyLock<
    StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);

pub(super) fn context_peer_lock(machine: &str) -> Arc<tokio::sync::Mutex<()>> {
    CONTEXT_PEER_LOCKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(machine.to_string())
        .or_default()
        .clone()
}

pub(super) async fn peer_context_deploy(
    peer: &Arc<federation::PeerFanout>,
    actor: &crate::authorization::Actor,
    bundle: crate::global_context::ContextBundle,
    reviews: Vec<crate::global_context::ReviewedOverwrite>,
) -> Result<crate::global_context::AppliedState, PeerRequestError> {
    let lock = context_peer_lock(&peer.machine_id);
    let _guard = lock.lock().await;
    let result = peer_context_deploy_inner(peer, actor, bundle.clone(), reviews).await;
    if result.is_ok() {
        let _ = tokio::task::spawn_blocking(move || {
            crate::global_context::clear_pending_bundle_if(&bundle)
        })
        .await;
    }
    result
}

pub(super) async fn peer_context_deploy_inner(
    peer: &Arc<federation::PeerFanout>,
    actor: &crate::authorization::Actor,
    bundle: crate::global_context::ContextBundle,
    reviews: Vec<crate::global_context::ReviewedOverwrite>,
) -> Result<crate::global_context::AppliedState, PeerRequestError> {
    let request_id = federation::random_hex(8);
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    if !peer.register_pending(request_id.clone(), ack_tx).await {
        return Err(PeerRequestError::Unreachable(
            "peer connection closed".into(),
        ));
    }
    if peer
        .outbound
        .send(FedServerMsg::ContextDeploy {
            actor: actor.clone(),
            request_id: request_id.clone(),
            bundle: Box::new(bundle),
            reviews,
        })
        .await
        .is_err()
    {
        peer.pending.lock().await.remove(&request_id);
        return Err(PeerRequestError::Unreachable(
            "peer connection closed".into(),
        ));
    }
    match tokio::time::timeout(Duration::from_secs(120), ack_rx).await {
        Ok(Ok(FedServerMsg::ContextDeployAck {
            ok: true,
            applied: Some(applied),
            ..
        })) => {
            let machine_id = peer.machine_id.clone();
            let reported = applied.clone();
            tokio::task::spawn_blocking(move || {
                crate::global_context::record_remote_applied(&machine_id, &reported)
            })
            .await
            .map_err(|error| {
                PeerRequestError::Unreachable(format!(
                    "record context deployment join failed: {error}"
                ))
            })?
            .map_err(|error| {
                PeerRequestError::Unreachable(format!(
                    "record context deployment failed: {error:#}"
                ))
            })?;
            Ok(applied)
        }
        Ok(Ok(FedServerMsg::ContextDeployAck {
            ok: false, error, ..
        })) => {
            Err(PeerRequestError::Rejected(error.unwrap_or_else(|| {
                "remote context deployment failed".into()
            })))
        }
        Ok(Ok(_)) => Err(PeerRequestError::Unreachable(
            "malformed context deployment ack".into(),
        )),
        Ok(Err(_)) => Err(PeerRequestError::Unreachable(
            "peer connection closed".into(),
        )),
        Err(_) => {
            peer.pending.lock().await.remove(&request_id);
            Err(PeerRequestError::Unreachable(
                "remote context deployment timed out".into(),
            ))
        }
    }
}

pub(super) async fn peer_context_propose(
    peer: &Arc<federation::PeerFanout>,
    actor: &crate::authorization::Actor,
    proposal: crate::global_context::ContextProposal,
) -> Result<String, String> {
    let request_id = federation::random_hex(8);
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    if !peer.register_pending(request_id.clone(), ack_tx).await {
        return Err("peer connection closed".into());
    }
    if peer
        .outbound
        .send(FedServerMsg::ContextPropose {
            actor: actor.clone(),
            request_id: request_id.clone(),
            proposal: Box::new(proposal),
        })
        .await
        .is_err()
    {
        peer.pending.lock().await.remove(&request_id);
        return Err("peer connection closed".into());
    }
    match tokio::time::timeout(Duration::from_secs(30), ack_rx).await {
        Ok(Ok(FedServerMsg::ContextProposeAck {
            ok: true,
            proposal_id: Some(id),
            ..
        })) => Ok(id),
        Ok(Ok(FedServerMsg::ContextProposeAck {
            ok: false, error, ..
        })) => Err(error.unwrap_or_else(|| "remote context propose failed".into())),
        Ok(Ok(_)) => Err("malformed context propose ack".into()),
        Ok(Err(_)) => Err("peer connection closed".into()),
        Err(_) => {
            peer.pending.lock().await.remove(&request_id);
            Err("remote context propose timed out".into())
        }
    }
}

/// A federated data request that did not return a body.
///
/// The owner is the only daemon that can say whether a session exists, so its
/// answer has to survive the trip back instead of being flattened into one
/// opaque transport string. `not_found` carries that answer.
pub(super) struct RemoteDataError {
    pub(super) message: String,
    pub(super) not_found: bool,
    pub(super) retryable: bool,
}

impl RemoteDataError {
    /// The link itself failed, so the owner never got to answer. Worth a
    /// bounded resend: reads are side-effect free, so a duplicate delivery
    /// just re-renders the same answer instead of double-applying anything.
    pub(super) fn transport(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            not_found: false,
            retryable: true,
        }
    }

    /// Only a transport failure earns another attempt. A peer that processed
    /// the request and refused it will refuse it identically.
    pub(super) fn is_retryable(&self) -> bool {
        self.retryable
    }

    /// Render this at the HTTP boundary.
    ///
    /// `context` names the operation that failed, which is what a caller needs
    /// when the link or the owner broke. A not-found is not a failure of the
    /// operation: the owner ran it and answered that the session does not
    /// exist, so it becomes a plain 404 carrying the owner's own words.
    pub(super) fn api(self, transport_status: StatusCode, context: &str) -> ApiError {
        if self.not_found {
            ApiError::not_found(self.message)
        } else {
            ApiError {
                status: transport_status,
                message: format!("{context}: {}", self.message),
            }
        }
    }
}

impl std::fmt::Display for RemoteDataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

// raw transcript pages include completion and read at most 64 KiB. keep them
// out of the queues and worker slots used by full transcript rendering.
pub(super) fn federated_command_output(kind: DataRequestKind, params: &Json) -> bool {
    kind == DataRequestKind::Transcript && params.get("raw") == Some(&Json::Bool(true))
}

pub(super) fn federated_data_inflight_key(
    session_id: &str,
    kind: DataRequestKind,
    params: &Json,
) -> String {
    let suffix = if federated_command_output(kind, params) {
        ":raw"
    } else {
        ""
    };
    format!("{session_id}\u{1}{kind:?}{suffix}")
}

/// How long the coordinator waits for one peer data answer. Every heavy kind
/// names its own budget; the default is the fast-lane 10s. A spawn preview
/// runs the target's full actor-aware launch resolution (config snapshot,
/// account reads, placement mapping), so it gets the same 30s the cloud
/// capability lane grants it (`fetch_remote_body`): a loaded peer that
/// resolves in ~5s dry-runs fine, and the CLI's 45s end-to-end preview budget
/// (`SPAWN_PREVIEW_TIMEOUT`) still holds the whole stack with margin for the
/// requester's own validation and HTTP hops. t-muzcqbcz-9jw0: the 10s default
/// timed out healthy-but-loaded peer previews as 502s while `--here` answered
/// in 0.15s.
fn data_request_timeout(kind: DataRequestKind) -> Duration {
    match kind {
        DataRequestKind::Search => crate::commands::search::SEARCH_TIMEOUT,
        DataRequestKind::Drift => crate::commands::drift::OWNER_BUDGET,
        DataRequestKind::Usage => crate::commands::usage::OWNER_BUDGET,
        DataRequestKind::SessionList => Duration::from_secs(120),
        DataRequestKind::Handoff => Duration::from_secs(120),
        DataRequestKind::SessionSettings => Duration::from_secs(70),
        DataRequestKind::AttachmentUpload => Duration::from_secs(120),
        DataRequestKind::ConversationExport => Duration::from_secs(120),
        DataRequestKind::ShareView
        | DataRequestKind::ShareBrowse
        | DataRequestKind::Diff
        | DataRequestKind::SessionGit => Duration::from_secs(60),
        DataRequestKind::SpawnPreview => Duration::from_secs(30),
        // Terminal snapshots are polled ~once/second by mobile and the GUI. A
        // snapshot the owning peer can't render in a few seconds is useless for
        // a live poll and, worse, holds the client's scarce HTTP connection
        // open for the full timeout — starving the shared pool that
        // /api/version, the overview, and Zero sync also need (this is the
        // observed mobile-starvation mode when one huge remote terminal on a
        // busy peer runs slow). Fail fast so the connection frees and the next
        // poll proceeds. The owner render itself reads only a bounded ≤1MiB
        // tail, so a healthy peer answers well inside this window.
        DataRequestKind::TerminalSnapshot => Duration::from_secs(3),
        _ => Duration::from_secs(10),
    }
}

pub(super) async fn peer_data_request(
    peer: &Arc<federation::PeerFanout>,
    actor: &crate::authorization::Actor,
    session_id: &str,
    kind: DataRequestKind,
    params: Json,
) -> Result<Json, RemoteDataError> {
    peer_data_request_with_timeout(
        peer,
        actor,
        session_id,
        kind,
        params,
        data_request_timeout(kind),
    )
    .await
}

pub(super) async fn peer_data_request_with_timeout(
    peer: &Arc<federation::PeerFanout>,
    actor: &crate::authorization::Actor,
    session_id: &str,
    kind: DataRequestKind,
    params: Json,
    timeout: Duration,
) -> Result<Json, RemoteDataError> {
    let started = Instant::now();
    let sid = session_id.to_string();
    let request_id = federation::random_hex(8);
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    if !peer.register_pending(request_id.clone(), ack_tx).await {
        return Err(RemoteDataError::transport("peer connection closed"));
    }
    let queued_at = Instant::now();
    let command_output = federated_command_output(kind, &params);
    let frame = FedServerMsg::AuthorizedDataRequest {
        actor: actor.clone(),
        request_id: request_id.clone(),
        session_id: sid,
        kind,
        params,
    };
    let lane = if federated_mutation_kind(kind)
        || kind == DataRequestKind::SessionView
        || command_output
    {
        &peer.control
    } else {
        &peer.outbound
    };
    let send_and_recv = async {
        if lane.send(frame).await.is_err() {
            return Err(RemoteDataError::transport("peer connection closed"));
        }
        tracing::debug!(
            request_id,
            session_id,
            kind = ?kind,
            enqueue_us = queued_at.elapsed().as_micros(),
            "federation data trace: coordinator request queued"
        );
        ack_rx
            .await
            .map_err(|_| RemoteDataError::transport("peer connection closed"))
    };
    match tokio::time::timeout(timeout, send_and_recv).await {
        Ok(Ok(FedServerMsg::DataAck {
            ok: true,
            payload: Some(payload),
            ..
        })) => {
            let payload_bytes = serde_json::to_vec(&payload)
                .map(|bytes| bytes.len())
                .unwrap_or(0);
            tracing::debug!(
                request_id,
                session_id,
                kind = ?kind,
                total_us = started.elapsed().as_micros(),
                payload_bytes,
                "federation data trace: coordinator ack received"
            );
            Ok(payload)
        }
        Ok(Ok(FedServerMsg::DataAck {
            ok: false,
            error,
            error_code,
            ..
        })) => {
            let message = error.unwrap_or_else(|| "remote data request failed".into());
            // a rotation in progress is transient: the owner answers the same
            // read once its manifest settles, so it resends like a transport
            // failure instead of failing a large-output wait mid-rotation.
            // a substring match so future context wrapping the owner's words
            // still resends.
            let rotation_retry = message.contains(crate::transcript::PTY_ROTATION_RETRY_MESSAGE);
            Err(RemoteDataError {
                message,
                not_found: error_code == Some(federation::DataErrorCode::SessionNotFound),
                // The owner ran the request and answered. Resending collects the
                // same refusal, so this stays loud on the first attempt.
                retryable: rotation_retry,
            })
        }
        Ok(Ok(_)) => Err(RemoteDataError::transport("malformed data ack")),
        Ok(Err(error)) => {
            peer.pending.lock().await.remove(&request_id);
            Err(error)
        }
        Err(_) => {
            peer.pending.lock().await.remove(&request_id);
            tracing::warn!(
                request_id,
                session_id,
                kind = ?kind,
                total_us = started.elapsed().as_micros(),
                "federation data trace: coordinator request timed out"
            );
            Err(RemoteDataError::transport(
                if kind == DataRequestKind::Drift {
                    crate::commands::drift::owner_budget_message()
                } else {
                    "remote data request timed out".to_string()
                },
            ))
        }
    }
}

pub(super) fn federated_mutation_kind(kind: DataRequestKind) -> bool {
    matches!(
        kind,
        DataRequestKind::Reparent
            | DataRequestKind::SessionSettings
            | DataRequestKind::AgentAdopt
            | DataRequestKind::MailSend
            | DataRequestKind::WorkflowStart
    )
}

/// Bounded resend for one federated session-data read: a single transient
/// transport failure must not escape as a 503 that kills a fleet watcher,
/// while a permanent refusal stays loud on the first attempt. Same attempts
/// and backoff shape as `route_remote_command`. Reads need no dedup id
/// because they are side-effect free: a duplicate delivery re-renders the
/// same answer instead of double-applying a command.
pub(super) async fn retry_remote_data_request<F, Fut>(mut send: F) -> Result<Json, RemoteDataError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Json, RemoteDataError>>,
{
    let mut last_err = RemoteDataError::transport("remote data request failed");
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(200 * (1 << attempt))).await;
        }
        match send().await {
            Ok(payload) => return Ok(payload),
            // Only a transport failure earns another attempt. A peer that
            // processed the request and refused it will refuse it identically.
            Err(error) if error.is_retryable() => {
                last_err = error;
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_err)
}

pub(super) async fn route_remote_data_request(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
    kind: DataRequestKind,
    params: Json,
) -> Result<Json, RemoteDataError> {
    // participant daemons have no peer link to the owner. these reads use the
    // same verified capability lane as status, with bodies rendered by the owner.
    let cloud_kind = match kind {
        DataRequestKind::Turns => Some(crate::fleet::CapabilityFetchKind::SessionTurns),
        DataRequestKind::Output => Some(crate::fleet::CapabilityFetchKind::SessionOutput),
        DataRequestKind::Changes => Some(crate::fleet::CapabilityFetchKind::SessionChanges),
        _ => None,
    };
    if let Some(cloud_kind) = cloud_kind
        && select_remote_transport(
            peer_for_session(state, session_id).await.is_ok(),
            crate::commands::cloud_writer::command_transport_available(),
        ) == RemoteTransport::Cloud
    {
        return fetch_remote_session(
            state,
            actor,
            session_id,
            cloud_kind,
            if params.is_null() {
                serde_json::json!({})
            } else {
                params
            },
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await
        .map_err(|error| RemoteDataError {
            not_found: error.status == StatusCode::NOT_FOUND,
            message: error.message,
            retryable: false,
        });
    }
    // Mutations are not side-effect free. A timeout after the owner applied
    // the first send would double-apply on retry (mail, respawn, workflow).
    let send = || async {
        // Bound how many identical federated reads for one remote session we hold
        // open at once. A slow peer + a ~1/s poll storm would otherwise stack
        // requests and pin the shared client connection pool. Attachment uploads
        // are distinct writes, including the mobile picker's bounded multi-select
        // batch, so shedding one as a duplicate would lose user data. Their bytes
        // are bounded at the HTTP endpoint and owner execution remains behind the
        // federation data semaphore.
        let _inflight = if kind == DataRequestKind::AttachmentUpload {
            None
        } else {
            let key = federated_data_inflight_key(session_id, kind, &params);
            Some(
                try_acquire_remote_data_slot(&state.remote_data_inflight, key).ok_or_else(
                    || {
                        RemoteDataError::transport(format!(
                            "remote {kind:?} for {session_id} busy: at in-flight cap; retry"
                        ))
                    },
                )?,
            )
        };
        // Re-resolve the owner on every attempt: a flap that drops the peer
        // between attempts must not pin the resend to a dead connection.
        let peer = peer_for_session(state, session_id)
            .await
            .map_err(RemoteDataError::transport)?;
        peer_data_request(&peer, actor, session_id, kind, params.clone()).await
    };
    if federated_mutation_kind(kind) {
        send().await
    } else {
        retry_remote_data_request(send).await
    }
}

pub(super) async fn peer_machine_request(
    peer: &Arc<federation::PeerFanout>,
    actor: &crate::authorization::Actor,
    action: federation::MachineAction,
) -> Result<Json, String> {
    let request_id = federation::random_hex(8);
    let timeout = match &action {
        federation::MachineAction::InstallBinaryUpdate { .. } => Duration::from_secs(600),
        federation::MachineAction::SessionMove { action } => action.timeout(),
        federation::MachineAction::Version
        | federation::MachineAction::RestartDaemon
        | federation::MachineAction::SetAccountStatus { .. }
        | federation::MachineAction::RecordQuotaRefusal { .. }
        | federation::MachineAction::SyncRunnerBalance { .. }
        | federation::MachineAction::SyncAccountPauses { .. }
        | federation::MachineAction::RecordAccountMeasurement { .. }
        | federation::MachineAction::AccountCredentialSave { .. }
        | federation::MachineAction::CodexRefresh { .. } => Duration::from_secs(30),
        federation::MachineAction::Inventory { .. } => Duration::from_secs(15),
        federation::MachineAction::TaskSlotPreview { .. } => Duration::from_secs(30),
        // background reconcile fetch — keep it short so one slow/old peer
        // can't stall the mirror tick.
        federation::MachineAction::Endpoints
        | federation::MachineAction::ConfigStatus { .. }
        | federation::MachineAction::Runners { .. }
        | federation::MachineAction::Agents { .. }
        | federation::MachineAction::ContextState
        | federation::MachineAction::ContextProposal { .. }
        | federation::MachineAction::AttachmentRead { .. } => Duration::from_secs(10),
    };
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    if !peer.register_pending(request_id.clone(), ack_tx).await {
        return Err("peer connection closed".into());
    }
    let frame = FedServerMsg::MachineRequest {
        actor: actor.clone(),
        request_id: request_id.clone(),
        action,
    };
    let send_and_recv = async {
        if peer.control.send(frame).await.is_err() {
            return Err("peer connection closed".to_string());
        }
        ack_rx
            .await
            .map_err(|_| "peer connection closed".to_string())
    };
    match tokio::time::timeout(timeout, send_and_recv).await {
        Ok(Ok(FedServerMsg::DataAck {
            ok: true,
            payload: Some(payload),
            ..
        })) => Ok(payload),
        Ok(Ok(FedServerMsg::DataAck {
            ok: false, error, ..
        })) => Err(error.unwrap_or_else(|| "remote machine request failed".into())),
        Ok(Ok(_)) => Err("malformed machine ack".into()),
        Ok(Err(error)) => {
            peer.pending.lock().await.remove(&request_id);
            Err(error)
        }
        Err(_) => {
            peer.pending.lock().await.remove(&request_id);
            Err("remote machine request timed out".into())
        }
    }
}

pub(super) async fn route_remote_machine_request(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    action: federation::MachineAction,
) -> Result<Json, String> {
    let peer = {
        let peers = state.peers.read().await;
        peers.get(machine_id).map(Arc::clone)
    };
    let Some(peer) = peer else {
        return Err(format!("no connected peer `{machine_id}`"));
    };
    if !peer.is_online() {
        return Err(format!("peer {machine_id} is offline"));
    }
    if matches!(action, federation::MachineAction::TaskSlotPreview { .. })
        && !peer.supports_task_slot_preview()
    {
        return Err(format!(
            "peer {machine_id} needs a daemon update for slot previews"
        ));
    }
    peer_machine_request(&peer, actor, action).await
}

/// Apply `action` here when the target is this machine, otherwise route it to the
/// connected peer that owns the id.
///
/// Every `/api/machines/{id}/…` handler needs this. A caller's roster lists the
/// coordinator among its peers, so the coordinator is routinely asked to act on
/// itself: `tm account … --fleet` from a participant, or
/// `tm machine network restart-daemon <coordinator-id>`. Routing alone answers
/// `no connected peer <our own id>`, because a machine holds no peer socket back
/// to itself.
pub(super) async fn apply_local_or_route_machine_action(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    action: federation::MachineAction,
) -> Result<Json, ApiError> {
    if machine_id == state.machine_id.as_ref() {
        if let federation::MachineAction::SessionMove { action } = action {
            return apply_session_move(state, actor.clone(), action)
                .await
                .map_err(ApiError::from);
        }
        if let federation::MachineAction::TaskSlotPreview {
            lane,
            rule,
            release_series,
        } = action
        {
            return local_task_slot_preview(state, actor, lane, rule, release_series).await;
        }
        let actor = actor.clone();
        let version = matches!(action, federation::MachineAction::Version);
        let started_at = state.boot_started_at_ms;
        return tokio::task::spawn_blocking(move || {
            apply_local_machine_action(&actor, action).map(|mut outcome| {
                if version {
                    outcome.payload["started_at"] = started_at.into();
                }
                outcome.payload
            })
        })
        .await
        .map_err(|error| ApiError::internal(format!("machine action join: {error}")))?
        .map_err(ApiError::from);
    }
    route_remote_machine_request(state, actor, machine_id, action)
        .await
        .map_err(|message| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message,
        })
}

pub(super) async fn route_remote_command(
    state: &AppState,
    session_id: &str,
    actor: &crate::authorization::Actor,
    command: FedCommand,
) -> Result<Option<Json>, String> {
    // One identity for the whole logical command, reused by every attempt, so
    // the peer can recognize a retry as the same injection it already ran. A
    // fresh id per attempt is what made a flapping link deliver a message twice.
    let command_id = federation::random_hex(16);
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(200 * (1 << attempt))).await;
        }
        let peer = peer_for_session(state, session_id).await?;
        let sid = session_id.to_string();
        let cmd = command.clone();
        let cid = command_id.clone();
        let actor = actor.clone();
        match peer_request(&peer, REMOTE_COMMAND_ACK_TIMEOUT, move |request_id| {
            FedServerMsg::AuthorizedCommand {
                actor: actor.clone(),
                session_id: sid.clone(),
                request_id,
                command: cmd.clone(),
                command_id: cid.clone(),
            }
        })
        .await
        {
            Ok(ack) => return Ok(ack.payload),
            // Only a transport failure earns another attempt. A peer that
            // processed the command and refused it will refuse it identically.
            Err(error) if error.is_retryable() => {
                last_err = error.to_string();
                continue;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Err(last_err)
}

/// Route a lifecycle action (stop/interrupt/continue) to the peer that owns
/// `session_id` (roles.md §7).
pub(super) async fn route_remote_lifecycle(
    state: &AppState,
    session_id: &str,
    actor: &crate::authorization::Actor,
    action: federation::LifecycleAction,
) -> Result<(), PeerRequestError> {
    // A stop is idempotent (an already-stopped session acks success), so a
    // transport failure (the owner restarting under a deploy) earns a resend
    // after re-resolving the peer, within the same teardown budget.
    // Interrupt, Finish and Continue carry side effects that must not run
    // twice, so they keep single-attempt semantics.
    let resendable = matches!(
        action,
        federation::LifecycleAction::Stop
            | federation::LifecycleAction::StopPreservingChildren
            | federation::LifecycleAction::StopWithIntent { .. }
    );
    // The owner acks a lifecycle op only after its teardown ladder has actually
    // finished, so the deadline here has to cover that ladder's own bound. A
    // shorter constant made every remote `tm stop` expire: the owner measured
    // ~11.5s for a local stop of a live session against a 10s deadline, so the
    // coordinator reported "remote request timed out" for a stop that was
    // working, and could only answer 204 through `remote_session_already_stopped`.
    let budget = crate::pty::SESSION_TEARDOWN_WORST_CASE;
    let started = Instant::now();
    loop {
        let peer = peer_for_session(state, session_id)
            .await
            .map_err(PeerRequestError::Unreachable)?;
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(PeerRequestError::Unreachable(
                "remote request timed out".into(),
            ));
        }
        let sid = session_id.to_string();
        let actor = actor.clone();
        let attempt = action.clone();
        let result = peer_request(&peer, remaining, move |request_id| {
            FedServerMsg::AuthorizedLifecycle {
                actor,
                session_id: sid,
                request_id,
                action: attempt,
            }
        })
        .await
        .map(|_| ());
        match result {
            Ok(()) => return Ok(()),
            Err(error) if resendable && error.is_retryable() && started.elapsed() < budget => {
                // The link dropped mid-stop, most often the owner's deploy
                // restart. Re-resolve (which waits out a reconnecting peer and
                // fails fast on one gone long) and resend the same stop.
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Route a continuation to the peer that owns `session_id` and return the
/// owner's structured receipt payload. Unlike `route_remote_lifecycle` this
/// must not discard the ack: a queued owner answers success-with-reason,
/// and only that payload tells the caller it started no turn. A missing
/// payload is an error, never a default success — an owner that never
/// confirmed anything must not read back as continued.
pub(super) async fn route_remote_lifecycle_continue(
    state: &AppState,
    session_id: &str,
    actor: &crate::authorization::Actor,
    text: Option<String>,
) -> Result<Json, String> {
    let peer = peer_for_session(state, session_id).await?;
    let sid = session_id.to_string();
    let actor = actor.clone();
    let ack = peer_request(
        &peer,
        crate::pty::SESSION_TEARDOWN_WORST_CASE,
        move |request_id| FedServerMsg::AuthorizedLifecycle {
            actor,
            session_id: sid,
            request_id,
            action: federation::LifecycleAction::Continue { text },
        },
    )
    .await
    .map_err(String::from)?;
    ack.payload
        .ok_or_else(|| format!("owner did not return a continuation receipt for `{session_id}`"))
}

enum DirectSpawn {
    Started {
        session_id: String,
        reply_lost: bool,
    },
    /// The target is still preparing. The caller prints this receipt and
    /// stops; it does not relaunch.
    Pending {
        launch_token: String,
        machine_id: String,
    },
}

fn follow_reconcile(
    result: Result<String, PeerRequestError>,
    worktree: Option<String>,
) -> Result<ReconcileFollowup, PeerRequestError> {
    match result {
        Ok(session_id) => Ok(ReconcileFollowup::Session(session_id)),
        Err(PeerRequestError::StillPreparing {
            machine_id,
            launch_token,
        }) => Ok(ReconcileFollowup::Pending(
            crate::launch_receipt::PendingLaunchReceipt::preparing(
                launch_token,
                machine_id,
                worktree,
            ),
        )),
        Err(error) => Err(error),
    }
}

enum ReconcileFollowup {
    Session(String),
    Pending(crate::launch_receipt::PendingLaunchReceipt),
}

#[cfg(test)]
mod pending_launch_followup_tests {}

async fn request_remote_spawn(
    state: &AppState,
    peer: &Arc<federation::PeerFanout>,
    machine_id: &str,
    mut spec: federation::SpawnSpec,
) -> Result<DirectSpawn, PeerRequestError> {
    let actor = spec.actor.clone();
    let launch_token = spec
        .launch_token
        .get_or_insert_with(crate::session::mint_launch_token)
        .clone();
    let exit_completes = spec.inline_mode == Some(crate::config_engine::RunnerMode::Terminal);
    match peer_request(peer, REMOTE_SPAWN_ACK_BUDGET, move |request_id| {
        FedServerMsg::Spawn {
            request_id,
            spec: Box::new(spec),
        }
    })
    .await
    {
        Ok(ack)
            if ack
                .payload
                .as_ref()
                .and_then(|p| p.get("preparing"))
                .and_then(Json::as_bool)
                == Some(true) =>
        {
            Ok(DirectSpawn::Pending {
                launch_token,
                machine_id: machine_id.to_string(),
            })
        }
        Ok(ack)
            if ack
                .payload
                .as_ref()
                .and_then(|p| p.get("pending"))
                .and_then(Json::as_bool)
                != Some(true) =>
        {
            let session_id = ack.session_id.ok_or_else(|| {
                PeerRequestError::Unreachable("spawn ack did not return a session id".into())
            })?;
            Ok(DirectSpawn::Started {
                session_id,
                reply_lost: false,
            })
        }
        Ok(_) => {
            match reconcile_lost_spawn_token(
                state,
                &actor,
                machine_id,
                &launch_token,
                exit_completes,
            )
            .await
            {
                Ok(session_id) => Ok(DirectSpawn::Started {
                    session_id,
                    reply_lost: false,
                }),
                Err(PeerRequestError::StillPreparing {
                    machine_id,
                    launch_token,
                }) => Ok(DirectSpawn::Pending {
                    launch_token,
                    machine_id,
                }),
                Err(error) => Err(error),
            }
        }
        Err(error) if error.is_retryable() => {
            match reconcile_lost_spawn_token(
                state,
                &actor,
                machine_id,
                &launch_token,
                exit_completes,
            )
            .await
            {
                Ok(session_id) => {
                    tracing::info!(
                        session_id,
                        launch_token = %launch_token,
                        "federation: lost spawn reply resolved on the target via launch token"
                    );
                    Ok(DirectSpawn::Started {
                        session_id,
                        reply_lost: true,
                    })
                }
                Err(PeerRequestError::StillPreparing {
                    machine_id,
                    launch_token,
                }) => Ok(DirectSpawn::Pending {
                    launch_token,
                    machine_id,
                }),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Route a spawn from either a coordinator or a participant. Participants
/// have no peer map, so they send the request up the authenticated coordinator
/// link and let the coordinator choose the local machine or sibling peer.
/// a relaying daemon's refusal of a cloud launch for another machine's
/// caller; the client retries it through that caller's own daemon.
pub(crate) const CLOUD_ATTESTATION_NEEDS_CALLER: &str =
    "a cloud launch needs attestation by the caller's machine";

pub(super) enum RemoteSpawnError {
    Fleet(crate::fleet::FleetError),
    /// The machine that would run the spawn refused the request itself, so the
    /// caller has to change something (a different account, a runner that
    /// offers the requested option). Distinct from `Route` because the caller,
    /// not the fleet, is what is wrong.
    Rejected(String),
    Route(String),
}

impl std::fmt::Display for RemoteSpawnError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fleet(error) => error.fmt(formatter),
            Self::Rejected(message) | Self::Route(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for RemoteSpawnError {
    fn from(message: String) -> Self {
        Self::Route(message)
    }
}

impl From<PeerRequestError> for RemoteSpawnError {
    fn from(error: PeerRequestError) -> Self {
        match error {
            PeerRequestError::Rejected(message) | PeerRequestError::Answered { message, .. } => {
                Self::Rejected(message)
            }
            PeerRequestError::Unreachable(message) => Self::Route(message),
            // a preparing launch is a receipt, converted before this. if one
            // still arrives here the message names the token and the resolve
            // command instead of a bare gateway failure.
            PeerRequestError::StillPreparing {
                machine_id,
                launch_token,
            } => Self::Route(
                crate::launch_receipt::PendingLaunchReceipt::preparing(
                    launch_token,
                    machine_id,
                    None,
                )
                .to_string(),
            ),
        }
    }
}

/// Mirrors `fleet_error_to_api` for the spawn routing errors: whose problem the
/// failure is decides the class. A peer that answered and refused is the
/// caller's request to fix (4xx); a peer that could not be reached is ours
/// (502).
pub(super) fn remote_spawn_error_to_api(error: RemoteSpawnError) -> ApiError {
    match error {
        RemoteSpawnError::Fleet(error) => fleet_error_to_api(error),
        RemoteSpawnError::Rejected(message) => ApiError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message,
        },
        RemoteSpawnError::Route(message) => ApiError {
            status: StatusCode::BAD_GATEWAY,
            message,
        },
    }
}

/// Whether a failed cloud spawn may still have started on the target, so the
/// caller must ask the target by launch token instead of answering 502.
/// Mirrors the direct peer path (`request_remote_spawn`), which reconciles
/// every transport-unknown failure and propagates only answered refusals: a
/// timeout or a send the sidecar may have received says nothing about what
/// the target did, while a verdict from the cloud side (refused, unroutable,
/// ran and failed, owner-rejected stale delivery) is definitive.
fn cloud_spawn_failure_needs_reconcile(error: &crate::fleet::FleetError) -> bool {
    use crate::fleet::FleetErrorCode as Code;
    matches!(
        error.code,
        Code::DeadlineExceeded
            | Code::EnqueuedUnacknowledged
            | Code::SidecarUnavailable
            | Code::ZeroDisconnected
            | Code::Internal,
    ) || (error.code == Code::CommandExpired
        && error
            .data
            .as_ref()
            .and_then(|data| data.get("owner_acknowledged"))
            .and_then(Json::as_bool)
            != Some(true))
}

/// A cloud refusal issued before any send is definitive: nothing reached the
/// target, so the caller drops its pending receipt and a fresh launch cannot
/// duplicate. Only the locally built writer-off refusal qualifies; a route
/// failure from the sidecar says nothing about what was sent.
fn cloud_spawn_refused_before_dispatch(error: &crate::fleet::FleetError) -> bool {
    error.code == crate::fleet::FleetErrorCode::RouteUnavailable
        && error
            .data
            .as_ref()
            .and_then(|data| data.get("refused_before_dispatch"))
            .and_then(Json::as_bool)
            == Some(true)
}

/// Classify a cloud spawn dispatch failure that needs no reconcile: a refusal
/// before dispatch answers what the caller treats as definitive (422), while
/// every other failure stays a gateway error with the pending receipt kept.
fn cloud_spawn_dispatch_error(error: crate::fleet::FleetError) -> RemoteSpawnError {
    if cloud_spawn_refused_before_dispatch(&error) {
        RemoteSpawnError::Rejected(format!("{}; nothing was sent", error.message))
    } else {
        RemoteSpawnError::Fleet(error)
    }
}

fn cloud_spawn_reconcile_error(
    verdict: PeerRequestError,
    dispatch_id: &str,
    dispatch_error: &crate::fleet::FleetError,
    resend_id: &str,
    resend_error: Option<&crate::fleet::FleetError>,
) -> PeerRequestError {
    // settlement decides the outcome; retain dispatch evidence without
    // turning an answered resend refusal into proof about the first attempt.
    let evidence = serde_json::json!({
        "dispatch": { "command_id": dispatch_id, "error": dispatch_error },
        "resend": { "command_id": resend_id, "error": resend_error },
    });
    match verdict {
        PeerRequestError::Rejected(message) | PeerRequestError::Answered { message, .. } => {
            PeerRequestError::Rejected(format!(
                "{message}; cloud spawn dispatch evidence: {evidence}"
            ))
        }
        PeerRequestError::Unreachable(message) => PeerRequestError::Unreachable(format!(
            "{message}; cloud spawn dispatch evidence: {evidence}"
        )),
        pending @ PeerRequestError::StillPreparing { .. } => pending,
    }
}

#[cfg(test)]
mod cloud_spawn_reconcile_tests {
    use super::cloud_spawn_failure_needs_reconcile;
    use crate::fleet::{FleetError, FleetErrorCode as Code};

    fn needs_reconcile(code: Code) -> bool {
        cloud_spawn_failure_needs_reconcile(&FleetError::new(code, "probe"))
    }

    #[test]
    fn remote_spawn_submission_recovers_only_an_unknown_owner_outcome() {
        {
            for acknowledged_at_ms in [None, Some(1_800_000_000_000)] {
                let response = crate::fleet::CommandResponse {
                    version: crate::fleet::VERSION,
                    instance_id: "instance-expiry-probe".to_string(),
                    command_id: "command-expiry-probe".to_string(),
                    state: crate::fleet::CommandState::Expired,
                    result: None,
                    error: None,
                    acknowledged_at_ms,
                };
                let error = response.require_applied().unwrap_err();
                // the daemon error envelope preserves the sidecar's acknowledgement proof.
                let error: FleetError =
                    serde_json::from_value(serde_json::to_value(error).unwrap()).unwrap();
                assert_eq!(error.code.cli_exit(), 12);
                assert_eq!(
                    cloud_spawn_failure_needs_reconcile(&error),
                    acknowledged_at_ms.is_none(),
                    "expiry without an owner acknowledgement leaves execution unconfirmed"
                );
            }
            for owner_acknowledged in [
                serde_json::Value::Null,
                serde_json::Value::Bool(false),
                serde_json::json!("true"),
            ] {
                let error = FleetError::new(Code::CommandExpired, "expired")
                    .with_data(serde_json::json!({ "owner_acknowledged": owner_acknowledged }));
                assert!(
                    cloud_spawn_failure_needs_reconcile(&error),
                    "only explicit owner acknowledgement proves stale delivery was rejected"
                );
            }
        }

        // Only failures that leave the target's outcome unknown earn a launch
        // token lookup: answering 502 for a spawn that landed makes the caller
        // retry into a duplicate session.
        {
            for code in [
                Code::DeadlineExceeded,
                Code::EnqueuedUnacknowledged,
                Code::SidecarUnavailable,
                Code::ZeroDisconnected,
                Code::Internal,
                Code::CommandExpired,
            ] {
                assert!(
                    needs_reconcile(code),
                    "{code:?} may have landed, so it reconciles"
                );
            }
            for code in [
                Code::CloudUnconfigured,
                Code::WriterUnavailable,
                Code::EnrollmentUnavailable,
                Code::BadRequest,
                Code::BoundsExceeded,
                Code::UnknownTarget,
                Code::AmbiguousTarget,
                Code::RouteUnavailable,
                Code::CommandFailed,
            ] {
                assert!(
                    !needs_reconcile(code),
                    "{code:?} is a verdict, so it propagates"
                );
            }
        }
    }
}

/// Attest the privilege facts a federated shell borrows for the target's
/// root gate. Only inline commands (no agent, runner, or group selector)
/// borrow: agent launches carry their own model. A verified session actor
/// resolves against this daemon's own records; anything else must name a
/// live session mirrored from the actor's own machine, so a caller can never
/// borrow another machine's size. A service actor naming a local session
/// attests nothing: the loopback bypass authenticates the uid, not the
/// session, so resolving it would let any local process borrow any local
/// session's size. Human actors attest nothing. Every failure fails closed
/// to `None`, which keeps today's deny-unknown behavior on the target. The
/// wire bodies carry no origin field, so client input can never inject one.
pub(super) async fn resolve_spawn_privilege_origin(
    state: &AppState,
    actor: &crate::authorization::Actor,
    spec: &federation::SpawnSpec,
) -> Option<crate::policy::PrivilegeOrigin> {
    if !spec.who.is_empty()
        || spec.agent.is_some()
        || spec.runner.is_some()
        || spec.group.is_some()
        || spec.command.is_empty()
    {
        return None;
    }
    if actor.kind == crate::authorization::ActorKind::AgentSession {
        // verified against the local record by the actor middleware, so this
        // daemon owns the session and its record is authoritative.
        let record = crate::session::load_record(&actor.id).ok()?;
        return crate::session::privilege_origin_from_record(&record);
    }
    let spawner = spec.spawner_id.as_deref()?;
    let machine = actor.machine_id.as_deref()?;
    if machine == state.machine_id.as_ref() {
        // a service actor's machine is this one, but its session is only
        // asserted, never verified: resolving it locally would upgrade any
        // uid process to any local session's size.
        return None;
    }
    let peers = state.peers.read().await;
    let peer = peers.get(machine)?;
    let mirror = peer.sessions.read().await;
    let record = mirror.get(spawner)?;
    crate::session::privilege_origin_from_record(record)
}

pub(super) enum RemoteSpawnOutcome {
    Started {
        session_id: String,
        reply_lost: bool,
    },
    Pending(crate::launch_receipt::PendingLaunchReceipt),
}

pub(super) async fn route_remote_spawn_any(
    state: &AppState,
    machine: &str,
    mut spec: federation::SpawnSpec,
) -> Result<RemoteSpawnOutcome, RemoteSpawnError> {
    let pending_worktree = spec.worktree.clone();
    let _ = spec
        .launch_token
        .get_or_insert_with(crate::session::mint_launch_token);
    let privilege_origin = resolve_spawn_privilege_origin(state, &spec.actor, &spec).await;
    spec.privilege_origin = privilege_origin;
    if spec.source_blocked_models.is_empty() || spec.source_tier_rules.is_empty() {
        let config_cwd = spec
            .cwd
            .as_deref()
            .map(std::path::Path::new)
            .unwrap_or_else(|| std::path::Path::new("."));
        if spec.source_blocked_models.is_empty() {
            spec.source_blocked_models = crate::policy::load_blocked_models_for(config_cwd)
                .map_err(|error| format!("load source-machine model policy: {error:#}"))?;
        }
        if spec.source_tier_rules.is_empty() {
            let context = crate::tier_admission::tier_context_for_caller(config_cwd, &spec.actor)
                .map_err(|error| format!("load source-machine tier policy: {error:#}"))?;
            spec.source_tier_rules = context.rules;
            spec.source_tier_sizes = context.sizes;
            spec.source_tier_caller_size = context.caller_size;
        }
    }
    let peers = machine_reference_candidates(state).await;
    // refused before dispatch: an unresolvable reference names no target,
    // so nothing was sent and the caller retries safely with a fresh launch.
    let resolved = resolve_spawn_machine_reference(
        machine,
        state.machine.id(),
        state.machine.label(),
        &state.machine.hostname,
        &peers,
    )
    .map_err(RemoteSpawnError::Rejected)?;
    let machine_id = resolved.as_deref().unwrap_or_else(|| machine.trim());
    crate::commands::spawn::authorize_spawn_target(
        &spawn_request_from_spec(&spec),
        &spec.actor,
        Some(machine_id),
    )
    .map_err(|error| {
        RemoteSpawnError::Rejected(format!("authorize spawn: {error:#}; nothing was sent"))
    })?;
    if machine_id == state.machine_id.as_ref() {
        if spec.env.contains_key(crate::task_slots::SERIES_FENCE_ENV) {
            return spawn_task_slot_locally(state, spec).await;
        }
        match start_local_spawn(state, spec, None, None).await {
            Ok(session_id) => {
                return Ok(RemoteSpawnOutcome::Started {
                    session_id,
                    reply_lost: false,
                });
            }
            Err(error) => {
                // answer what the local spawn endpoint would answer for the
                // same failure: a settled refusal (admission, provider,
                // startup verdict) stays definitive so the caller drops its
                // pending receipt and retries safely with a fresh launch
                // instead of holding an unconfirmed receipt that hides the
                // reason. only an unconfirmed outcome stays a gateway failure.
                let api = session_start_api_error(error);
                if api.status.is_client_error() {
                    return Err(RemoteSpawnError::Rejected(api.message));
                }
                return Err(RemoteSpawnError::Route(api.message));
            }
        }
    }
    let parent_id = spec.parent_id.clone();
    let (session_id, reply_lost, owner_machine_id) = if let Some(peer) =
        online_peer_within_reconnect_grace(state, machine_id).await
    {
        match request_remote_spawn(state, &peer, machine_id, spec).await? {
            DirectSpawn::Started {
                session_id,
                reply_lost,
            } => (session_id, reply_lost, peer.machine_id.clone()),
            DirectSpawn::Pending {
                launch_token,
                machine_id,
            } => {
                return Ok(RemoteSpawnOutcome::Pending(
                    crate::launch_receipt::PendingLaunchReceipt::preparing(
                        launch_token,
                        machine_id,
                        pending_worktree,
                    ),
                ));
            }
        }
    } else if spec.actor.machine_id.as_deref() != Some(state.machine.id()) {
        // a cloud launch must be attested by the caller's own machine, which
        // this daemon is not. its own daemon has the cloud lane for it.
        return Err(RemoteSpawnError::Rejected(format!(
            "{CLOUD_ATTESTATION_NEEDS_CALLER}: no live link from this daemon to `{machine_id}`; nothing was sent, so a retry is safe"
        )));
    } else if crate::commands::cloud_writer::command_transport_available() {
        let cloud_machine_id = if let Some(resolved) = resolved {
            resolved
        } else {
            let now_ms = crate::session::now_ms();
            let snapshot = crate::fleet::Client::new(state.fleet_registry.clone())
                .snapshot(&crate::fleet::SnapshotRequest {
                    version: crate::fleet::VERSION,
                    deadline_ms: now_ms.saturating_add(4_000),
                    machines: None,
                    sessions: crate::fleet::SessionBounds {
                        limit_per_machine: 0,
                        cursor: None,
                        session_id: None,
                    },
                    include_self: false,
                    allow_truncated: true,
                    metadata: crate::fleet::MetadataBounds {
                        accounts: false,
                        messages_per_session: 0,
                    },
                })
                .await
                .map_err(RemoteSpawnError::Fleet)?;
            resolve_projected_machine_reference(machine, &snapshot)
                .map_err(RemoteSpawnError::Fleet)?
        };
        // the sidecar's cloud "spawn" command applies by posting this payload
        // straight to the target's `/api/spawn`, so the payload must be
        // exactly that endpoint's `LocalSpawnBody`. the internal
        // `SpawnSpec` carries source-only fields (`actor`, policy, ...) the
        // sidecar's allow-list rejects (see `cloud_spawn_body`). resuming
        // uses the same endpoint with the original `adopt_session_id`.
        let payload = {
            let mut body = cloud_spawn_body(&spec).map_err(RemoteSpawnError::Route)?;
            // only the daemon owning the authenticated session can attest it.
            // mirrored sessions from another machine never become our claims.
            if body.inline_exec()
                && spec.actor.kind == crate::authorization::ActorKind::AgentSession
                && let Some(origin) = spec.privilege_origin.clone()
            {
                let digest = body.privilege_digest().map_err(|error| error.message)?;
                body.cloud_privilege = Some(
                    crate::cloud_spawn_privilege::CloudSpawnPrivilege::mint(
                        &state.machine,
                        &cloud_machine_id,
                        &spec.actor.id,
                        origin,
                        digest,
                    )
                    .map_err(|error| format!("attest cloud privilege origin: {error:#}"))?,
                );
            }
            body.cloud_origin = Some(
                crate::cloud_launch_authority::CloudLaunchAuthority::mint_body(
                    &state.machine,
                    &cloud_machine_id,
                    spec.launch_token.as_deref().unwrap_or_default(),
                    crate::cloud_launch_authority::LaunchOperation::Spawn,
                    &spec.actor,
                    body.privilege_digest().map_err(|error| error.message)?,
                    session::now_ms(),
                )
                .map_err(|error| format!("attest cloud spawn origin: {error:#}"))?,
            );
            serde_json::to_value(&body)
                .map_err(|error| format!("encode cloud spawn request: {error}"))?
        };
        // the token is already minted above and already rides the payload
        // (`cloud_spawn_body` carries it), so a reply lost after the target
        // started is answered from the target's record, never relaunched.
        let launch_token = spec.launch_token.clone();
        let exit_completes = spec.inline_mode == Some(crate::config_engine::RunnerMode::Terminal);
        // the first attempt moves the payload; keep a copy for the resend
        // below, which carries the same launch token under a fresh command
        // id and lifetime.
        let resend_payload = payload.clone();
        let dispatch_id = crate::fleet::new_command_id(crate::session::now_ms());
        match cloud_command(
            state,
            cloud_machine_id.clone(),
            None,
            crate::fleet::CommandKind::Spawn,
            payload,
            Some(&dispatch_id),
        )
        .await
        {
            Err(dispatch_error) if cloud_spawn_failure_needs_reconcile(&dispatch_error) => {
                let Some(launch_token) = launch_token else {
                    return Err(RemoteSpawnError::Fleet(dispatch_error));
                };
                // the queue may have eaten the first command (expiry before
                // the target's intake saw it, a lost wait): resend once
                // under the same launch token before concluding the outcome
                // is unknown. the target's begin() refuses a second launch
                // on one token, so the resend reconciles instead of
                // duplicating; anything but a session still falls through
                // to the reconcile below, which observes either delivery.
                let resend_id = crate::fleet::new_command_id(crate::session::now_ms());
                let resent = cloud_command(
                    state,
                    cloud_machine_id.clone(),
                    None,
                    crate::fleet::CommandKind::Spawn,
                    resend_payload,
                    Some(&resend_id),
                )
                .await;
                if let Ok(result) = &resent
                    && result.get("preparing").and_then(Json::as_bool) == Some(true)
                    && let Some(receipt) = crate::launch_receipt::pending_receipt_from_spawn_body(
                        result,
                        &launch_token,
                        &cloud_machine_id,
                        pending_worktree.clone(),
                    )
                {
                    return Ok(RemoteSpawnOutcome::Pending(receipt));
                }
                let resent_session = resent
                    .as_ref()
                    .ok()
                    .filter(|resent| resent.get("pending").and_then(Json::as_bool) != Some(true))
                    .and_then(|resent| {
                        resent
                            .get("session_id")
                            .and_then(Json::as_str)
                            .map(str::to_string)
                    });
                if let Some(session_id) = resent_session {
                    tracing::info!(
                        session_id,
                        launch_token = %launch_token,
                        "federation: cloud spawn resent under the same launch token after the first command went unacknowledged"
                    );
                    (session_id, true, cloud_machine_id)
                } else {
                    let session_id = match follow_reconcile(
                        reconcile_lost_spawn_token(
                            state,
                            &spec.actor,
                            &cloud_machine_id,
                            &launch_token,
                            exit_completes,
                        )
                        .await,
                        pending_worktree.clone(),
                    ) {
                        Ok(ReconcileFollowup::Session(session_id)) => session_id,
                        Ok(ReconcileFollowup::Pending(receipt)) => {
                            return Ok(RemoteSpawnOutcome::Pending(receipt));
                        }
                        Err(error) => {
                            return Err(RemoteSpawnError::from(cloud_spawn_reconcile_error(
                                error,
                                &dispatch_id,
                                &dispatch_error,
                                &resend_id,
                                resent.as_ref().err(),
                            )));
                        }
                    };
                    tracing::info!(
                        session_id,
                        launch_token = %launch_token,
                        "federation: lost cloud spawn reply resolved on the target via launch token"
                    );
                    (session_id, true, cloud_machine_id)
                }
            }
            result => {
                let result = result.map_err(cloud_spawn_dispatch_error)?;
                if result.get("preparing").and_then(Json::as_bool) == Some(true)
                    && let Some(token) = &launch_token
                    && let Some(receipt) = crate::launch_receipt::pending_receipt_from_spawn_body(
                        &result,
                        token,
                        &cloud_machine_id,
                        pending_worktree.clone(),
                    )
                {
                    return Ok(RemoteSpawnOutcome::Pending(receipt));
                }
                match (
                    result
                        .get("session_id")
                        .filter(|_| result.get("pending").and_then(Json::as_bool) != Some(true))
                        .and_then(Json::as_str)
                        .map(str::to_string),
                    launch_token,
                ) {
                    (Some(session_id), _) => (session_id, false, cloud_machine_id),
                    (None, Some(launch_token)) => {
                        // applied but the ack carries no session: the same lost
                        // reply, answered the same way.
                        let session_id = match follow_reconcile(
                            reconcile_lost_spawn_token(
                                state,
                                &spec.actor,
                                &cloud_machine_id,
                                &launch_token,
                                exit_completes,
                            )
                            .await,
                            pending_worktree.clone(),
                        ) {
                            Ok(ReconcileFollowup::Session(session_id)) => session_id,
                            Ok(ReconcileFollowup::Pending(receipt)) => {
                                return Ok(RemoteSpawnOutcome::Pending(receipt));
                            }
                            Err(error) => return Err(RemoteSpawnError::from(error)),
                        };
                        tracing::info!(
                            session_id,
                            launch_token = %launch_token,
                            "federation: lost cloud spawn reply resolved on the target via launch token"
                        );
                        (session_id, true, cloud_machine_id)
                    }
                    (None, None) => {
                        return Err(RemoteSpawnError::Route(
                            "cloud spawn acknowledgement has no session id".to_string(),
                        ));
                    }
                }
            }
        }
    } else if let Some(peer) = {
        let peers = state.peers.read().await;
        peers.get(machine_id).map(Arc::clone)
    } {
        // refused before dispatch: nothing reached the target, so the caller
        // drops its pending receipt and a fresh launch cannot duplicate.
        return Err(RemoteSpawnError::Rejected(format!(
            "peer {} is offline; nothing was sent",
            peer.machine_id
        )));
    } else if state.participant && crate::cloud_outbox::is_disabled().unwrap_or(false) {
        // a participant reaches peers only through the cloud writer, so a
        // deliberately stopped writer is the cause, not a missing peer.
        // refused before dispatch: nothing was sent.
        return Err(RemoteSpawnError::Rejected(format!(
            "cannot reach `{machine_id}`: this participant's cloud writer is stopped, so it has no route to other machines; `tm app relay writer start` re-enables it; nothing was sent"
        )));
    } else {
        // refused before dispatch: nothing reached the target, so the caller
        // drops its pending receipt and a fresh launch cannot duplicate.
        return Err(RemoteSpawnError::Rejected(format!(
            "no connected machine `{machine_id}`; nothing was sent"
        )));
    };
    if !crate::session_id::is_canonical(&session_id) {
        return Err(RemoteSpawnError::Route(
            "remote spawn acknowledgement has no canonical session id".to_string(),
        ));
    }
    state.fleet_session_authorization.write().await.insert(
        session_id.clone(),
        FleetSessionAuthorizationContext {
            parent_id,
            ..FleetSessionAuthorizationContext::owner(owner_machine_id)
        },
    );
    Ok(RemoteSpawnOutcome::Started {
        session_id,
        reply_lost,
    })
}

pub(super) fn resolve_projected_machine_reference(
    reference: &str,
    snapshot: &crate::fleet::SnapshotResponse,
) -> Result<String, crate::fleet::FleetError> {
    let normalized = reference.trim().to_ascii_lowercase();
    let matches_machine = |machine: &crate::fleet::ProjectedMachine, fuzzy: bool| {
        let matches = |value: &str| {
            value.eq_ignore_ascii_case(&normalized)
                || (fuzzy && value.to_ascii_lowercase().contains(&normalized))
        };
        matches(&machine.completeness.machine_id)
            || matches(&crate::fleet::machine_label(
                machine.machine.as_ref(),
                &machine.completeness.machine_id,
            ))
            || machine
                .machine
                .as_ref()
                .and_then(|row| row.get("hostname"))
                .and_then(Json::as_str)
                .is_some_and(matches)
    };
    let exact = snapshot
        .machines
        .iter()
        .filter(|machine| matches_machine(machine, false))
        .map(|machine| machine.completeness.machine_id.clone())
        .collect::<Vec<_>>();
    let matches = if exact.is_empty() {
        snapshot
            .machines
            .iter()
            .filter(|machine| matches_machine(machine, true))
            .map(|machine| machine.completeness.machine_id.clone())
            .collect::<Vec<_>>()
    } else {
        exact
    };
    match matches.as_slice() {
        [machine_id] => Ok(machine_id.clone()),
        [] => Err(crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::UnknownTarget,
            format!(
                "machine not found: {reference}{}",
                snapshot.unresolved_machines_note()
            ),
        )
        .with_data(serde_json::json!({
            "projection_complete": snapshot.complete,
            "missing_machine_ids": snapshot.missing_machine_ids(),
        }))),
        _ => Err(crate::fleet::FleetError::new(
            crate::fleet::FleetErrorCode::AmbiguousTarget,
            format!(
                "machine reference `{reference}` is ambiguous: {}",
                matches.join(", ")
            ),
        )
        .with_data(serde_json::json!({
            "matches": matches,
            "projection_complete": snapshot.complete,
            "missing_machine_ids": snapshot.missing_machine_ids(),
        }))),
    }
}

/// Every machine identity this routing hop knows: the union of the durable peer
/// records and the live peer sockets, latest label winning. Shared by the
/// spawn route and the read-only cwd preview so both resolve a reference the
/// same way.
pub(super) async fn machine_reference_candidates(state: &AppState) -> Vec<(String, String)> {
    let mut peers = tokio::task::spawn_blocking(|| {
        let mut peers = crate::federation::PeerRecord::load_all()
            .unwrap_or_default()
            .into_iter()
            .map(|peer| (peer.machine_id, peer.label))
            .collect::<Vec<_>>();
        for (id, label) in crate::fleet::durable_member_labels() {
            if peers.iter().all(|(known, _)| known != &id) {
                peers.push((id, label));
            }
        }
        peers
    })
    .await
    .unwrap_or_default();
    for (id, label) in state
        .peers
        .read()
        .await
        .values()
        .map(|peer| (peer.machine_id.clone(), peer.label()))
    {
        if let Some((_, known_label)) = peers.iter_mut().find(|(known_id, _)| known_id == &id) {
            *known_label = label;
        } else {
            peers.push((id, label));
        }
    }
    peers
}

/// Resolve a machine reference the read-only preview was asked about. A name
/// known to this hop resolves locally; an unknown friendly name is resolved
/// against the cloud machine projection. The preview never invents a target:
/// an unresolved reference is an error, not a silent local fallback.
pub(super) async fn resolve_preview_machine_reference(
    state: &AppState,
    reference: &str,
) -> Result<String, ApiError> {
    let peers = machine_reference_candidates(state).await;
    match resolve_spawn_machine_reference(
        reference,
        state.machine.id(),
        state.machine.label(),
        &state.machine.hostname,
        &peers,
    )
    .map_err(ApiError::bad_request)?
    {
        Some(machine_id) => Ok(machine_id),
        None => {
            let snapshot = cloud_machine_projection(state, false)
                .await
                .map_err(ApiError::from)?;
            resolve_projected_machine_reference(reference, &snapshot).map_err(fleet_error_to_api)
        }
    }
}

/// resolve a machine reference using the identities known at this routing hop.
/// `None` leaves an unknown friendly name for the cloud projection resolver;
/// without cloud configuration the caller reports it as unknown.
pub(super) fn resolve_spawn_machine_reference(
    query: &str,
    local_id: &str,
    local_label: &str,
    local_hostname: &str,
    peers: &[(String, String)],
) -> Result<Option<String>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("machine reference must not be empty".to_string());
    }
    if query.starts_with("mc-") {
        crate::paths::validate_machine_id(query).map_err(|error| format!("{error:#}"))?;
        return Ok(Some(query.to_string()));
    }
    let normalized = query.to_ascii_lowercase();
    let mut matches = Vec::<(String, String)>::new();
    if matches!(normalized.as_str(), "self" | "local" | "me")
        || normalized == local_label.to_ascii_lowercase()
        || normalized == local_hostname.to_ascii_lowercase()
    {
        matches.push((local_id.to_string(), local_label.to_string()));
    }
    for (id, label) in peers {
        if normalized == label.to_ascii_lowercase() && matches.iter().all(|(seen, _)| seen != id) {
            matches.push((id.clone(), label.clone()));
        }
    }
    if matches.is_empty() {
        if normalized == local_id.to_ascii_lowercase()
            || local_id.to_ascii_lowercase().contains(&normalized)
            || local_label.to_ascii_lowercase().contains(&normalized)
            || local_hostname.to_ascii_lowercase().contains(&normalized)
        {
            matches.push((local_id.to_string(), local_label.to_string()));
        }
        for (id, label) in peers {
            if (id.to_ascii_lowercase().contains(&normalized)
                || label.to_ascii_lowercase().contains(&normalized))
                && matches.iter().all(|(seen, _)| seen != id)
            {
                matches.push((id.clone(), label.clone()));
            }
        }
    }
    match matches.as_slice() {
        [(id, _)] => Ok(Some(id.clone())),
        [] => Ok(None),
        many => Err(format!(
            "`--machine {query}` is ambiguous; matches: {}",
            many.iter()
                .map(|(id, label)| format!("{label} ({id})"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}
