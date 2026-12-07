use super::*;

// --- WS streaming ----------------------------------------------------------

/// Channel capacity per session fanout. New events arrive at chunk granularity
/// (event-log lines + summary chunks + pty bursts). 256 is plenty of slack
/// for slow clients before we start dropping.
pub(super) const FANOUT_CAPACITY: usize = 256;
pub(super) const TERMINAL_INPUT_STREAM_LIMIT: usize = 256;
pub(super) const TERMINAL_INPUT_STREAM_TTL_MS: u64 = 30 * 60 * 1000;

pub(super) struct TerminalInputStreamState {
    pub(super) last_seq: u64,
    pub(super) touched_at_ms: u64,
}

/// Terminal-lens state for one session, owned by its [`SessionFanout`].
///
/// the wrapper owns the live libghostty state and streams it directly to
/// attached terminal clients. The daemon owns winsize negotiation here
/// (`remote.md` section 4): a PTY has exactly one size, so the **last
/// interacted** client drives it. A phone joining in the background no longer
/// shrinks the desktop view; the PTY follows whichever client most recently
/// focused or typed.
pub(super) struct TermState {
    /// the Ghostty model used only to render archived terminal snapshots.
    pub(super) engine: StdMutex<Option<crate::terminal_engine::TerminalEngine>>,
    /// Serializes wrapper state replacement with pty.log tail feeding at the
    /// logical offset carried by the wrapper handshake.
    grid_sync: StdMutex<()>,
    /// Registered client viewports, keyed by per-connection id. Viewport-only
    /// clients can size the PTY without becoming human-attached.
    pub(super) viewports: StdMutex<HashMap<u64, (u16, u16)>>,
    /// clients that explicitly attached the wrapper terminal stream.
    /// safe-send uses this, not bare viewport registration, so
    /// a passive mobile PiP cannot reroute chat messages into pending mail.
    pub(super) attached_clients: StdMutex<HashSet<u64>>,
    /// clients using the daemon renderer for archived terminal products.
    /// The engine is released when this set becomes empty.
    pub(super) renderer_clients: StdMutex<HashSet<u64>>,
    /// human-origin terminal bytes that form a non-empty, unsubmitted input
    /// buffer. Attachment alone is passive; safe-send holds only on this state.
    pub(super) human_input: Arc<crate::control::HumanInputState>,
    /// orders accepted terminal keystrokes with safe-send's final input check
    /// and PTY injection. Without one lane, async control writes can reorder.
    pub(super) input_order: tokio::sync::Mutex<()>,
    /// The conn id of the last-interacted (focused/typing) client — the one
    /// whose viewport currently drives the PTY size. `None` until a client
    /// is promoted (sole attach, focus, or keystroke).
    pub(super) active: StdMutex<Option<u64>>,
    /// Last PTY size we asked `tm _session` to adopt (cols, rows).
    /// `(0, 0)` means unknown: the last viewers detached without reverting,
    /// or a local attach may have sized the PTY behind our back, so the next
    /// attach or focus re-applies unconditionally. A redundant same-size
    /// resize is free at the wrapper (no SIGWINCH), while a skipped resize
    /// would leave the client on the wrong geometry.
    pty_size: StdMutex<(u16, u16)>,
    /// The session fanout's broadcast bus, so a size renegotiation reaches
    /// *every* attached client (not just the one that triggered it) — they
    /// all reflow together to the active client's geometry.
    pub(super) bus: broadcast::Sender<Arc<WsEvent>>,
    /// pty.log byte offset the grid was synchronously primed up to at
    /// fanout-spawn time. The pty tailer resumes from here so it neither
    /// re-feeds nor skips bytes.
    pub(super) primed_offset: std::sync::atomic::AtomicU64,
    /// The worker's `pty.log` path, captured at prime time, so a
    /// `history`-flagged attach can replay a raw tail for scrollback.
    pub(super) pty_log_path: StdMutex<Option<PathBuf>>,
    /// Live wrapper control socket. Present only for live-session fanouts.
    pub(super) wrapper_socket_path: StdMutex<Option<PathBuf>>,
    /// Whether this wrapper supports the authoritative terminal handshake.
    pub(super) wrapper_authoritative: std::sync::atomic::AtomicBool,
    /// Raw-history page size in bytes (`[terminal] history_page_kb`), read once
    /// at fanout spawn. The size of each `history` attach / `term.history` page;
    /// the client pages older ranges on demand by byte offset, so this bounds a
    /// single frame, not total scrollback.
    pub(super) history_page_bytes: std::sync::atomic::AtomicU64,
    /// Repaint-dominant detector inputs: total bytes fed to the grid and total
    /// newlines / absolute cursor moves among them. codex repaints in place via
    /// absolute cursor addressing and can emit few durable newlines — its raw
    /// log has no real line-scrollback, so deep paging would ship repaint noise
    /// the client's emulator collapses anyway. claude/shell output is
    /// newline-dense and pages into genuine scrollback.
    pub(super) bytes_fed: std::sync::atomic::AtomicU64,
    newlines_fed: std::sync::atomic::AtomicU64,
    cursor_positions_fed: std::sync::atomic::AtomicU64,
    /// Passive counters for the current daemon terminal path.
    pub(super) metrics: TerminalMetrics,
}

#[derive(Default)]
pub(super) struct TerminalMetrics {
    pty_bytes_in: std::sync::atomic::AtomicU64,
    engine_parse_calls: std::sync::atomic::AtomicU64,
    engine_parse_ns: std::sync::atomic::AtomicU64,
    engine_parse_failures: std::sync::atomic::AtomicU64,
    ws_frames_out: std::sync::atomic::AtomicU64,
    ws_bytes_out: std::sync::atomic::AtomicU64,
    snapshot_count: std::sync::atomic::AtomicU64,
    snapshot_ns: std::sync::atomic::AtomicU64,
    grid_rebuild_count: std::sync::atomic::AtomicU64,
    grid_rebuild_ns: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub(super) struct TerminalMetricsSnapshot {
    pty_bytes_in: u64,
    engine_parse_calls: u64,
    engine_parse_ns: u64,
    engine_parse_failures: u64,
    ws_frames_out: u64,
    ws_bytes_out: u64,
    snapshot_count: u64,
    snapshot_ns: u64,
    grid_rebuild_count: u64,
    grid_rebuild_ns: u64,
}

impl TerminalMetrics {
    fn record_engine_parse(&self, bytes: usize, elapsed: Duration, ok: bool) {
        self.pty_bytes_in
            .fetch_add(bytes as u64, std::sync::atomic::Ordering::Relaxed);
        self.engine_parse_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.engine_parse_ns.fetch_add(
            duration_nanos_u64(elapsed),
            std::sync::atomic::Ordering::Relaxed,
        );
        if !ok {
            self.engine_parse_failures
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(super) fn record_ws_out(&self, bytes: usize) {
        self.ws_frames_out
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.ws_bytes_out
            .fetch_add(bytes as u64, std::sync::atomic::Ordering::Relaxed);
    }

    fn record_snapshot(&self, elapsed: Duration) {
        self.snapshot_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.snapshot_ns.fetch_add(
            duration_nanos_u64(elapsed),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    fn record_grid_rebuild(&self, elapsed: Duration) {
        self.grid_rebuild_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.grid_rebuild_ns.fetch_add(
            duration_nanos_u64(elapsed),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub(super) fn snapshot(&self) -> TerminalMetricsSnapshot {
        TerminalMetricsSnapshot {
            pty_bytes_in: self.pty_bytes_in.load(std::sync::atomic::Ordering::Relaxed),
            engine_parse_calls: self
                .engine_parse_calls
                .load(std::sync::atomic::Ordering::Relaxed),
            engine_parse_ns: self
                .engine_parse_ns
                .load(std::sync::atomic::Ordering::Relaxed),
            engine_parse_failures: self
                .engine_parse_failures
                .load(std::sync::atomic::Ordering::Relaxed),
            ws_frames_out: self
                .ws_frames_out
                .load(std::sync::atomic::Ordering::Relaxed),
            ws_bytes_out: self.ws_bytes_out.load(std::sync::atomic::Ordering::Relaxed),
            snapshot_count: self
                .snapshot_count
                .load(std::sync::atomic::Ordering::Relaxed),
            snapshot_ns: self.snapshot_ns.load(std::sync::atomic::Ordering::Relaxed),
            grid_rebuild_count: self
                .grid_rebuild_count
                .load(std::sync::atomic::Ordering::Relaxed),
            grid_rebuild_ns: self
                .grid_rebuild_ns
                .load(std::sync::atomic::Ordering::Relaxed),
        }
    }
}

fn duration_nanos_u64(duration: Duration) -> u64 {
    duration.as_nanos().min(u64::MAX as u128) as u64
}

/// Default raw `pty.log` page a `history` attach / `term.history` replays when
/// the client doesn't request a specific size. Overridden per session from
/// `[terminal] history_page_kb`. Bounded so one page never floods the client;
/// older history is paged on demand by byte offset.
const DEFAULT_TERM_HISTORY_BYTES: u64 = 128 * 1024;

/// Below this newline density (1 newline per N bytes) over a meaningful sample,
/// a session is repaint-dominant (full-screen TUI) and deep scrollback paging is
/// pointless. codex ≈ 0 newlines/MB, claude ≈ 11k/MB — the threshold sits in a
/// wide empty gap, so the classification is robust.
pub(super) const REPAINT_NEWLINE_STRIDE: u64 = 2048;
/// Absolute cursor-positioning above this density (1 move per N bytes), paired
/// with sparse-ish newlines, is also repaint-dominant. This catches real Codex
/// tails that happen to contain enough newlines to evade the pure newline test
/// while still being mostly `ESC[row;colH` frame repaint traffic.
const REPAINT_CURSOR_POSITION_STRIDE: u64 = 512;
const REPAINT_CURSOR_NEWLINE_STRIDE: u64 = 64;
/// Minimum bytes fed before the repaint detector will judge — don't classify a
/// session that has barely produced output.
const REPAINT_MIN_SAMPLE_BYTES: u64 = 256 * 1024;

/// Geometry the daemon terminal model uses before any client attaches. Wide
/// enough not to wrap a real TUI; the model is re-sized to the negotiated PTY
/// size as soon as a client attaches.
pub(super) const TERM_GRID_COLS: u16 = 200;
pub(super) const TERM_GRID_ROWS: u16 = 50;
// terminal panes can report tiny dimensions transiently during layout; keep the
// daemon engine useful and keep client geometry stable.
const TERM_GRID_MIN_COLS: u16 = 2;
const TERM_GRID_MIN_ROWS: u16 = 2;
pub(super) const TERM_GRID_SCROLLBACK: usize = 1000;
/// Maximum raw `pty.log` bytes replayed to rebuild the daemon-side terminal
/// grid after a daemon restart or while no terminal client was attached.
///
/// The full log can be hundreds of MB in Codex/build sessions because TUIs
/// repaint in place. The grid only needs a recent suffix to paint the current
/// screen; deep scrollback is paged separately through `term.history`.
pub(super) const TERM_GRID_PRIME_MAX_BYTES: u64 = 1024 * 1024;
pub(super) fn count_absolute_cursor_positions(bytes: &[u8]) -> u64 {
    let mut count = 0u64;
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] != 0x1b || bytes[i + 1] != b'[' {
            i += 1;
            continue;
        }
        let mut j = i + 2;
        if j < bytes.len() && bytes[j] == b'?' {
            j += 1;
        }
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
            j += 1;
        }
        if j < bytes.len() && (bytes[j] == b'H' || bytes[j] == b'f') {
            count += 1;
            i = j + 1;
        } else {
            i += 2;
        }
    }
    count
}

pub(super) fn term_engine_lock(
    engine: &StdMutex<Option<crate::terminal_engine::TerminalEngine>>,
) -> std::sync::MutexGuard<'_, Option<crate::terminal_engine::TerminalEngine>> {
    engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn sane_term_grid_size(rows: u16, cols: u16) -> (u16, u16) {
    (rows.max(TERM_GRID_MIN_ROWS), cols.max(TERM_GRID_MIN_COLS))
}

fn term_engine_size(engine: &crate::terminal_engine::TerminalEngine) -> (u16, u16) {
    engine.size()
}

pub(super) fn reset_term_engine(
    engine: &mut crate::terminal_engine::TerminalEngine,
    rows: u16,
    cols: u16,
) {
    let (rows, cols) = sane_term_grid_size(rows, cols);
    let _ = engine.reset(rows, cols);
}

pub(super) fn resize_term_engine(
    engine: &mut crate::terminal_engine::TerminalEngine,
    rows: u16,
    cols: u16,
) -> bool {
    let (rows, cols) = sane_term_grid_size(rows, cols);
    engine.resize(rows, cols)
}

fn snapshot_term_engine(
    engine: &mut crate::terminal_engine::TerminalEngine,
) -> Option<(u16, u16, Vec<u8>)> {
    engine
        .snapshot()
        .map(|snapshot| (snapshot.cols, snapshot.rows, snapshot.ansi))
}

struct WrapperTerminalStateFrame {
    cols: u16,
    rows: u16,
    ansi: Vec<u8>,
}

pub(super) fn slice_history_page(
    mut buf: Vec<u8>,
    raw_start: u64,
    end: u64,
    log_start: u64,
) -> Option<(u64, u64, Vec<u8>, bool)> {
    let start = crate::transcript::align_terminal_replay_start(&buf, raw_start, log_start);
    let trim = start.saturating_sub(raw_start) as usize;
    if trim > 0 {
        buf.drain(..trim);
    }
    if buf.is_empty() {
        return None;
    }
    let at_log_start = start == log_start;
    Some((start, end, buf, at_log_start))
}

pub(super) fn terminal_semantic_history_page(
    session_id: &str,
    until_offset: u64,
    max_bytes: u64,
) -> Option<(u64, u64, Vec<u8>, bool)> {
    let bytes = terminal_semantic_history_bytes(session_id)?;
    let len = bytes.len() as u64;
    let end = until_offset.min(len);
    if end == 0 {
        return None;
    }
    let max_bytes = max_bytes.max(1);
    let raw_start = end.saturating_sub(max_bytes);
    let page = bytes[raw_start as usize..end as usize].to_vec();
    slice_history_page(page, raw_start, end, 0)
}

pub(super) fn terminal_semantic_history_len(session_id: &str) -> u64 {
    terminal_semantic_history_bytes(session_id)
        .map(|bytes| bytes.len() as u64)
        .unwrap_or(0)
}

pub(super) fn terminal_semantic_history_cursor(session_id: &str) -> Option<u64> {
    let len = terminal_semantic_history_len(session_id);
    (len > 0).then_some(len)
}

pub(super) fn terminal_semantic_history_bytes(session_id: &str) -> Option<Vec<u8>> {
    let record = session::load_record(session_id).ok()?;
    let rows = crate::events::read_all_indexed(&record.events_path).ok()?;
    let entries = crate::turns::build_timeline(&rows, 0);
    terminal_semantic_history_bytes_from_entries(&entries)
}

pub(super) fn terminal_semantic_history_bytes_from_entries(
    entries: &[crate::turns::TimelineEntry],
) -> Option<Vec<u8>> {
    let mut out = String::new();
    for entry in entries {
        append_terminal_semantic_entry(&mut out, entry);
    }
    if out.trim().is_empty() {
        None
    } else {
        Some(out.into_bytes())
    }
}

fn append_terminal_semantic_entry(out: &mut String, entry: &crate::turns::TimelineEntry) {
    match entry.kind {
        crate::turns::TimelineKind::Message => {
            let role = match entry.role {
                crate::turns::TimelineRole::User => "user",
                crate::turns::TimelineRole::Assistant => "assistant",
                _ => "message",
            };
            append_terminal_block(out, role, entry.text.as_deref().unwrap_or(""));
        }
        crate::turns::TimelineKind::Question => {
            append_terminal_block(out, "question", entry.text.as_deref().unwrap_or(""));
            if let Some(options) = &entry.options {
                for option in options {
                    out.push_str("  - ");
                    append_terminal_text(out, option.label.trim());
                    if let Some(description) = option.description.as_deref()
                        && !description.trim().is_empty()
                    {
                        out.push_str(": ");
                        append_terminal_text(out, description.trim());
                    }
                    out.push_str(TERMINAL_LINE_ENDING);
                }
                out.push_str(TERMINAL_LINE_ENDING);
            }
        }
        crate::turns::TimelineKind::ToolCall => {
            let label = match entry.status.as_deref() {
                Some(status) if !status.is_empty() => {
                    format!(
                        "tool {} {}",
                        entry.tool.as_deref().unwrap_or("tool"),
                        status
                    )
                }
                _ => format!("tool {}", entry.tool.as_deref().unwrap_or("tool")),
            };
            append_terminal_block(out, &label, entry.args_preview.as_deref().unwrap_or(""));
        }
        crate::turns::TimelineKind::ActivityGroup => {}
        crate::turns::TimelineKind::FileChange => {
            let change = match entry.change {
                Some(crate::activity::FileChangeKind::Added) => "added",
                Some(crate::activity::FileChangeKind::Modified) => "modified",
                Some(crate::activity::FileChangeKind::Deleted) => "deleted",
                Some(crate::activity::FileChangeKind::Unknown) | None => "changed",
            };
            append_terminal_block(
                out,
                &format!("file {change}"),
                entry.path.as_deref().unwrap_or(""),
            );
        }
        crate::turns::TimelineKind::SessionDiff => {
            append_terminal_block(out, "session diff", "");
        }
        crate::turns::TimelineKind::TurnMarker
        | crate::turns::TimelineKind::Share
        | crate::turns::TimelineKind::Notice => {}
    }
}

const TERMINAL_LINE_ENDING: &str = "\r\n";

fn append_terminal_block(out: &mut String, label: &str, body: &str) {
    let body = body.trim();
    if body.is_empty() {
        out.push('[');
        append_terminal_label(out, label);
        out.push(']');
        out.push_str(TERMINAL_LINE_ENDING);
        out.push_str(TERMINAL_LINE_ENDING);
        return;
    }
    out.push('[');
    append_terminal_label(out, label);
    out.push(']');
    out.push_str(TERMINAL_LINE_ENDING);
    append_terminal_text(out, body);
    out.push_str(TERMINAL_LINE_ENDING);
    out.push_str(TERMINAL_LINE_ENDING);
}

fn append_terminal_text(out: &mut String, text: &str) {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if matches!(chars.peek(), Some('\n')) {
                    chars.next();
                }
                out.push_str(TERMINAL_LINE_ENDING);
            }
            '\n' => out.push_str(TERMINAL_LINE_ENDING),
            _ => out.push(ch),
        }
    }
}

fn append_terminal_label(out: &mut String, label: &str) {
    let mut first = true;
    for part in label.trim().split(['\r', '\n']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !first {
            out.push(' ');
        }
        out.push_str(part);
        first = false;
    }
}

impl TermState {
    pub(super) fn new(bus: broadcast::Sender<Arc<WsEvent>>) -> Self {
        TermState {
            engine: StdMutex::new(None),
            grid_sync: StdMutex::new(()),
            viewports: StdMutex::new(HashMap::new()),
            attached_clients: StdMutex::new(HashSet::new()),
            renderer_clients: StdMutex::new(HashSet::new()),
            human_input: Arc::new(crate::control::HumanInputState::default()),
            input_order: tokio::sync::Mutex::new(()),
            active: StdMutex::new(None),
            pty_size: StdMutex::new((TERM_GRID_COLS, TERM_GRID_ROWS)),
            bus,
            primed_offset: std::sync::atomic::AtomicU64::new(0),
            pty_log_path: StdMutex::new(None),
            wrapper_socket_path: StdMutex::new(None),
            wrapper_authoritative: std::sync::atomic::AtomicBool::new(false),
            history_page_bytes: std::sync::atomic::AtomicU64::new(DEFAULT_TERM_HISTORY_BYTES),
            bytes_fed: std::sync::atomic::AtomicU64::new(0),
            newlines_fed: std::sync::atomic::AtomicU64::new(0),
            cursor_positions_fed: std::sync::atomic::AtomicU64::new(0),
            metrics: TerminalMetrics::default(),
        }
    }

    /// Set the configured raw-history page size (`[terminal] history_page_kb`).
    /// Called once at fanout spawn; a zero/absent config keeps the default.
    fn set_history_page_bytes(&self, bytes: u64) {
        if bytes > 0 {
            self.history_page_bytes
                .store(bytes, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Feed raw PTY bytes into the engine. Called by the pty tailer while at
    /// least one terminal client is attached. Also feeds the repaint-dominant
    /// detector (bytes + newline counts).
    pub(super) fn feed(&self, bytes: &[u8]) {
        let newlines = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
        let cursor_positions = count_absolute_cursor_positions(bytes);
        self.bytes_fed
            .fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::SeqCst);
        self.newlines_fed
            .fetch_add(newlines, std::sync::atomic::Ordering::SeqCst);
        self.cursor_positions_fed
            .fetch_add(cursor_positions, std::sync::atomic::Ordering::SeqCst);
        let mut engine = term_engine_lock(&self.engine);
        let Some(engine) = engine.as_mut() else {
            return;
        };
        let (rows, cols) = term_engine_size(engine);
        let started = Instant::now();
        let ok = engine.feed(bytes);
        self.metrics
            .record_engine_parse(bytes.len(), started.elapsed(), ok);
        if !ok {
            reset_term_engine(engine, rows, cols);
        }
    }

    fn feed_range(&self, bytes: &[u8], end_offset: u64) {
        let _sync = self
            .grid_sync
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let start_offset = end_offset.saturating_sub(bytes.len() as u64);
        let parsed = self.primed_offset.load(std::sync::atomic::Ordering::SeqCst);
        if end_offset <= parsed {
            return;
        }
        let unseen = parsed.saturating_sub(start_offset) as usize;
        let bytes = &bytes[unseen.min(bytes.len())..];
        self.feed(bytes);
        self.primed_offset
            .store(end_offset, std::sync::atomic::Ordering::SeqCst);
    }

    pub(super) fn set_client_attached(&self, conn_id: u64, attached: bool) {
        let mut clients = self
            .attached_clients
            .lock()
            .expect("attached clients lock poisoned");
        if attached {
            clients.insert(conn_id);
        } else {
            clients.remove(&conn_id);
        }
    }

    pub(super) fn set_renderer_client(&self, conn_id: u64, attached: bool) {
        let mut clients = self
            .renderer_clients
            .lock()
            .expect("renderer clients lock poisoned");
        if attached {
            clients.insert(conn_id);
        } else {
            clients.remove(&conn_id);
            if clients.is_empty() {
                *term_engine_lock(&self.engine) = None;
            }
        }
    }

    pub(super) fn has_daemon_engine(&self) -> bool {
        term_engine_lock(&self.engine).is_some()
    }

    pub(super) fn has_attached_clients(&self) -> bool {
        !self
            .attached_clients
            .lock()
            .expect("attached clients lock poisoned")
            .is_empty()
    }

    pub(super) fn has_pending_human_input(&self) -> bool {
        self.has_attached_clients() && self.human_input.pending()
    }

    /// True once enough bytes have been seen AND newline density is so low the
    /// stream is a full-screen repaint (codex/pi/TUI) with no real line
    /// scrollback — so deep history paging would ship repaint noise the client's
    /// emulator collapses anyway. The pager uses this to cap such a session to
    /// one page instead of letting it walk MBs of cursor-addressing noise.
    pub(super) fn is_repaint_dominant(&self) -> bool {
        let bytes = self.bytes_fed.load(std::sync::atomic::Ordering::SeqCst);
        if bytes < REPAINT_MIN_SAMPLE_BYTES {
            return false;
        }
        let newlines = self.newlines_fed.load(std::sync::atomic::Ordering::SeqCst);
        let cursor_positions = self
            .cursor_positions_fed
            .load(std::sync::atomic::Ordering::SeqCst);
        let newline_sparse = newlines.saturating_mul(REPAINT_NEWLINE_STRIDE) < bytes;
        let cursor_repaint = cursor_positions.saturating_mul(REPAINT_CURSOR_POSITION_STRIDE)
            >= bytes
            && newlines.saturating_mul(REPAINT_CURSOR_NEWLINE_STRIDE) < bytes;
        newline_sparse || cursor_repaint
    }

    /// Initialize a live fanout from the owning wrapper. Pre-rollout wrappers
    /// remain on the bounded tail prime until their sessions are relaunched.
    fn prime_live_from_record(&self, record: &SessionRecord) {
        *self
            .pty_log_path
            .lock()
            .expect("pty_log_path lock poisoned") = Some(record.pty_log_path.clone());
        *self
            .wrapper_socket_path
            .lock()
            .expect("wrapper_socket_path lock poisoned") = Some(record.socket_path.clone());
        let authoritative = record
            .wrapper_protocol_version
            .is_some_and(|version| version >= crate::session::WRAPPER_PROTOCOL_TERM_ATTACH);
        self.wrapper_authoritative
            .store(authoritative, std::sync::atomic::Ordering::SeqCst);
        // idle live fanouts intentionally own no terminal engine. The wrapper
        // provides terminal state on demand.
        self.primed_offset
            .store(self.head_offset(), std::sync::atomic::Ordering::SeqCst);
    }

    fn wrapper_state(&self) -> Result<WrapperTerminalStateFrame, anyhow::Error> {
        let socket = self
            .wrapper_socket_path
            .lock()
            .expect("wrapper_socket_path lock poisoned")
            .clone()
            .context("terminal wrapper socket is unavailable")?;
        // A REST snapshot is exactly the current screen, so it never asks for
        // the retained scrollback it would immediately drop. It reads one state
        // frame and hangs up, so the live mode never comes into play.
        let mut stream =
            crate::control::open_term_attach(&socket, false, crate::control::TermLiveMode::Raw)?;
        let state = match crate::control::read_term_attach_frame(&mut stream)? {
            Some(crate::control::TermAttachFrame::State {
                cols,
                rows,
                scrollback_rows: _,
                pty_offset: _,
                ansi,
            }) => WrapperTerminalStateFrame { cols, rows, ansi },
            Some(frame) => bail!("terminal attach began with unexpected frame: {frame:?}"),
            None => bail!("terminal attach ended before state"),
        };
        match crate::control::read_term_attach_frame(&mut stream)? {
            Some(crate::control::TermAttachFrame::Ready) => {}
            Some(frame) => bail!("terminal attach state followed by unexpected frame: {frame:?}"),
            None => bail!("terminal attach ended before ready"),
        }

        Ok(state)
    }

    pub(super) fn live_rest_snapshot(&self) -> Result<TerminalSnapshotResponse, anyhow::Error> {
        let state = self.wrapper_state()?;
        let mut engine = crate::terminal_engine::TerminalEngine::new(state.rows, state.cols, 0)
            .map_err(anyhow::Error::msg)?;
        engine.feed(&state.ansi);
        Ok(engine
            .snapshot()
            .map(|snapshot| terminal_snapshot_from_engine_snapshot(snapshot, true))
            .unwrap_or(TerminalSnapshotResponse {
                cols: state.cols,
                rows: state.rows,
                screen_b64: base64_encode_redacted(&state.ansi),
                screen_text: String::new(),
                screen_rows: Vec::new(),
                scrollback_rows: Vec::new(),
                live: true,
            }))
    }

    /// Synchronously prime an archived or pre-rollout engine from pty.log.
    pub(super) fn prime_from(&self, pty_log_path: &FsPath) {
        *self
            .pty_log_path
            .lock()
            .expect("pty_log_path lock poisoned") = Some(pty_log_path.to_path_buf());
        *term_engine_lock(&self.engine) = Some(
            crate::terminal_engine::TerminalEngine::new(
                TERM_GRID_ROWS,
                TERM_GRID_COLS,
                TERM_GRID_SCROLLBACK,
            )
            .expect("create terminal engine"),
        );
        self.rebuild_grid_from_tail(pty_log_path);
    }

    pub(super) fn rebuild_grid_from_tail(&self, path: &FsPath) {
        let Ok((retained_start, len)) = crate::transcript::logical_bounds(path) else {
            return;
        };
        let started = Instant::now();
        let start = len
            .saturating_sub(TERM_GRID_PRIME_MAX_BYTES)
            .max(retained_start);
        let Ok(range) = crate::transcript::read_logical_range(path, start, len) else {
            return;
        };
        let range_end = range.end;
        let bytes = range.bytes;
        let mut engine = term_engine_lock(&self.engine);
        let Some(engine) = engine.as_mut() else {
            return;
        };
        let (rows, cols) = term_engine_size(engine);
        reset_term_engine(engine, rows, cols);
        let newlines = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
        let cursor_positions = count_absolute_cursor_positions(&bytes);
        self.bytes_fed
            .store(bytes.len() as u64, std::sync::atomic::Ordering::SeqCst);
        self.newlines_fed
            .store(newlines, std::sync::atomic::Ordering::SeqCst);
        self.cursor_positions_fed
            .store(cursor_positions, std::sync::atomic::Ordering::SeqCst);
        if !bytes.is_empty() {
            let parse_started = Instant::now();
            let ok = engine.feed(&bytes);
            self.metrics
                .record_engine_parse(bytes.len(), parse_started.elapsed(), ok);
            if !ok {
                reset_term_engine(engine, rows, cols);
            }
        }
        self.primed_offset
            .store(range_end, std::sync::atomic::Ordering::SeqCst);
        self.metrics.record_grid_rebuild(started.elapsed());
    }

    /// Current head of the append-only `pty.log` (its length in bytes).
    /// Returns 0 if no path is registered or the file is unreadable.
    pub(super) fn head_offset(&self) -> u64 {
        let Some(path) = self
            .pty_log_path
            .lock()
            .expect("pty_log_path lock poisoned")
            .clone()
        else {
            return 0;
        };
        crate::transcript::logical_bounds(&path)
            .map(|(_, head)| head)
            .unwrap_or(0)
    }

    /// Configured raw-history page size in bytes.
    pub(super) fn history_page_bytes(&self) -> u64 {
        self.history_page_bytes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Read a bounded raw `pty.log` slice ending at `until_offset` (exclusive,
    /// clamped to the log head), at most `max_bytes`. When the slice cuts into
    /// the middle of the log it is trimmed forward to the next line boundary so
    /// replay never begins mid-escape-sequence. Returns
    /// `(start_offset, end_offset, bytes, at_log_start)` — the exact byte range
    /// the bytes cover (after trimming) and whether `start_offset` reached the
    /// retained boundary (no older history remains, possibly because rotation
    /// explicitly truncated it). `None` if no path / read fails / empty.
    ///
    /// This is the one read path behind both the `history` attach (first page,
    /// `until_offset = u64::MAX`) and `term.history` (older pages,
    /// `until_offset = the client's current oldest offset`).
    pub(super) fn history_page(
        &self,
        until_offset: u64,
        max_bytes: u64,
    ) -> Option<(u64, u64, Vec<u8>, bool)> {
        let path = self
            .pty_log_path
            .lock()
            .expect("pty_log_path lock poisoned")
            .clone()?;
        let (retained_start, len) = crate::transcript::logical_bounds(&path).ok()?;
        let end = until_offset.min(len);
        if end <= retained_start {
            // A stale cursor must name the retained boundary explicitly. An
            // empty page at the caller's old offset would look like complete
            // history beginning at byte zero and silently hide rotation.
            return (retained_start > 0).then_some((
                retained_start,
                retained_start,
                Vec::new(),
                true,
            ));
        }
        let max_bytes = max_bytes.max(1);
        let raw_start = end.saturating_sub(max_bytes).max(retained_start);
        let range = crate::transcript::read_logical_range(&path, raw_start, end).ok()?;
        slice_history_page(range.bytes, range.start, range.end, retained_start)
    }

    /// Build a self-contained reset+repaint of the current engine plus its
    /// dimensions for static `term.snapshot` responses.
    pub(super) fn snapshot(&self) -> (u16, u16, Vec<u8>) {
        let started = Instant::now();
        let mut engine = term_engine_lock(&self.engine);
        let Some(engine) = engine.as_mut() else {
            return (TERM_GRID_COLS, TERM_GRID_ROWS, Vec::new());
        };
        if let Some(snapshot) = snapshot_term_engine(engine) {
            self.metrics.record_snapshot(started.elapsed());
            return snapshot;
        }
        reset_term_engine(engine, TERM_GRID_ROWS, TERM_GRID_COLS);
        let snapshot =
            snapshot_term_engine(engine).unwrap_or((TERM_GRID_COLS, TERM_GRID_ROWS, Vec::new()));
        self.metrics.record_snapshot(started.elapsed());
        snapshot
    }

    /// Select the first static `term.snapshot` payload for a non-live session.
    /// Line-oriented sessions get raw history so emulator clients own real
    /// scrollback; repaint-dominant TUIs get the clean current grid because
    /// their raw log is cursor-addressed frame noise, not useful scrollback.
    pub(super) fn initial_snapshot_payload(
        &self,
        history: bool,
        head: u64,
        grid_blob: Vec<u8>,
    ) -> (u64, u64, Vec<u8>) {
        if history
            && !self.is_repaint_dominant()
            && let Some((start, end, bytes, _)) =
                self.history_page(u64::MAX, self.history_page_bytes())
        {
            return (start, end, bytes);
        }
        (head, head, grid_blob)
    }

    /// Mark `conn_id` as the active (last-interacted) client — the one whose
    /// viewport should drive the PTY size. Returns `true` if this changed the
    /// active client, so the caller knows to renegotiate. A no-op (and `false`)
    /// when `conn_id` is already active, so the hot path (typing into the
    /// client you're already looking at) never renegotiates.
    pub(super) fn note_active(&self, conn_id: u64) -> bool {
        let mut active = self.active.lock().expect("active lock poisoned");
        if *active == Some(conn_id) {
            return false;
        }
        *active = Some(conn_id);
        true
    }

    /// Mark the cached PTY size unknown so the next renegotiation
    /// re-applies unconditionally. Used when a viewer arrives (a local attach
    /// may have sized the PTY behind our back) and when the last viewer
    /// leaves (the PTY keeps its size; nothing is sent to the wrapper).
    pub(super) fn invalidate_pty_size(&self) {
        *self.pty_size.lock().expect("pty_size lock poisoned") = (0, 0);
    }

    /// Resolve the PTY size from the active client's viewport. Returns the new
    /// `(cols, rows)` if it changed from the last negotiated size, else `None`.
    ///
    /// When no viewport remains, the PTY keeps its last size: reverting to
    /// the launch size SIGWINCHed the child into a repaint nobody watches
    /// and guaranteed the next attach resized again into a second repaint.
    /// The cache is poisoned to `(0, 0)` instead, so the next attach or
    /// focus re-applies (a redundant same-size resize is free at the
    /// wrapper, while a skipped one would strand the client).
    ///
    /// The active client drives the size. If none is set — or it just detached
    /// — and exactly one client remains, that sole viewer is promoted so it is
    /// never stuck on a departed client's geometry. With several clients and no
    /// active one we keep the current size (return `None`) and wait for an
    /// interaction (focus/keystroke) rather than guess.
    pub(super) fn recompute_size(&self) -> Option<(u16, u16)> {
        let viewports = self.viewports.lock().expect("viewports lock poisoned");
        let mut active = self.active.lock().expect("active lock poisoned");
        let next = if viewports.is_empty() {
            *active = None;
            drop(active);
            drop(viewports);
            self.invalidate_pty_size();
            return None;
        } else {
            let chosen = match *active {
                Some(c) if viewports.contains_key(&c) => Some(c),
                _ if viewports.len() == 1 => {
                    let c = *viewports.keys().next().expect("len == 1");
                    *active = Some(c);
                    Some(c)
                }
                _ => None,
            };
            // Several clients attached, none active yet: hold the current size
            // until one focuses or types.
            let c = chosen?;
            let (cols, rows) = viewports[&c];
            let (rows, cols) = sane_term_grid_size(rows, cols);
            (cols, rows)
        };
        drop(active);
        drop(viewports);
        let mut size = self.pty_size.lock().expect("pty_size lock poisoned");
        // pty_size starts at the grid default; (0,0) is the "unknown" poison
        // (see invalidate_pty_size), which no sanitized viewport can equal,
        // so a poisoned cache always re-applies the remote size.
        let prev_remote = *size;
        if next == prev_remote {
            return None;
        }
        *size = next;
        Some(next)
    }
}

/// One per live session. Owns the file-tail tasks and broadcasts decoded
/// events to subscribed WS clients.
pub(super) struct SessionFanout {
    /// current live record shared with the event tailer. artifact paths remain
    /// available for the final Zero projection when the record is archived.
    pub(super) record: Arc<StdMutex<SessionRecord>>,
    pub(super) tx: broadcast::Sender<Arc<WsEvent>>,
    pub(super) event_cursor: Arc<StdMutex<EventFileCursor>>,
    pub(super) refresh_draft: Arc<tokio::sync::Notify>,
    /// Terminal-lens grid + attach registry.
    pub(super) term: Arc<TermState>,
    pub(super) _tasks: Vec<tokio::task::JoinHandle<()>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct EventFileCursor {
    pub(super) offset: u64,
    pub(super) line_seq: u64,
}

static EVENT_CURSOR_TEMP_SEQUENCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(super) fn event_file_cursor_path(events_path: &std::path::Path) -> PathBuf {
    events_path.with_extension("timeline-cursor.json")
}

pub(super) fn load_event_file_cursor(
    events_path: &std::path::Path,
) -> Result<Option<EventFileCursor>> {
    let path = event_file_cursor_path(events_path);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse {}", path.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub(super) fn persist_event_file_cursor(
    events_path: &std::path::Path,
    cursor: EventFileCursor,
) -> Result<()> {
    let path = event_file_cursor_path(events_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let temp = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        EVENT_CURSOR_TEMP_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let json = serde_json::to_vec(&cursor).context("serialize event cursor")?;
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("create {}", temp.display()))?;
        file.write_all(&json)
            .with_context(|| format!("write {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("sync {}", temp.display()))?;
        std::fs::rename(&temp, &path).with_context(|| format!("replace {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

pub(super) fn read_event_file_cursor_suffix(
    events_path: &std::path::Path,
    cursor: EventFileCursor,
) -> Result<EventFileCursor> {
    let suffix = events::read_indexed_suffix(events_path, cursor.offset, cursor.line_seq)?;
    Ok(EventFileCursor {
        offset: suffix.end_offset,
        line_seq: suffix.end_seq,
    })
}

pub(super) fn resolve_event_file_cursor(
    events_path: &std::path::Path,
    live_cursor: Option<EventFileCursor>,
) -> Result<EventFileCursor> {
    if let Some(cursor) = live_cursor.filter(|cursor| cursor.line_seq > 0) {
        return Ok(cursor);
    }
    let persisted = load_event_file_cursor(events_path)?;
    let cursor = read_event_file_cursor_suffix(events_path, persisted.unwrap_or_default())?;
    if persisted != Some(cursor) {
        persist_event_file_cursor(events_path, cursor)?;
    }
    Ok(cursor)
}

/// Server -> client event envelope. `seq` is monotonic per session,
/// generated by the fanout. Survives WS reconnect via `cursor.json`.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum WsEvent {
    /// Forwarded line from `<id>.events.jsonl`.
    Event {
        seq: u64,
        session_id: String,
        event: Json,
    },
    /// Durable session state update. Derived from a `kind == "state"` row
    /// and enriched with the same structured question/controls shape that
    /// REST session views expose.
    #[serde(rename = "session.state")]
    SessionState {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        ts_ms: u64,
        state: crate::state::State,
        awaiting_answer: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        pending_question: Option<PendingQuestion>,
        controls: SessionControls,
    },
    /// a session's pinned human-facing identity changed.
    #[serde(rename = "session.identity")]
    SessionIdentity {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        title: String,
        slug: String,
        slug_pinned: bool,
    },
    /// Semantic activity — a tool call open/close (`remote.md` §5).
    /// Derived from an `Event::Activity` row in `events.jsonl`; forwarded
    /// as a typed frame so a client switches on `type` not on a nested
    /// payload.
    #[serde(rename = "activity.tool_call")]
    ActivityToolCall {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        source: String,
        confidence: Confidence,
        tool: String,
        args_preview: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<Json>,
    },
    /// Semantic activity — a block of assistant prose.
    #[serde(rename = "activity.assistant_message")]
    ActivityAssistantMessage {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        source: String,
        confidence: Confidence,
        text: String,
        /// Harness-reported model id that produced this message, when known.
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// True while the message is still being generated; false (or absent)
        /// for the final, persisted entry. An empty streaming snapshot clears
        /// the draft for its turn, or the current subscription if unscoped.
        /// Streaming frames are transient and never enter events.jsonl.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_streaming: bool,
    },
    /// Semantic activity — the harness is soliciting an answer.
    #[serde(rename = "activity.question")]
    ActivityQuestion {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        source: String,
        confidence: Confidence,
        prompt: String,
        options: Option<Vec<QuestionOption>>,
    },
    /// Semantic activity — a user-authored message. Either intercepted
    /// from the harness's own channel (`source` like `claude_hook`) or
    /// injected by Team Machine (`source` = `team_machine_send` /
    /// `team_machine_command` / `team_machine_answer`, see
    /// `control::record_injection`). `source` lets a client tell the two
    /// apart.
    #[serde(rename = "activity.user_message")]
    ActivityUserMessage {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        source: String,
        confidence: Confidence,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        sender: Option<crate::events::ActionActor>,
        native_session_id: Option<String>,
        message_id: Option<String>,
    },
    /// Semantic activity — a file mutation with optional unified diff.
    #[serde(rename = "activity.file_change")]
    ActivityFileChange {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        source: String,
        confidence: Confidence,
        path: String,
        change: String,
        diff: Option<String>,
        additions: Option<u64>,
        deletions: Option<u64>,
        tool_call_id: Option<String>,
        native_session_id: Option<String>,
    },
    /// Semantic activity — a cumulative harness session diff.
    #[serde(rename = "activity.session_diff")]
    ActivitySessionDiff {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        source: String,
        confidence: Confidence,
        native_session_id: String,
        files: Json,
    },
    /// A conversation turn opens. W1a row-level event — every activity
    /// emitted between this and the matching `turn.end` references its
    /// `turn_id`.
    #[serde(rename = "turn.start")]
    TurnStart {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        turn_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        native_turn_id: Option<String>,
        trigger: String,
        source: String,
    },
    /// A conversation turn closes.
    #[serde(rename = "turn.end")]
    TurnEnd {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        turn_id: String,
        status: String,
        source: String,
    },
    /// Forwarded row from `<id>.summaries.jsonl`.
    SummaryChunk {
        seq: u64,
        session_id: String,
        chunk: SummaryChunk,
    },
    /// Local dev server appeared in the daemon's scan cache.
    #[serde(rename = "local_server.started")]
    LocalServerStarted {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        server: LocalServerRecord,
    },
    /// Local dev server metadata changed without disappearing.
    #[serde(rename = "local_server.updated")]
    LocalServerUpdated {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        server: LocalServerRecord,
    },
    /// Local dev server disappeared from the daemon's scan cache.
    #[serde(rename = "local_server.stopped")]
    LocalServerStopped {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        server_id: String,
    },
    /// A session opted in to publish a browsable site (`src/sites.rs`).
    #[serde(rename = "site.exposed")]
    SiteExposed {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        site: SiteRecord,
    },
    /// An exposed site's metadata changed without disappearing.
    #[serde(rename = "site.updated")]
    SiteUpdated {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        site: SiteRecord,
    },
    /// An exposed site went away (unexposed, or its session ended).
    #[serde(rename = "site.unexposed")]
    SiteUnexposed {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        site_id: String,
    },
    /// Raw PTY bytes (base64-encoded). Clients opt in via subscribe option.
    TranscriptChunk {
        seq: u64,
        session_id: String,
        bytes_b64: String,
        #[serde(default)]
        start_offset: u64,
        #[serde(default)]
        retained_start_offset: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        history_truncated: bool,
    },
    /// Static terminal lens snapshot for non-live sessions.
    ///
    /// `start_offset` is the history cursor for
    /// `term.history { until_offset: start_offset }`: raw pty.log bytes for
    /// line-oriented sessions, or synthesized semantic-chat bytes for
    /// repaint-dominant sessions. Plain grid repaints use `start_offset == head`.
    #[serde(rename = "term.snapshot")]
    TermSnapshot {
        seq: u64,
        session_id: String,
        cols: u16,
        rows: u16,
        screen_b64: String,
        #[serde(default)]
        start_offset: u64,
        #[serde(default)]
        end_offset: u64,
    },
    /// Wrapper-authoritative O(screen) attach baseline.
    #[serde(rename = "term.state")]
    TermState {
        seq: u64,
        session_id: String,
        cols: u16,
        rows: u16,
        scrollback_rows: u64,
        pty_offset: u64,
        screen_b64: String,
    },
    /// The state baseline is installed; input and live output may now flow.
    #[serde(rename = "term.ready")]
    TermReady {
        seq: u64,
        session_id: String,
        #[serde(skip)]
        attach_token: Option<(u64, u64)>,
    },
    /// Exact live bytes from the wrapper after the ready boundary.
    #[serde(rename = "term.output")]
    TermOutput {
        seq: u64,
        session_id: String,
        bytes_b64: String,
    },
    /// One retained history chunk, newest chunk first.
    #[serde(rename = "term.scrollback")]
    TermScrollback {
        seq: u64,
        session_id: String,
        start_row: u64,
        end_row: u64,
        bytes_b64: String,
    },
    #[serde(rename = "term.scrollback.end")]
    TermScrollbackEnd { seq: u64, session_id: String },
    /// The wrapper stream ended or lost framing. Clients restart the cheap
    /// state/ready handshake instead of attempting local recovery.
    #[serde(rename = "term.stream.end")]
    TermStreamEnd {
        seq: u64,
        session_id: String,
        message: String,
    },
    /// A terminal input batch was written exactly once, or was an
    /// already-applied retransmission on the same logical input stream.
    #[serde(rename = "term.input.ack")]
    TermInputAck {
        seq: u64,
        session_id: String,
        stream_id: String,
        input_seq: u64,
    },
    /// The daemon no longer holds this logical input lane, usually because it
    /// restarted or expired an idle lane. The client must mint a new stream id,
    /// resequence its unacknowledged input from `next_input_seq`, and replay it.
    #[serde(rename = "term.input.reset")]
    TermInputReset {
        seq: u64,
        session_id: String,
        stream_id: String,
        next_input_seq: u64,
    },
    /// Terminal lens — an older history page, in reply to `term.history`.
    /// Line-oriented sessions page raw `pty.log`; repaint-dominant sessions
    /// page a plain semantic chat transcript built from events.jsonl. The
    /// client prepends `bytes_b64` to its scrollback. `start_offset..end_offset`
    /// is the covered range in that history source; `at_log_start` is true when
    /// `start_offset` reached byte 0 (no older history remains — stop paging).
    #[serde(rename = "term.history.chunk")]
    TermHistoryChunk {
        seq: u64,
        session_id: String,
        bytes_b64: String,
        start_offset: u64,
        end_offset: u64,
        at_log_start: bool,
    },
    /// Terminal lens — the PTY winsize changed (the active client's viewport
    /// now drives it). Every attached client reflows together.
    #[serde(rename = "term.resize")]
    TermResize {
        seq: u64,
        session_id: String,
        cols: u16,
        rows: u16,
    },
    /// Immediate acknowledgement for a successful client control op. Durable
    /// provenance is still recorded as `send` / `command` / `answer` rows in
    /// the session event log; this frame gives native clients the resolved
    /// text synchronously, especially for answer option selectors.
    #[serde(rename = "control.ack")]
    ControlAck {
        seq: u64,
        session_id: String,
        kind: String,
        text: String,
        enter: bool,
    },
    /// Heartbeat from the server (every ~10s) so disconnected clients are
    /// detected promptly.
    Ping { seq: u64, ts_ms: u64 },
    /// Server-side notice (errors, lifecycle).
    Notice {
        seq: u64,
        level: String,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// A mutation the client was already told had succeeded did not apply.
    ///
    /// The sync push transaction commits before the work is attempted — the
    /// engine's `MutateFn` is synchronous and runs *inside* that transaction,
    /// so it can only queue the work, never await it. That makes the success
    /// the client sees mean "queued", not "done". This frame is the only thing
    /// that ever contradicts it, so without it a rejected send is invisible:
    /// the optimistic row sits queued forever and the user's text looks eaten.
    #[serde(rename = "mutation.failed")]
    MutationFailed {
        seq: u64,
        /// Absent for mutations that target no session (the task lane).
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The id the client minted for its optimistic row, echoed so it can
        /// mark that exact row failed instead of guessing which one died.
        #[serde(skip_serializing_if = "Option::is_none")]
        client_message_id: Option<String>,
        /// Mutator name, e.g. `message|send`.
        mutation: String,
        message: String,
    },
    /// The authoritative outcome of one send, addressed to the optimistic row
    /// the client drew for it.
    ///
    /// A client cannot learn this from its own write. The sync push commits
    /// before the send is even attempted, so the success it sees means
    /// "queued", never "delivered". Nor can it wait for the message to appear
    /// in the durable chat: that row is the harness's own later re-observation
    /// of the prompt, which lags tens of seconds behind delivery, is collapsed
    /// by the write-time dedup window, is merged when a TUI coalesces two
    /// prompts into one, and never appears at all for a prompt the harness
    /// swallows (a slash command). Treating it as the acknowledgement is what
    /// left delivered messages sitting pending for the life of a session.
    ///
    /// `Delivered` rides the wrapper's own injection row rather than being
    /// emitted here, so it is stamped at the exact moment the bytes reached the
    /// PTY, is durable, and covers a held message the idle mail nudge submits
    /// minutes later. Every other status is emitted by the send decision, which
    /// is the only place that knows a message was held back or refused.
    #[serde(rename = "send.delivery")]
    SendDelivery {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        /// The id the client minted for its optimistic row. A send without one
        /// draws no row to address and never produces this frame.
        client_message_id: String,
        delivery: crate::delivery::SendDelivery,
    },
    /// User-requested attention signal. Subtle alerts stay in-app; strong alerts
    /// may also be promoted to a platform notification by the client.
    Alert {
        seq: u64,
        title: String,
        message: String,
        tier: crate::commands::alert::AlertTier,
        /// The session that raised the alert, so the app can deep-link the
        /// notification tap into that session's chat.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// Human-friendly label for that session (title or slug), so the app
        /// can show WHICH session sent the alert without a second lookup.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_label: Option<String>,
        /// Machine the alert was raised on, carried from the origin. A machine
        /// service (a fleet-loop probe, a supervisor) has no session, so this is
        /// often the only thing that names the sender.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        /// The share or question this alert announces. The app presents that
        /// item itself, so it draws no separate banner for it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
    },
    /// A pre-serialized frame forwarded verbatim — the federated terminal
    /// lens ships fully-formed, already-redacted ws frames from the owning
    /// peer (`FedClientMsg::TermStream`). Serializes as the inner value.
    #[serde(untagged)]
    #[schema(value_type = Object)]
    Raw(Json),
}

impl WsEvent {
    pub(super) fn notice(level: impl Into<String>, message: impl Into<String>) -> Arc<Self> {
        Arc::new(WsEvent::Notice {
            seq: 0,
            level: level.into(),
            message: message.into(),
            session_id: None,
        })
    }

    pub(super) fn session_notice(
        session_id: impl Into<String>,
        level: impl Into<String>,
        message: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(WsEvent::Notice {
            seq: 0,
            level: level.into(),
            message: message.into(),
            session_id: Some(session_id.into()),
        })
    }

    pub(super) fn origin_machine_id(&self) -> Option<&str> {
        match self {
            WsEvent::Event { event, .. } => event.get("machine_id").and_then(Json::as_str),
            // Federated frames arrive already stamped with the peer's id —
            // preserve it so the writer doesn't restamp with the coordinator's.
            WsEvent::Raw(frame) => frame.get("machine_id").and_then(Json::as_str),
            WsEvent::SessionState {
                origin_machine_id, ..
            }
            | WsEvent::SessionIdentity {
                origin_machine_id, ..
            }
            | WsEvent::ActivityToolCall {
                origin_machine_id, ..
            }
            | WsEvent::ActivityAssistantMessage {
                origin_machine_id, ..
            }
            | WsEvent::ActivityQuestion {
                origin_machine_id, ..
            }
            | WsEvent::ActivityUserMessage {
                origin_machine_id, ..
            }
            | WsEvent::ActivityFileChange {
                origin_machine_id, ..
            }
            | WsEvent::ActivitySessionDiff {
                origin_machine_id, ..
            }
            | WsEvent::TurnStart {
                origin_machine_id, ..
            }
            | WsEvent::TurnEnd {
                origin_machine_id, ..
            }
            | WsEvent::LocalServerStarted {
                origin_machine_id, ..
            }
            | WsEvent::LocalServerUpdated {
                origin_machine_id, ..
            }
            | WsEvent::LocalServerStopped {
                origin_machine_id, ..
            }
            | WsEvent::SiteExposed {
                origin_machine_id, ..
            }
            | WsEvent::SiteUpdated {
                origin_machine_id, ..
            }
            | WsEvent::SiteUnexposed {
                origin_machine_id, ..
            } => origin_machine_id.as_deref(),
            _ => None,
        }
    }

    pub(super) fn terminal_metrics_session_id(&self) -> Option<&str> {
        match self {
            WsEvent::TranscriptChunk { session_id, .. }
            | WsEvent::TermSnapshot { session_id, .. }
            | WsEvent::TermState { session_id, .. }
            | WsEvent::TermReady { session_id, .. }
            | WsEvent::TermOutput { session_id, .. }
            | WsEvent::TermScrollback { session_id, .. }
            | WsEvent::TermScrollbackEnd { session_id, .. }
            | WsEvent::TermStreamEnd { session_id, .. }
            | WsEvent::TermHistoryChunk { session_id, .. }
            | WsEvent::TermResize { session_id, .. } => Some(session_id),
            _ => None,
        }
    }
}

/// Board-relevant events every connected client should see live for the
/// overview/projects board, even without a per-session subscription: rolling
/// summaries (the card body) and session-state transitions (the card border /
/// status dot). The board can't subscribe to every live session — a fresh
/// subscribe replays history and would storm — so these two low-frequency event
/// types are side-channelled to the global bus instead. High-frequency streaming
/// tokens and full chat activity are deliberately NOT bridged; they stay
/// per-subscription (the open chat) so a busy board can't flood every client.
fn is_board_event(ev: &WsEvent) -> bool {
    matches!(
        ev,
        WsEvent::SummaryChunk { .. }
            | WsEvent::SessionState { .. }
            | WsEvent::SessionIdentity { .. }
    )
}

pub(super) fn subscription_allows_event(
    ev: &WsEvent,
    summary_only: bool,
    with_transcript: bool,
    term_attached: bool,
) -> bool {
    if summary_only {
        return matches!(
            ev,
            WsEvent::SummaryChunk { .. }
                | WsEvent::SessionState { .. }
                | WsEvent::SessionIdentity { .. }
                | WsEvent::Ping { .. }
                | WsEvent::Notice { .. }
        ) || (term_attached && is_terminal_lens_event(ev));
    }
    match ev {
        WsEvent::TranscriptChunk { .. } => with_transcript,
        ev if is_terminal_lens_event(ev) => term_attached,
        _ => true,
    }
}

fn is_terminal_lens_event(ev: &WsEvent) -> bool {
    matches!(
        ev,
        WsEvent::TermSnapshot { .. }
            | WsEvent::TermState { .. }
            | WsEvent::TermReady { .. }
            | WsEvent::TermOutput { .. }
            | WsEvent::TermScrollback { .. }
            | WsEvent::TermScrollbackEnd { .. }
            | WsEvent::TermStreamEnd { .. }
            | WsEvent::TermHistoryChunk { .. }
            | WsEvent::TermResize { .. }
    )
}

/// Forward a session fanout's [`is_board_event`] frames onto the daemon-wide
/// global bus (which every WS client already mirrors). Held in the fanout's task
/// set alongside the file tailers and ends when the fanout's bus closes.
fn spawn_board_bridge(
    mut rx: broadcast::Receiver<Arc<WsEvent>>,
    global_tx: broadcast::Sender<Arc<WsEvent>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if is_board_event(&ev) {
                        let _ = global_tx.send(ev);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

impl SessionFanout {
    pub(super) fn spawn(record: SessionRecord, global_tx: broadcast::Sender<Arc<WsEvent>>) -> Self {
        let (tx, _) = broadcast::channel(FANOUT_CAPACITY);
        let seq_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let initial_event_cursor = resolve_event_file_cursor(&record.events_path, None)
            .unwrap_or_else(|error| {
                tracing::warn!(
                    session_id = record.id,
                    "failed to initialize live event cursor: {error:#}"
                );
                EventFileCursor::default()
            });
        let event_cursor = Arc::new(StdMutex::new(initial_event_cursor));
        let shared_record = Arc::new(StdMutex::new(record.clone()));
        let term = Arc::new(TermState::new(tx.clone()));
        // configured history page size (read once per session; a daemon restart
        // picks up a changed value, which is how daemon config goes live anyway).
        if let Ok(engine) = crate::config_engine::runtime_global_engine() {
            term.set_history_page_bytes(engine.terminal.history_page_kb().saturating_mul(1024));
        }
        // Prime the terminal engine from the owning wrapper before the tailer
        // starts, so the first attach has a byte-exact authoritative baseline.
        term.prime_live_from_record(&record);
        let mut tasks = Vec::new();

        // board bridge — mirror this session's summaries + state transitions onto
        // the global bus so the overview/projects board is live without a
        // per-session subscription. subscribes to the fanout's own bus, so it sees
        // every tailer's frames.
        tasks.push(spawn_board_bridge(tx.subscribe(), global_tx.clone()));

        // events.jsonl tailer
        tasks.push(spawn_line_tailer(
            record.events_path.clone(),
            record.id.clone(),
            tx.clone(),
            Some(global_tx.clone()),
            seq_counter.clone(),
            TailKind::Events,
            Some((Arc::clone(&shared_record), Arc::clone(&event_cursor))),
        ));
        let refresh_draft = Arc::new(tokio::sync::Notify::new());
        if let Ok(streaming_path) = crate::paths::streaming_text_path(&record.scope, &record.id) {
            tasks.push(spawn_draft_tailer(
                streaming_path,
                record.id.clone(),
                tx.clone(),
                seq_counter.clone(),
                Arc::clone(&refresh_draft),
            ));
        }
        // summaries.jsonl tailer (best-effort path)
        if let Ok(summaries_path) = chunks::chunks_path(&record.scope, &record.id) {
            tasks.push(spawn_line_tailer(
                summaries_path,
                record.id.clone(),
                tx.clone(),
                Some(global_tx.clone()),
                seq_counter.clone(),
                TailKind::Summaries,
                None,
            ));
        }
        // pty bytes feed transcript storage and explicit history pages. Live
        // terminal frames come directly from the wrapper stream.
        tasks.push(spawn_pty_tailer(
            record.pty_log_path.clone(),
            record.id.clone(),
            tx.clone(),
            seq_counter.clone(),
            Arc::clone(&term),
        ));
        // heartbeat
        tasks.push(spawn_pinger(tx.clone(), seq_counter.clone()));

        SessionFanout {
            record: shared_record,
            tx,
            event_cursor,
            refresh_draft,
            term,
            _tasks: tasks,
        }
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<Arc<WsEvent>> {
        self.tx.subscribe()
    }
}

impl Drop for SessionFanout {
    fn drop(&mut self) {
        for task in &self._tasks {
            task.abort();
        }
    }
}

#[derive(Copy, Clone)]
pub(super) enum TailKind {
    Events,
    Summaries,
}

pub(super) type EventTailContext = (Arc<StdMutex<SessionRecord>>, Arc<StdMutex<EventFileCursor>>);

const LINE_TAIL_ACTIVE_POLL: Duration = Duration::from_millis(300);
const LINE_TAIL_IDLE_POLL: Duration = Duration::from_secs(2);
const PTY_TAIL_ACTIVE_POLL: Duration = Duration::from_millis(24);
const PTY_TAIL_IDLE_POLL: Duration = Duration::from_secs(2);

pub(super) fn next_seq(counter: &Arc<std::sync::atomic::AtomicU64>) -> u64 {
    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

pub(super) fn fanout_real_subscribers(tx: &broadcast::Sender<Arc<WsEvent>>) -> usize {
    // The board bridge owns one permanent subscription to each session fanout.
    // It is not a real per-session viewer, so do not let it keep idle tails hot.
    tx.receiver_count().saturating_sub(1)
}

fn line_tail_poll_interval(
    tx: &broadcast::Sender<Arc<WsEvent>>,
    global_tx: Option<&broadcast::Sender<Arc<WsEvent>>>,
) -> Duration {
    if fanout_real_subscribers(tx) > 0 || global_tx.is_some_and(|tx| tx.receiver_count() > 0) {
        LINE_TAIL_ACTIVE_POLL
    } else {
        LINE_TAIL_IDLE_POLL
    }
}

fn pty_tail_poll_interval(tx: &broadcast::Sender<Arc<WsEvent>>) -> Duration {
    if fanout_real_subscribers(tx) > 0 {
        PTY_TAIL_ACTIVE_POLL
    } else {
        PTY_TAIL_IDLE_POLL
    }
}

fn file_len(path: &FsPath) -> Option<u64> {
    fs::metadata(path).ok().map(|meta| meta.len())
}

/// Convert one `events.jsonl` JSON row into a [`WsEvent`].
///
/// State/activity/turn rows are re-shaped into typed frames so clients
/// switch on the frame `type` directly. Unrecognized rows are forwarded
/// verbatim as a generic `Event` frame.
pub(super) fn ws_event_for_row_with_context(
    seq: u64,
    session_id: &str,
    row: Json,
    context: Option<SessionFrameContext<'_>>,
    mut question_tracker: Option<&mut StateQuestionTracker>,
) -> Option<WsEvent> {
    let origin_machine_id = row
        .get("machine_id")
        .and_then(Json::as_str)
        .map(str::to_string);
    let activity_meta = ActivityFrameMeta::from_row(&row);
    // W1a turn lifecycle events ride at the row level — re-shape them
    // into typed `turn.start` / `turn.end` frames so a client can switch
    // on the frame type without parsing the underlying JSON.
    match row.get("kind").and_then(Json::as_str) {
        Some("turn_start") => {
            return Some(WsEvent::TurnStart {
                seq,
                session_id: session_id.to_string(),
                origin_machine_id,
                turn_id: json_str(&row, "turn_id"),
                native_turn_id: json_optional_string(&row, "native_turn_id"),
                trigger: json_str(&row, "trigger"),
                source: json_str(&row, "source"),
            });
        }
        Some("turn_end") => {
            return Some(WsEvent::TurnEnd {
                seq,
                session_id: session_id.to_string(),
                origin_machine_id,
                turn_id: json_str(&row, "turn_id"),
                status: json_str(&row, "status"),
                source: json_str(&row, "source"),
            });
        }
        Some("state") => {
            return Some(session_state_ws_event(
                seq,
                session_id,
                origin_machine_id,
                &row,
                context,
                question_tracker.as_deref_mut(),
            ));
        }
        // The wrapper writes this row the instant a send's bytes reach the PTY,
        // so a send that named a client row becomes that row's delivery
        // acknowledgement. One that named none has no row to address and stays
        // a generic event.
        Some("send") => {
            if let Some(client_message_id) = json_optional_string(&row, "message_id") {
                return Some(WsEvent::SendDelivery {
                    seq,
                    session_id: session_id.to_string(),
                    origin_machine_id,
                    client_message_id,
                    delivery: crate::delivery::SendDelivery::Delivered,
                });
            }
        }
        Some("send_outcome") => {
            let client_message_id = json_optional_string(&row, "message_id")?;
            let delivery = serde_json::from_value(row.get("delivery")?.clone()).ok()?;
            return Some(WsEvent::SendDelivery {
                seq,
                session_id: session_id.to_string(),
                origin_machine_id,
                client_message_id,
                delivery,
            });
        }
        _ => {}
    }
    if row.get("kind").and_then(Json::as_str) == Some("activity") {
        match row.get("type").and_then(Json::as_str) {
            Some("tool_call") => {
                let tool = json_str(&row, "tool");
                if crate::activity::is_question_tool(&tool) {
                    if let Some(question) = session::pending_question_from_question_tool_preview(
                        &json_str(&row, "args_preview"),
                    ) {
                        if let Some(tracker) = question_tracker.as_mut() {
                            tracker.pending_question = Some(question.clone());
                        }
                        return Some(WsEvent::ActivityQuestion {
                            seq,
                            session_id: session_id.to_string(),
                            origin_machine_id,
                            turn_id: activity_meta.turn_id,
                            source: activity_meta.source,
                            confidence: activity_meta.confidence,
                            prompt: question.prompt,
                            options: question.options,
                        });
                    }
                    return None;
                }
                return Some(WsEvent::ActivityToolCall {
                    seq,
                    session_id: session_id.to_string(),
                    origin_machine_id,
                    turn_id: activity_meta.turn_id,
                    source: activity_meta.source,
                    confidence: activity_meta.confidence,
                    tool,
                    args_preview: json_str(&row, "args_preview"),
                    status: json_str(&row, "status"),
                    result: row.get("result").cloned(),
                });
            }
            Some("assistant_message") => {
                return Some(WsEvent::ActivityAssistantMessage {
                    seq,
                    session_id: session_id.to_string(),
                    origin_machine_id,
                    turn_id: activity_meta.turn_id,
                    source: activity_meta.source,
                    confidence: activity_meta.confidence,
                    text: json_str(&row, "text"),
                    model: row.get("model").and_then(Json::as_str).map(str::to_string),
                    // events.jsonl only ever holds final, persisted messages.
                    is_streaming: false,
                });
            }
            Some("question") => {
                let prompt = json_str(&row, "prompt");
                let options = question_options_from_json(row.get("options"));
                if let Some(tracker) = question_tracker.as_mut() {
                    let trimmed = prompt.trim();
                    if !trimmed.is_empty() {
                        tracker.pending_question = Some(PendingQuestion {
                            prompt: trimmed.to_string(),
                            options: options.clone(),
                            approval: row.get("approval").and_then(Json::as_bool).unwrap_or(false),
                            ..Default::default()
                        });
                    }
                }
                return Some(WsEvent::ActivityQuestion {
                    seq,
                    session_id: session_id.to_string(),
                    origin_machine_id,
                    turn_id: activity_meta.turn_id,
                    source: activity_meta.source,
                    confidence: activity_meta.confidence,
                    prompt,
                    options,
                });
            }
            Some("user_message") => {
                let (text, parsed_sender) =
                    crate::turns::format_agent_mail_text(json_str(&row, "text"));
                let sender = row
                    .get("sender")
                    .and_then(|value| {
                        serde_json::from_value::<crate::events::ActionActor>(value.clone()).ok()
                    })
                    .or(parsed_sender);
                return Some(WsEvent::ActivityUserMessage {
                    seq,
                    session_id: session_id.to_string(),
                    origin_machine_id,
                    turn_id: activity_meta.turn_id,
                    source: activity_meta.source,
                    confidence: activity_meta.confidence,
                    text,
                    sender,
                    native_session_id: json_optional_string(&row, "session_id"),
                    message_id: json_optional_string(&row, "message_id"),
                });
            }
            Some("file_change") => {
                return Some(WsEvent::ActivityFileChange {
                    seq,
                    session_id: session_id.to_string(),
                    origin_machine_id,
                    turn_id: activity_meta.turn_id,
                    source: activity_meta.source,
                    confidence: activity_meta.confidence,
                    path: json_str(&row, "path"),
                    change: json_str(&row, "change"),
                    diff: json_optional_string(&row, "diff"),
                    additions: row.get("additions").and_then(Json::as_u64),
                    deletions: row.get("deletions").and_then(Json::as_u64),
                    tool_call_id: json_optional_string(&row, "tool_call_id"),
                    native_session_id: json_optional_string(&row, "session_id"),
                });
            }
            Some("session_diff") => {
                return Some(WsEvent::ActivitySessionDiff {
                    seq,
                    session_id: session_id.to_string(),
                    origin_machine_id,
                    turn_id: activity_meta.turn_id,
                    source: activity_meta.source,
                    confidence: activity_meta.confidence,
                    native_session_id: json_str(&row, "session_id"),
                    files: row
                        .get("files")
                        .cloned()
                        .unwrap_or_else(|| Json::Array(vec![])),
                });
            }
            _ => {}
        }
    }
    Some(WsEvent::Event {
        seq,
        session_id: session_id.to_string(),
        event: row,
    })
}

#[derive(Clone, Copy)]
pub(super) struct SessionFrameContext<'a> {
    pub(super) record: &'a SessionRecord,
    pub(super) live: bool,
    pub(super) local: bool,
}

#[derive(Default)]
pub(super) struct StateQuestionTracker {
    pub(super) pending_question: Option<PendingQuestion>,
}

fn session_state_ws_event(
    seq: u64,
    session_id: &str,
    origin_machine_id: Option<String>,
    row: &Json,
    context: Option<SessionFrameContext<'_>>,
    question_tracker: Option<&mut StateQuestionTracker>,
) -> WsEvent {
    let ts_ms = row
        .get("ts_ms")
        .and_then(Json::as_u64)
        .unwrap_or_else(events::now_ms);
    let state = row
        .get("state")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .or_else(|| context.map(|ctx| ctx.record.state))
        .unwrap_or(crate::state::State::Running);
    let awaiting_answer = row
        .get("awaiting_answer")
        .and_then(Json::as_bool)
        .or_else(|| context.map(|ctx| ctx.record.awaiting_answer))
        .unwrap_or(false);
    let prompt = row
        .get("question")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(str::to_string);
    let tracked_question = question_tracker
        .as_ref()
        .and_then(|tracker| tracker.pending_question.clone());
    let allow_context_pending_question = question_tracker.is_none();
    let pending_question = pending_question_for_state_row(
        awaiting_answer,
        prompt,
        tracked_question,
        context,
        allow_context_pending_question,
    );
    if let Some(tracker) = question_tracker {
        tracker.pending_question = if awaiting_answer {
            pending_question.clone()
        } else {
            None
        };
    }
    let controls = controls_for_state(
        session_id,
        state,
        awaiting_answer,
        &pending_question,
        context,
    );
    WsEvent::SessionState {
        seq,
        session_id: session_id.to_string(),
        origin_machine_id,
        ts_ms,
        state,
        awaiting_answer,
        pending_question,
        controls,
    }
}

fn pending_question_for_state_row(
    awaiting_answer: bool,
    prompt: Option<String>,
    tracked_question: Option<PendingQuestion>,
    context: Option<SessionFrameContext<'_>>,
    allow_context_pending_question: bool,
) -> Option<PendingQuestion> {
    if !awaiting_answer {
        return None;
    }
    if let Some(prompt) = prompt {
        if let Some(tracked) = tracked_question.as_ref()
            && question_prompts_match(&prompt, &tracked.prompt)
        {
            return Some(PendingQuestion {
                prompt,
                ..tracked.clone()
            });
        }
        if allow_context_pending_question
            && let Some(record) = context.map(|ctx| ctx.record)
            && let Some(existing) = record.pending_question.as_ref()
            && question_prompts_match(&prompt, &existing.prompt)
        {
            return Some(PendingQuestion {
                prompt,
                ..existing.clone()
            });
        }
        return Some(PendingQuestion {
            prompt,
            ..Default::default()
        });
    }
    tracked_question.or_else(|| {
        allow_context_pending_question.then(|| {
            context
                .filter(|ctx| ctx.record.awaiting_answer)
                .and_then(|ctx| ctx.record.pending_question.clone())
        })?
    })
}

fn controls_for_state(
    session_id: &str,
    state: crate::state::State,
    awaiting_answer: bool,
    pending_question: &Option<PendingQuestion>,
    context: Option<SessionFrameContext<'_>>,
) -> SessionControls {
    let loaded_record = if context.is_none() {
        session::load_record(session_id).ok()
    } else {
        None
    };
    let (record, live, local) = if let Some(record) = loaded_record.as_ref() {
        (record, session::is_record_live(record), true)
    } else if let Some(context) = context {
        let live = if context.local {
            session::is_record_live(context.record)
        } else {
            context.live
        };
        (context.record, live, context.local)
    } else {
        return fallback_controls();
    };
    let mut projected = record.clone();
    projected.state = state;
    projected.awaiting_answer = awaiting_answer;
    projected.pending_question = pending_question.clone();
    session_controls(&projected, live, local)
}

fn fallback_controls() -> SessionControls {
    SessionControls {
        send: false,
        command: false,
        answer: false,
        answer_options: false,
        terminal: false,
        stop: false,
    }
}

fn question_prompts_match(left: &str, right: &str) -> bool {
    left.trim() == right.trim()
}

struct ActivityFrameMeta {
    turn_id: Option<String>,
    source: String,
    confidence: Confidence,
}

impl ActivityFrameMeta {
    fn from_row(row: &Json) -> Self {
        ActivityFrameMeta {
            turn_id: json_optional_string(row, "turn_id"),
            source: json_str_or(row, "source", "unknown"),
            confidence: row
                .get("confidence")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_default(),
        }
    }
}

fn json_str(value: &Json, key: &str) -> String {
    json_str_or(value, key, "")
}

fn json_str_or(value: &Json, key: &str, default: &str) -> String {
    value
        .get(key)
        .and_then(Json::as_str)
        .unwrap_or(default)
        .to_string()
}

fn json_optional_string(value: &Json, key: &str) -> Option<String> {
    value.get(key).and_then(Json::as_str).map(str::to_string)
}

pub(super) fn spawn_draft_tailer(
    path: PathBuf,
    session_id: String,
    tx: broadcast::Sender<Arc<WsEvent>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    refresh: Arc<tokio::sync::Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tail = crate::activity::streaming_text::DraftTail::default();
        let mut published_turn = None;
        let mut refresh_requested = false;
        loop {
            if fanout_real_subscribers(&tx) == 0 {
                tail = Default::default();
                published_turn = None;
                refresh_requested = tokio::select! {
                    () = refresh.notified() => true,
                    () = time::sleep(LINE_TAIL_IDLE_POLL) => false,
                };
                continue;
            }
            let draft = match tail.read(&path) {
                Ok(Some(draft)) => {
                    published_turn.clone_from(&draft.turn_id);
                    Some(draft)
                }
                // the producer retires the draft. raw event positions can
                // advance independently while the rollout is projected.
                Ok(None) if tail.current().is_none() => {
                    let turn_id = published_turn.take();
                    (turn_id.is_some() || refresh_requested).then(|| {
                        crate::activity::streaming_text::Draft {
                            turn_id,
                            ..Default::default()
                        }
                    })
                }
                Ok(None) if refresh_requested => tail.current().cloned(),
                _ => None,
            };
            if let Some(draft) = draft {
                let _ = tx.send(Arc::new(WsEvent::ActivityAssistantMessage {
                    seq: next_seq(&seq),
                    session_id: session_id.clone(),
                    origin_machine_id: None,
                    turn_id: draft.turn_id,
                    source: "streaming".to_string(),
                    confidence: Confidence::BestEffort,
                    text: draft.text,
                    model: draft.model,
                    is_streaming: true,
                }));
            }
            refresh_requested = tokio::select! {
                () = refresh.notified() => true,
                () = time::sleep(LINE_TAIL_ACTIVE_POLL) => false,
            };
        }
    })
}

pub(super) fn spawn_line_tailer(
    path: PathBuf,
    session_id: String,
    tx: broadcast::Sender<Arc<WsEvent>>,
    global_tx: Option<broadcast::Sender<Arc<WsEvent>>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    kind: TailKind,
    event_context: Option<EventTailContext>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut state_question_tracker = StateQuestionTracker::default();
        // event history is replayed explicitly for each subscriber. the live
        // tail starts at the durable cursor so a daemon restart does not parse
        // and broadcast every historical row again.
        let initial_cursor = event_context
            .as_ref()
            .map(|(_, cursor)| *cursor.lock().expect("event cursor lock poisoned"))
            .unwrap_or_default();
        let mut offset = initial_cursor.offset;
        let mut line = Vec::new();
        // For `TailKind::Events`: the raw 1-based JSONL line seq, counting
        // every newline-terminated line (incl. blanks) from the start of
        // the file — the same cursor `read_all_indexed` / `/timeline` use.
        // Stamping it on each frame gives one seq space end to end, so the
        // append-only client store keys snapshot, replay, and live deltas
        // by the same `evt-{seq}` id (`plans/chat-overhaul.md` §3.1).
        let mut line_seq = initial_cursor.line_seq;
        loop {
            let Some(size) = file_len(&path) else {
                if tx.receiver_count() == 0 && offset == 0 {
                    // No subscribers yet AND no file — keep waiting.
                }
                time::sleep(line_tail_poll_interval(&tx, global_tx.as_ref())).await;
                continue;
            };
            if size < offset {
                // file truncated/recreated — restart the line seq too.
                offset = 0;
                line_seq = 0;
                if let Some((_, cursor)) = &event_context {
                    *cursor.lock().expect("event cursor lock poisoned") =
                        EventFileCursor::default();
                }
            }
            if size > offset {
                let _ = visit_log_lines(&path, &mut offset, size, &mut line, |line| {
                    // Every newline-terminated line advances the raw
                    // line seq, blanks included — so it stays aligned
                    // with `read_all_indexed` / `last_seq`.
                    line_seq += 1;
                    if line.is_empty() {
                        return;
                    }
                    match kind {
                        TailKind::Events => {
                            if let Ok(value) = serde_json::from_str::<Json>(line) {
                                let record = event_context.as_ref().map(|(record, _)| {
                                    record.lock().expect("fanout record lock poisoned")
                                });
                                let context = record.as_ref().map(|record| SessionFrameContext {
                                    record,
                                    live: true,
                                    local: true,
                                });
                                let Some(ev) = ws_event_for_row_with_context(
                                    line_seq,
                                    &session_id,
                                    value,
                                    context,
                                    Some(&mut state_question_tracker),
                                ) else {
                                    return;
                                };
                                let _ = tx.send(Arc::new(ev));
                            }
                        }
                        TailKind::Summaries => {
                            if let Ok(chunk) = serde_json::from_str::<SummaryChunk>(line) {
                                let ev = WsEvent::SummaryChunk {
                                    seq: next_seq(&seq),
                                    session_id: session_id.clone(),
                                    chunk,
                                };
                                let _ = tx.send(Arc::new(ev));
                            }
                        }
                    }
                });
                if line.capacity() > 64 * 1024 {
                    line = Vec::new();
                }
                if let Some((_, cursor)) = &event_context {
                    *cursor.lock().expect("event cursor lock poisoned") =
                        EventFileCursor { offset, line_seq };
                }
            }
            time::sleep(line_tail_poll_interval(&tx, global_tx.as_ref())).await;
        }
    })
}

fn spawn_pty_tailer(
    path: PathBuf,
    session_id: String,
    tx: broadcast::Sender<Arc<WsEvent>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    term: Arc<TermState>,
) -> tokio::task::JoinHandle<()> {
    // Start tailing from the grid's primed offset (see `SessionFanout::
    // spawn`): the grid was synchronously fed the existing pty.log before
    // this task spawned, so we must not re-feed those bytes.
    let start_offset = term.primed_offset.load(std::sync::atomic::Ordering::SeqCst);
    tokio::spawn(async move {
        let mut offset: u64 = start_offset;
        let mut was_idle = false;
        // appends, truncation and rotation all move the log's inode, length or
        // mtime, so an unmoved log since the last handled read has no new bytes.
        let mut handled: Option<(u64, u64, Option<std::time::SystemTime>)> = None;
        loop {
            let daemon_rendering = term.has_daemon_engine();
            let has_subscribers = fanout_real_subscribers(&tx) > 0;
            if !daemon_rendering && !has_subscribers {
                was_idle = true;
                time::sleep(PTY_TAIL_IDLE_POLL).await;
                continue;
            }
            let seen = std::fs::metadata(&path).ok().map(|meta| {
                use std::os::unix::fs::MetadataExt;
                (meta.ino(), meta.len(), meta.modified().ok())
            });
            if !was_idle && seen.is_some() && seen == handled {
                time::sleep(pty_tail_poll_interval(&tx)).await;
                continue;
            }
            // One layout per iteration, not two. This loop runs every
            // `PTY_TAIL_ACTIVE_POLL` (24 ms) for every watched session, and the
            // size check plus the range read used to resolve the layout
            // separately — two manifest reads, two stats, and two JSON parses
            // each, in the hottest loop in the daemon. Resolving once bounds the
            // iteration to a single resolution and makes the bytes and the
            // bounds it is measured against come from one generation.
            let Ok(layout) = crate::transcript::layout(&path) else {
                time::sleep(pty_tail_poll_interval(&tx)).await;
                continue;
            };
            let (retained_start, size) = layout.bounds();
            if std::mem::take(&mut was_idle) {
                offset = if daemon_rendering {
                    term.primed_offset.load(std::sync::atomic::Ordering::SeqCst)
                } else {
                    offset
                        .max(size.saturating_sub(DEFAULT_TERM_HISTORY_BYTES))
                        .max(retained_start)
                };
            }
            let stale = offset < retained_start || size < offset;
            let read_start = if stale {
                size.saturating_sub(TERM_GRID_PRIME_MAX_BYTES)
                    .max(retained_start)
            } else {
                offset
            };
            let mut advanced = size <= read_start;
            let mut next_offset = size;
            if size > read_start
                && let Ok(range) = layout.read_range(&path, read_start, size)
            {
                let range_end = range.end;
                let slice = range.bytes;
                if daemon_rendering {
                    if stale {
                        term.rebuild_grid_from_tail(&path);
                    } else {
                        term.feed_range(&slice, range_end);
                    }
                }
                if has_subscribers {
                    // transcript.chunk — the denoised firehose lens.
                    let _ = tx.send(Arc::new(WsEvent::TranscriptChunk {
                        seq: next_seq(&seq),
                        session_id: session_id.clone(),
                        bytes_b64: base64_encode_redacted(&slice),
                        start_offset: range.start,
                        retained_start_offset: retained_start,
                        history_truncated: stale,
                    }));
                }
                next_offset = range_end;
                advanced = true;
            }
            if advanced {
                offset = next_offset;
                handled = seen;
            } else {
                handled = None;
            }
            // adaptive cadence: when a real client is watching this session
            // (terminal lens / conversation), poll fast so keystroke echo feels
            // immediate; when idle, fall back to a lazy poll (the grid is
            // re-primed from the file on attach, so no snapshot latency is lost).
            // gating on real subscribers keeps the hot engine loop off idle
            // sessions — the board bridge alone must NOT count as a watcher.
            time::sleep(pty_tail_poll_interval(&tx)).await;
        }
    })
}

fn spawn_pinger(
    tx: broadcast::Sender<Arc<WsEvent>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            time::sleep(Duration::from_secs(10)).await;
            if fanout_real_subscribers(&tx) == 0 {
                continue;
            }
            let _ = tx.send(Arc::new(WsEvent::Ping {
                seq: next_seq(&seq),
                ts_ms: events::now_ms(),
            }));
        }
    })
}

pub(super) async fn read_range(path: &FsPath, start: u64, end: u64) -> Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
    let mut file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("open {}", path.display()))?;
    file.seek(SeekFrom::Start(start)).await?;
    let to_read = end.saturating_sub(start) as usize;
    let mut buf = vec![0_u8; to_read];
    file.read_exact(&mut buf).await?;
    Ok(buf)
}

fn visit_log_lines(
    path: &FsPath,
    offset: &mut u64,
    end: u64,
    line: &mut Vec<u8>,
    mut visit: impl FnMut(&str),
) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(*offset))?;
    let mut reader = BufReader::new(file.take(end - *offset));
    loop {
        line.clear();
        let read = reader.read_until(b'\n', line)?;
        let Some(body) = line.strip_suffix(b"\n") else {
            return Ok(());
        };
        *offset += read as u64;
        visit(&String::from_utf8_lossy(body));
    }
}

pub(super) fn split_lines(text: &str) -> Vec<(usize, &str)> {
    // Returns (byte-end-of-line, line-without-trailing-\n).
    // Lines without a trailing newline are not yielded — caller keeps the
    // remainder in `leftover`.
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    for i in 0..bytes.len() {
        if bytes[i] == b'\n' {
            let end = i + 1;
            out.push((end, &text[start..i]));
            start = end;
        }
    }
    out
}

pub(super) fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 2 < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = bytes[i + 1] as u32;
        let b2 = bytes[i + 2] as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(ALPHABET[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push('=');
    }
    out
}

pub(super) fn base64_encode_redacted(bytes: &[u8]) -> String {
    let (redacted, _) = crate::redaction::redact_bytes_counted(bytes);
    base64_encode(&redacted)
}

pub(super) struct RedactedJsonResponse(pub(super) Vec<u8>);

impl IntoResponse for RedactedJsonResponse {
    fn into_response(self) -> axum::response::Response {
        ([(header::CONTENT_TYPE, "application/json")], self.0).into_response()
    }
}

pub(super) fn redact_json_response<T: Serialize>(
    value: &T,
) -> Result<RedactedJsonResponse, ApiError> {
    crate::redaction::redact_to_json_bytes(value)
        .map(RedactedJsonResponse)
        .map_err(ApiError::from_serde)
}

pub(super) fn redact_response<T>(value: T) -> Result<T, ApiError>
where
    T: Serialize + DeserializeOwned,
{
    crate::redaction::redact_json(value).map_err(ApiError::from_serde)
}

pub(super) fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let mut buf: u32 = 0;
    let mut bits = 0u8;
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    for byte in input.bytes().filter(|b| !b" \n\r\t".contains(b)) {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => bail!("invalid base64 byte 0x{byte:02x}"),
        } as u32;
        buf = (buf << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// Subscribe a UI connection to a remote (peer-mirrored) session's
/// [`RemoteFanout`]. Coordinator-only. Replays the coordinator's bounded
/// in-memory history, then streams new frames. Returns `Some(())` if a remote
/// fanout existed.
pub(super) async fn subscribe_remote(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &mut HashMap<String, Subscription>,
) -> Option<()> {
    let remote = {
        let map = state.remote_fanouts.read().await;
        map.get(session).cloned()
    }?;
    let (mut rx, replay) = remote.subscribe();
    let out_tx_clone = out_tx.clone();
    let sid = session.to_string();
    for event in replay {
        if out_tx.send(event).await.is_err() {
            return None;
        }
    }
    let mut forwarder_actor = actor.clone();
    let forwarder_state = state.clone();
    let handle = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    // re-authorized per event for the same reason the local
                    // forwarder is: a client that subscribes and then goes
                    // quiet is never re-checked by the connection's main loop.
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
                    match out_tx_clone.try_send(ev) {
                        Ok(()) => {}
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                            tracing::warn!("ws client outbound full for remote {sid}; dropping");
                            break;
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    // Remote sessions have no terminal lens (no local PTY) — install a
    // dummy TermState so the Subscription type is satisfied; it is never
    // exercised because remote sessions reject `term.attach` upstream.
    let (dummy_bus, _) = broadcast::channel(1);
    subs.insert(
        session.to_string(),
        Subscription {
            handle,
            forward_events: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            wrapper_stream: Arc::new(StdMutex::new(None)),
            wrapper_stream_scope: AttachScope::new(),
            wrapper_scrollback_task: Arc::new(StdMutex::new(None)),
            term_viewport_registered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            with_transcript: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            summary_only: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            term: Arc::new(TermState::new(dummy_bus)),
        },
    );
    Some(())
}

/// Load the selected remote conversation through the enrolled sidecar. The
/// owner supplies the bounded history and live frames; Zero remains the GUI's
/// durable read model, just as it is for a local session.
#[allow(clippy::too_many_arguments)]
pub(super) async fn subscribe_cloud_conversation(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    summary_only: bool,
    forward_events: bool,
    out_tx: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    subs: &mut HashMap<String, Subscription>,
) -> Option<()> {
    let summary_only = Arc::new(std::sync::atomic::AtomicBool::new(summary_only));
    let forward_events = Arc::new(std::sync::atomic::AtomicBool::new(forward_events));
    let summary_flag = summary_only.clone();
    let forward_flag = forward_events.clone();
    let state = state.clone();
    let mut actor = actor.clone();
    let sid = session.to_string();
    let out = out_tx.clone();
    let handle = tokio::spawn(async move {
        let result = stream_remote_conversation(
            &state,
            &mut actor,
            &sid,
            &out,
            &summary_flag,
            &forward_flag,
        )
        .await;
        if let Err(error) = result {
            let _ = out
                .send(WsEvent::session_notice(
                    &sid,
                    "error",
                    error.client_message(),
                ))
                .await;
        }
    });
    let (dummy_bus, _) = broadcast::channel(1);
    subs.insert(
        session.to_string(),
        Subscription {
            handle,
            forward_events,
            wrapper_stream: Arc::new(StdMutex::new(None)),
            wrapper_stream_scope: AttachScope::new(),
            wrapper_scrollback_task: Arc::new(StdMutex::new(None)),
            term_viewport_registered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            with_transcript: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            summary_only,
            term: Arc::new(TermState::new(dummy_bus)),
        },
    );
    Some(())
}

async fn mirror_remote_conversation(
    state: &AppState,
    actor: &crate::authorization::Actor,
    session: &str,
    since_seq: u64,
) -> Result<u64, ApiError> {
    let timeline: crate::turns::Timeline = fetch_remote_session(
        state, actor, session, crate::fleet::CapabilityFetchKind::SessionTimeline,
        serde_json::json!({ "since_seq": since_seq, "limit": (since_seq == 0).then_some(crate::projection::MESSAGE_MIRROR_WINDOW) }),
        crate::fleet::MAX_FETCH_BODY_BYTES,
    ).await?;
    let (items, entries): (Vec<_>, Vec<_>) = timeline
        .entries
        .into_iter()
        .partition(|entry| crate::projection::is_timeline_item(entry.kind));
    if !state
        .sync_writer
        .write_timeline_entries_for_session(session, &entries, Some(&items))
        .await
    {
        return Err(ApiError::internal("remote conversation mirror failed"));
    }
    Ok(timeline.next_seq)
}

async fn stream_remote_conversation(
    state: &AppState,
    actor: &mut crate::authorization::Actor,
    session: &str,
    out: &tokio::sync::mpsc::Sender<Arc<WsEvent>>,
    summary_only: &std::sync::atomic::AtomicBool,
    forward_events: &std::sync::atomic::AtomicBool,
) -> Result<(), ApiError> {
    let mut cursor = mirror_remote_conversation(state, actor, session, 0).await?;
    let mut reopened = false;
    loop {
        let bridge = crate::fleet::Client::new(state.fleet_registry.clone())
            .open(&crate::fleet::CapabilityOpenRequest {
                version: crate::fleet::VERSION,
                deadline_ms: session::now_ms().saturating_add(15_000),
                target: remote_capability_target(state, session).await?,
                kind: crate::fleet::CapabilityOpenKind::Conversation,
            })
            .await
            .map_err(fleet_error_to_api)?;
        let (mut socket, _) = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(&bridge.bridge.url),
        )
        .await
        .map_err(|_| ApiError::internal("conversation bridge connection timed out"))?
        .map_err(|_| ApiError::internal("conversation bridge connection failed"))?;
        socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::json!({
                "op": "subscribe", "session": session, "since_seq": cursor, "summary_only": false,
            })
            .to_string()
            .into(),
        ))
        .await
        .map_err(|_| ApiError::internal("conversation subscribe failed"))?;
        let renew_in = bridge
            .bridge
            .stream_expires_at_ms
            .saturating_sub(session::now_ms())
            .saturating_sub(1_000);
        if renew_in == 0 {
            return Err(ApiError::internal(
                "conversation capability expired before attachment",
            ));
        }
        let renew_at = tokio::time::Instant::now() + Duration::from_millis(renew_in);
        let mut dirty = false;
        let mut mirror_at = tokio::time::Instant::now() + FEDERATED_MIRROR_INTERVAL;
        loop {
            let message = tokio::select! {
                _ = tokio::time::sleep_until(renew_at) => {
                    if !forwarder_still_authorized(state, actor, session, out).await { return Ok(()); }
                    cursor = mirror_remote_conversation(state, actor, session, cursor).await?;
                    let _ = socket.close(None).await;
                    break;
                }
                message = socket.next() => message,
                _ = tokio::time::sleep_until(mirror_at), if dirty => {
                    if !forwarder_still_authorized(state, actor, session, out).await { return Ok(()); }
                    cursor = mirror_remote_conversation(state, actor, session, cursor).await?;
                    dirty = false;
                    mirror_at = tokio::time::Instant::now() + FEDERATED_MIRROR_INTERVAL;
                    continue;
                }
            };
            let message = match message {
                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(Some(frame))))
                    if u16::from(frame.code) == 1008 =>
                {
                    return Err(ApiError::internal("remote conversation stream refused"));
                }
                None
                | Some(Err(_))
                | Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => {
                    if reopened {
                        return Err(ApiError::internal(
                            "remote conversation stream ended after reopening",
                        ));
                    }
                    if !forwarder_still_authorized(state, actor, session, out).await {
                        return Ok(());
                    }
                    // one bounded reopen repairs a transient owner/carrier close. the
                    // delta catches the gap before resubscribing from the durable cursor.
                    cursor = mirror_remote_conversation(state, actor, session, cursor).await?;
                    reopened = true;
                    break;
                }
                Some(Ok(message)) => message,
            };
            let tokio_tungstenite::tungstenite::Message::Text(text) = message else {
                continue;
            };
            let frame: Json = serde_json::from_str(&text).map_err(ApiError::from_serde)?;
            if frame.get("session_id").and_then(Json::as_str) != Some(session) {
                return Err(ApiError::internal("conversation stream session mismatch"));
            }
            if !forwarder_still_authorized(state, actor, session, out).await {
                return Ok(());
            }
            let kind = frame.get("type").and_then(Json::as_str).unwrap_or("");
            // keep this classification aligned with sessionSocketProtocol.ts.
            if (kind.starts_with("activity.")
                && frame.get("is_streaming").and_then(Json::as_bool) != Some(true))
                || kind.starts_with("turn.")
                || kind == "event"
            {
                dirty = true;
            }
            let summary = matches!(
                kind,
                "summary_chunk" | "session.state" | "session.identity" | "notice"
            );
            if forward_events.load(std::sync::atomic::Ordering::SeqCst)
                && (!summary_only.load(std::sync::atomic::Ordering::SeqCst) || summary)
                && out.send(Arc::new(WsEvent::Raw(frame))).await.is_err()
            {
                return Ok(());
            }
        }
    }
}
