use super::*;

pub(super) const FANOUT_CAPACITY: usize = 256;
pub(super) const TERMINAL_INPUT_STREAM_LIMIT: usize = 256;
pub(super) const TERMINAL_INPUT_STREAM_TTL_MS: u64 = 30 * 60 * 1000;

pub(super) struct TerminalInputStreamState {
    pub(super) last_seq: u64,
    pub(super) touched_at_ms: u64,
}

/// terminal-lens state for one session. the wrapper owns the live libghostty state and streams it to attached clients; the daemon negotiates winsize here: a PTY has one size, so the last interacted (focused or typing) client drives it and a background phone never shrinks the desktop view.
pub(super) struct TermState {
    pub(super) engine: StdMutex<Option<crate::terminal_engine::TerminalEngine>>,
    grid_sync: StdMutex<()>,
    pub(super) viewports: StdMutex<HashMap<u64, (u16, u16)>>,
    /// clients that explicitly attached the wrapper terminal stream. safe-send uses this, not bare viewport registration, so a passive mobile PiP cannot reroute chat messages into pending mail.
    pub(super) attached_clients: StdMutex<HashSet<u64>>,
    pub(super) renderer_clients: StdMutex<HashSet<u64>>,
    /// human-origin terminal bytes forming a non-empty unsubmitted input buffer; attachment alone is passive and safe-send holds only on this state.
    pub(super) human_input: Arc<crate::control::HumanInputState>,
    /// orders accepted keystrokes with safe-send's final input check and PTY injection; without one lane async control writes can reorder.
    pub(super) input_order: tokio::sync::Mutex<()>,
    pub(super) active: StdMutex<Option<u64>>,
    /// last PTY size we asked `tm _session` to adopt. `(0, 0)` means unknown (viewers left, or a local attach sized the PTY), so the next attach or focus re-applies; a redundant same-size resize is free at the wrapper (no SIGWINCH) while a skipped one strands the client.
    pty_size: StdMutex<(u16, u16)>,
    pub(super) bus: broadcast::Sender<Arc<WsEvent>>,
    /// pty.log byte offset the grid was primed up to at fanout spawn; the tailer resumes here so it neither re-feeds nor skips bytes.
    pub(super) primed_offset: std::sync::atomic::AtomicU64,
    pub(super) pty_log_path: StdMutex<Option<PathBuf>>,
    pub(super) wrapper_socket_path: StdMutex<Option<PathBuf>>,
    pub(super) wrapper_authoritative: std::sync::atomic::AtomicBool,
    /// raw-history page size (`[terminal] history_page_kb`), read once at fanout spawn; bounds a single frame, not total scrollback.
    pub(super) history_page_bytes: std::sync::atomic::AtomicU64,
    /// repaint-dominant detector inputs: bytes fed and newlines / absolute cursor moves among them. codex repaints in place and emits few durable newlines, so deep paging would ship repaint noise; claude/shell output is newline-dense and pages into real scrollback.
    pub(super) bytes_fed: std::sync::atomic::AtomicU64,
    newlines_fed: std::sync::atomic::AtomicU64,
    cursor_positions_fed: std::sync::atomic::AtomicU64,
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

const DEFAULT_TERM_HISTORY_BYTES: u64 = 128 * 1024;

/// below this newline density a session over a meaningful sample is repaint-dominant (full-screen TUI) and deep paging is pointless; codex ≈ 0 newlines/MB, claude ≈ 11k/MB, so the threshold sits in a wide empty gap.
pub(super) const REPAINT_NEWLINE_STRIDE: u64 = 2048;
/// absolute cursor-positioning above this density, with sparse newlines, is also repaint-dominant: catches Codex tails with enough newlines to evade the pure newline test.
const REPAINT_CURSOR_POSITION_STRIDE: u64 = 512;
const REPAINT_CURSOR_NEWLINE_STRIDE: u64 = 64;
const REPAINT_MIN_SAMPLE_BYTES: u64 = 256 * 1024;

/// geometry before any client attaches: wide enough not to wrap a real TUI; resized to the negotiated PTY size on attach.
pub(super) const TERM_GRID_COLS: u16 = 200;
pub(super) const TERM_GRID_ROWS: u16 = 50;
// terminal panes can report tiny dimensions transiently during layout; keep the engine useful and client geometry stable.
const TERM_GRID_MIN_COLS: u16 = 2;
const TERM_GRID_MIN_ROWS: u16 = 2;
pub(super) const TERM_GRID_SCROLLBACK: usize = 1000;
/// max raw `pty.log` bytes replayed to rebuild the grid after a restart or with no client attached: the full log can be hundreds of MB since TUIs repaint in place, and the grid only needs a recent suffix; deep scrollback pages through `term.history`.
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
        crate::turns::TimelineKind::Plan => {
            let steps: Vec<String> = entry
                .steps
                .iter()
                .flatten()
                .map(|step| {
                    let mark = match step.status {
                        crate::activity::PlanStepStatus::Done => 'x',
                        crate::activity::PlanStepStatus::Active => '>',
                        crate::activity::PlanStepStatus::Pending => ' ',
                    };
                    format!("[{mark}] {}", step.title)
                })
                .collect();
            append_terminal_block(out, "plan", &steps.join("\n"));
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

    fn set_history_page_bytes(&self, bytes: u64) {
        if bytes > 0 {
            self.history_page_bytes
                .store(bytes, std::sync::atomic::Ordering::SeqCst);
        }
    }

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

    /// true once enough bytes are seen and newline density is so low the stream is a full-screen repaint with no real scrollback, so the pager caps it to one page instead of walking MBs of cursor-addressing noise.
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

    /// pre-rollout wrappers remain on the bounded tail prime until relaunched.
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
        // a REST snapshot is exactly the current screen: it never asks for retained scrollback it would drop, reads one state frame and hangs up.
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

    pub(super) fn history_page_bytes(&self) -> u64 {
        self.history_page_bytes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// read a bounded raw `pty.log` slice ending at `until_offset` (exclusive, clamped to head), at most `max_bytes`. a slice cutting into the log is trimmed forward to the next line boundary so replay never starts mid-escape-sequence. returns `(start, end, bytes, at_log_start)` for the range covered after trimming; the one read path behind the `history` attach and `term.history`.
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
            // a stale cursor must name the retained boundary explicitly: an empty page at the old offset would look like complete history from byte zero and hide rotation.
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

    /// line-oriented sessions get raw history so emulator clients own real scrollback; repaint-dominant TUIs get the clean current grid, since their raw log is frame noise.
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

    /// mark `conn_id` as the active (last-interacted) client; true only when it changed, so typing into the already-active client never renegotiates.
    pub(super) fn note_active(&self, conn_id: u64) -> bool {
        let mut active = self.active.lock().expect("active lock poisoned");
        if *active == Some(conn_id) {
            return false;
        }
        *active = Some(conn_id);
        true
    }

    pub(super) fn invalidate_pty_size(&self) {
        *self.pty_size.lock().expect("pty_size lock poisoned") = (0, 0);
    }

    /// resolve the PTY size from the active client's viewport; returns the new size only if it changed. with no viewport left the PTY keeps its size (reverting SIGWINCHed the child into a repaint nobody watches) and the cache is poisoned to `(0, 0)`. if no client is active and exactly one remains it is promoted; with several and none active keep the current size and wait for an interaction.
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
            let c = chosen?;
            let (cols, rows) = viewports[&c];
            let (rows, cols) = sane_term_grid_size(rows, cols);
            (cols, rows)
        };
        drop(active);
        drop(viewports);
        let mut size = self.pty_size.lock().expect("pty_size lock poisoned");
        // `(0,0)` is the unknown poison (see invalidate_pty_size), which no sanitized viewport equals, so a poisoned cache always re-applies.
        let prev_remote = *size;
        if next == prev_remote {
            return None;
        }
        *size = next;
        Some(next)
    }
}

pub(super) struct SessionFanout {
    pub(super) record: Arc<StdMutex<SessionRecord>>,
    pub(super) tx: broadcast::Sender<Arc<WsEvent>>,
    pub(super) event_cursor: Arc<StdMutex<EventFileCursor>>,
    /// a to-do list or helper changed since the last fold. an open chat gets neither as a live frame, so the fold must not wait out its interval.
    pub(super) fold_now: Arc<std::sync::atomic::AtomicBool>,
    pub(super) refresh_draft: Arc<tokio::sync::Notify>,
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
    crate::paths::read_json_opt(&path)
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

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum WsEvent {
    Event {
        seq: u64,
        session_id: String,
        event: Json,
    },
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
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// true while the message is still being generated; an empty streaming snapshot clears the draft for its turn. streaming frames are transient and never enter events.jsonl.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_streaming: bool,
    },
    /// the one line a working agent is thinking about; empty when it stops. never in events.jsonl.
    Thinking {
        seq: u64,
        session_id: String,
        text: String,
    },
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
    /// a user-authored message, either intercepted from the harness (`source` like `claude_hook`) or injected by Team Machine (`team_machine_send`/`_command`/`_answer`, see `control::record_injection`).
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
    SummaryChunk {
        seq: u64,
        session_id: String,
        chunk: SummaryChunk,
    },
    #[serde(rename = "local_server.started")]
    LocalServerStarted {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        server: LocalServerRecord,
    },
    #[serde(rename = "local_server.updated")]
    LocalServerUpdated {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        server: LocalServerRecord,
    },
    #[serde(rename = "local_server.stopped")]
    LocalServerStopped {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        server_id: String,
    },
    #[serde(rename = "site.exposed")]
    SiteExposed {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        site: SiteRecord,
    },
    #[serde(rename = "site.updated")]
    SiteUpdated {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        site: SiteRecord,
    },
    #[serde(rename = "site.unexposed")]
    SiteUnexposed {
        seq: u64,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        site_id: String,
    },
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
    /// static terminal lens snapshot for non-live sessions. `start_offset` is the history cursor for `term.history { until_offset }`: raw pty.log bytes for line-oriented sessions, synthesized chat bytes for repaint-dominant ones; plain grid repaints use `start_offset == head`.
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
    #[serde(rename = "term.ready")]
    TermReady {
        seq: u64,
        session_id: String,
        #[serde(skip)]
        attach_token: Option<(u64, u64)>,
    },
    #[serde(rename = "term.output")]
    TermOutput {
        seq: u64,
        session_id: String,
        bytes_b64: String,
    },
    #[serde(rename = "term.scrollback")]
    TermScrollback {
        seq: u64,
        session_id: String,
        start_row: u64,
        end_row: u64,
        bytes_b64: String,
    },
    #[serde(rename = "term.scrollback.end")]
    TermScrollbackEnd {
        seq: u64,
        session_id: String,
    },
    #[serde(rename = "term.stream.end")]
    TermStreamEnd {
        seq: u64,
        session_id: String,
        message: String,
    },
    #[serde(rename = "term.input.ack")]
    TermInputAck {
        seq: u64,
        session_id: String,
        stream_id: String,
        input_seq: u64,
    },
    /// the daemon no longer holds this input lane (restart or idle expiry): the client mints a new stream id, resequences unacknowledged input from `next_input_seq`, and replays it.
    #[serde(rename = "term.input.reset")]
    TermInputReset {
        seq: u64,
        session_id: String,
        stream_id: String,
        next_input_seq: u64,
    },
    /// an older history page in reply to `term.history`: raw `pty.log` for line-oriented sessions, a plain chat transcript built from events.jsonl for repaint-dominant ones. `at_log_start` is true when `start_offset` reached byte 0.
    #[serde(rename = "term.history.chunk")]
    TermHistoryChunk {
        seq: u64,
        session_id: String,
        bytes_b64: String,
        start_offset: u64,
        end_offset: u64,
        at_log_start: bool,
    },
    #[serde(rename = "term.resize")]
    TermResize {
        seq: u64,
        session_id: String,
        cols: u16,
        rows: u16,
    },
    /// immediate acknowledgement for a successful control op; durable provenance is still the `send`/`command`/`answer` rows, and this gives native clients the resolved text synchronously.
    #[serde(rename = "control.ack")]
    ControlAck {
        seq: u64,
        session_id: String,
        kind: String,
        text: String,
        enter: bool,
    },
    Ping {
        seq: u64,
        ts_ms: u64,
    },
    Notice {
        seq: u64,
        level: String,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// a mutation the client was told succeeded did not apply: the sync push commits before the work is attempted, so success only means "queued". this frame is the only thing that contradicts it; without it a rejected send is invisible and the user's text looks eaten.
    #[serde(rename = "mutation.failed")]
    MutationFailed {
        seq: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        client_message_id: Option<String>,
        mutation: String,
        message: String,
    },
    /// the authoritative outcome of one send, addressed to the client's optimistic row. a client cannot learn this from its own write (success means "queued"), nor from the durable chat row, which is the harness's later re-observation: it lags, is deduped or merged, and never appears for a swallowed slash command. `Delivered` rides the wrapper's own injection row, stamped when bytes reached the PTY and covering a held message the idle nudge submits later; every other status is emitted by the send decision.
    #[serde(rename = "send.delivery")]
    SendDelivery {
        seq: u64,
        session_id: String,
        #[serde(skip_serializing)]
        origin_machine_id: Option<String>,
        client_message_id: String,
        delivery: crate::delivery::SendDelivery,
    },
    Alert {
        seq: u64,
        title: String,
        message: String,
        tier: crate::commands::alert::AlertTier,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_label: Option<String>,
        /// machine the alert was raised on; a machine service has no session, so this is often the only thing naming the sender.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
    },
    /// a pre-serialized frame forwarded verbatim: the federated terminal lens ships already-redacted ws frames from the owning peer.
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

/// board-relevant events every client sees live without a per-session subscription: rolling summaries and session-state transitions. a fresh subscribe replays history and would storm, so only these two low-frequency types ride the global bus; streaming tokens and chat activity stay per-subscription.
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
        let fold_now = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let term = Arc::new(TermState::new(tx.clone()));
        if let Ok(engine) = crate::config_engine::runtime_global_engine() {
            term.set_history_page_bytes(engine.terminal.history_page_kb().saturating_mul(1024));
        }
        term.prime_live_from_record(&record);
        let mut tasks = Vec::new();

        tasks.push(spawn_board_bridge(tx.subscribe(), global_tx.clone()));

        tasks.push(spawn_line_tailer(
            record.events_path.clone(),
            record.id.clone(),
            tx.clone(),
            Some(global_tx.clone()),
            seq_counter.clone(),
            TailKind::Events,
            Some((
                Arc::clone(&shared_record),
                Arc::clone(&event_cursor),
                Arc::clone(&fold_now),
            )),
        ));
        let refresh_draft = Arc::new(tokio::sync::Notify::new());
        if let Ok(streaming_path) = crate::paths::streaming_text_path(&record.scope, &record.id) {
            tasks.push(spawn_draft_tailer(
                streaming_path,
                crate::activity::thought::file(&record.events_path),
                record.id.clone(),
                tx.clone(),
                seq_counter.clone(),
                Arc::clone(&refresh_draft),
            ));
        }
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
        tasks.push(spawn_pty_tailer(
            record.pty_log_path.clone(),
            record.id.clone(),
            tx.clone(),
            seq_counter.clone(),
            Arc::clone(&term),
        ));
        tasks.push(spawn_pinger(tx.clone(), seq_counter.clone()));

        SessionFanout {
            record: shared_record,
            tx,
            event_cursor,
            fold_now,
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

pub(super) type EventTailContext = (
    Arc<StdMutex<SessionRecord>>,
    Arc<StdMutex<EventFileCursor>>,
    Arc<std::sync::atomic::AtomicBool>,
);

const LINE_TAIL_ACTIVE_POLL: Duration = Duration::from_millis(300);
const LINE_TAIL_IDLE_POLL: Duration = Duration::from_secs(2);
const PTY_TAIL_ACTIVE_POLL: Duration = Duration::from_millis(24);
const PTY_TAIL_IDLE_POLL: Duration = Duration::from_secs(2);

pub(super) fn next_seq(counter: &Arc<std::sync::atomic::AtomicU64>) -> u64 {
    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

pub(super) fn fanout_real_subscribers(tx: &broadcast::Sender<Arc<WsEvent>>) -> usize {
    // the board bridge holds one permanent subscription to each fanout and is not a real viewer, so it must not keep idle tails hot.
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
        // the wrapper writes this row the instant a send's bytes reach the PTY, so a send naming a client row becomes that row's delivery acknowledgement; one naming none stays a generic event.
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
    thought_path: PathBuf,
    session_id: String,
    tx: broadcast::Sender<Arc<WsEvent>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    refresh: Arc<tokio::sync::Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tail = crate::activity::streaming_text::DraftTail::default();
        let mut published_turn = None;
        let mut published_thought = String::new();
        let mut refresh_requested = false;
        loop {
            if fanout_real_subscribers(&tx) == 0 {
                tail = Default::default();
                published_turn = None;
                published_thought.clear();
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
            let thought = std::fs::read_to_string(&thought_path).unwrap_or_default();
            if refresh_requested || thought != published_thought {
                let _ = tx.send(Arc::new(WsEvent::Thinking {
                    seq: next_seq(&seq),
                    session_id: session_id.clone(),
                    text: thought.clone(),
                }));
                published_thought = thought;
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
        // event history is replayed explicitly per subscriber; the live tail starts at the durable cursor so a restart does not rebroadcast every historical row.
        let initial_cursor = event_context
            .as_ref()
            .map(|(_, cursor, _)| *cursor.lock().expect("event cursor lock poisoned"))
            .unwrap_or_default();
        let mut offset = initial_cursor.offset;
        let mut line = Vec::new();
        // the raw 1-based JSONL line seq counts every newline-terminated line including blanks, the same cursor `read_all_indexed` and `/timeline` use, so snapshot, replay and live deltas share one `evt-{seq}` id space.
        let mut line_seq = initial_cursor.line_seq;
        loop {
            let Some(size) = file_len(&path) else {
                time::sleep(line_tail_poll_interval(&tx, global_tx.as_ref())).await;
                continue;
            };
            if size < offset {
                offset = 0;
                line_seq = 0;
                if let Some((_, cursor, _)) = &event_context {
                    *cursor.lock().expect("event cursor lock poisoned") =
                        EventFileCursor::default();
                }
            }
            if size > offset {
                let _ = visit_log_lines(&path, &mut offset, size, &mut line, |line| {
                    line_seq += 1;
                    if line.is_empty() {
                        return;
                    }
                    match kind {
                        TailKind::Events => {
                            if let Ok(value) = serde_json::from_str::<Json>(line) {
                                if let Some((_, _, fold_now)) = &event_context
                                    && (value["type"] == "plan"
                                        || value["tool"]
                                            .as_str()
                                            .is_some_and(crate::activity::stands_alone))
                                {
                                    fold_now.store(true, std::sync::atomic::Ordering::Release);
                                }
                                let record = event_context.as_ref().map(|(record, _, _)| {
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
                if let Some((_, cursor, _)) = &event_context {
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
    // tail from the grid's primed offset: the grid was already fed the existing pty.log, so those bytes must not be fed again.
    let start_offset = term.primed_offset.load(std::sync::atomic::Ordering::SeqCst);
    tokio::spawn(async move {
        let mut offset: u64 = start_offset;
        let mut was_idle = false;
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
            // one layout per iteration: this loop runs every 24 ms per watched session, and resolving the layout twice cost two manifest reads, stats and JSON parses in the hottest loop in the daemon; once also ties the bytes to the bounds they are measured against.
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
            // poll fast when a real client watches (keystroke echo feels immediate) and lazily when idle, since the grid is re-primed on attach; the board bridge alone must not count as a watcher.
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
    // remote sessions have no terminal lens; a dummy TermState satisfies the Subscription type and is never used because `term.attach` is rejected upstream.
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
