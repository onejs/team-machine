use super::*;

// --- WS handler ------------------------------------------------------------

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum ClientOp {
    /// Subscribe to a single session's stream. The fresh subscription
    /// **replays** the durable `events.jsonl` rows with raw line seq
    /// `> since_seq` as the same typed `activity.*` frames it streams live,
    /// then continues live — closing the snapshot→live seam with no gap,
    /// no overlap (`plans/chat-overhaul.md` §3.1). Pass the `/timeline`
    /// snapshot's `next_seq` here. `since_seq = 0` (default) replays
    /// everything, matching the historical behavior.
    Subscribe {
        session: String,
        #[serde(default)]
        with_transcript: bool,
        #[serde(default)]
        summary_only: bool,
        #[serde(default)]
        skip_summary_replay: bool,
        #[serde(default)]
        since_seq: u64,
    },
    Unsubscribe {
        session: String,
    },
    Send {
        session: String,
        text: String,
        #[serde(default = "default_enter")]
        enter: bool,
    },
    Command {
        session: String,
        #[schema(pattern = r"^/\S.*$")]
        text: String,
        #[serde(default = "default_enter")]
        enter: bool,
    },
    Answer {
        session: String,
        /// Free-form answer text. Exactly one of `text`, `option_index`, or
        /// `option_label` must be present.
        text: Option<String>,
        /// Zero-based index into the current `pending_question.options` array.
        option_index: Option<usize>,
        /// Exact option label from the current `pending_question.options` array.
        option_label: Option<String>,
        #[serde(default = "default_enter")]
        enter: bool,
    },
    /// attach a viewport to the wrapper-authoritative terminal stream.
    #[serde(rename = "term.attach")]
    TermAttach {
        session: String,
        viewport: Viewport,
        #[serde(default)]
        history: bool,
        /// the attaching client is the one being looked at. it becomes the
        /// active viewer before the PTY is sized, so the first snapshot is
        /// already at its width instead of another client's.
        #[serde(default)]
        focus: bool,
    },
    /// Terminal lens — page older raw `pty.log` history. The client requests the
    /// range ending just before what it already holds
    /// (`until_offset = its current oldest offset`); the server replies with one
    /// `term.history.chunk` of up to `max_bytes` (default: the session's
    /// configured page) that the client prepends to its scrollback. Repeat as
    /// the user scrolls up until `at_log_start`. A repaint-dominant session
    /// (codex/pi) pages a synthesized plain-text chat transcript instead of
    /// raw repaint bytes.
    #[serde(rename = "term.history")]
    TermHistory {
        session: String,
        until_offset: u64,
        #[serde(default)]
        max_bytes: u64,
    },
    /// Terminal lens — raw input routed straight into the session's PTY
    /// master (merges with local stdin, like `screen -x`).
    #[serde(rename = "term.input")]
    TermInput {
        session: String,
        stream_id: String,
        input_seq: u64,
        bytes_b64: String,
    },
    /// Terminal lens — this client's viewport changed. Updates the stored
    /// viewport and re-applies the active client's size; a background client's
    /// resize never hijacks the PTY (only the active client's does).
    #[serde(rename = "term.resize")]
    TermResize {
        session: String,
        viewport: Viewport,
    },
    /// register a viewport without attaching the terminal stream.
    #[serde(rename = "term.viewport")]
    TermViewport {
        session: String,
        viewport: Viewport,
        #[serde(default)]
        focus: bool,
    },
    /// Terminal lens — this client became the focused/foreground viewer.
    /// Promotes it to the active client so the PTY reflows to its viewport,
    /// without needing a keystroke. Sent on terminal-pane focus / app
    /// foreground.
    #[serde(rename = "term.focus")]
    TermFocus {
        session: String,
    },
    /// Terminal lens — stop mirroring this session. Renegotiates the PTY size
    /// (it may grow back toward another client or the local terminal).
    #[serde(rename = "term.detach")]
    TermDetach {
        session: String,
    },
    Ping,
}

impl ClientOp {
    pub(super) fn allowed_on_terminal_socket(&self) -> bool {
        matches!(
            self,
            Self::TermAttach { .. }
                | Self::TermHistory { .. }
                | Self::TermInput { .. }
                | Self::TermResize { .. }
                | Self::TermViewport { .. }
                | Self::TermFocus { .. }
                | Self::TermDetach { .. }
                | Self::Ping
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WebSocketScope {
    Full,
    Terminal,
}

#[derive(Debug, Deserialize, Clone, Copy, utoipa::ToSchema)]
pub(super) struct Viewport {
    pub(super) cols: u16,
    pub(super) rows: u16,
}

async fn send_control_ack(
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    session_id: &str,
    kind: &str,
    text: &str,
    enter: bool,
) {
    let _ = out_tx
        .send(Arc::new(WsEvent::ControlAck {
            seq: 0,
            session_id: session_id.to_string(),
            kind: kind.to_string(),
            text: text.to_string(),
            enter,
        }))
        .await;
}

async fn resolve_ws_session_ref(
    state: &AppState,
    raw: &str,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> Option<String> {
    match resolve_session_ref(state, raw).await {
        Ok(id) => Some(id),
        Err(err) => {
            let _ = out_tx
                .send(WsEvent::session_notice(
                    raw,
                    "error",
                    format!("could not resolve session ref `{raw}`: {}", err.message),
                ))
                .await;
            None
        }
    }
}

pub(super) async fn ws_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    Ok(ws.on_upgrade(move |socket| ws_connection(state, actor, socket, WebSocketScope::Full)))
}

/// Per-connection counter handing out unique ids for the terminal-lens
/// viewport registry. The id only needs to be unique across live
/// connections; a process-global atomic is plenty.
pub(super) fn next_conn_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

pub(super) fn terminal_snapshot_payload(
    session_id: &str,
    term: &TermState,
    history: bool,
    head: u64,
    grid_blob: Vec<u8>,
    semantic_history_grid: bool,
) -> (u64, u64, Vec<u8>) {
    if history && let Some(cursor) = terminal_semantic_history_cursor(session_id) {
        if semantic_history_grid
            && let Some((start_offset, _end_offset, bytes, _at_log_start)) =
                terminal_semantic_history_page(session_id, cursor, term.history_page_bytes())
        {
            return (start_offset, head, bytes);
        }
        return (cursor, head, grid_blob);
    }
    term.initial_snapshot_payload(history, head, grid_blob)
}

pub(super) fn terminal_history_page(
    session_id: &str,
    term: &TermState,
    until_offset: u64,
    max_bytes: u64,
) -> Option<(u64, u64, Vec<u8>, bool)> {
    let page = if max_bytes == 0 {
        term.history_page_bytes()
    } else {
        max_bytes.min(term.history_page_bytes())
    };
    if terminal_semantic_history_cursor(session_id).is_some() {
        return terminal_semantic_history_page(session_id, until_offset, page);
    }
    term.history_page(until_offset, page)
}

async fn send_static_terminal_snapshot(
    session_id: &str,
    history: bool,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    let session = session_id.to_string();
    let result = tokio::task::spawn_blocking(move || -> Result<Option<WsEvent>, anyhow::Error> {
        let record = session::load_record(&session)?;
        if session::is_record_live(&record) {
            return Ok(None);
        }
        let (tx, _) = broadcast::channel(1);
        let term = TermState::new(tx);
        term.prime_from(&record.pty_log_path);
        let head = term.head_offset();
        let (cols, rows, grid_blob) = term.snapshot();
        let (start_offset, end_offset, blob) =
            terminal_snapshot_payload(&session, &term, history, head, grid_blob, true);
        Ok(Some(WsEvent::TermSnapshot {
            seq: 0,
            session_id: session,
            cols,
            rows,
            screen_b64: base64_encode_redacted(&blob),
            start_offset,
            end_offset,
        }))
    })
    .await;

    match result {
        Ok(Ok(Some(event))) => out_tx.send(Arc::new(event)).await.is_ok(),
        _ => false,
    }
}

async fn send_static_terminal_history(
    session_id: &str,
    until_offset: u64,
    max_bytes: u64,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    let session = session_id.to_string();
    let result = tokio::task::spawn_blocking(move || -> Result<Option<WsEvent>, anyhow::Error> {
        let record = session::load_record(&session)?;
        if session::is_record_live(&record) {
            return Ok(None);
        }
        let (tx, _) = broadcast::channel(1);
        let term = TermState::new(tx);
        term.prime_from(&record.pty_log_path);
        let chunk = terminal_history_page(&session, &term, until_offset, max_bytes);
        let event = match chunk {
            Some((start_offset, end_offset, bytes, at_log_start)) => WsEvent::TermHistoryChunk {
                seq: 0,
                session_id: session,
                bytes_b64: base64_encode_redacted(&bytes),
                start_offset,
                end_offset,
                at_log_start,
            },
            None => WsEvent::TermHistoryChunk {
                seq: 0,
                session_id: session,
                bytes_b64: String::new(),
                start_offset: until_offset,
                end_offset: until_offset,
                at_log_start: true,
            },
        };
        Ok(Some(event))
    })
    .await;

    match result {
        Ok(Ok(Some(event))) => out_tx.send(Arc::new(event)).await.is_ok(),
        _ => false,
    }
}

/// one per session this connection has joined. The fanout task carries
/// activity and transcript events. Terminal frames come directly from the
/// wrapper control stream.
pub(super) struct Subscription {
    pub(super) handle: tokio::task::JoinHandle<()>,
    /// Whether this subscription forwards activity/transcript events. Terminal
    /// attachments use the subscription only as the owner of terminal state;
    /// forwarding unrelated activity can terminate a healthy terminal stream
    /// when a federated principal is re-resolved on the owning machine.
    pub(super) forward_events: Arc<std::sync::atomic::AtomicBool>,
    /// Clone used to close a wrapper-authoritative control stream on detach or
    /// restart, waking its blocking reader immediately.
    pub(super) wrapper_stream: Arc<StdMutex<Option<UnixStream>>>,
    pub(super) wrapper_stream_scope: Arc<AttachScope>,
    /// Forwarder task draining the non-blocking scrollback spool into `bulk_tx`.
    /// Aborted on detach/reattach so a suspended send cannot emit stale history.
    pub(super) wrapper_scrollback_task: Arc<StdMutex<Option<tokio::task::JoinHandle<()>>>>,
    /// Whether this connection has a registered terminal viewport. This can be
    /// true before raw term.* forwarding is enabled (`term.viewport`), so cleanup
    /// can still deregister the size and renegotiate.
    pub(super) term_viewport_registered: Arc<std::sync::atomic::AtomicBool>,
    /// Whether this connection wants raw transcript chunks. Toggled live
    /// so a later subscribe can widen an existing terminal-only stream.
    pub(super) with_transcript: Arc<std::sync::atomic::AtomicBool>,
    /// whether this connection wants only rolling-summary traffic for this session.
    pub(super) summary_only: Arc<std::sync::atomic::AtomicBool>,
    /// The session's terminal-lens state, for snapshot + size negotiation.
    pub(super) term: Arc<TermState>,
}

// --- terminal-lens ops, shared by local `/ws` clients and the federated
// terminal lens (peer-side synthetic clients driven by `FedTermOp`). Every
// caller passes a `conn_id` minted by `next_conn_id()` — the term viewport
// registry is keyed by it process-wide, so synthetic and real clients share
// one id space and can never collide. ---------------------------------------

pub(super) struct TermAttachRequest {
    pub(super) viewport: Viewport,
    pub(super) history: bool,
    pub(super) focus: bool,
}

static NEXT_ATTACH_SCOPE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Unique per-Subscription identity paired with its monotonic attach counter so
/// recreating a Subscription after unsubscribe/reattach can never reuse an old
/// `(scope_id, generation)` readiness token on the same WebSocket mux.
pub(super) struct AttachScope {
    pub(super) id: u64,
    pub(super) generation: std::sync::atomic::AtomicU64,
}

impl AttachScope {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_ATTACH_SCOPE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            generation: std::sync::atomic::AtomicU64::new(0),
        })
    }

    fn next_generation(&self) -> u64 {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    fn current_generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub(super) struct BulkWsEvent {
    pub(super) event: Arc<WsEvent>,
    pub(super) attach: Option<(u64, Arc<AttachScope>)>,
}

impl BulkWsEvent {
    pub(super) fn is_current(&self) -> bool {
        match &self.attach {
            Some((generation, scope)) => scope.current_generation() == *generation,
            None => true,
        }
    }

    pub(super) fn token(&self) -> Option<(u64, u64)> {
        self.attach
            .as_ref()
            .map(|(generation, scope)| (scope.id, *generation))
    }
}

/// live frames and scrollback leave on different queues, so a backfill
/// cannot fill the queue that carries keystrokes.
pub(super) struct TermAttachQueues<'a> {
    pub(super) out: &'a tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    pub(super) bulk: &'a tokio::sync::mpsc::Sender<BulkWsEvent>,
}

fn stop_wrapper_stream(stream: &StdMutex<Option<UnixStream>>, scope: &AttachScope) {
    scope.next_generation();
    if let Some(stream) = stream.lock().expect("wrapper stream lock poisoned").take() {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

pub(super) fn stop_wrapper_terminal_stream(sub: &Subscription) {
    stop_wrapper_stream(&sub.wrapper_stream, &sub.wrapper_stream_scope);
    if let Some(task) = sub
        .wrapper_scrollback_task
        .lock()
        .expect("wrapper scrollback task lock poisoned")
        .take()
    {
        task.abort();
    }
}

// cap in-flight spooled scrollback per attach to 2x the wrapper's 8 MiB
// retention limit so a wedged client cannot grow memory unboundedly while
// keeping the single live reader free of bulk_tx backpressure.
const MAX_SPOOLED_SCROLLBACK_BYTES: usize = 16 * 1024 * 1024;

fn pump_wrapper_terminal_stream(
    mut stream: UnixStream,
    session: String,
    history: bool,
    out_tx: tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    scrollback_tx: Option<tokio::sync::mpsc::UnboundedSender<BulkWsEvent>>,
    generation: u64,
    scope: Arc<AttachScope>,
) {
    let wrap_bulk = |event: WsEvent| BulkWsEvent {
        event: Arc::new(event),
        attach: Some((generation, Arc::clone(&scope))),
    };
    let mut saw_ready = false;
    let mut sent_scrollback_end = false;
    let mut spooled_scrollback_bytes = 0usize;
    let mut scrollback_abandoned = false;
    let result = loop {
        match crate::control::read_term_attach_frame(&mut stream) {
            Ok(Some(frame)) => match frame {
                crate::control::TermAttachFrame::State {
                    cols,
                    rows,
                    scrollback_rows,
                    pty_offset,
                    ansi,
                } => {
                    let event = WsEvent::TermState {
                        seq: 0,
                        session_id: session.clone(),
                        cols,
                        rows,
                        scrollback_rows,
                        pty_offset,
                        screen_b64: base64_encode_redacted(&ansi),
                    };
                    if out_tx.blocking_send(Arc::new(event)).is_err() {
                        break Ok(());
                    }
                }
                crate::control::TermAttachFrame::Ready => {
                    saw_ready = true;
                    let event = WsEvent::TermReady {
                        seq: 0,
                        session_id: session.clone(),
                        attach_token: Some((scope.id, generation)),
                    };
                    if out_tx.blocking_send(Arc::new(event)).is_err() {
                        break Ok(());
                    }
                }
                crate::control::TermAttachFrame::Output(bytes) => {
                    let event = WsEvent::TermOutput {
                        seq: 0,
                        session_id: session.clone(),
                        bytes_b64: base64_encode_redacted(&bytes),
                    };
                    if out_tx.blocking_send(Arc::new(event)).is_err() {
                        break Ok(());
                    }
                }
                crate::control::TermAttachFrame::Resize { cols, rows } => {
                    let event = WsEvent::TermResize {
                        seq: 0,
                        session_id: session.clone(),
                        cols,
                        rows,
                    };
                    if out_tx.blocking_send(Arc::new(event)).is_err() {
                        break Ok(());
                    }
                }
                crate::control::TermAttachFrame::Scrollback {
                    start_row,
                    end_row,
                    ansi,
                } => {
                    if !history || scrollback_abandoned {
                        continue;
                    }
                    let Some(tx) = scrollback_tx.as_ref() else {
                        continue;
                    };
                    let bytes_b64 = base64_encode_redacted(&ansi);
                    spooled_scrollback_bytes =
                        spooled_scrollback_bytes.saturating_add(bytes_b64.len());
                    if spooled_scrollback_bytes > MAX_SPOOLED_SCROLLBACK_BYTES {
                        scrollback_abandoned = true;
                        sent_scrollback_end = true;
                        let _ = tx.send(wrap_bulk(WsEvent::TermScrollbackEnd {
                            seq: 0,
                            session_id: session.clone(),
                        }));
                        continue;
                    }
                    let event = wrap_bulk(WsEvent::TermScrollback {
                        seq: 0,
                        session_id: session.clone(),
                        start_row,
                        end_row,
                        bytes_b64,
                    });
                    if tx.send(event).is_err() {
                        scrollback_abandoned = true;
                    }
                }
                crate::control::TermAttachFrame::ScrollbackEnd => {
                    if !history || sent_scrollback_end {
                        continue;
                    }
                    sent_scrollback_end = true;
                    if let Some(tx) = scrollback_tx.as_ref() {
                        let _ = tx.send(wrap_bulk(WsEvent::TermScrollbackEnd {
                            seq: 0,
                            session_id: session.clone(),
                        }));
                    }
                }
                crate::control::TermAttachFrame::Error(message) => {
                    break Err(format!("wrapper rejected terminal attach: {message}"));
                }
            },
            Ok(None) => break Err("wrapper terminal stream closed".to_string()),
            Err(error) => break Err(format!("wrapper terminal stream failed: {error}")),
        }
    };
    if history
        && saw_ready
        && !sent_scrollback_end
        && let Some(tx) = scrollback_tx.as_ref()
    {
        let _ = tx.send(wrap_bulk(WsEvent::TermScrollbackEnd {
            seq: 0,
            session_id: session.clone(),
        }));
    }
    if let Err(message) = result
        && scope.current_generation() == generation
    {
        let _ = out_tx.blocking_send(Arc::new(WsEvent::TermStreamEnd {
            seq: 0,
            session_id: session,
            message,
        }));
    }
}

async fn start_wrapper_terminal_stream(
    session: &str,
    sub: &Subscription,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    bulk_tx: &tokio::sync::mpsc::Sender<BulkWsEvent>,
    history: bool,
) -> Result<(), anyhow::Error> {
    stop_wrapper_terminal_stream(sub);
    let socket = sub
        .term
        .wrapper_socket_path
        .lock()
        .expect("wrapper_socket_path lock poisoned")
        .clone()
        .context("terminal wrapper socket is unavailable")?;
    // raw: bind screen, retained scrollback, and live cutoff to one atomic
    // attach snapshot so concurrent output cannot duplicate rows, and decouple
    // bulk_tx forwarding via a non-blocking spool so a full bulk lane never
    // stalls live Output frames behind history chunks.
    let stream = tokio::task::spawn_blocking(move || {
        crate::control::open_term_attach(&socket, history, crate::control::TermLiveMode::Raw)
    })
    .await
    .context("terminal attach task failed")??;
    let shutdown = stream
        .try_clone()
        .context("failed to clone terminal attach socket")?;
    *sub.wrapper_stream
        .lock()
        .expect("wrapper stream lock poisoned") = Some(shutdown);
    let generation = sub.wrapper_stream_scope.next_generation();
    let scope = Arc::clone(&sub.wrapper_stream_scope);
    let session = session.to_string();
    let out_tx = out_tx.clone();
    let scrollback_tx = if history {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<BulkWsEvent>();
        let bulk_forward = bulk_tx.clone();
        let handle = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if !ev.is_current() {
                    break;
                }
                if bulk_forward.send(ev).await.is_err() {
                    break;
                }
            }
        });
        *sub.wrapper_scrollback_task
            .lock()
            .expect("wrapper scrollback task lock poisoned") = Some(handle);
        Some(tx)
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        pump_wrapper_terminal_stream(
            stream,
            session,
            history,
            out_tx,
            scrollback_tx,
            generation,
            scope,
        );
    });
    Ok(())
}

pub(super) async fn term_attach_client(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    conn_id: u64,
    request: TermAttachRequest,
    queues: TermAttachQueues<'_>,
    subs: &mut HashMap<String, Subscription>,
) {
    let TermAttachRequest {
        viewport,
        history,
        focus,
    } = request;
    let TermAttachQueues {
        out: out_tx,
        bulk: bulk_tx,
    } = queues;
    if ensure_local_fanout(state, session).await != LocalFanout::Running
        && send_static_terminal_snapshot(session, history, out_tx).await
    {
        return;
    }
    let Some(()) = ensure_subscription(
        state, actor, session, false, false, false, None, conn_id, out_tx, subs,
    )
    .await
    else {
        return;
    };
    let sub = subs.get(session).expect("just ensured");
    stop_wrapper_terminal_stream(sub);
    sub.term_viewport_registered
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let term = Arc::clone(&sub.term);
    // Register this client's viewport, then renegotiate.
    term.viewports
        .lock()
        .expect("viewports lock poisoned")
        .insert(conn_id, (viewport.cols, viewport.rows));
    term.set_client_attached(conn_id, true);
    if focus {
        let _ = term.note_active(conn_id);
    }
    // A local `tm attach` sizes the PTY behind our back, so the cache cannot
    // be trusted for a fresh viewer: re-apply unconditionally. Redundant
    // same-size resizes are free at the wrapper (no SIGWINCH).
    term.invalidate_pty_size();
    renegotiate_term(&term, session).await;
    term.set_renderer_client(conn_id, false);
    if !term
        .wrapper_authoritative
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        let _ = out_tx
            .send(Arc::new(WsEvent::TermStreamEnd {
                seq: 0,
                session_id: session.to_string(),
                message: "terminal wrapper does not support the authoritative stream".to_string(),
            }))
            .await;
        return;
    }
    if let Err(error) = start_wrapper_terminal_stream(session, sub, out_tx, bulk_tx, history).await
    {
        let _ = out_tx
            .send(Arc::new(WsEvent::TermStreamEnd {
                seq: 0,
                session_id: session.to_string(),
                message: format!("failed to attach to wrapper terminal: {error:#}"),
            }))
            .await;
    }
}

pub(super) async fn term_history_client(
    session: &str,
    until_offset: u64,
    max_bytes: u64,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &HashMap<String, Subscription>,
) {
    let Some(sub) = subs.get(session) else {
        if send_static_terminal_history(session, until_offset, max_bytes, out_tx).await {
            return;
        }
        let _ = out_tx
            .send(WsEvent::session_notice(
                session,
                "error",
                format!("term.history before term.attach for `{session}`"),
            ))
            .await;
        return;
    };
    let term = Arc::clone(&sub.term);
    if let Some((start_offset, end_offset, bytes, at_log_start)) =
        terminal_history_page(session, &term, until_offset, max_bytes)
    {
        let _ = out_tx
            .send(Arc::new(WsEvent::TermHistoryChunk {
                seq: 0,
                session_id: session.to_string(),
                bytes_b64: base64_encode_redacted(&bytes),
                start_offset,
                end_offset,
                at_log_start,
            }))
            .await;
    } else {
        // nothing older (until_offset at/below log start, or read
        // failed) — empty range, tell the client to stop paging.
        let _ = out_tx
            .send(Arc::new(WsEvent::TermHistoryChunk {
                seq: 0,
                session_id: session.to_string(),
                bytes_b64: String::new(),
                start_offset: until_offset,
                end_offset: until_offset,
                at_log_start: true,
            }))
            .await;
    }
}

pub(super) async fn term_resize_client(
    session: &str,
    conn_id: u64,
    viewport: Viewport,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &HashMap<String, Subscription>,
) {
    let registered = subs.get(session).filter(|sub| {
        sub.term_viewport_registered
            .load(std::sync::atomic::Ordering::SeqCst)
    });
    let Some(sub) = registered else {
        let _ = out_tx
            .send(WsEvent::session_notice(
                session,
                "error",
                format!("term.resize before term.attach/viewport for `{session}`"),
            ))
            .await;
        return;
    };
    let term = Arc::clone(&sub.term);
    term.viewports
        .lock()
        .expect("viewports lock poisoned")
        .insert(conn_id, (viewport.cols, viewport.rows));
    renegotiate_term(&term, session).await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn term_viewport_client(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    conn_id: u64,
    viewport: Viewport,
    focus: bool,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &mut HashMap<String, Subscription>,
) {
    ensure_local_fanout(state, session).await;
    let Some(()) = ensure_subscription(
        state, actor, session, false, false, false, None, conn_id, out_tx, subs,
    )
    .await
    else {
        return;
    };
    let sub = subs.get(session).expect("just ensured");
    stop_wrapper_terminal_stream(sub);
    // the registered size stays live, and `term.attach` can start the wrapper
    // stream on this same connection without a detach/reconnect resize.
    sub.term_viewport_registered
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let term = Arc::clone(&sub.term);
    term.set_renderer_client(conn_id, false);
    term.viewports
        .lock()
        .expect("viewports lock poisoned")
        .insert(conn_id, (viewport.cols, viewport.rows));
    term.set_client_attached(conn_id, false);
    if focus {
        let _ = term.note_active(conn_id);
    }
    // Fresh registration: the cache cannot be trusted (see term_attach_client).
    term.invalidate_pty_size();
    renegotiate_term(&term, session).await;
}

pub(super) async fn term_focus_client(
    session: &str,
    conn_id: u64,
    subs: &HashMap<String, Subscription>,
) {
    // this client came to the foreground — promote it to the
    // active viewer so the PTY reflows to its viewport without
    // waiting for a keystroke.
    if let Some(sub) = subs.get(session)
        && sub
            .term_viewport_registered
            .load(std::sync::atomic::Ordering::SeqCst)
    {
        let term = Arc::clone(&sub.term);
        if term.note_active(conn_id) {
            // A newly active client drives the size; re-apply even if the
            // cache claims it already matches (see term_attach_client).
            term.invalidate_pty_size();
            renegotiate_term(&term, session).await;
        }
    }
}

async fn term_detach_client(
    session: &str,
    conn_id: u64,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &HashMap<String, Subscription>,
) {
    if let Some(sub) = subs.get(session) {
        stop_wrapper_terminal_stream(sub);
        sub.term_viewport_registered
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let term = Arc::clone(&sub.term);
        detach_term(&term, conn_id, session, out_tx).await;
    }
}

pub(super) struct TermInputRequest {
    pub(super) stream_id: String,
    pub(super) input_seq: u64,
    pub(super) bytes_b64: String,
}

pub(super) async fn term_input_client(
    state: &AppState,
    session: &str,
    conn_id: u64,
    request: TermInputRequest,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &HashMap<String, Subscription>,
) {
    let TermInputRequest {
        stream_id,
        input_seq,
        bytes_b64,
    } = request;
    let send_ack = |out_tx: tokio::sync::mpsc::Sender<Arc<WsEvent>>| {
        let session = session.to_string();
        let stream_id = stream_id.clone();
        async move {
            let _ = out_tx
                .send(Arc::new(WsEvent::TermInputAck {
                    seq: 0,
                    session_id: session,
                    stream_id,
                    input_seq,
                }))
                .await;
        }
    };
    let lane = match terminal_input_stream(state, session, &stream_id) {
        Ok(lane) => lane,
        Err(error) => {
            let _ = out_tx
                .send(WsEvent::session_notice(session, "error", error))
                .await;
            return;
        }
    };
    let mut input_stream = lane.lock().await;
    if input_seq <= input_stream.last_seq {
        input_stream.touched_at_ms = events::now_ms();
        send_ack(out_tx.clone()).await;
        return;
    }
    if input_seq != input_stream.last_seq.saturating_add(1) {
        let _ = out_tx
            .send(Arc::new(WsEvent::TermInputReset {
                seq: 0,
                session_id: session.to_string(),
                stream_id,
                next_input_seq: 1,
            }))
            .await;
        return;
    }
    let Some(decoded_input) = base64_decode(&bytes_b64).ok() else {
        let _ = out_tx
            .send(WsEvent::session_notice(
                session,
                "error",
                "term.input contains invalid base64",
            ))
            .await;
        return;
    };
    let term = subs
        .get(session)
        .filter(|sub| {
            sub.term_viewport_registered
                .load(std::sync::atomic::Ordering::SeqCst)
        })
        .map(|sub| Arc::clone(&sub.term));
    let _input_guard = match term.as_ref() {
        Some(term) => Some(term.input_order.lock().await),
        None => None,
    };
    // a keystroke is an interaction: promote this client to the
    // active viewer so the PTY tracks whoever is actually typing.
    // change-gated, so typing into the already-active client is a
    // no-op (no renegotiation on the hot path).
    if let Some(term) = term.as_ref()
        && term.note_active(conn_id)
    {
        renegotiate_term(term, session).await;
    }
    let session_clone = session.to_string();
    let result = tokio::task::spawn_blocking(move || {
        let socket = session::live_socket_path(&session_clone)?;
        crate::control::term_input(&socket, bytes_b64)
    })
    .await;
    if let Err(err) = result.unwrap_or_else(|e| Err(anyhow::anyhow!(e))) {
        drop(_input_guard);
        let _ = out_tx
            .send(WsEvent::session_notice(
                session,
                "error",
                format!("term.input to {session} failed: {err:#}"),
            ))
            .await;
        return;
    }
    if let Some(term) = term.as_ref() {
        // Commit human-input state only after the PTY write succeeds, while the
        // same ordering lane still excludes safe-send.
        term.human_input.observe(&decoded_input);
    }
    drop(_input_guard);
    input_stream.last_seq = input_seq;
    input_stream.touched_at_ms = events::now_ms();
    send_ack(out_tx.clone()).await;
}

fn terminal_input_stream(
    state: &AppState,
    session: &str,
    stream_id: &str,
) -> Result<Arc<tokio::sync::Mutex<TerminalInputStreamState>>, String> {
    if stream_id.is_empty()
        || stream_id.len() > 128
        || !stream_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        return Err("term.input stream id is invalid".to_string());
    }
    let key = format!("{session}\u{1f}{stream_id}");
    let now = events::now_ms();
    let mut streams = state
        .terminal_input_streams
        .lock()
        .expect("terminal input streams lock poisoned");
    if let Some(stream) = streams.get(&key) {
        return Ok(Arc::clone(stream));
    }
    if streams.len() >= TERMINAL_INPUT_STREAM_LIMIT {
        streams.retain(|_, stream| {
            Arc::strong_count(stream) > 1
                || stream.try_lock().map_or(true, |state| {
                    now.saturating_sub(state.touched_at_ms) < TERMINAL_INPUT_STREAM_TTL_MS
                })
        });
    }
    if streams.len() >= TERMINAL_INPUT_STREAM_LIMIT {
        return Err("too many active terminal input streams".to_string());
    }
    let stream = Arc::new(tokio::sync::Mutex::new(TerminalInputStreamState {
        last_seq: 0,
        touched_at_ms: now,
    }));
    streams.insert(key, Arc::clone(&stream));
    Ok(stream)
}

/// Owner and authorization captured at attach. Later keystrokes reuse it
/// instead of resolving the session and scanning the peer map again.
struct RemoteTermBinding {
    client_id: String,
    machine_id: String,
    resource: crate::authorization::Resource,
}

fn term_op_interactive(op: &federation::FedTermOp) -> bool {
    matches!(
        op,
        federation::FedTermOp::Input { .. }
            | federation::FedTermOp::Resize { .. }
            | federation::FedTermOp::Focus
            | federation::FedTermOp::Viewport { .. }
    )
}

fn term_op_checks(op: &federation::FedTermOp) -> (bool, bool) {
    match op {
        federation::FedTermOp::History { .. } => (true, false),
        federation::FedTermOp::Attach { .. } | federation::FedTermOp::Viewport { .. } => {
            (true, true)
        }
        _ => (false, true),
    }
}

enum BoundTermDelivery {
    /// Handled, including an authorization denial. The caller must not resolve.
    Done,
    /// The cached peer is gone. The caller resolves and sends once.
    FallThrough,
}

async fn enforce_bound_term(
    actor: &crate::authorization::Actor,
    op: &federation::FedTermOp,
    resource: &crate::authorization::Resource,
    session: &str,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    let now_ms = crate::session::now_ms();
    let (need_read, need_control) = term_op_checks(op);
    let mut decision = None;
    if need_read {
        decision = crate::authorization::enforce(
            actor,
            crate::authorization::Action::SessionContentRead,
            resource,
            now_ms,
        )
        .err();
    }
    if decision.is_none() && need_control {
        decision = crate::authorization::enforce(
            actor,
            crate::authorization::Action::SessionControl,
            resource,
            now_ms,
        )
        .err();
    }
    if let Some(decision) = decision {
        let _ = out_tx
            .send(WsEvent::session_notice(
                session,
                "error",
                format!("authorization denied: {}", decision.reason),
            ))
            .await;
        return false;
    }
    true
}

async fn send_term_ctl(
    peer: &federation::PeerFanout,
    frame: FedServerMsg,
    interactive: bool,
) -> bool {
    if !interactive {
        return peer.outbound.send(frame).await.is_ok();
    }
    // Keystrokes use the control lane. A full control queue falls back to
    // bulk, and only a saturated peer blocks, so one snapshot flush cannot
    // stall typing and one stuck writer cannot drop the character.
    match peer.control.try_send(frame) {
        Ok(()) => true,
        Err(tokio::sync::mpsc::error::TrySendError::Full(frame)) => {
            match peer.outbound.try_send(frame) {
                Ok(()) => true,
                Err(tokio::sync::mpsc::error::TrySendError::Full(frame)) => {
                    peer.control.send(frame).await.is_ok()
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
            }
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
    }
}

/// Deliver one op on the binding captured at attach. A miss or a dead peer
/// falls through; a denial does not.
async fn deliver_bound_term_op(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    remote_terms: &mut HashMap<String, RemoteTermBinding>,
    op: federation::FedTermOp,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> BoundTermDelivery {
    let Some(binding) = remote_terms.get(session).map(|binding| RemoteTermBinding {
        client_id: binding.client_id.clone(),
        machine_id: binding.machine_id.clone(),
        resource: binding.resource.clone(),
    }) else {
        return BoundTermDelivery::FallThrough;
    };
    if !enforce_bound_term(actor, &op, &binding.resource, session, out_tx).await {
        return BoundTermDelivery::Done;
    }
    let peer = {
        let peers = state.peers.read().await;
        peers.get(&binding.machine_id).cloned()
    };
    let Some(peer) = peer else {
        remote_terms.remove(session);
        return BoundTermDelivery::FallThrough;
    };
    if !peer.is_online() {
        remote_terms.remove(session);
        return BoundTermDelivery::FallThrough;
    }
    let frame = FedServerMsg::AuthorizedTermCtl {
        actor: actor.clone(),
        client_id: binding.client_id,
        session_id: session.to_string(),
        term_op: op.clone(),
    };
    if send_term_ctl(&peer, frame, term_op_interactive(&op)).await {
        BoundTermDelivery::Done
    } else {
        remote_terms.remove(session);
        BoundTermDelivery::FallThrough
    }
}

/// Forward one terminal op for a remote session to its owning peer over
/// federation. Allocates this connection's per-session client id on first
/// use and registers `out_tx` in `state.remote_term_clients` so `TermStream`
/// frames route straight back to this ws client. Notifies the client and
/// returns false when the peer is unreachable.
async fn route_remote_term_op(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    conn_id: u64,
    remote_terms: &mut HashMap<String, RemoteTermBinding>,
    op: federation::FedTermOp,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    let peer = match peer_for_session(state, session).await {
        Ok(peer) => peer,
        Err(err) => {
            let _ = out_tx
                .send(WsEvent::session_notice(
                    session,
                    "error",
                    format!("remote terminal for {session} unavailable: {err}"),
                ))
                .await;
            return false;
        }
    };
    let client_id = remote_terms
        .get(session)
        .map(|binding| binding.client_id.clone())
        .unwrap_or_else(|| format!("tc-{conn_id}-{session}"));
    let resource = session_authorization_resource(state, session).await;
    remote_terms.insert(
        session.to_string(),
        RemoteTermBinding {
            client_id: client_id.clone(),
            machine_id: peer.machine_id.clone(),
            resource,
        },
    );
    state
        .remote_term_clients
        .write()
        .await
        .entry(client_id.clone())
        .or_insert_with(|| out_tx.clone());
    // A (re)attached client is live: forget any detach nudge sent while it
    // was gone, so a later drown re-nudges immediately instead of inheriting
    // the dead client's suppression window.
    state
        .term_detach_sent
        .lock()
        .expect("term detach map poisoned")
        .remove(&client_id);
    let interactive = term_op_interactive(&op);
    let sent = send_term_ctl(
        &peer,
        FedServerMsg::AuthorizedTermCtl {
            actor: actor.clone(),
            client_id,
            session_id: session.to_string(),
            term_op: op,
        },
        interactive,
    )
    .await;
    if !sent {
        let _ = out_tx
            .send(WsEvent::session_notice(
                session,
                "error",
                format!("remote terminal for {session}: peer connection closed"),
            ))
            .await;
        return false;
    }
    true
}

/// Best-effort federated terminal detach: unregister the client sender and
/// tell the owning peer to drop its synthetic client (viewport + stream).
async fn detach_remote_term(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    binding: RemoteTermBinding,
) {
    state
        .remote_term_clients
        .write()
        .await
        .remove(&binding.client_id);
    let peer = {
        let peers = state.peers.read().await;
        peers.get(&binding.machine_id).cloned()
    };
    let Some(peer) = peer else {
        return;
    };
    let _ = peer
        .outbound
        .send(FedServerMsg::AuthorizedTermCtl {
            actor: actor.clone(),
            client_id: binding.client_id,
            session_id: session.to_string(),
            term_op: federation::FedTermOp::Detach,
        })
        .await;
}

/// What happened when we pushed one event at a client's outbound queue.
pub(super) enum ClientPush {
    Sent,
    /// The queue was full: this event is gone, the client is still here.
    Dropped,
    Closed,
}

/// Push one event to a client's outbound queue: when the queue is full, drop the
/// *event* and tell the client to refetch — never drop the client.
///
/// This is the policy the broadcast `Lagged` branch has always applied to the
/// same underlying condition (a client that has fallen behind). Killing the
/// connection instead turned one slow moment — a phone on bad wifi, a laptop
/// waking up — into a disconnect, and the client would reconnect only to fall
/// behind again. Same condition, two opposite answers; this is the surviving one.
///
/// A genuinely dead socket is still reclaimed: the writer task errors on send and
/// closes the channel, which surfaces here as `Closed`.
pub(super) fn push_to_client(
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    event: Arc<WsEvent>,
    pending_drops: &mut u64,
    notice: impl Fn(u64) -> Arc<WsEvent>,
) -> ClientPush {
    match out_tx.try_send(event) {
        Ok(()) => {
            // There is room again — account for the gap once, then reset. The
            // count survives a failed notice so it is reported, not lost.
            if *pending_drops > 0 && out_tx.try_send(notice(*pending_drops)).is_ok() {
                *pending_drops = 0;
            }
            ClientPush::Sent
        }
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            *pending_drops += 1;
            ClientPush::Dropped
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => ClientPush::Closed,
    }
}

/// one second is shorter than any human-visible permission change and long
/// enough that a broadcast burst loads the record once for every socket.
async fn session_event_resource(state: &AppState, id: &str) -> crate::authorization::Resource {
    const TTL: Duration = Duration::from_secs(1);
    if let Ok(cache) = state.event_resources.lock()
        && let Some((at, resource)) = cache.get(id)
        && at.elapsed() < TTL
    {
        return resource.clone();
    }
    let resource = session_authorization_resource(state, id).await;
    if let Ok(mut cache) = state.event_resources.lock() {
        cache.retain(|_, (at, _)| at.elapsed() < TTL);
        cache.insert(id.to_string(), (Instant::now(), resource.clone()));
    }
    resource
}

pub(super) async fn project_global_event_for_actor(
    state: &AppState,
    actor: &crate::authorization::Actor,
    event: Arc<WsEvent>,
) -> Option<Arc<WsEvent>> {
    let now_ms = crate::session::now_ms();
    match &*event {
        WsEvent::SessionState {
            seq,
            session_id,
            origin_machine_id,
            ts_ms,
            state: session_state,
            awaiting_answer,
            pending_question,
            controls,
        } => {
            let resource = match session_event_resource(state, session_id).await {
                crate::authorization::Resource::Session {
                    machine_id: None,
                    project_id,
                    parent_id,
                    team_run_id,
                    human_launched,
                    ..
                } => crate::authorization::Resource::session_context(
                    session_id,
                    origin_machine_id.clone(),
                    project_id,
                    parent_id,
                    team_run_id,
                    human_launched,
                ),
                resource => resource,
            };
            let content = crate::authorization::authorize(
                actor,
                crate::authorization::Action::SessionContentRead,
                &resource,
                now_ms,
            )
            .allowed;
            let send = crate::authorization::authorize(
                actor,
                crate::authorization::Action::SessionSend,
                &resource,
                now_ms,
            )
            .allowed;
            let control = crate::authorization::authorize(
                actor,
                crate::authorization::Action::SessionControl,
                &resource,
                now_ms,
            )
            .allowed;
            let stop = crate::authorization::authorize(
                actor,
                crate::authorization::Action::SessionStop,
                &resource,
                now_ms,
            )
            .allowed;
            Some(Arc::new(WsEvent::SessionState {
                seq: *seq,
                session_id: session_id.clone(),
                origin_machine_id: origin_machine_id.clone(),
                ts_ms: *ts_ms,
                state: *session_state,
                awaiting_answer: content && *awaiting_answer,
                pending_question: content.then(|| pending_question.clone()).flatten(),
                controls: SessionControls {
                    send: controls.send && send,
                    command: controls.command && control,
                    answer: controls.answer && control,
                    answer_options: controls.answer_options && control,
                    terminal: controls.terminal && content,
                    stop: controls.stop && stop,
                },
            }))
        }
        // A send outcome is scoped to the session it was addressed to, for the
        // same reason the rejected-send frame below is: the wildcard arm would
        // gate a client's own send result on permission to read EVERY session,
        // so the client that wrote the message would be the one told nothing
        // about it.
        WsEvent::SummaryChunk { session_id, .. }
        | WsEvent::SessionIdentity { session_id, .. }
        | WsEvent::SendDelivery { session_id, .. } => {
            let resource = session_authorization_resource(state, session_id).await;
            crate::authorization::authorize(
                actor,
                crate::authorization::Action::SessionContentRead,
                &resource,
                now_ms,
            )
            .allowed
            .then_some(event)
        }
        // Scope a failure to the session it belongs to. Falling through to the
        // wildcard arm below would gate a client's own rejected send on
        // permission to read EVERY session, so the client that wrote the
        // message would be the one told nothing about it — the silent loss this
        // frame exists to end, reintroduced one layer up.
        WsEvent::MutationFailed {
            session_id: Some(session_id),
            ..
        } => {
            let resource = session_authorization_resource(state, session_id).await;
            crate::authorization::authorize(
                actor,
                crate::authorization::Action::SessionContentRead,
                &resource,
                now_ms,
            )
            .allowed
            .then_some(event)
        }
        _ => crate::authorization::authorize(
            actor,
            crate::authorization::Action::SessionContentRead,
            &crate::authorization::Resource::Network,
            now_ms,
        )
        .allowed
        .then_some(event),
    }
}

async fn ws_actor_allows(
    state: &AppState,
    actor: &crate::authorization::Actor,
    action: crate::authorization::Action,
    session_id: &str,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    ws_actor_allows_at(
        state,
        actor,
        action,
        session_id,
        crate::session::now_ms(),
        out_tx,
    )
    .await
}

async fn ws_actor_allows_at(
    state: &AppState,
    actor: &crate::authorization::Actor,
    action: crate::authorization::Action,
    session_id: &str,
    now_ms: u64,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    let resource = session_authorization_resource(state, session_id).await;
    match crate::authorization::enforce(actor, action, &resource, now_ms) {
        Ok(()) => true,
        Err(decision) => {
            let _ = out_tx
                .send(WsEvent::session_notice(
                    session_id,
                    "error",
                    format!("authorization denied: {}", decision.reason),
                ))
                .await;
            false
        }
    }
}

async fn authorize_terminal_attachment(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session_id: &str,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    // both grants are evaluated at one instant so an actor cannot expire
    // between the read and control checks.
    let now_ms = crate::session::now_ms();
    if !ws_actor_allows_at(
        state,
        actor,
        crate::authorization::Action::SessionContentRead,
        session_id,
        now_ms,
        out_tx,
    )
    .await
        || !ws_actor_allows_at(
            state,
            actor,
            crate::authorization::Action::SessionControl,
            session_id,
            now_ms,
            out_tx,
        )
        .await
    {
        return false;
    }
    true
}

/// Live frames and scrollback share one socket. Scrollback is bulk: it must
/// not leave before that session's `term.ready` has been written, and it must
/// not sit in front of every following echo. One live frame, then one ready
/// bulk frame, when both are waiting. Idle live lets bulk drain.
pub(super) struct TerminalLaneMux {
    live_rx: tokio::sync::mpsc::Receiver<Arc<WsEvent>>,
    pub(super) bulk_rx: tokio::sync::mpsc::Receiver<BulkWsEvent>,
    owe_bulk: bool,
    pub(super) ready: HashMap<String, Option<(u64, u64)>>,
    pub(super) held: VecDeque<BulkWsEvent>,
    live_open: bool,
    bulk_open: bool,
}

impl TerminalLaneMux {
    pub(super) fn new(
        live_rx: tokio::sync::mpsc::Receiver<Arc<WsEvent>>,
        bulk_rx: tokio::sync::mpsc::Receiver<BulkWsEvent>,
    ) -> Self {
        Self {
            live_rx,
            bulk_rx,
            owe_bulk: false,
            ready: HashMap::new(),
            held: VecDeque::new(),
            live_open: true,
            bulk_open: true,
        }
    }

    fn take_ready_held(&mut self) -> Option<BulkWsEvent> {
        self.held.retain(BulkWsEvent::is_current);
        let pos = self
            .held
            .iter()
            .position(|ev| scrollback_frame_ready(ev, &self.ready))?;
        self.held.remove(pos)
    }

    fn emit_live(&mut self, ev: Arc<WsEvent>) -> Arc<WsEvent> {
        match ev.as_ref() {
            WsEvent::TermState { session_id, .. } => {
                // a new attach resets readiness until its own TermReady leaves.
                self.ready.remove(session_id);
            }
            WsEvent::TermReady {
                session_id,
                attach_token,
                ..
            } => {
                self.ready.insert(session_id.clone(), *attach_token);
            }
            _ => {}
        }
        self.owe_bulk = true;
        ev
    }

    pub(super) async fn next_event(&mut self) -> Option<Arc<WsEvent>> {
        loop {
            if let Some(ev) = self.take_ready_held() {
                if self.owe_bulk || !self.live_open {
                    self.owe_bulk = false;
                    return Some(ev.event);
                }
                match self.live_rx.try_recv() {
                    Ok(live) => {
                        self.held.push_front(ev);
                        return Some(self.emit_live(live));
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                        self.owe_bulk = false;
                        return Some(ev.event);
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        self.live_open = false;
                        self.owe_bulk = false;
                        return Some(ev.event);
                    }
                }
            }
            if !self.live_open && !self.bulk_open {
                return None;
            }
            let prefer_bulk = self.owe_bulk && self.bulk_open;
            let item = if self.live_open && self.bulk_open {
                if prefer_bulk {
                    tokio::select! {
                        biased;
                        bulk = self.bulk_rx.recv() => LanePoll::Bulk(bulk),
                        live = self.live_rx.recv() => LanePoll::Live(live),
                    }
                } else {
                    tokio::select! {
                        biased;
                        live = self.live_rx.recv() => LanePoll::Live(live),
                        bulk = self.bulk_rx.recv() => LanePoll::Bulk(bulk),
                    }
                }
            } else if self.live_open {
                LanePoll::Live(self.live_rx.recv().await)
            } else {
                LanePoll::Bulk(self.bulk_rx.recv().await)
            };
            match item {
                LanePoll::Live(None) => self.live_open = false,
                LanePoll::Bulk(None) => self.bulk_open = false,
                LanePoll::Live(Some(ev)) => return Some(self.emit_live(ev)),
                LanePoll::Bulk(Some(ev)) => {
                    if !ev.is_current() {
                        continue;
                    }
                    if scrollback_frame_ready(&ev, &self.ready) {
                        self.owe_bulk = false;
                        return Some(ev.event);
                    }
                    self.held.push_back(ev);
                }
            }
        }
    }
}

enum LanePoll {
    Live(Option<Arc<WsEvent>>),
    Bulk(Option<BulkWsEvent>),
}

/// Scrollback stays off the wire until its own `(scope_id, generation)` ready
/// frame has been written. Anything else on the bulk lane is already ordered
/// behind that boundary.
fn scrollback_frame_ready(item: &BulkWsEvent, ready: &HashMap<String, Option<(u64, u64)>>) -> bool {
    match item.event.as_ref() {
        WsEvent::TermScrollback { session_id, .. }
        | WsEvent::TermScrollbackEnd { session_id, .. } => match ready.get(session_id) {
            Some(ready_token) => match item.token() {
                Some(bulk_token) => *ready_token == Some(bulk_token),
                None => true,
            },
            None => false,
        },
        _ => true,
    }
}

#[cfg(test)]
mod terminal_lane_mux_tests {
    use super::*;

    fn state(session_id: &str) -> Arc<WsEvent> {
        Arc::new(WsEvent::TermState {
            seq: 0,
            session_id: session_id.to_string(),
            cols: 80,
            rows: 24,
            scrollback_rows: 1,
            pty_offset: 0,
            screen_b64: String::new(),
        })
    }

    fn ready_token(session_id: &str, attach_token: Option<(u64, u64)>) -> Arc<WsEvent> {
        Arc::new(WsEvent::TermReady {
            seq: 0,
            session_id: session_id.to_string(),
            attach_token,
        })
    }

    fn scroll(session_id: &str) -> BulkWsEvent {
        BulkWsEvent {
            event: Arc::new(WsEvent::TermScrollback {
                seq: 0,
                session_id: session_id.to_string(),
                start_row: 0,
                end_row: 1,
                bytes_b64: String::new(),
            }),
            attach: None,
        }
    }

    fn kind(ev: &WsEvent) -> &'static str {
        match ev {
            WsEvent::TermState { .. } => "state",
            WsEvent::TermReady { .. } => "ready",
            WsEvent::TermOutput { .. } => "output",
            WsEvent::TermScrollback { .. } => "scroll",
            WsEvent::TermScrollbackEnd { .. } => "end",
            _ => "other",
        }
    }

    #[tokio::test]
    async fn terminal_attachment_orders_history_and_live_frames_across_reconnect() {
        {
            use std::io::Read as _;

            struct CleanupGuard {
                socket: UnixStream,
                forwarder: tokio::task::JoinHandle<()>,
            }
            impl Drop for CleanupGuard {
                fn drop(&mut self) {
                    let _ = self.socket.shutdown(Shutdown::Both);
                    self.forwarder.abort();
                }
            }

            let terminal = Arc::new(
                crate::pty::WrapperTerminal::new(4, 24, 1024 * 1024).expect("wrapper terminal"),
            );
            for line in 0..800 {
                terminal.feed(
                    format!("hist-{line:04}\r\n").as_bytes(),
                    Some((line + 1) * 10),
                );
            }
            let (mut client, server) = UnixStream::pair().expect("socket pair");
            crate::pty::WrapperTerminal::start_attach(
                &terminal,
                server,
                true,
                crate::control::TermLiveMode::Raw,
            );
            let mut prelude = vec![0u8; crate::control::TERM_ATTACH_MAGIC.len()];
            client.read_exact(&mut prelude).expect("read prelude");
            assert_eq!(prelude, crate::control::TERM_ATTACH_MAGIC);

            let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(32);
            let (bulk_tx, _bulk_rx_undrained) = tokio::sync::mpsc::channel(8);
            // completely saturate the 8-slot bulk lane and never drain it.
            for _ in 0..8 {
                bulk_tx.try_send(scroll("s1")).expect("fill bulk");
            }
            let (scroll_tx, mut scroll_rx) = tokio::sync::mpsc::unbounded_channel::<BulkWsEvent>();
            let (blocked_tx, blocked_rx) = tokio::sync::oneshot::channel();
            let bulk_forward = bulk_tx.clone();
            let forwarder = tokio::spawn(async move {
                let mut blocked_tx = Some(blocked_tx);
                while let Some(ev) = scroll_rx.recv().await {
                    if !ev.is_current() {
                        break;
                    }
                    if let Some(tx) = blocked_tx.take() {
                        let _ = tx.send(());
                    }
                    if bulk_forward.send(ev).await.is_err() {
                        break;
                    }
                }
            });
            let shutdown = client.try_clone().expect("clone client");
            let guard = CleanupGuard {
                socket: shutdown,
                forwarder,
            };
            let scope = AttachScope::new();
            let gen1 = scope.next_generation();
            let reader = tokio::task::spawn_blocking({
                let scope = Arc::clone(&scope);
                move || {
                    pump_wrapper_terminal_stream(
                        client,
                        "s1".to_string(),
                        true,
                        out_tx,
                        Some(scroll_tx),
                        gen1,
                        scope,
                    );
                }
            });

            // wait for State + Ready AND confirm the forwarder is blocked trying to
            // push the first scrollback frame into the saturated 8/8 bulk lane.
            let mut saw_ready = false;
            while !saw_ready {
                let ev = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
                    .await
                    .expect("wait state/ready")
                    .expect("live event");
                if matches!(*ev, WsEvent::TermReady { .. }) {
                    saw_ready = true;
                }
            }
            tokio::time::timeout(Duration::from_secs(2), blocked_rx)
                .await
                .expect("first scrollback chunk must reach forwarder")
                .expect("forwarder armed");
            tokio::task::yield_now().await;
            assert_eq!(bulk_tx.capacity(), 0, "bulk lane must remain 8/8 full");

            terminal.feed(b"echo-now", Some(99999));

            let mut saw_echo = false;
            for _ in 0..8 {
                let ev = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
                    .await
                    .expect("live output must not stall behind a full bulk lane")
                    .expect("live event");
                if let WsEvent::TermOutput { bytes_b64, .. } = &*ev {
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(bytes_b64)
                        .expect("decode output");
                    if decoded == b"echo-now" {
                        saw_echo = true;
                        break;
                    }
                }
            }
            assert!(
                saw_echo,
                "expected live echo while bulk lane stays 8/8 full"
            );
            drop(guard);
            let _ = reader.await;
        }

        {
            let (live_tx, live_rx) = tokio::sync::mpsc::channel(16);
            let (bulk_tx, bulk_rx) = tokio::sync::mpsc::channel(8);
            let scope = AttachScope::new();
            let gen1 = scope.next_generation();

            let make_gen_scroll = |gen_num: u64, row: u64, scope: &Arc<AttachScope>| BulkWsEvent {
                event: Arc::new(WsEvent::TermScrollback {
                    seq: 0,
                    session_id: "s1".to_string(),
                    start_row: row,
                    end_row: row + 1,
                    bytes_b64: String::new(),
                }),
                attach: Some((gen_num, Arc::clone(scope))),
            };
            let make_gen_end = |gen_num: u64, scope: &Arc<AttachScope>| BulkWsEvent {
                event: Arc::new(WsEvent::TermScrollbackEnd {
                    seq: 0,
                    session_id: "s1".to_string(),
                }),
                attach: Some((gen_num, Arc::clone(scope))),
            };

            // seed the same mux with generation 1's State + Ready so ready[s1]=Some((scope.id, 1))
            // and owe_bulk=true before the replacement attachment arrives.
            let mut mux = TerminalLaneMux::new(live_rx, bulk_rx);
            live_tx.send(state("s1")).await.unwrap();
            live_tx
                .send(ready_token("s1", Some((scope.id, gen1))))
                .await
                .unwrap();
            assert_eq!(kind(&mux.next_event().await.unwrap()), "state");
            assert_eq!(kind(&mux.next_event().await.unwrap()), "ready");

            // fill all 8 slots of bulk_tx with generation-1 history + end frames.
            for row in 0..7 {
                bulk_tx
                    .try_send(make_gen_scroll(gen1, row, &scope))
                    .expect("fill gen1 scroll");
            }
            bulk_tx
                .try_send(make_gen_end(gen1, &scope))
                .expect("fill gen1 end");

            // suspend an old generation-1 forwarder trying to send one more stale frame.
            let (stale_tx, mut stale_rx) = tokio::sync::mpsc::unbounded_channel::<BulkWsEvent>();
            stale_tx
                .send(make_gen_scroll(gen1, 99, &scope))
                .expect("queue stale");
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let bulk_forward = bulk_tx.clone();
            let stale_forwarder = tokio::spawn(async move {
                let mut entered_tx = Some(entered_tx);
                while let Some(ev) = stale_rx.recv().await {
                    if let Some(tx) = entered_tx.take() {
                        let _ = tx.send(());
                    }
                    if bulk_forward.send(ev).await.is_err() {
                        break;
                    }
                }
            });
            entered_rx
                .await
                .expect("stale forwarder suspended on full bulk");
            tokio::task::yield_now().await;

            // replace the attachment on the same socket: abort forwarder and advance scope generation.
            stale_forwarder.abort();
            let _ = stale_forwarder.await;
            let gen2 = scope.next_generation();

            // enqueue generation 2's State, Ready, and bulk history before polling the same mux.
            live_tx.send(state("s1")).await.unwrap();
            live_tx
                .send(ready_token("s1", Some((scope.id, gen2))))
                .await
                .unwrap();
            let gen2_sender = tokio::spawn({
                let bulk_tx = bulk_tx.clone();
                let scope = Arc::clone(&scope);
                async move {
                    bulk_tx
                        .send(make_gen_scroll(gen2, 500, &scope))
                        .await
                        .unwrap();
                    bulk_tx.send(make_gen_end(gen2, &scope)).await.unwrap();
                }
            });
            drop(live_tx);
            drop(bulk_tx);

            let mut emitted = Vec::new();
            while let Some(ev) = tokio::time::timeout(Duration::from_secs(2), mux.next_event())
                .await
                .expect("drain mux")
            {
                match ev.as_ref() {
                    WsEvent::TermState { .. } => emitted.push("state".to_string()),
                    WsEvent::TermReady { .. } => emitted.push("ready".to_string()),
                    WsEvent::TermScrollback { start_row, .. } => {
                        emitted.push(format!("scroll:{start_row}"));
                    }
                    WsEvent::TermScrollbackEnd { .. } => emitted.push("end".to_string()),
                    _ => emitted.push("other".to_string()),
                }
            }
            gen2_sender.await.unwrap();
            assert_eq!(emitted, ["state", "ready", "scroll:500", "end"]);
        }

        {
            let (live_tx, live_rx) = tokio::sync::mpsc::channel(16);
            let (bulk_tx, bulk_rx) = tokio::sync::mpsc::channel(8);

            // subscription #1 emits State + Ready at generation 1, leaving owe_bulk=true.
            let scope1 = AttachScope::new();
            let gen1 = scope1.next_generation();
            assert_eq!(gen1, 1);
            let mut mux = TerminalLaneMux::new(live_rx, bulk_rx);
            live_tx.send(state("s1")).await.unwrap();
            live_tx
                .send(ready_token("s1", Some((scope1.id, gen1))))
                .await
                .unwrap();
            assert_eq!(kind(&mux.next_event().await.unwrap()), "state");
            assert_eq!(kind(&mux.next_event().await.unwrap()), "ready");

            // unsubscribe drops subscription #1 and a fresh subscription #2 starts at
            // generation 1 again (reusing the exact same numeric counter on a fresh allocation).
            scope1.next_generation();
            let scope2 = AttachScope::new();
            let gen2 = scope2.next_generation();
            assert_eq!(gen2, gen1, "fresh subscription reuses counter value 1");
            assert_ne!(scope2.id, scope1.id);

            live_tx.send(state("s1")).await.unwrap();
            live_tx
                .send(ready_token("s1", Some((scope2.id, gen2))))
                .await
                .unwrap();
            bulk_tx
                .send(BulkWsEvent {
                    event: Arc::new(WsEvent::TermScrollback {
                        seq: 0,
                        session_id: "s1".to_string(),
                        start_row: 0,
                        end_row: 2,
                        bytes_b64: String::new(),
                    }),
                    attach: Some((gen2, Arc::clone(&scope2))),
                })
                .await
                .unwrap();
            bulk_tx
                .send(BulkWsEvent {
                    event: Arc::new(WsEvent::TermScrollbackEnd {
                        seq: 0,
                        session_id: "s1".to_string(),
                    }),
                    attach: Some((gen2, Arc::clone(&scope2))),
                })
                .await
                .unwrap();
            drop(live_tx);
            drop(bulk_tx);

            let mut kinds = Vec::new();
            while let Some(ev) = mux.next_event().await {
                kinds.push(kind(&ev));
            }
            assert_eq!(kinds, ["state", "ready", "scroll", "end"]);
        }
    }
}

/// When to re-establish the claim behind a connection: one second before it
/// expires, or halfway through a lifetime shorter than two seconds.
fn reauthenticate_delay(actor: &crate::authorization::Actor) -> Duration {
    let ttl_ms = actor.expires_at_ms.saturating_sub(actor.issued_at_ms);
    let at_ms = actor.expires_at_ms.saturating_sub((ttl_ms / 2).min(1_000));
    Duration::from_millis(at_ms.saturating_sub(crate::session::now_ms()))
}

/// configured service and device principals are resolved again before every
/// inbound operation and projected event. permission narrowing or principal
/// deletion therefore takes effect without waiting for the socket to close.
pub(super) async fn ws_connection(
    state: AppState,
    mut actor: crate::authorization::Actor,
    socket: WebSocket,
    scope: WebSocketScope,
) {
    let (mut sender, mut receiver) = socket.split();
    let (out_tx, out_rx) = tokio::sync::mpsc::channel::<Arc<WsEvent>>(256);
    // Eight frames keeps history moving without burying echo behind a backfill.
    let (bulk_tx, bulk_rx) = tokio::sync::mpsc::channel::<BulkWsEvent>(8);
    let conn_id = next_conn_id();
    let mut reauthenticate = Box::pin(tokio::time::sleep(reauthenticate_delay(&actor)));

    let global_forwarder = (scope == WebSocketScope::Full).then(|| {
        let mut rx = state.global_tx.subscribe();
        let out_tx = out_tx.clone();
        let mut actor = actor.clone();
        let state = state.clone();
        tokio::spawn(async move {
            let mut pending_drops: u64 = 0;
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        actor = match refresh_long_lived_principal_off_thread(&actor).await {
                            Ok(actor) => actor,
                            Err(error) => {
                                tracing::warn!(?error, "websocket principal refresh failed");
                                break;
                            }
                        };
                        let Some(ev) = project_global_event_for_actor(&state, &actor, ev).await
                        else {
                            continue;
                        };
                        match push_to_client(&out_tx, ev, &mut pending_drops, |dropped| {
                            WsEvent::notice(
                                "warn",
                                format!("dropped {dropped} global message(s); refetch via REST"),
                            )
                        }) {
                            ClientPush::Sent | ClientPush::Dropped => {}
                            ClientPush::Closed => break,
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        let _ = out_tx.try_send(WsEvent::notice(
                            "warn",
                            format!(
                                "lagged: dropped {skipped} global message(s); refetch via REST"
                            ),
                        ));
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    });

    // Writer task: pulls from out_rx, stamps the machine id onto every
    // frame (wire envelope, remote.md §3), and serializes to JSON.
    let mut writer = {
        let machine_id = state.machine_id.clone();
        let state_for_metrics = state.clone();
        tokio::spawn(async move {
            let mut lanes = TerminalLaneMux::new(out_rx, bulk_rx);
            while let Some(ev) = lanes.next_event().await {
                let terminal_metrics_session = ev.terminal_metrics_session_id().map(str::to_string);
                let text = match serde_json::to_value(&*ev) {
                    Ok(mut value) => {
                        crate::redaction::redact_json_value(&mut value);
                        if let Some(obj) = value.as_object_mut() {
                            let frame_machine_id = ev
                                .origin_machine_id()
                                .unwrap_or_else(|| machine_id.as_ref());
                            obj.insert(
                                "machine_id".to_string(),
                                Json::String(frame_machine_id.to_string()),
                            );
                        }
                        value.to_string()
                    }
                    Err(err) => {
                        tracing::warn!("ws serialize failed: {err}");
                        continue;
                    }
                };
                if let Some(session_id) = terminal_metrics_session
                    && let Some(fanout) = state_for_metrics.fanouts.read().await.get(&session_id)
                {
                    fanout.term.metrics.record_ws_out(text.len());
                }
                if sender.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
        })
    };

    // Map of session_id -> subscription state for this connection.
    let mut subs: HashMap<String, Subscription> = HashMap::new();
    // Federated terminal attachments this connection opened on remote
    // sessions. The binding keeps the client id, owning machine, and
    // authorization resource captured at attach so a keystroke does not
    // resolve the session again. Torn down on detach/unsubscribe/disconnect.
    let mut remote_terms: HashMap<String, RemoteTermBinding> = HashMap::new();
    let mut shutdown_rx = state.shutdown_rx.clone();

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let message = tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            _ = reauthenticate.as_mut() => {
                // the claim that authenticated this connection is about to
                // expire. A principal re-resolves from configuration and its
                // replacement claim moves the deadline forward, so an idle
                // client is not disconnected on a timer and a revocation lands
                // here even on a connection that never sends a frame. A session
                // bearer's claim does not move, so the connection ends with the
                // credential and the client reconnects with a fresh one.
                match refresh_long_lived_principal_off_thread(&actor).await {
                    Ok(refreshed) if refreshed.expires_at_ms > actor.expires_at_ms => {
                        actor = refreshed;
                        reauthenticate = Box::pin(tokio::time::sleep(reauthenticate_delay(&actor)));
                        continue;
                    }
                    _ => None,
                }
            }
            message = receiver.next() => message,
        };
        let Some(msg) = message else {
            break;
        };
        let msg = match msg {
            Ok(m) => m,
            Err(err) => {
                tracing::debug!("ws recv error: {err}");
                break;
            }
        };
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) | Message::Binary(_) => continue,
        };
        actor = match refresh_long_lived_principal_off_thread(&actor).await {
            Ok(actor) => actor,
            Err(error) => {
                tracing::warn!(?error, "websocket principal refresh failed");
                break;
            }
        };
        let op: ClientOp = match serde_json::from_str(&text) {
            Ok(op) => op,
            Err(err) => {
                let _ = out_tx
                    .send(WsEvent::notice("error", format!("bad client op: {err}")))
                    .await;
                continue;
            }
        };
        if scope == WebSocketScope::Terminal && !op.allowed_on_terminal_socket() {
            let _ = out_tx
                .send(WsEvent::notice(
                    "error",
                    "paired-machine terminal socket accepts only terminal operations",
                ))
                .await;
            continue;
        }
        match op {
            ClientOp::Subscribe {
                session,
                with_transcript,
                summary_only,
                skip_summary_replay,
                since_seq,
            } => {
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !ws_actor_allows(
                    &state,
                    &actor,
                    crate::authorization::Action::SessionContentRead,
                    &session,
                    &out_tx,
                )
                .await
                {
                    continue;
                }
                if ensure_subscription(
                    &state,
                    &actor,
                    &session,
                    with_transcript,
                    summary_only,
                    true,
                    Some(ReplayWindow {
                        since_seq,
                        summaries: !skip_summary_replay,
                    }),
                    conn_id,
                    &out_tx,
                    &mut subs,
                )
                .await
                .is_none()
                {
                    continue;
                }
            }
            ClientOp::Unsubscribe { session } => {
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if let Some(sub) = subs.remove(&session) {
                    stop_wrapper_terminal_stream(&sub);
                    // Detach any terminal-lens registration before tearing
                    // the task down so the PTY size renegotiates.
                    if sub
                        .term_viewport_registered
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        detach_term(&sub.term, conn_id, &session, &out_tx).await;
                    }
                    sub.handle.abort();
                }
                if let Some(binding) = remote_terms.remove(&session) {
                    detach_remote_term(&state, &actor, &session, binding).await;
                }
            }
            ClientOp::TermAttach {
                session,
                viewport,
                history,
                focus,
            } => {
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !authorize_terminal_attachment(&state, &actor, &session, &out_tx).await {
                    continue;
                }
                if is_remote_session(&state, &session).await {
                    // Federated terminal lens: forward the attach to the
                    // owning peer; its frames stream back to this client's
                    // queue via `TermStream`.
                    route_remote_term_op(
                        &state,
                        &actor,
                        &session,
                        conn_id,
                        &mut remote_terms,
                        federation::FedTermOp::Attach {
                            cols: viewport.cols,
                            rows: viewport.rows,
                            history,
                            focus,
                        },
                        &out_tx,
                    )
                    .await;
                    continue;
                }
                term_attach_client(
                    &state,
                    &actor,
                    &session,
                    conn_id,
                    TermAttachRequest {
                        viewport,
                        history,
                        focus,
                    },
                    TermAttachQueues {
                        out: &out_tx,
                        bulk: &bulk_tx,
                    },
                    &mut subs,
                )
                .await;
            }
            ClientOp::TermHistory {
                session,
                until_offset,
                max_bytes,
            } => {
                if remote_terms.contains_key(&session) {
                    match deliver_bound_term_op(
                        &state,
                        &actor,
                        &session,
                        &mut remote_terms,
                        federation::FedTermOp::History {
                            until_offset,
                            max_bytes,
                        },
                        &out_tx,
                    )
                    .await
                    {
                        BoundTermDelivery::Done => continue,
                        BoundTermDelivery::FallThrough => {}
                    }
                }
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !ws_actor_allows(
                    &state,
                    &actor,
                    crate::authorization::Action::SessionContentRead,
                    &session,
                    &out_tx,
                )
                .await
                {
                    continue;
                }
                if is_remote_session(&state, &session).await {
                    if remote_terms.contains_key(&session) {
                        route_remote_term_op(
                            &state,
                            &actor,
                            &session,
                            conn_id,
                            &mut remote_terms,
                            federation::FedTermOp::History {
                                until_offset,
                                max_bytes,
                            },
                            &out_tx,
                        )
                        .await;
                    }
                    continue;
                }
                term_history_client(&session, until_offset, max_bytes, &out_tx, &subs).await;
            }
            ClientOp::TermResize { session, viewport } => {
                if remote_terms.contains_key(&session) {
                    match deliver_bound_term_op(
                        &state,
                        &actor,
                        &session,
                        &mut remote_terms,
                        federation::FedTermOp::Resize {
                            cols: viewport.cols,
                            rows: viewport.rows,
                        },
                        &out_tx,
                    )
                    .await
                    {
                        BoundTermDelivery::Done => continue,
                        BoundTermDelivery::FallThrough => {}
                    }
                }
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !ws_actor_allows(
                    &state,
                    &actor,
                    crate::authorization::Action::SessionControl,
                    &session,
                    &out_tx,
                )
                .await
                {
                    continue;
                }
                if is_remote_session(&state, &session).await {
                    if remote_terms.contains_key(&session) {
                        route_remote_term_op(
                            &state,
                            &actor,
                            &session,
                            conn_id,
                            &mut remote_terms,
                            federation::FedTermOp::Resize {
                                cols: viewport.cols,
                                rows: viewport.rows,
                            },
                            &out_tx,
                        )
                        .await;
                    } else {
                        let _ = out_tx
                            .send(WsEvent::session_notice(
                                session.as_str(),
                                "error",
                                format!("term.resize before term.attach/viewport for `{session}`"),
                            ))
                            .await;
                    }
                    continue;
                }
                term_resize_client(&session, conn_id, viewport, &out_tx, &subs).await;
            }
            ClientOp::TermViewport {
                session,
                viewport,
                focus,
            } => {
                if remote_terms.contains_key(&session) {
                    match deliver_bound_term_op(
                        &state,
                        &actor,
                        &session,
                        &mut remote_terms,
                        federation::FedTermOp::Viewport {
                            cols: viewport.cols,
                            rows: viewport.rows,
                            focus,
                        },
                        &out_tx,
                    )
                    .await
                    {
                        BoundTermDelivery::Done => continue,
                        BoundTermDelivery::FallThrough => {}
                    }
                }
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !authorize_terminal_attachment(&state, &actor, &session, &out_tx).await {
                    continue;
                }
                if is_remote_session(&state, &session).await {
                    route_remote_term_op(
                        &state,
                        &actor,
                        &session,
                        conn_id,
                        &mut remote_terms,
                        federation::FedTermOp::Viewport {
                            cols: viewport.cols,
                            rows: viewport.rows,
                            focus,
                        },
                        &out_tx,
                    )
                    .await;
                    continue;
                }
                term_viewport_client(
                    &state, &actor, &session, conn_id, viewport, focus, &out_tx, &mut subs,
                )
                .await;
            }
            ClientOp::TermFocus { session } => {
                if remote_terms.contains_key(&session) {
                    match deliver_bound_term_op(
                        &state,
                        &actor,
                        &session,
                        &mut remote_terms,
                        federation::FedTermOp::Focus,
                        &out_tx,
                    )
                    .await
                    {
                        BoundTermDelivery::Done => continue,
                        BoundTermDelivery::FallThrough => {}
                    }
                }
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !ws_actor_allows(
                    &state,
                    &actor,
                    crate::authorization::Action::SessionControl,
                    &session,
                    &out_tx,
                )
                .await
                {
                    continue;
                }
                if is_remote_session(&state, &session).await {
                    if remote_terms.contains_key(&session) {
                        route_remote_term_op(
                            &state,
                            &actor,
                            &session,
                            conn_id,
                            &mut remote_terms,
                            federation::FedTermOp::Focus,
                            &out_tx,
                        )
                        .await;
                    }
                    continue;
                }
                term_focus_client(&session, conn_id, &subs).await;
            }
            ClientOp::TermDetach { session } => {
                if remote_terms.contains_key(&session) {
                    let resource = remote_terms
                        .get(&session)
                        .map(|binding| binding.resource.clone());
                    if let Some(resource) = resource
                        && !enforce_bound_term(
                            &actor,
                            &federation::FedTermOp::Detach,
                            &resource,
                            &session,
                            &out_tx,
                        )
                        .await
                    {
                        continue;
                    }
                    if let Some(binding) = remote_terms.remove(&session) {
                        detach_remote_term(&state, &actor, &session, binding).await;
                    }
                    continue;
                }
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !ws_actor_allows(
                    &state,
                    &actor,
                    crate::authorization::Action::SessionControl,
                    &session,
                    &out_tx,
                )
                .await
                {
                    continue;
                }
                if let Some(client_id) = remote_terms.remove(&session) {
                    detach_remote_term(&state, &actor, &session, client_id).await;
                    continue;
                }
                term_detach_client(&session, conn_id, &out_tx, &subs).await;
            }
            ClientOp::TermInput {
                session,
                stream_id,
                input_seq,
                bytes_b64,
            } => {
                if remote_terms.contains_key(&session) {
                    match deliver_bound_term_op(
                        &state,
                        &actor,
                        &session,
                        &mut remote_terms,
                        federation::FedTermOp::Input {
                            stream_id: stream_id.clone(),
                            input_seq,
                            bytes_b64: bytes_b64.clone(),
                        },
                        &out_tx,
                    )
                    .await
                    {
                        BoundTermDelivery::Done => continue,
                        BoundTermDelivery::FallThrough => {}
                    }
                }
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !ws_actor_allows(
                    &state,
                    &actor,
                    crate::authorization::Action::SessionControl,
                    &session,
                    &out_tx,
                )
                .await
                {
                    continue;
                }
                if is_remote_session(&state, &session).await {
                    route_remote_term_op(
                        &state,
                        &actor,
                        &session,
                        conn_id,
                        &mut remote_terms,
                        federation::FedTermOp::Input {
                            stream_id,
                            input_seq,
                            bytes_b64,
                        },
                        &out_tx,
                    )
                    .await;
                    continue;
                }
                term_input_client(
                    &state,
                    &session,
                    conn_id,
                    TermInputRequest {
                        stream_id,
                        input_seq,
                        bytes_b64,
                    },
                    &out_tx,
                    &subs,
                )
                .await;
            }
            ClientOp::Send {
                session,
                text,
                enter,
            } => {
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                match safe_send(
                    &state,
                    SafeSendRequest {
                        id: &session,
                        text: &text,
                        enter,
                        source_session: None,
                        client_message_id: None,
                        bypass_attached_human: false,
                        priority: SendPriority::Regular,
                        wake_cold: false,
                        hold: None,
                        actor: actor.clone(),
                    },
                )
                .await
                {
                    Ok(delivery) if delivery.delivered() => {
                        send_control_ack(&out_tx, &session, "send", &text, enter).await;
                    }
                    Ok(crate::delivery::SendDelivery::PendingHumanAttached { .. }) => {}
                    Ok(delivery) => {
                        // held back (mid-question / offline):
                        // surface the reason instead of a fake success ack.
                        let _ = out_tx
                            .send(WsEvent::session_notice(
                                session.as_str(),
                                "warn",
                                delivery.human_line(&session),
                            ))
                            .await;
                    }
                    Err(err) => {
                        let _ = out_tx
                            .send(WsEvent::session_notice(
                                session.as_str(),
                                "error",
                                format!("send to {session} failed: {}", err.message),
                            ))
                            .await;
                    }
                }
            }
            ClientOp::Command {
                session,
                text,
                enter,
            } => {
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if let Err(err) =
                    ws_route_control(&state, &actor, &session, &text, enter, "command").await
                {
                    let _ = out_tx
                        .send(WsEvent::session_notice(
                            session.as_str(),
                            "error",
                            format!("command to {session} failed: {err}"),
                        ))
                        .await;
                } else {
                    send_control_ack(&out_tx, &session, "command", &text, enter).await;
                }
            }
            ClientOp::Answer {
                session,
                text,
                option_index,
                option_label,
                enter,
            } => {
                let Some(session) = resolve_ws_session_ref(&state, &session, &out_tx).await else {
                    continue;
                };
                if !ws_actor_allows(
                    &state,
                    &actor,
                    crate::authorization::Action::SessionControl,
                    &session,
                    &out_tx,
                )
                .await
                {
                    continue;
                }
                let selection = match answer_selection_from_parts(text, option_index, option_label)
                {
                    Ok(selection) => selection,
                    Err(err) => {
                        let _ = out_tx
                            .send(WsEvent::session_notice(
                                session.as_str(),
                                "error",
                                format!("answer to {session} failed: {}", err.message),
                            ))
                            .await;
                        continue;
                    }
                };
                let text = match resolve_answer_text(&state, &session, selection).await {
                    Ok(text) => text,
                    Err(err) => {
                        let _ = out_tx
                            .send(WsEvent::session_notice(
                                session.as_str(),
                                "error",
                                format!("answer to {session} failed: {}", err.message),
                            ))
                            .await;
                        continue;
                    }
                };
                if let Err(err) =
                    ws_route_control(&state, &actor, &session, &text, enter, "answer").await
                {
                    let _ = out_tx
                        .send(WsEvent::session_notice(
                            session.as_str(),
                            "error",
                            format!("answer to {session} failed: {err}"),
                        ))
                        .await;
                } else {
                    send_control_ack(&out_tx, &session, "answer", &text, enter).await;
                }
            }
            ClientOp::Ping => {
                let _ = out_tx
                    .send(Arc::new(WsEvent::Ping {
                        seq: 0,
                        ts_ms: events::now_ms(),
                    }))
                    .await;
            }
        }
    }

    // Client gone: detach any terminal-lens registrations (so the PTY size
    // renegotiates — promoting a remaining client or, if none, letting
    // `tm _session` grow back toward the local terminal), then tear down
    // subscriptions + writer.
    for (session, sub) in subs.drain() {
        stop_wrapper_terminal_stream(&sub);
        if sub
            .term_viewport_registered
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            detach_term(&sub.term, conn_id, &session, &out_tx).await;
        }
        sub.handle.abort();
    }
    // And the federated ones: unregister + tell each owning peer to drop its
    // synthetic client so the remote PTY renegotiates too.
    for (session, binding) in remote_terms.drain() {
        detach_remote_term(&state, &actor, &session, binding).await;
    }
    drop(out_tx);
    drop(bulk_tx);
    if let Some(global_forwarder) = global_forwarder {
        global_forwarder.abort();
    }
    if tokio::time::timeout(Duration::from_millis(500), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
}

pub(super) async fn is_remote_session(state: &AppState, session: &str) -> bool {
    remote_session_transport(state, session).await.is_some()
}

pub(super) async fn remote_session_transport(
    state: &AppState,
    session: &str,
) -> Option<RemoteTransport> {
    // A live local record wins outright: its control socket answers here, so
    // this machine owns the session's current state. Anything else local — a
    // corpse, a move remnant, a previous incarnation's archive — yields to the
    // peer that owns the id, instead of reading as the session's state while
    // it runs elsewhere.
    if live_local_session_exists(session).await {
        return None;
    }
    let direct_available = state.coordinator && peer_for_session(state, session).await.is_ok();
    if direct_available {
        // The peer's claim has to be identity-proven: the id carries its
        // machine prefix, or a move marker names that machine. A peer that
        // merely lists the same unprefixed id does not outrank a record on
        // this machine — that record is this machine's own session, live or
        // not, and routing it away would need the cloud sidecar for a session
        // that never left (`local_sessions_bypass_cloud_and_cannot_be_shadowed`).
        if peer_owns_session_identity(state, session).await || !local_session_exists(session).await
        {
            return Some(select_remote_transport(direct_available, false));
        }
        return None;
    }
    if local_session_exists(session).await {
        return None;
    }
    // a compact id names the machine that owns it. when that peer's link has
    // dropped (a restart, a busy host) the owner is still the authority: a
    // read answers its real state through the cloud lane or a retryable
    // peer-offline error, never the "not found" of a coordinator that holds no
    // copy. an id with no namespace owner has only the authorization binding.
    let cloud = crate::commands::cloud_writer::command_transport_available();
    let recorded = state
        .fleet_session_authorization
        .read()
        .await
        .get(session)
        .is_some_and(|context| context.machine_id != state.machine_id.as_ref());
    if recorded {
        return cloud.then_some(RemoteTransport::Cloud);
    }
    let owner = identity_peer_owner(state, session).await?;
    if cloud {
        state
            .fleet_session_authorization
            .write()
            .await
            .entry(session.to_string())
            .or_insert_with(|| FleetSessionAuthorizationContext::owner(owner));
        return Some(RemoteTransport::Cloud);
    }
    Some(RemoteTransport::Federation)
}

/// The paired peer whose session namespace or move marker owns this id, found
/// from the persisted pairing even while its link is down. Only a coordinator
/// holds those records.
pub(super) async fn identity_peer_owner(state: &AppState, session: &str) -> Option<String> {
    if !state.coordinator {
        return None;
    }
    if let Some(owner) = crate::session_move::moved_owner(session) {
        return (owner != state.machine_id.as_ref()).then_some(owner);
    }
    let prefix = crate::session_id::parse(session)?
        .machine_prefix
        .to_string();
    tokio::task::spawn_blocking(move || {
        crate::federation::PeerRecord::load_all()
            .ok()?
            .into_iter()
            .find(|peer| peer.session_prefix == prefix)
            .map(|peer| peer.machine_id)
    })
    .await
    .ok()
    .flatten()
}

/// Whether the id itself says which machine owns it: a compact id carries its
/// owner's machine prefix, and a moved id names the machine that adopted it.
/// Both are settled before this machine's own record file is consulted, so a
/// stale local copy cannot shadow the owner. A legacy id that only a peer's
/// mirror lists is not identity-proven, so the local record keeps precedence.
pub(super) async fn peer_owns_session_identity(state: &AppState, session_id: &str) -> bool {
    if crate::session_move::moved_owner(session_id).is_some() {
        return true;
    }
    let Some(prefix) = crate::session_id::parse(session_id).map(|compact| compact.machine_prefix)
    else {
        return false;
    };
    state
        .peers
        .read()
        .await
        .values()
        .any(|peer| peer.session_prefix == prefix)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemoteTransport {
    Federation,
    Cloud,
}

pub(super) fn select_remote_transport(
    direct_available: bool,
    cloud_configured: bool,
) -> RemoteTransport {
    if direct_available || !cloud_configured {
        RemoteTransport::Federation
    } else {
        RemoteTransport::Cloud
    }
}

pub(super) async fn local_session_exists(session_id: &str) -> bool {
    let session_id = session_id.to_string();
    tokio::task::spawn_blocking(move || session::load_record(&session_id).is_ok())
        .await
        .unwrap_or(false)
}

/// Whether this machine holds the session's live record with a control
/// socket that answers. Archive copies and corpses do not count: they are
/// history, never authority over a peer that owns the id now.
pub(super) async fn live_local_session_exists(session_id: &str) -> bool {
    let session_id = session_id.to_string();
    tokio::task::spawn_blocking(move || {
        session::load_live_record(&session_id)
            .map(|record| session::is_record_live(&record))
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

/// May this subscription still deliver this session's content?
///
/// Refreshes the actor first, so a revoked grant or a narrowed permission set
/// lands on the first event after the runtime configuration debounce rather
/// than at the next inbound frame.
pub(super) async fn forwarder_still_authorized(
    state: &AppState,
    actor: &mut crate::authorization::Actor,
    session_id: &str,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) -> bool {
    match refresh_long_lived_principal_off_thread(actor).await {
        Ok(refreshed) => *actor = refreshed,
        Err(error) => {
            tracing::debug!(?error, session_id, "subscription actor refresh failed");
            let _ = out_tx
                .send(WsEvent::session_notice(
                    session_id,
                    "error",
                    "subscription ended: actor is no longer valid",
                ))
                .await;
            return false;
        }
    }
    ws_actor_allows(
        state,
        actor,
        crate::authorization::Action::SessionContentRead,
        session_id,
        out_tx,
    )
    .await
}

/// Ensure this connection has a forwarding task for `session`. If one
/// already exists it is reused (and its `with_transcript` flag widened by
/// `want_transcript`); a fresh subscription replays history. Returns
/// `Some(())` on success, `None` if the session has no live fanout.
#[allow(clippy::too_many_arguments)]
async fn ensure_subscription(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    want_transcript: bool,
    summary_only: bool,
    forward_events: bool,
    replay: Option<ReplayWindow>,
    _conn_id: u64,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &mut HashMap<String, Subscription>,
) -> Option<()> {
    // already subscribed: nothing to rebuild. The wrapper terminal stream is
    // independent of this activity/transcript fanout.
    if let Some(sub) = subs.get(session) {
        use std::sync::atomic::Ordering::SeqCst;
        let was_forwarding = if forward_events {
            sub.forward_events.swap(true, SeqCst)
        } else {
            sub.forward_events.load(SeqCst)
        };
        if want_transcript {
            sub.with_transcript
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let was_summary_only = sub.summary_only.swap(summary_only, SeqCst);
        if forward_events
            && !summary_only
            && (was_summary_only || !was_forwarding)
            && let Some(fanout) = state.fanouts.read().await.get(session)
        {
            fanout.refresh_draft.notify_one();
        }
        return Some(());
    }

    if remote_session_transport(state, session).await == Some(RemoteTransport::Cloud) {
        return subscribe_cloud_conversation(
            state,
            actor,
            session,
            summary_only,
            forward_events,
            out_tx,
            subs,
        )
        .await;
    }

    // Install only the requested session's fanout. The periodic reconciler
    // also projects tasks, projects, machines, and agent catalogs, which can take
    // seconds and must not block a client subscription.
    let local = ensure_local_fanout(state, session).await;
    let fanout = {
        let map = state.fanouts.read().await;
        map.get(session).cloned()
    };
    let Some(fanout) = fanout else {
        if state.coordinator
            && let Some(remote) = subscribe_remote(state, actor, session, out_tx, subs).await
        {
            return Some(remote);
        }
        // an exited chat reads its history from Zero; there is no stream to miss.
        if local == LocalFanout::Exited {
            return None;
        }
        let _ = out_tx
            .send(WsEvent::session_notice(
                session,
                "error",
                format!("no fanout for session `{session}` (not live?)"),
            ))
            .await;
        return None;
    };

    // Subscribe BEFORE replaying existing content so frames emitted
    // between snapshot-read and stream-pipe are not lost.
    let mut rx = fanout.subscribe();
    let term = Arc::clone(&fanout.term);
    let wrapper_stream = Arc::new(StdMutex::new(None));
    let wrapper_stream_scope = AttachScope::new();
    let term_viewport_registered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let with_transcript = Arc::new(std::sync::atomic::AtomicBool::new(want_transcript));
    let summary_only = Arc::new(std::sync::atomic::AtomicBool::new(summary_only));
    let forward_events = Arc::new(std::sync::atomic::AtomicBool::new(forward_events));
    // A plain `subscribe` replays history; `term.attach` does not (the
    // grid snapshot is the terminal lens's equivalent of replay).
    if let Some(window) = replay {
        let cursor = *fanout
            .event_cursor
            .lock()
            .expect("event cursor lock poisoned");
        replay_existing(
            session,
            want_transcript,
            summary_only.load(std::sync::atomic::Ordering::SeqCst),
            window,
            cursor,
            out_tx,
        )
        .await;
    }

    if forward_events.load(std::sync::atomic::Ordering::SeqCst)
        && !summary_only.load(std::sync::atomic::Ordering::SeqCst)
    {
        fanout.refresh_draft.notify_one();
    }

    let sid = session.to_string();
    let out_tx_clone = out_tx.clone();
    let transcript_flag = Arc::clone(&with_transcript);
    let summary_only_flag = Arc::clone(&summary_only);
    let forward_events_flag = Arc::clone(&forward_events);
    let mut forwarder_actor = actor.clone();
    let forwarder_state = state.clone();
    let handle = tokio::spawn(async move {
        let mut pending_drops: u64 = 0;
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if !forward_events_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        continue;
                    }
                    let allow = subscription_allows_event(
                        &ev,
                        summary_only_flag.load(std::sync::atomic::Ordering::SeqCst),
                        transcript_flag.load(std::sync::atomic::Ordering::SeqCst),
                        false,
                    );
                    if !allow {
                        continue;
                    }
                    // Authorization is re-evaluated per event, the way the
                    // global forwarder does it. Authorizing once at Subscribe
                    // leaks: a client that subscribes and then never sends
                    // another frame is never re-checked, so it keeps receiving
                    // this session's content past its claim's expiry and past
                    // a revocation. The main loop cannot cover it, because it
                    // only refreshes when a frame arrives.
                    if !forwarder_still_authorized(
                        &forwarder_state,
                        &mut forwarder_actor,
                        &sid,
                        &out_tx_clone,
                    )
                    .await
                    {
                        break;
                    }
                    // Per-client backpressure: a full outbound queue costs this
                    // client the *event*, never the connection and never the
                    // session. The broadcast bus keeps running for everyone else.
                    match push_to_client(&out_tx_clone, ev, &mut pending_drops, |dropped| {
                        WsEvent::session_notice(
                            sid.as_str(),
                            "warn",
                            format!(
                                "dropped {dropped} message(s) for session {sid}; refetch via REST"
                            ),
                        )
                    }) {
                        ClientPush::Sent | ClientPush::Dropped => {}
                        ClientPush::Closed => break,
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    let _ = out_tx_clone.try_send(WsEvent::session_notice(
                        sid.as_str(),
                        "warn",
                        format!(
                            "lagged: dropped {skipped} message(s) for session {sid}; refetch via REST"
                        ),
                    ));
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    subs.insert(
        session.to_string(),
        Subscription {
            handle,
            forward_events,
            wrapper_stream,
            wrapper_stream_scope,
            wrapper_scrollback_task: Arc::new(StdMutex::new(None)),
            term_viewport_registered,
            with_transcript,
            summary_only,
            term,
        },
    );
    Some(())
}

/// Drop a client's viewport from a session's terminal registry and
/// renegotiate the PTY size. If the departing client was the active one,
/// clear it so a remaining client gets promoted.
pub(super) async fn detach_term(
    term: &Arc<TermState>,
    conn_id: u64,
    session: &str,
    _out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) {
    term.viewports
        .lock()
        .expect("viewports lock poisoned")
        .remove(&conn_id);
    term.set_client_attached(conn_id, false);
    term.set_renderer_client(conn_id, false);
    {
        let mut active = term.active.lock().expect("active lock poisoned");
        if *active == Some(conn_id) {
            *active = None;
        }
    }
    renegotiate_term(term, session).await;
}

/// Recompute the PTY size from the active client's viewport. If it changed,
/// push the new winsize down to `tm _session` via the control socket and
/// broadcast a `term.resize` so *every* attached client reflows together.
async fn renegotiate_term(term: &Arc<TermState>, session: &str) {
    let Some((cols, rows)) = term.recompute_size() else {
        return;
    };
    // Tell `tm _session` to adopt the new size. recompute never yields
    // (0, 0): when the last viewer leaves, the PTY keeps its size and only
    // the cache is poisoned, so the next viewer re-applies unconditionally.
    let session_clone = session.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(socket) = session::live_socket_path(&session_clone) {
            let _ = crate::control::term_resize(&socket, cols, rows);
        }
    })
    .await;
    // Resize the daemon-side terminal engine + broadcast to all attached
    // clients. The (0, 0) guard below is now unreachable but kept as a
    // backstop: no client is attached to hear it, and the grid keeps its
    // geometry until the next attach.
    if cols != 0 && rows != 0 {
        let mut engine = term_engine_lock(&term.engine);
        if let Some(engine) = engine.as_mut()
            && !resize_term_engine(engine, rows, cols)
        {
            reset_term_engine(engine, rows, cols);
        }
        // Broadcast via the fanout bus so every attached client's
        // forwarding task delivers it. receiver_count() == 0 just means
        // no one is listening yet, which is fine.
        let _ = term.bus.send(Arc::new(WsEvent::TermResize {
            seq: 0,
            session_id: session.to_string(),
            cols,
            rows,
        }));
    }
}

struct ReplayWindow {
    since_seq: u64,
    summaries: bool,
}

// the fanout cursor counts newline-terminated raw rows, including blanks.
// locate a recent missing suffix from that boundary without decoding the prefix.
fn open_event_replay(
    path: &std::path::Path,
    cursor: EventFileCursor,
    since: u64,
) -> std::io::Result<Option<(std::fs::File, u64, u64)>> {
    use std::io::{Read, Seek, SeekFrom};

    let size = std::fs::metadata(path)?.len();
    if size == cursor.offset && since >= cursor.line_seq {
        return Ok(None);
    }
    let mut file = std::fs::File::open(path)?;
    let mut start = 0;
    let mut seq = 0;
    if cursor.offset <= size && since > 0 {
        if since >= cursor.line_seq {
            start = cursor.offset;
            seq = cursor.line_seq;
        } else {
            let mut end = cursor.offset.saturating_sub(1);
            let mut missing = cursor.line_seq - since;
            let mut block = [0u8; 8192];
            'blocks: while end != 0 {
                let begin = end.saturating_sub(block.len() as u64);
                let bytes = &mut block[..(end - begin) as usize];
                file.seek(SeekFrom::Start(begin))?;
                file.read_exact(bytes)?;
                for (index, byte) in bytes.iter().enumerate().rev() {
                    if *byte == b'\n' {
                        missing -= 1;
                        if missing == 0 {
                            start = begin + index as u64 + 1;
                            seq = since;
                            break 'blocks;
                        }
                    }
                }
                end = begin;
            }
        }
    }
    file.seek(SeekFrom::Start(start))?;
    Ok(Some((file, seq, size - start)))
}

#[test]
fn event_replay_reads_only_the_missing_suffix() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events");
    let mut history = "old row\n".repeat(20_000);
    history.push_str("\nlast\n");
    std::fs::write(&path, &history).unwrap();
    let cursor = EventFileCursor {
        offset: history.len() as u64,
        line_seq: 20_002,
    };
    assert!(
        open_event_replay(&path, cursor, cursor.line_seq)
            .unwrap()
            .is_none()
    );
    std::fs::write(&path, format!("{history}live\npartial")).unwrap();
    let (file, seq, length) = open_event_replay(&path, cursor, 20_000).unwrap().unwrap();
    let mut bytes = String::new();
    file.take(length).read_to_string(&mut bytes).unwrap();
    assert_eq!((seq, bytes.as_str()), (20_000, "\nlast\nlive\npartial"));
}

async fn replay_existing(
    session_id: &str,
    with_transcript: bool,
    summary_only: bool,
    window: ReplayWindow,
    cursor: EventFileCursor,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
) {
    let id = session_id.to_string();
    let record = match tokio::task::spawn_blocking(move || session::load_record(&id)).await {
        Ok(Ok(r)) => r,
        other => {
            tracing::debug!("replay: load_record({session_id}) failed: {other:?}");
            return;
        }
    };
    let live = session::is_record_live(&record);
    let context = SessionFrameContext {
        record: &record,
        live,
        local: true,
    };
    let mut state_question_tracker = StateQuestionTracker::default();

    if !summary_only {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
        let path = record.events_path.clone();
        let since = window.since_seq;
        if let Ok(Ok(Some((file, mut seq, length)))) =
            tokio::task::spawn_blocking(move || open_event_replay(&path, cursor, since)).await
        {
            let mut rows = BufReader::new(tokio::fs::File::from_std(file).take(length));
            let mut line = Vec::new();
            loop {
                line.clear();
                if rows.read_until(b'\n', &mut line).await.is_err() || line.last() != Some(&b'\n') {
                    break;
                }
                seq += 1;
                if seq > since
                    && let Ok(value) = serde_json::from_slice::<Json>(&line)
                    && let Some(event) = ws_event_for_row_with_context(
                        seq,
                        &record.id,
                        value,
                        Some(context),
                        Some(&mut state_question_tracker),
                    )
                    && out_tx.send(Arc::new(event)).await.is_err()
                {
                    return;
                }
            }
        }
    }

    if window.summaries
        && let Ok(path) = chunks::chunks_path(&record.scope, &record.id)
        && let Ok(bytes) = tokio::fs::read(&path).await
    {
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(chunk) = serde_json::from_str::<SummaryChunk>(line) {
                let _ = out_tx
                    .send(Arc::new(WsEvent::SummaryChunk {
                        seq: 0,
                        session_id: record.id.clone(),
                        chunk,
                    }))
                    .await;
            }
        }
    }

    // Logical PTY tail (last 64KB) — only if the client opted in. This must use
    // the shared rotation-aware reader: physical offsets reset at rotation.
    if with_transcript && !summary_only {
        match crate::transcript::logical_bounds(&record.pty_log_path) {
            Ok((retained_start, size)) => {
                let start = size.saturating_sub(64 * 1024).max(retained_start);
                tracing::debug!(
                    "replay logical pty.log head={size}, start={start} ({} bytes)",
                    size - start
                );
                if size > 0 {
                    match crate::transcript::read_logical_range(&record.pty_log_path, start, size) {
                        Ok(range) => {
                            let _ = out_tx
                                .send(Arc::new(WsEvent::TranscriptChunk {
                                    seq: 0,
                                    session_id: record.id.clone(),
                                    bytes_b64: base64_encode_redacted(&range.bytes),
                                    start_offset: range.start,
                                    retained_start_offset: range.retained_start,
                                    history_truncated: range.retained_start > 0,
                                }))
                                .await;
                        }
                        Err(err) => tracing::warn!("replay: read pty.log failed: {err:#}"),
                    }
                }
            }
            Err(err) => tracing::warn!("replay: logical pty.log bounds failed: {err:#}"),
        }
    }
}

/// Route a WS `send`/`answer` op: local sessions go through the per-session
/// control socket; remote (peer-mirrored) sessions on a coordinator route
/// over `/federation`.
async fn ws_route_control(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    text: &str,
    enter: bool,
    kind: &'static str,
) -> Result<(), String> {
    crate::authorization::enforce(
        actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(state, session).await,
        crate::session::now_ms(),
    )
    .map_err(|error| error.reason.to_string())?;
    if kind == "command" {
        crate::control::ensure_slash_command(text).map_err(|err| format!("{err:#}"))?;
    }
    if is_remote_session(state, session).await {
        let command = match kind {
            "answer" => FedCommand::Answer {
                text: text.to_string(),
                enter,
                request_id: None,
            },
            "command" => FedCommand::Send {
                text: text.to_string(),
                enter,
                source_session: None,
                client_message_id: None,
                control_kind: FedSendKind::Command,
                priority: SendPriority::Regular,
                bypass_attached_human: false,
                wake_cold: false,
                hold: None,
            },
            // the WS `send`/`answer` ops carry no urgency either.
            _ => FedCommand::Send {
                text: text.to_string(),
                enter,
                source_session: None,
                client_message_id: None,
                control_kind: FedSendKind::Send,
                priority: SendPriority::Regular,
                bypass_attached_human: false,
                wake_cold: false,
                hold: None,
            },
        };
        return route_remote_command(state, session, actor, command)
            .await
            .map(|_| ());
    }
    let session = session.to_string();
    let text = text.to_string();
    tokio::task::spawn_blocking(move || inject_to_session(&session, &text, enter, kind))
        .await
        .map_err(|e| format!("join: {e}"))?
        .map_err(|e| format!("{e:#}"))
}

fn inject_to_session(session_id: &str, text: &str, enter: bool, kind: &str) -> Result<()> {
    if enter {
        crate::share::validate_attachment_send(session_id, text)?;
    }
    if kind == "command" {
        crate::control::ensure_slash_command(text)?;
    }
    let socket = session::live_socket_path(session_id)?;
    let mut stream =
        UnixStream::connect(&socket).with_context(|| format!("connect {}", socket.display()))?;
    let message = serde_json::json!({
        "kind": kind,
        "text": text,
        "enter": enter,
    });
    serde_json::to_writer(&mut stream, &message)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    if reply.trim() != "ok" {
        bail!("control reply: {}", reply.trim());
    }
    Ok(())
}

// ===========================================================================
// federation — coordinator + participant (remote.md §7)
// ===========================================================================
