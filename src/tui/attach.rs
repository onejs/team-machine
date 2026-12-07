use std::collections::VecDeque;
use std::fs;
#[cfg(not(test))]
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::net::Shutdown;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, channel, sync_channel};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use crossterm::terminal;
use futures::{SinkExt, StreamExt};
use serde_json::{Value as Json, json};
use tokio::sync::mpsc;
use tokio_tungstenite::{
    connect_async, connect_async_with_config,
    tungstenite::{Message as TungsteniteMessage, client::IntoClientRequest},
};

use crate::control::{self, TermAttachFrame};
use crate::terminal_engine::TerminalEngine;

const TMUX_PREFIX: u8 = 0x02; // Ctrl+B
const TMUX_DETACH_TIMEOUT: Duration = Duration::from_millis(900);
const FUNCTION_KEY_TIMEOUT: Duration = Duration::from_millis(100);
/// How long an idle terminal reader waits before rechecking shutdown and the
/// pending Ctrl+B prefix. Keystrokes wake it immediately, so this never sits
/// in front of one.
const IDLE_INPUT_WAIT: Duration = Duration::from_millis(100);
const DAEMON_RECONNECT_DELAY: Duration = Duration::from_millis(250);
/// A quiet attach paints the next change immediately. A burst of output
/// collapses into one paint per frame so a flood does not re-snapshot the grid
/// on every byte. The wrapper's own screen clients keep their slower cadence.
const ATTACH_PAINT_COALESCE: Duration = Duration::from_millis(8);
/// Bound on one terminal handshake. Healthy bridges answer in tens of
/// milliseconds and loaded ones in a few seconds; past this the bridge is
/// wedged and the attach must fail (or fall back) instead of hanging past
/// all user input.
const TERMINAL_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Patient connect timeout for the single retry on fast-first
/// federation/daemon paths. The initial 800ms attempt fails under load
/// while the route itself is healthy.
const DAEMON_RETRY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const FALLBACK_COLS: u16 = 132;
const FALLBACK_ROWS: u16 = 40;
/// Rows of this attach's viewport moved per wheel notch.
const LOCAL_SCROLL_ROWS_PER_WHEEL: isize = 3;
const ATTACH_MOUSE_RESET: &[u8] = b"\x1b[?9l\x1b[?1000l\x1b[?1001l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l";
/// let the terminal convert wheel movement on attach's alternate screen into
/// legacy cursor sequences. mouse reporting stays off, so ordinary drag is
/// native text selection and the pointer remains a text cursor.
const ATTACH_ALTERNATE_SCROLL: &[u8] = b"\x1b[?1007h";
/// force Ghostty's AppKit view back to an I-beam. A transient pointer update
/// can leave the view showing an arrow while the terminal model already says
/// `text`; sending `text` alone is then deduplicated before it reaches AppKit.
const ATTACH_MOUSE_SHAPE_RESET: &[u8] = b"\x1b]22;default\x1b\\\x1b]22;text\x1b\\";

enum AttachInput {
    Bytes(Vec<u8>),
    Status,
    Detach,
}

enum AttachConnectionExit {
    Stop,
    Reconnect,
    Error(String),
}

enum LocalAttachEvent {
    Frame(TermAttachFrame),
    Scroll(isize),
    Status(String),
    Error(String),
    End,
}

#[derive(Debug, PartialEq, Eq)]
enum LocalAttachInput {
    Bytes(Vec<u8>),
    ScrollPage(isize),
    ScrollRows(isize),
}

struct RawModeGuard;

impl RawModeGuard {
    fn enable() -> Self {
        terminal::enable_raw_mode().ok();
        Self
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        terminal::disable_raw_mode().ok();
    }
}

struct AttachSignalGuard {
    #[cfg(unix)]
    registrations: Vec<signal_hook::SigId>,
}

impl AttachSignalGuard {
    fn install(done: &Arc<AtomicBool>) -> Result<Self> {
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGHUP, SIGTERM};

            let registrations = [SIGTERM, SIGHUP]
                .into_iter()
                .map(|signal| signal_hook::flag::register(signal, Arc::clone(done)))
                .collect::<io::Result<Vec<_>>>()
                .context("install attach signal handlers")?;
            Ok(Self { registrations })
        }
        #[cfg(not(unix))]
        {
            let _ = done;
            Ok(Self {})
        }
    }
}

impl Drop for AttachSignalGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        for registration in self.registrations.drain(..) {
            signal_hook::low_level::unregister(registration);
        }
    }
}

struct AttachScreen<W: Write> {
    writer: W,
    title_pushed: bool,
}

// set kitty's disambiguate and report-event flags on the outer terminal.
// besides preserving shift+enter, the event annotation distinguishes a real
// arrow key from the legacy cursor sequence synthesized by alternate-scroll.
// setting is idempotent across viewport repaints, unlike pushing onto the stack.
const KITTY_KEYBOARD_SET: &[u8] = b"\x1b[=3u";

impl<W: Write> AttachScreen<W> {
    fn enter(writer: W, title: &str) -> Result<Self> {
        let mut screen = Self {
            writer,
            title_pushed: false,
        };
        crate::pty::push_terminal_title(&mut screen.writer, title)?;
        screen.title_pushed = true;
        screen.writer.write_all(b"\x1b[?1049h\x1b[H\x1b[2J")?;
        screen.writer.write_all(ATTACH_MOUSE_RESET)?;
        screen.writer.write_all(ATTACH_ALTERNATE_SCROLL)?;
        screen.writer.write_all(ATTACH_MOUSE_SHAPE_RESET)?;
        screen.writer.flush()?;
        Ok(screen)
    }

    fn writer(&mut self) -> &mut W {
        &mut self.writer
    }
}

fn write_working_directory_marker(writer: &mut impl Write, cwd: &Path) -> io::Result<()> {
    writer.write_all(b"\x1b]7;file://")?;
    for byte in cwd.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'-' | b'_' | b'~') {
            writer.write_all(&[byte])?;
        } else {
            write!(writer, "%{byte:02X}")?;
        }
    }
    writer.write_all(b"\x07")
}

/// paint one already-rendered viewport without resetting or switching the
/// outer terminal's screen buffer. attach owns its alternate screen for the
/// whole connection. a full terminal rehydration begins with RIS and may
/// return a real terminal to its primary buffer, where every wheel repaint
/// becomes another page in the caller's scrollback — so baselines install
/// into the view's engine and only snapshots reach the outer terminal.
///
/// wrapped in synchronized output (DECSET 2026): each paint is a full repaint,
/// and the screen formatter clears synchronized output, so replace every
/// nested release with a new hold and release only after the authoritative
/// cursor is set. terminals that do not implement the private mode ignore the
/// sequences.
fn install_terminal_snapshot(stdout: &mut impl Write, snapshot: &[u8]) -> io::Result<()> {
    const SYNC_ON: &[u8] = b"\x1b[?2026h";
    const SYNC_OFF: &[u8] = b"\x1b[?2026l";

    stdout.write_all(SYNC_ON)?;
    let mut remaining = snapshot;
    while let Some(release) = remaining
        .windows(SYNC_OFF.len())
        .position(|window| window == SYNC_OFF)
    {
        stdout.write_all(&remaining[..release])?;
        stdout.write_all(SYNC_ON)?;
        remaining = &remaining[release + SYNC_OFF.len()..];
    }
    stdout.write_all(remaining)?;
    // the outer terminal belongs to the attached human, not the child tui.
    // any mouse-reporting mode makes ghostty give clicks to the application,
    // clears native selection, and changes the text cursor to a pointer. clear
    // every reporting mode after the replayed frame, then use alternate-scroll
    // to receive the wheel without claiming the mouse.
    stdout.write_all(ATTACH_MOUSE_RESET)?;
    stdout.write_all(ATTACH_ALTERNATE_SCROLL)?;
    stdout.write_all(ATTACH_MOUSE_SHAPE_RESET)?;
    stdout.write_all(KITTY_KEYBOARD_SET)?;
    if let Ok(cwd) = std::env::current_dir() {
        write_working_directory_marker(stdout, &cwd)?;
    }
    stdout.write_all(SYNC_OFF)?;
    stdout.flush()
}

impl<W: Write> Drop for AttachScreen<W> {
    fn drop(&mut self) {
        // raw PTY replay can enable the worker's input protocols on the outer
        // terminal. disable the known harness modes before returning to the
        // parent shell, restore its text cursor, then leave attach's alternate
        // screen.
        let _ = self.writer.write_all(crate::pty::TERMINAL_MODE_RESET);
        let _ = self.writer.write_all(ATTACH_MOUSE_SHAPE_RESET);
        let _ = self.writer.write_all(b"\x1b[0m\x1b[?2026l\x1b[?1049l");
        if self.title_pushed {
            let _ = crate::pty::pop_terminal_title(&mut self.writer);
        }
        let _ = self.writer.flush();
    }
}

fn scrollback_budget() -> usize {
    crate::config_engine::TerminalSettings::default()
        .scrollback_mb()
        .saturating_mul(1024 * 1024)
        .try_into()
        .unwrap_or(usize::MAX)
}

/// Put a rebuilt engine back where the user had scrolled. The new engine
/// starts at the tail; `offset` is rows above that tail.
fn pin_scrollback(engine: &mut TerminalEngine, offset: usize) -> usize {
    let available = engine
        .scrollback_state()
        .map(|state| state.rows)
        .unwrap_or(0);
    let offset = offset.min(available);
    if offset > 0 {
        engine.scroll_viewport(-(offset as isize));
    }
    offset
}

fn current_viewport() -> (u16, u16) {
    terminal::size()
        .ok()
        .filter(|(cols, rows)| *cols > 0 && *rows > 0)
        .unwrap_or((FALLBACK_COLS, FALLBACK_ROWS))
}

/// The client-local terminal model behind every `tm attach`, local and remote.
/// It owns the outer alternate screen, rebuilds the wrapper's retained
/// scrollback from backfill chunks, feeds live output through a Ghostty engine,
/// and paints snapshot repaints — so the wheel and page keys scroll retained
/// history on every attach route instead of reaching the child.
struct AttachView<W: Write> {
    screen: AttachScreen<W>,
    session_id: String,
    title: String,
    next_title_refresh: Instant,
    status: Option<(String, Instant)>,
    initial_state: Option<(u16, u16, Vec<u8>)>,
    history: Vec<(u64, u64, Vec<u8>)>,
    /// Child bytes since the baseline. A splice rebuilds the engine from
    /// history plus these bytes, so live output during the backfill is not
    /// dropped and is not applied twice.
    live_since_baseline: Vec<u8>,
    pending_output: Vec<u8>,
    pending_scroll: isize,
    pending_resize: Option<(u16, u16)>,
    /// Viewport the user is actually showing. The baseline size stays in
    /// `initial_state`; a splice starts there and then resizes to this.
    viewport: Option<(u16, u16)>,
    engine: Option<TerminalEngine>,
    /// Kept so a byte that arrives before the baseline still has somewhere
    /// to be painted. The real engine exists as soon as the baseline does.
    preview: Option<TerminalEngine>,
    scroll_offset: usize,
    /// Set once history has been spliced for good. Further chunks are
    /// ignored and live bytes stay only in the engine.
    history_closed: bool,
    dirty: bool,
    last_render: Instant,
}

impl<W: Write> AttachView<W> {
    fn new(screen: AttachScreen<W>, session_id: &str, title: String) -> Self {
        Self {
            screen,
            session_id: session_id.to_string(),
            title,
            next_title_refresh: Instant::now() + crate::pty::LOCAL_TERMINAL_TITLE_POLL,
            status: None,
            initial_state: None,
            history: Vec::new(),
            live_since_baseline: Vec::new(),
            pending_output: Vec::new(),
            pending_scroll: 0,
            pending_resize: None,
            viewport: None,
            engine: None,
            preview: None,
            scroll_offset: 0,
            history_closed: false,
            dirty: false,
            last_render: Instant::now(),
        }
    }

    fn install_initial(&mut self, cols: u16, rows: u16, ansi: Vec<u8>) -> io::Result<()> {
        // The wheel has to work the moment the screen paints. History is
        // spliced in front of this baseline later; waiting for it left the
        // viewport unable to scroll for the whole backfill, which on a deep
        // session never finished before the user gave up.
        let mut engine =
            TerminalEngine::new(rows, cols, scrollback_budget()).map_err(io::Error::other)?;
        engine.feed(&ansi);
        let pending = std::mem::take(&mut self.pending_output);
        if !pending.is_empty() {
            engine.feed(&pending);
            self.live_since_baseline.extend_from_slice(&pending);
        }
        self.viewport = Some((cols, rows));
        if let Some((cols, rows)) = self.pending_resize.take() {
            engine.resize(rows, cols);
            self.viewport = Some((cols, rows));
        }
        let snapshot = engine.snapshot().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "render initial local attach viewport",
            )
        })?;
        install_terminal_snapshot(self.screen.writer(), &snapshot.ansi)?;
        crate::pty::write_terminal_title(self.screen.writer(), &self.title)?;
        self.engine = Some(engine);
        self.preview = None;
        self.initial_state = Some((cols, rows, ansi));
        self.history_closed = false;
        self.last_render = Instant::now();
        let pending_scroll = std::mem::take(&mut self.pending_scroll);
        if pending_scroll != 0 {
            let _ = self.scroll(pending_scroll);
        }
        Ok(())
    }

    fn push_history_chunk(&mut self, start_row: u64, end_row: u64, ansi: Vec<u8>) {
        if self.history_closed {
            return;
        }
        self.history.push((start_row, end_row, ansi));
        // The first chunk is the newest page. Splice it now so a wheel during
        // the rest of the backfill moves through recent rows. The closing
        // frame rebuilds once more with everything older above that page.
        if self.history.len() == 1 {
            let _ = self.rebuild_history(false);
        }
    }

    /// Drop the current model so a reconnect handshake rebuilds from a fresh
    /// baseline. The alternate-screen guard stays in place: the outer terminal
    /// keeps showing the last painted frame until the new baseline lands.
    fn reset_for_handshake(&mut self) {
        self.initial_state = None;
        self.history.clear();
        self.live_since_baseline.clear();
        self.pending_output.clear();
        self.pending_scroll = 0;
        self.pending_resize = None;
        self.viewport = None;
        self.engine = None;
        self.preview = None;
        self.scroll_offset = 0;
        self.history_closed = false;
        self.dirty = false;
    }

    fn close_history(&mut self) {
        self.history_closed = true;
        self.history.clear();
        self.live_since_baseline.clear();
    }

    fn finish_history(&mut self) -> Result<()> {
        if self.initial_state.is_none() {
            bail!("terminal history ended before its initial state");
        }
        // An empty end is the live socket's "no history" terminator, or a
        // session that retained nothing. The engine already showing the
        // baseline stays; destroying it is what made the wheel die.
        if self.history.is_empty() && self.engine.is_some() {
            self.close_history();
            self.dirty = true;
            self.render(true)?;
            return Ok(());
        }
        self.rebuild_history(true)
    }

    /// Rebuild the engine with retained rows in front of the baseline.
    /// `final_pass` drops the chunk buffer. A failed splice leaves the
    /// engine the user is already scrolling.
    fn rebuild_history(&mut self, final_pass: bool) -> Result<()> {
        let Some((cols, rows, state)) = self.initial_state.clone() else {
            bail!("terminal history ended before its initial state");
        };
        let Some(state_body) = state.strip_prefix(b"\x1bc").map(|body| body.to_vec()) else {
            if self.engine.is_some() {
                if final_pass {
                    self.close_history();
                    self.dirty = true;
                    self.render(true)?;
                }
                return Ok(());
            }
            bail!("authoritative terminal state must start with RIS");
        };
        self.history.sort_by_key(|(start, _, _)| *start);
        let mut engine = TerminalEngine::new(rows, cols, scrollback_budget())
            .map_err(anyhow::Error::msg)
            .context("create local attach terminal")?;
        let mut history_rows = 0u64;
        for (start, end, ansi) in &self.history {
            history_rows = history_rows.saturating_add(end.saturating_sub(*start));
            engine.feed(ansi);
        }

        // selection formatting writes the newest viewport-sized tail onto the
        // active grid. move those rows into history before installing the
        // authoritative screen, otherwise the last page of retained output is
        // overwritten by the baseline and disappears from scrollback.
        for _ in 0..rows.saturating_add(1) {
            if engine
                .scrollback_state()
                .map(|retained| retained.rows as u64 >= history_rows)
                .unwrap_or(true)
            {
                break;
            }
            engine.feed(b"\r\n");
        }

        engine.feed(&state_body);
        engine.feed(&self.live_since_baseline);
        if let Some((viewport_cols, viewport_rows)) = self.viewport
            && (viewport_cols != cols || viewport_rows != rows)
        {
            engine.resize(viewport_rows, viewport_cols);
        }
        self.scroll_offset = pin_scrollback(&mut engine, self.scroll_offset);
        self.engine = Some(engine);
        self.preview = None;
        if final_pass {
            self.close_history();
        }
        self.dirty = true;
        self.render(true)?;
        Ok(())
    }

    fn push_output(&mut self, bytes: &[u8]) {
        if let Some(engine) = self.engine.as_mut() {
            if !self.history_closed {
                self.live_since_baseline.extend_from_slice(bytes);
            }
            let generation = engine
                .scrollback_state()
                .map(|state| state.generation)
                .unwrap_or(0);
            engine.feed(bytes);
            if self.scroll_offset != 0 {
                let next_generation = engine
                    .scrollback_state()
                    .map(|state| state.generation)
                    .unwrap_or(generation);
                self.scroll_offset = self
                    .scroll_offset
                    .saturating_add(next_generation.saturating_sub(generation) as usize);
            }
            self.dirty = true;
        } else {
            self.pending_output.extend_from_slice(bytes);
            if let Some(preview) = self.preview.as_mut() {
                preview.feed(bytes);
                self.dirty = true;
            }
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.viewport = Some((cols, rows));
        if let Some(engine) = self.engine.as_mut() {
            engine.resize(rows, cols);
            self.dirty = true;
        } else {
            if let Some(preview) = self.preview.as_mut() {
                preview.resize(rows, cols);
                self.dirty = true;
            }
            self.pending_resize = Some((cols, rows));
        }
    }

    fn scroll(&mut self, rows: isize) -> Result<()> {
        if let Some(engine) = self.engine.as_mut() {
            let available = engine.scrollback_state().map_err(anyhow::Error::msg)?.rows;
            if rows < 0 {
                self.scroll_offset = self
                    .scroll_offset
                    .saturating_add(rows.unsigned_abs())
                    .min(available);
            } else {
                self.scroll_offset = self.scroll_offset.saturating_sub(rows as usize);
            }
            engine.scroll_viewport(rows);
            self.dirty = true;
            self.render(true)
        } else {
            self.pending_scroll = self.pending_scroll.saturating_add(rows);
            Ok(())
        }
    }

    fn live_engine(&mut self) -> Option<&mut TerminalEngine> {
        if self.engine.is_some() {
            self.engine.as_mut()
        } else {
            self.preview.as_mut()
        }
    }

    fn can_paint(&self) -> bool {
        self.engine.is_some() || self.preview.is_some()
    }

    fn render(&mut self, force: bool) -> Result<()> {
        if !self.dirty || (!force && self.last_render.elapsed() < ATTACH_PAINT_COALESCE) {
            return Ok(());
        }
        let state = self
            .live_engine()
            .and_then(TerminalEngine::snapshot)
            .context("render local attach terminal")?;
        let active_state = if self.status.is_some() {
            self.live_engine()
                .and_then(TerminalEngine::overlay_restore_state)
        } else {
            None
        };
        install_terminal_snapshot(self.screen.writer(), &state.ansi)?;
        if let (Some((banner, _)), Some(active_state)) = (&self.status, active_state.as_deref()) {
            crate::pty::write_status_overlay(self.screen.writer(), banner, active_state)?;
            self.screen.writer().flush()?;
        }
        self.dirty = false;
        self.last_render = Instant::now();
        Ok(())
    }

    fn show_status(&mut self, banner: String) -> Result<()> {
        self.status = Some((
            banner,
            Instant::now() + crate::pty::LOCAL_SESSION_STATUS_VISIBLE,
        ));
        if self.can_paint() {
            self.dirty = true;
            self.render(true)?;
        }
        Ok(())
    }

    fn maintain_chrome(&mut self) -> Result<()> {
        let now = Instant::now();
        if self.status.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.status = None;
            if self.can_paint() {
                self.dirty = true;
            }
        }
        if now >= self.next_title_refresh {
            self.next_title_refresh = now + crate::pty::LOCAL_TERMINAL_TITLE_POLL;
            let title = crate::pty::terminal_session_title(&self.session_id);
            if title != self.title {
                self.title = title;
                crate::pty::write_terminal_title(self.screen.writer(), &self.title)?;
                self.screen.writer().flush()?;
            }
        }
        Ok(())
    }
}

/// Attach to a session running on this machine, straight against the
/// wrapper's authoritative terminal stream.
///
/// The daemon is not in this path. It used to be — attach spoke `/ws/attach`,
/// which made the daemon open this exact control stream on our behalf and
/// relay every frame back as base64 inside JSON, and every keystroke forward
/// the same way. That relay cost ~130ms before the first painted screen and
/// ~10ms per keystroke, all of it in a hop to a process on the same machine
/// that adds nothing a local client needs: the wrapper hands over a complete
/// O(screen) baseline in ~0.2ms.
///
/// Blocks until the user detaches with Ctrl+B then d or F12, or the session
/// ends. Ctrl+C is passed through.
/// Phase timings for one attach, in milliseconds since the process started,
/// logged once when the first screen paints.
///
/// Every field is cumulative rather than a duration, so the log line reads as a
/// timeline and a gap between two adjacent numbers names the phase that spent
/// the time. This exists because attach slowness has only ever reproduced on
/// the user's own terminal: probes run from another session have repeatedly
/// reported single-digit milliseconds for an attach the user watched stall for
/// ten seconds, so the timing has to be recorded inside the real attach.
#[derive(Clone, Copy, Default)]
pub struct AttachPhases {
    pub resolve_ms: u128,
    pub load_record_ms: u128,
    pub liveness_ms: u128,
    pub daemon_client_ms: u128,
    pub capability_ms: u128,
    pub enforce_ms: u128,
    pub viewport_ms: u128,
    pub resize_ms: u128,
    pub connect_ms: u128,
    pub screen_ms: u128,
}

impl AttachPhases {
    fn render(&self, path: &str, total_ms: u128) -> String {
        format!(
            "path={path} total={total_ms}ms resolve={}ms load_record={}ms liveness={}ms \
             daemon_client={}ms capability={}ms enforce={}ms viewport={}ms \
             resize={}ms connect={}ms altscreen={}ms",
            self.resolve_ms,
            self.load_record_ms,
            self.liveness_ms,
            self.daemon_client_ms,
            self.capability_ms,
            self.enforce_ms,
            self.viewport_ms,
            self.resize_ms,
            self.connect_ms,
            self.screen_ms,
        )
    }
}

pub fn attach(
    session_id: &str,
    socket_path: &Path,
    started: Instant,
    mut phases: AttachPhases,
) -> Result<()> {
    crate::authorization::enforce_local(crate::authorization::Action::SessionControl, session_id)?;
    phases.enforce_ms = started.elapsed().as_millis();
    let done = Arc::new(AtomicBool::new(false));
    let _signals = AttachSignalGuard::install(&done)?;
    let _raw = RawModeGuard::enable();
    let result = attach_local(session_id, socket_path, &done, started, phases);
    if let Err(error) = &result {
        log_attach_event(session_id, "client_error", &format!("{error:#}"));
    }
    result
}

fn attach_local(
    session_id: &str,
    socket_path: &Path,
    done: &Arc<AtomicBool>,
    started: Instant,
    mut phases: AttachPhases,
) -> Result<()> {
    let mut viewport = current_viewport();
    phases.viewport_ms = started.elapsed().as_millis();
    // Adopt this terminal's size before the wrapper renders the baseline, so
    // the first screen we install is already laid out at the size we will
    // display it at and the session never reflows on arrival.
    //
    // one resize, never a bounce: the wrapper no-ops a same-size resize
    // (no SIGWINCH), so reattaching at the PTY's current size is repaint-free.
    // a cols-1 bounce used to force a redraw here, but it also forced two
    // full child repaints on every attach (measured ~2x1150 transcript lines
    // on an idle codex session) which streamed in as visible history replay.
    control::term_resize(socket_path, viewport.0, viewport.1)
        .context("register the attach viewport with the session wrapper")?;
    phases.resize_ms = started.elapsed().as_millis();
    // paint the O(screen) baseline immediately, then build a client-local
    // Ghostty model from the wrapper's bounded history and exact live bytes.
    // the model gives this alternate-screen attachment its own scrollable
    // viewport while coalescing noisy inline repaint streams to visible frames.
    // Two sockets so a scrollback dump cannot sit in front of live bytes.
    // The live socket is the screen. The history socket is only the
    // retained rows, and it is closed once those rows have been sent.
    let live = control::open_term_attach(socket_path, false, control::TermLiveMode::Raw)
        .context("open the session wrapper's live terminal stream")?;
    let history = control::open_term_attach(socket_path, true, control::TermLiveMode::Raw)
        .context("open the session wrapper's history terminal stream");
    phases.connect_ms = started.elapsed().as_millis();
    let live_interrupt = live
        .try_clone()
        .context("clone the session wrapper's live terminal stream")?;
    let history_interrupt = history
        .as_ref()
        .ok()
        .and_then(|stream| stream.try_clone().ok());

    // own an alternate buffer for the whole attach so replaying the worker's
    // original terminal stream never modifies the caller's shell scrollback.
    // dropping the guard restores the exact pre-attach screen on every exit,
    // so the output thread owns it and every exit path joins that thread.
    let title = crate::pty::terminal_session_title(session_id);
    let screen = AttachScreen::enter(open_tty_for_output()?, &title)?;
    phases.screen_ms = started.elapsed().as_millis();
    let stream_ended = Arc::new(AtomicBool::new(false));
    let (render_tx, render_rx) = sync_channel(crate::pty::TERMINAL_ATTACH_QUEUE_FRAMES);
    let reader_thread = {
        let reader_tx = render_tx.clone();
        let stream_ended = Arc::clone(&stream_ended);
        thread::Builder::new()
            .name("attach-reader".to_string())
            .spawn(move || {
                merge_attach_sockets(live, history, &reader_tx);
                let _ = reader_tx.send(LocalAttachEvent::End);
                stream_ended.store(true, Ordering::Relaxed);
            })
            .context("start the attach reader thread")?
    };
    let output_thread = {
        let session_id = session_id.to_string();
        let stream_ended = Arc::clone(&stream_ended);
        thread::Builder::new()
            .name("attach-output".to_string())
            .spawn(move || {
                pump_wrapper_stream(
                    &session_id,
                    render_rx,
                    AttachView::new(screen, &session_id, title),
                    started,
                    phases,
                    "local",
                );
                stream_ended.store(true, Ordering::Relaxed);
            })
            .context("start the attach output thread")?
    };

    let (input_tx, input_rx) = channel();
    let input_thread =
        spawn_input_thread(Arc::clone(done), move |input| input_tx.send(input).is_ok());

    'attached: loop {
        match input_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(AttachInput::Detach) => {
                log_attach_event(session_id, "user_detached", "F12 or Ctrl+B D");
                break;
            }
            Ok(AttachInput::Status) => {
                let title = crate::pty::terminal_session_title(session_id);
                let state = crate::session::load_record(session_id)
                    .map(|record| record.state.as_str().to_string())
                    .unwrap_or_else(|_| "live".to_string());
                let banner = crate::pty::terminal_session_status_banner(session_id, &title, &state);
                if render_tx.send(LocalAttachEvent::Status(banner)).is_err() {
                    break;
                }
            }
            Ok(AttachInput::Bytes(bytes)) => {
                for input in local_attach_inputs(&bytes) {
                    match input {
                        LocalAttachInput::ScrollRows(rows) => {
                            if render_tx.send(LocalAttachEvent::Scroll(rows)).is_err() {
                                break 'attached;
                            }
                        }
                        LocalAttachInput::ScrollPage(direction) => {
                            let rows = isize::try_from(viewport.1.saturating_sub(1)).unwrap_or(1);
                            if render_tx
                                .send(LocalAttachEvent::Scroll(direction.saturating_mul(rows)))
                                .is_err()
                            {
                                break 'attached;
                            }
                        }
                        LocalAttachInput::Bytes(bytes) if !bytes.is_empty() => {
                            if let Err(error) = control::term_input(
                                socket_path,
                                base64::engine::general_purpose::STANDARD.encode(&bytes),
                            ) {
                                log_attach_event(session_id, "input_error", &format!("{error:#}"));
                                break 'attached;
                            }
                        }
                        LocalAttachInput::Bytes(_) => {}
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // The wrapper stream IS the liveness signal: it closes when the
        // session ends, so nothing here has to poll the session record.
        if stream_ended.load(Ordering::Relaxed) {
            log_attach_event(
                session_id,
                "session_ended",
                "wrapper terminal stream closed",
            );
            break;
        }
        if done.load(Ordering::Relaxed) {
            log_attach_event(session_id, "signal", "shutdown requested");
            break;
        }
        let next = current_viewport();
        if next != viewport {
            viewport = next;
            if let Err(error) = control::term_resize(socket_path, viewport.0, viewport.1) {
                log_attach_event(session_id, "resize_error", &format!("{error:#}"));
                break;
            }
        }
    }

    let _ = live_interrupt.shutdown(Shutdown::Both);
    if let Some(history_interrupt) = history_interrupt {
        let _ = history_interrupt.shutdown(Shutdown::Both);
    }
    reader_thread.join().ok();
    drop(render_tx);
    output_thread.join().ok();
    done.store(true, Ordering::Relaxed);
    input_thread.join().ok();
    // leave the PTY at this viewport's size. reverting to the launch size
    // SIGWINCHed the child into a repaint nobody watches, and guaranteed the
    // next attach resized again into a second repaint. a same-terminal
    // reattach now lands on its own size and paints with zero child output.
    Ok(())
}

struct AttachSocketLane {
    frames: VecDeque<TermAttachFrame>,
    closed: bool,
}

struct AttachSocketMerge {
    live: AttachSocketLane,
    history: AttachSocketLane,
    saw_state: bool,
}

fn merge_attach_sockets(
    live: std::os::unix::net::UnixStream,
    history: Result<std::os::unix::net::UnixStream>,
    out: &std::sync::mpsc::SyncSender<LocalAttachEvent>,
) {
    let state = Arc::new((
        Mutex::new(AttachSocketMerge {
            live: AttachSocketLane {
                frames: VecDeque::new(),
                closed: false,
            },
            history: AttachSocketLane {
                frames: VecDeque::new(),
                closed: false,
            },
            saw_state: false,
        }),
        Condvar::new(),
    ));
    let live_state = Arc::clone(&state);
    let live_out = out.clone();
    thread::Builder::new()
        .name("attach-live".to_string())
        .spawn(move || read_attach_lane(live, true, &live_state, &live_out))
        .ok();
    let history_state = Arc::clone(&state);
    let history_out = out.clone();
    match history {
        Ok(history) => {
            thread::Builder::new()
                .name("attach-history".to_string())
                .spawn(move || read_attach_lane(history, false, &history_state, &history_out))
                .ok();
        }
        Err(_) => {
            // The live socket still paints and scrolls. One end frame lets
            // the view stop recording bytes for a splice that will not come.
            let (lock, cv) = &*state;
            let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            guard
                .history
                .frames
                .push_back(TermAttachFrame::ScrollbackEnd);
            guard.history.closed = true;
            cv.notify_one();
        }
    };
    let (lock, cv) = &*state;
    loop {
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            if guard.live.frames.is_empty() && guard.history.frames.is_empty() && !guard.live.closed
            {
                guard = cv.wait(guard).unwrap_or_else(|error| error.into_inner());
                continue;
            }
            break;
        }
        let live_frame = guard.live.frames.pop_front();
        if matches!(live_frame, Some(TermAttachFrame::State { .. })) {
            guard.saw_state = true;
        }
        let history_frame = if guard.saw_state || guard.live.closed {
            guard.history.frames.pop_front()
        } else {
            None
        };
        let live_done = guard.live.closed && guard.live.frames.is_empty() && live_frame.is_none();
        drop(guard);
        if live_frame.is_none() && history_frame.is_none() {
            if live_done {
                break;
            }
            let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            while guard.live.frames.is_empty() && !guard.live.closed {
                guard = cv.wait(guard).unwrap_or_else(|error| error.into_inner());
            }
            continue;
        }
        if let Some(frame) = live_frame
            && out.send(LocalAttachEvent::Frame(frame)).is_err()
        {
            break;
        }
        if let Some(frame) = history_frame
            && out.send(LocalAttachEvent::Frame(frame)).is_err()
        {
            break;
        }
    }
}

fn read_attach_lane(
    mut stream: std::os::unix::net::UnixStream,
    live: bool,
    state: &Arc<(Mutex<AttachSocketMerge>, Condvar)>,
    out: &std::sync::mpsc::SyncSender<LocalAttachEvent>,
) {
    let mut sent_end = false;
    loop {
        match control::read_term_attach_frame(&mut stream) {
            Ok(Some(frame)) => {
                let history_frame = matches!(
                    frame,
                    TermAttachFrame::Scrollback { .. } | TermAttachFrame::ScrollbackEnd
                );
                // The live socket's empty end would close history before any
                // retained row arrived. The history socket's live bytes would
                // paint twice. Each lane keeps only its own frames.
                if live == history_frame {
                    continue;
                }
                let ended = !live && matches!(frame, TermAttachFrame::ScrollbackEnd);
                {
                    let (lock, cv) = &**state;
                    let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
                    let lane = if live {
                        &mut guard.live
                    } else {
                        &mut guard.history
                    };
                    lane.frames.push_back(frame);
                    if ended {
                        lane.closed = true;
                        sent_end = true;
                    }
                    cv.notify_one();
                }
                if ended {
                    let _ = stream.shutdown(Shutdown::Both);
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                if live {
                    let _ = out.send(LocalAttachEvent::Error(format!("{error:#}")));
                }
                break;
            }
        }
    }
    let (lock, cv) = &**state;
    let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    let lane = if live {
        &mut guard.live
    } else {
        &mut guard.history
    };
    if !live && !sent_end {
        lane.frames.push_back(TermAttachFrame::ScrollbackEnd);
    }
    lane.closed = true;
    cv.notify_one();
}

/// maintain the local terminal model and paint its visible viewport until the
/// wrapper stream ends. owns the alternate-screen guard so leaving this
/// function always restores the caller's shell screen.
fn pump_wrapper_stream<W: Write>(
    session_id: &str,
    events: std::sync::mpsc::Receiver<LocalAttachEvent>,
    mut view: AttachView<W>,
    started: Instant,
    phases: AttachPhases,
    path: &str,
) {
    let mut painted = false;
    loop {
        let timeout = if view.dirty {
            ATTACH_PAINT_COALESCE.saturating_sub(view.last_render.elapsed())
        } else {
            crate::pty::LOCAL_TERMINAL_TITLE_POLL
        };
        let event = match events.recv_timeout(timeout) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => {
                if let Err(error) = view.maintain_chrome() {
                    log_attach_event(session_id, "render_error", &format!("{error:#}"));
                    break;
                }
                if let Err(error) = view.render(false) {
                    log_attach_event(session_id, "render_error", &format!("{error:#}"));
                    break;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let result = match event {
            LocalAttachEvent::Frame(TermAttachFrame::State {
                cols, rows, ansi, ..
            }) => {
                let result = view.install_initial(cols, rows, ansi);
                if result.is_ok() && !painted {
                    painted = true;
                    log_attach_event(
                        session_id,
                        "first_paint",
                        &phases.render(path, started.elapsed().as_millis()),
                    );
                }
                result.map_err(anyhow::Error::from)
            }
            LocalAttachEvent::Frame(TermAttachFrame::Output(bytes)) => {
                view.push_output(&bytes);
                Ok(())
            }
            LocalAttachEvent::Frame(TermAttachFrame::Resize { cols, rows }) => {
                view.resize(cols, rows);
                Ok(())
            }
            LocalAttachEvent::Frame(TermAttachFrame::Scrollback {
                start_row,
                end_row,
                ansi,
            }) => {
                view.push_history_chunk(start_row, end_row, ansi);
                Ok(())
            }
            LocalAttachEvent::Frame(TermAttachFrame::ScrollbackEnd) => view.finish_history(),
            LocalAttachEvent::Frame(TermAttachFrame::Error(message)) => {
                log_attach_event(session_id, "wrapper_error", &message);
                break;
            }
            LocalAttachEvent::Frame(TermAttachFrame::Ready) => Ok(()),
            LocalAttachEvent::Scroll(rows) => view.scroll(rows),
            LocalAttachEvent::Status(banner) => view.show_status(banner),
            LocalAttachEvent::Error(message) => {
                log_attach_event(session_id, "stream_error", &message);
                break;
            }
            LocalAttachEvent::End => {
                let _ = view.render(true);
                break;
            }
        };
        if let Err(error) = result {
            log_attach_event(session_id, "stream_error", &format!("{error:#}"));
            break;
        }
        if let Err(error) = view.maintain_chrome() {
            log_attach_event(session_id, "render_error", &format!("{error:#}"));
            break;
        }
        if let Err(error) = view.render(false) {
            log_attach_event(session_id, "render_error", &format!("{error:#}"));
            break;
        }
    }
}

pub fn attach_remote<F>(
    session_id: &str,
    bridge_url: &str,
    mut refresh_bridge_url: F,
    started: Instant,
    phases: AttachPhases,
) -> Result<()>
where
    F: FnMut() -> Result<String>,
{
    // The remote path pays for daemon lookup and capability minting before it
    // opens a socket, so its phases are logged at handoff rather than at first
    // paint: by here the expensive work is already done and attributable.
    log_attach_event(
        session_id,
        "remote_start",
        &phases.render("remote", started.elapsed().as_millis()),
    );
    let done = Arc::new(AtomicBool::new(false));
    let _signals = AttachSignalGuard::install(&done)?;
    let _raw = RawModeGuard::enable();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build attach runtime")?;
    runtime.block_on(attach_ws_remote(
        session_id,
        bridge_url,
        &mut refresh_bridge_url,
        done,
    ))
}

async fn attach_ws_remote(
    session_id: &str,
    bridge_url: &str,
    refresh_bridge_url: &mut dyn FnMut() -> Result<String>,
    done: Arc<AtomicBool>,
) -> Result<()> {
    let mut viewport = current_viewport();
    let title = crate::pty::terminal_session_title(session_id);
    let screen = AttachScreen::enter(open_tty_for_output()?, &title)?;
    let mut view = AttachView::new(screen, session_id, title);
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let input_thread =
        spawn_input_thread(Arc::clone(&done), move |input| input_tx.send(input).is_ok());
    let result = attach_loop(
        AttachConnection {
            session_id,
            url: bridge_url,
            refresh_url: Some(refresh_bridge_url),
            actor_credentials: None,
            federation_credentials: None,
            connect_timeout: None,
            connect_retry_timeout: None,
            handshake_timeout: TERMINAL_HANDSHAKE_TIMEOUT,
            retry_initial_failure: true,
            reconnect_after_ready: true,
        },
        &mut view,
        &mut input_rx,
        &mut viewport,
        || false,
        || done.load(Ordering::Relaxed),
    )
    .await;
    done.store(true, Ordering::Relaxed);
    input_thread.join().ok();
    result
}

pub enum OwnerDial {
    Open,
    Unauthorized,
    Unavailable,
}

/// Complete the websocket upgrade and drop it. No screen, no attach frame.
/// A failed probe must not flash the alternate screen.
pub fn probe_owner_terminal(
    websocket_url: &str,
    machine_id: &str,
    machine_token: &str,
    keypair: &crate::machine::Keypair,
    timeout: Duration,
) -> OwnerDial {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return OwnerDial::Unavailable;
    };
    runtime.block_on(async {
        let Ok(mut request) = websocket_url.into_client_request() else {
            return OwnerDial::Unavailable;
        };
        let signed_at_ms = crate::session::now_ms();
        let Ok(signature) = keypair.sign(&crate::federation::hello_signing_payload(
            machine_id,
            machine_token,
            signed_at_ms,
        )) else {
            return OwnerDial::Unavailable;
        };
        for (name, value) in [
            (crate::federation::MACHINE_ID_HEADER, machine_id.to_string()),
            (
                crate::federation::MACHINE_TOKEN_HEADER,
                machine_token.to_string(),
            ),
            (
                crate::federation::MACHINE_SIGNED_AT_HEADER,
                signed_at_ms.to_string(),
            ),
            (crate::federation::MACHINE_SIGNATURE_HEADER, signature),
        ] {
            let Ok(value) = value.parse() else {
                return OwnerDial::Unavailable;
            };
            request.headers_mut().insert(name, value);
        }
        match tokio::time::timeout(timeout, connect_async(request)).await {
            Ok(Ok(_)) => OwnerDial::Open,
            Ok(Err(error)) => {
                if owner_probe_unauthorized(&error) {
                    OwnerDial::Unauthorized
                } else {
                    OwnerDial::Unavailable
                }
            }
            Err(_) => OwnerDial::Unavailable,
        }
    })
}

fn owner_probe_unauthorized(error: &tokio_tungstenite::tungstenite::Error) -> bool {
    match error {
        tokio_tungstenite::tungstenite::Error::Http(response) => response.status().as_u16() == 401,
        other => other.to_string().contains("401"),
    }
}

/// Attach through the paired coordinator's `/federation/terminal`, which relays
/// the terminal lens to whichever peer owns the session.
pub fn attach_federated_coordinator(
    session_id: &str,
    websocket_url: &str,
    machine_id: &str,
    machine_token: &str,
    keypair: &crate::machine::Keypair,
    started: Instant,
    phases: AttachPhases,
) -> Result<()> {
    attach_via_daemon(
        session_id,
        websocket_url,
        DaemonAttachCredentials::Federation(FederationCredentials {
            machine_id,
            machine_token,
            keypair,
        }),
        "federation",
        started,
        phases,
    )
}

/// Attach through this machine's own daemon.
///
/// A coordinator has no `network.json` and so no paired coordinator to relay
/// through, but it is the machine holding a live socket to every participant.
/// Its daemon routes a terminal op for a remote session over that socket
/// (`route_remote_term_op`), which is the same relay a participant reaches via
/// `/federation/terminal` — one hop shorter.
pub fn attach_daemon_terminal(
    session_id: &str,
    websocket_url: &str,
    actor_credentials: Option<&(String, String)>,
    started: Instant,
    phases: AttachPhases,
) -> Result<()> {
    attach_via_daemon(
        session_id,
        websocket_url,
        DaemonAttachCredentials::Actor(actor_credentials),
        "daemon",
        started,
        phases,
    )
}

enum DaemonAttachCredentials<'a> {
    Federation(FederationCredentials<'a>),
    Actor(Option<&'a (String, String)>),
}

fn attach_via_daemon(
    session_id: &str,
    websocket_url: &str,
    credentials: DaemonAttachCredentials<'_>,
    kind: &str,
    started: Instant,
    phases: AttachPhases,
) -> Result<()> {
    log_attach_event(
        session_id,
        &format!("{kind}_start"),
        &phases.render(kind, started.elapsed().as_millis()),
    );
    let done = Arc::new(AtomicBool::new(false));
    let _signals = AttachSignalGuard::install(&done)?;
    let _raw = RawModeGuard::enable();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build attach runtime")?;
    let mut viewport = current_viewport();
    let title = crate::pty::terminal_session_title(session_id);
    let screen = AttachScreen::enter(open_tty_for_output()?, &title)?;
    let mut view = AttachView::new(screen, session_id, title);
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let input_thread =
        spawn_input_thread(Arc::clone(&done), move |input| input_tx.send(input).is_ok());
    let (actor_credentials, federation_credentials) = match &credentials {
        DaemonAttachCredentials::Federation(federation) => (None, Some(federation)),
        DaemonAttachCredentials::Actor(actor) => (*actor, None),
    };
    let result = runtime.block_on(attach_loop(
        AttachConnection {
            session_id,
            url: websocket_url,
            refresh_url: None,
            actor_credentials,
            federation_credentials,
            connect_timeout: Some(Duration::from_millis(800)),
            connect_retry_timeout: Some(DAEMON_RETRY_CONNECT_TIMEOUT),
            handshake_timeout: TERMINAL_HANDSHAKE_TIMEOUT,
            retry_initial_failure: false,
            reconnect_after_ready: true,
        },
        &mut view,
        &mut input_rx,
        &mut viewport,
        || false,
        || done.load(Ordering::Relaxed),
    ));
    done.store(true, Ordering::Relaxed);
    input_thread.join().ok();
    result
}

struct FederationCredentials<'a> {
    machine_id: &'a str,
    machine_token: &'a str,
    keypair: &'a crate::machine::Keypair,
}

struct AttachConnection<'a> {
    session_id: &'a str,
    url: &'a str,
    refresh_url: Option<&'a mut dyn FnMut() -> Result<String>>,
    actor_credentials: Option<&'a (String, String)>,
    federation_credentials: Option<&'a FederationCredentials<'a>>,
    connect_timeout: Option<Duration>,
    /// Longer connect timeout for exactly one retry when the initial
    /// attempt fails before ready. `None` keeps fail-fast callers failing
    /// fast; the cloud path retries forever and needs none of this.
    connect_retry_timeout: Option<Duration>,
    handshake_timeout: Duration,
    retry_initial_failure: bool,
    reconnect_after_ready: bool,
}

struct AttachInputReplay {
    next_seq: u64,
    pending: VecDeque<(u64, String)>,
}

async fn attach_loop<W, F, H>(
    connection: AttachConnection<'_>,
    view: &mut AttachView<W>,
    input_rx: &mut mpsc::UnboundedReceiver<AttachInput>,
    viewport: &mut (u16, u16),
    session_ended: F,
    shutdown_requested: H,
) -> Result<()>
where
    W: Write,
    F: Fn() -> bool,
    H: Fn() -> bool,
{
    let AttachConnection {
        session_id,
        url,
        mut refresh_url,
        actor_credentials,
        federation_credentials,
        connect_timeout: initial_connect_timeout,
        connect_retry_timeout,
        handshake_timeout,
        retry_initial_failure,
        reconnect_after_ready,
    } = connection;
    let mut connect_timeout = initial_connect_timeout;
    // Fast-first federation/daemon paths fail their 800ms attempt under load
    // while the route itself is healthy; one patient retry at the longer
    // timeout lands those attaches instead of dropping to the cloud bridge.
    let mut initial_retry_used = false;
    let terminal_title = crate::pty::terminal_session_title(session_id);
    let mut resize_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_millis(250),
        Duration::from_millis(250),
    );
    resize_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut render_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + ATTACH_PAINT_COALESCE,
        ATTACH_PAINT_COALESCE,
    );
    render_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut liveness_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_millis(250),
        Duration::from_millis(250),
    );
    liveness_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut connect_failure_logged = false;
    let mut input_stream_id = format!("term:{}", crate::federation::random_hex(12));
    // The id the daemon answers with. `session_id` is whatever the user typed
    // (often a slug), and every ack and reset carries the canonical id, so
    // matching them against the typed reference never succeeded: pending input
    // was never acknowledged, and each reconnect replayed everything typed
    // since attach into a daemon that had just restarted and forgotten it.
    let mut wire_session_id = session_id.to_string();
    let mut input_replay = AttachInputReplay {
        next_seq: 1,
        pending: VecDeque::new(),
    };
    let mut current_url = url.to_string();
    let mut attempt = 0_u64;
    let mut reached_ready = false;
    let reconnect_allowed = |ready| retry_initial_failure || (ready && reconnect_after_ready);

    loop {
        if attempt > 0
            && let Some(refresh) = refresh_url.as_deref_mut()
        {
            current_url = refresh().context("refresh capability terminal bridge")?;
        }
        attempt = attempt.saturating_add(1);
        let mut request = current_url
            .as_str()
            .into_client_request()
            .context("build daemon websocket request")?;
        if let Some((actor_id, token)) = actor_credentials {
            request.headers_mut().insert(
                crate::authorization::ACTOR_ID_HEADER,
                actor_id.parse().context("encode actor id header")?,
            );
            request.headers_mut().insert(
                crate::authorization::ACTOR_TOKEN_HEADER,
                token.parse().context("encode actor bearer header")?,
            );
        }
        if let Some(credentials) = federation_credentials {
            let signed_at_ms = crate::session::now_ms();
            let signature = credentials
                .keypair
                .sign(&crate::federation::hello_signing_payload(
                    credentials.machine_id,
                    credentials.machine_token,
                    signed_at_ms,
                ))?;
            for (name, value) in [
                (
                    crate::federation::MACHINE_ID_HEADER,
                    credentials.machine_id.to_string(),
                ),
                (
                    crate::federation::MACHINE_TOKEN_HEADER,
                    credentials.machine_token.to_string(),
                ),
                (
                    crate::federation::MACHINE_SIGNED_AT_HEADER,
                    signed_at_ms.to_string(),
                ),
                (crate::federation::MACHINE_SIGNATURE_HEADER, signature),
            ] {
                request.headers_mut().insert(
                    name,
                    value.parse().context("encode paired-machine credential")?,
                );
            }
        }
        // Nagle holds a one-byte keystroke until the previous packet is
        // acknowledged. On a LAN that wait is the typing lag.
        let connection = if let Some(timeout) = connect_timeout {
            tokio::time::timeout(timeout, connect_async_with_config(request, None, true))
                .await
                .map_err(|_| anyhow::anyhow!("paired coordinator socket timed out"))?
                .map_err(anyhow::Error::from)
        } else {
            connect_async_with_config(request, None, true)
                .await
                .map_err(anyhow::Error::from)
        };
        let (ws, _) = match connection {
            Ok(connection) => {
                connect_failure_logged = false;
                connection
            }
            Err(error) => {
                if !reconnect_allowed(reached_ready) {
                    if !reached_ready
                        && !initial_retry_used
                        && let Some(retry_timeout) = connect_retry_timeout
                    {
                        initial_retry_used = true;
                        connect_timeout = Some(retry_timeout);
                        log_attach_event(
                            session_id,
                            "reconnect",
                            &format!("initial bridge failed, one patient retry: {error}"),
                        );
                        if wait_to_reconnect(
                            session_id,
                            &mut *view,
                            input_rx,
                            viewport,
                            &mut resize_tick,
                            &mut liveness_tick,
                            &|| shutdown_requested() || session_ended(),
                            &mut input_replay,
                        )
                        .await
                        {
                            return Ok(());
                        }
                        continue;
                    }
                    return Err(error).context("connect capability terminal bridge");
                }
                if !connect_failure_logged {
                    log_attach_event(
                        session_id,
                        "reconnect",
                        &format!("websocket connect error: {error}"),
                    );
                    connect_failure_logged = true;
                }
                if wait_to_reconnect(
                    session_id,
                    &mut *view,
                    input_rx,
                    viewport,
                    &mut resize_tick,
                    &mut liveness_tick,
                    &|| shutdown_requested() || session_ended(),
                    &mut input_replay,
                )
                .await
                {
                    return Ok(());
                }
                continue;
            }
        };
        let (mut ws_tx, mut ws_rx) = ws.split();
        if send_ws_json(
            &mut ws_tx,
            session_id,
            "term.attach",
            json!({
                "op": "term.attach",
                "session": session_id,
                "viewport": { "cols": viewport.0, "rows": viewport.1 },
                "authoritative": true,
                "history": true,
                "focus": true,
            }),
        )
        .await
        .is_err()
        {
            if !reconnect_allowed(reached_ready) {
                bail!("capability terminal bridge closed during attach");
            }
            if wait_to_reconnect(
                session_id,
                &mut *view,
                input_rx,
                viewport,
                &mut resize_tick,
                &mut liveness_tick,
                &|| shutdown_requested() || session_ended(),
                &mut input_replay,
            )
            .await
            {
                return Ok(());
            }
            continue;
        }

        // Input is deliberately held until the wrapper's O(screen) state is
        // installed and its ready marker arrives. WebSocket ordering then
        // guarantees that every subsequent output byte belongs after that
        // baseline, and an invalid sequence simply restarts this cheap phase.
        // The previous attempt's model is dropped first: a reconnect rebuilds
        // from a fresh baseline, and the outer terminal keeps showing the
        // last painted frame until the new one lands.
        let mut state_seen = false;
        view.reset_for_handshake();
        let mut handshake_rejection = None;
        let handshake_started = Instant::now();
        let handshake_deadline =
            tokio::time::Instant::now() + handshake_timeout.max(Duration::from_millis(1));
        let mut handshake_timed_out = false;
        let handshake_complete = loop {
            // The handshake waits on the bridge, but never deaf: input stays
            // live (detach quits, keystrokes queue for replay after ready),
            // shutdown is honored, and a silent bridge times out instead of
            // hanging the attach past any user input.
            let message = tokio::select! {
                biased;
                Some(input) = input_rx.recv() => {
                    match input {
                        AttachInput::Detach => {
                            log_attach_event(session_id, "user_detached", "F12 or Ctrl+B D");
                            return Ok(());
                        }
                        AttachInput::Bytes(bytes) if !bytes.is_empty() => {
                            let child = match decode_remote_input(
                                view,
                                remote_page_rows(*viewport),
                                &bytes,
                            ) {
                                Ok(child) => child,
                                Err(error) => {
                                    log_attach_event(
                                        session_id,
                                        "render_error",
                                        &format!("{error:#}"),
                                    );
                                    return Ok(());
                                }
                            };
                            if !child.is_empty() {
                                let bytes_b64 =
                                    base64::engine::general_purpose::STANDARD.encode(child);
                                input_replay.pending.push_back((
                                    input_replay.next_seq,
                                    bytes_b64,
                                ));
                                input_replay.next_seq =
                                    input_replay.next_seq.saturating_add(1);
                            }
                        }
                        AttachInput::Bytes(_) | AttachInput::Status => {}
                    }
                    continue;
                }
                _ = liveness_tick.tick() => {
                    if shutdown_requested() || session_ended() {
                        log_attach_event(session_id, "stop_requested", "during terminal handshake");
                        return Ok(());
                    }
                    continue;
                }
                _ = tokio::time::sleep_until(handshake_deadline) => {
                    handshake_timed_out = true;
                    log_attach_event(
                        session_id,
                        "reconnect",
                        &format!(
                            "terminal handshake timed out after={}ms state_seen={}",
                            handshake_started.elapsed().as_millis(),
                            state_seen,
                        ),
                    );
                    break false;
                }
                message = ws_rx.next() => message,
            };
            let Some(message) = message else {
                break false;
            };
            let message = match message {
                Ok(message) => message,
                Err(error) => {
                    log_attach_event(
                        session_id,
                        "reconnect",
                        &format!("terminal handshake read error: {error}"),
                    );
                    break false;
                }
            };
            match message {
                TungsteniteMessage::Text(text) => {
                    let Ok(frame) = serde_json::from_str::<Json>(&text) else {
                        continue;
                    };
                    match frame.get("type").and_then(Json::as_str) {
                        Some(kind @ ("term.state" | "term.snapshot"))
                            if !state_seen
                                && (kind == "term.state"
                                    || frame.get("session_id").and_then(Json::as_str)
                                        == Some(session_id)) =>
                        {
                            let Some(bytes_b64) = frame.get("screen_b64").and_then(Json::as_str)
                            else {
                                break false;
                            };
                            if let Some(canonical) = frame.get("session_id").and_then(Json::as_str)
                            {
                                wire_session_id = canonical.to_string();
                            }
                            let bytes = base64::engine::general_purpose::STANDARD
                                .decode(bytes_b64)
                                .context("decode authoritative terminal state")?;
                            // a static snapshot is the complete response when
                            // the wrapper has ended between bridge attempts.
                            // only the requested session may end this attach.
                            // snapshots are already-rendered repaints without
                            // the live baseline's RIS prefix, so they install
                            // without a reset.
                            if kind == "term.snapshot" {
                                install_terminal_snapshot(view.screen.writer(), &bytes)?;
                                crate::pty::write_terminal_title(
                                    view.screen.writer(),
                                    &terminal_title,
                                )?;
                                view.screen.writer().flush()?;
                                log_attach_event(
                                    session_id,
                                    "remote_complete",
                                    "matching static terminal snapshot",
                                );
                                return Ok(());
                            }
                            let (Some(cols), Some(rows)) = (
                                frame
                                    .get("cols")
                                    .and_then(Json::as_u64)
                                    .and_then(|cols| u16::try_from(cols).ok()),
                                frame
                                    .get("rows")
                                    .and_then(Json::as_u64)
                                    .and_then(|rows| u16::try_from(rows).ok()),
                            ) else {
                                break false;
                            };
                            view.install_initial(cols, rows, bytes)
                                .context("install remote terminal baseline")?;
                            state_seen = true;
                        }
                        Some("term.ready") if state_seen => {
                            log_attach_event(
                                session_id,
                                "remote_ready",
                                &format!("handshake={}ms", handshake_started.elapsed().as_millis()),
                            );
                            break true;
                        }
                        Some("term.stream.end") => break false,
                        Some("notice")
                            if frame.get("level").and_then(Json::as_str) == Some("error") =>
                        {
                            handshake_rejection = Some(frame.to_string());
                            break false;
                        }
                        Some("ping") => {}
                        Some("term.snapshot") => {
                            // A snapshot for another session, or a duplicate
                            // of one already consumed: the bridge serves
                            // static snapshots for ended sessions alongside
                            // live handshakes, so a stray one is ignored
                            // rather than restarting this handshake.
                        }
                        other => {
                            // Name the frame and the ordering. "out of order"
                            // alone cannot distinguish term.ready before
                            // term.state, a second term.state, or ordinary
                            // output arriving mid-handshake, and those want
                            // different fixes.
                            log_attach_event(
                                session_id,
                                "reconnect",
                                &format!(
                                    "terminal handshake arrived out of order: frame={} state_seen={} after={}ms",
                                    other.unwrap_or("<untyped>"),
                                    state_seen,
                                    handshake_started.elapsed().as_millis(),
                                ),
                            );
                            break false;
                        }
                    }
                }
                TungsteniteMessage::Ping(bytes) => {
                    if ws_tx.send(TungsteniteMessage::Pong(bytes)).await.is_err() {
                        break false;
                    }
                }
                TungsteniteMessage::Close(_) => break false,
                TungsteniteMessage::Binary(_)
                | TungsteniteMessage::Pong(_)
                | TungsteniteMessage::Frame(_) => {}
            }
        };
        if let Some(detail) = handshake_rejection {
            bail!("terminal attach rejected: {detail}");
        }
        if !handshake_complete {
            if !reconnect_allowed(reached_ready) {
                if !reached_ready
                    && !initial_retry_used
                    && let Some(retry_timeout) = connect_retry_timeout
                {
                    initial_retry_used = true;
                    connect_timeout = Some(retry_timeout);
                    log_attach_event(
                        session_id,
                        "reconnect",
                        "initial terminal handshake failed, one patient retry",
                    );
                    if wait_to_reconnect(
                        session_id,
                        &mut *view,
                        input_rx,
                        viewport,
                        &mut resize_tick,
                        &mut liveness_tick,
                        &|| shutdown_requested() || session_ended(),
                        &mut input_replay,
                    )
                    .await
                    {
                        return Ok(());
                    }
                    continue;
                }
                if handshake_timed_out {
                    bail!(
                        "terminal handshake timed out after {}ms",
                        handshake_started.elapsed().as_millis()
                    );
                }
                bail!("capability terminal bridge closed during terminal handshake");
            }
            if wait_to_reconnect(
                session_id,
                &mut *view,
                input_rx,
                viewport,
                &mut resize_tick,
                &mut liveness_tick,
                &|| shutdown_requested() || session_ended(),
                &mut input_replay,
            )
            .await
            {
                return Ok(());
            }
            continue;
        }
        reached_ready = true;

        if replay_pending_input(
            &mut ws_tx,
            &wire_session_id,
            &input_stream_id,
            &input_replay.pending,
        )
        .await
        .is_err()
        {
            if !reconnect_allowed(reached_ready) {
                bail!("capability terminal bridge closed while replaying input");
            }
            if wait_to_reconnect(
                session_id,
                &mut *view,
                input_rx,
                viewport,
                &mut resize_tick,
                &mut liveness_tick,
                &|| shutdown_requested() || session_ended(),
                &mut input_replay,
            )
            .await
            {
                return Ok(());
            }
            continue;
        }

        let exit = loop {
            tokio::select! {
                Some(input) = input_rx.recv() => {
                    match input {
                        AttachInput::Bytes(bytes) => {
                            if bytes.is_empty() {
                                continue;
                            }
                            let child = match decode_remote_input(
                                view,
                                remote_page_rows(*viewport),
                                &bytes,
                            ) {
                                Ok(child) => child,
                                Err(error) => {
                                    log_attach_event(
                                        session_id,
                                        "render_error",
                                        &format!("{error:#}"),
                                    );
                                    break AttachConnectionExit::Stop;
                                }
                            };
                            if child.is_empty() {
                                continue;
                            }
                            let bytes_b64 = base64::engine::general_purpose::STANDARD.encode(&child);
                            let input_seq = input_replay.next_seq;
                            input_replay.next_seq = input_replay.next_seq.saturating_add(1);
                            input_replay.pending.push_back((input_seq, bytes_b64.clone()));
                            if send_ws_json(
                                &mut ws_tx,
                                session_id,
                                "term.input",
                                json!({
                                    "op": "term.input",
                                    "session": wire_session_id,
                                    "stream_id": input_stream_id,
                                    "input_seq": input_seq,
                                    "bytes_b64": bytes_b64,
                                }),
                            ).await.is_err() {
                                break AttachConnectionExit::Reconnect;
                            }
                        }
                        AttachInput::Detach => {
                            log_attach_event(session_id, "user_detached", "F12 or Ctrl+B D");
                            break AttachConnectionExit::Stop;
                        }
                        AttachInput::Status => {
                            log_attach_event(session_id, "status_requested", "F11 or Ctrl+B S");
                            let title = crate::pty::terminal_session_title(session_id);
                            let state = crate::session::load_record(session_id)
                                .map(|record| record.state.as_str().to_string())
                                .unwrap_or_else(|_| "live".to_string());
                            let banner = crate::pty::terminal_session_status_banner(session_id, &title, &state);
                            if let Err(error) = view.show_status(banner) {
                                log_attach_event(
                                    session_id,
                                    "render_error",
                                    &format!("{error:#}"),
                                );
                                break AttachConnectionExit::Stop;
                            }
                        }
                    }
                }
                message = ws_rx.next() => {
                    let message = match message {
                        None => {
                            log_attach_event(session_id, "reconnect", "websocket clean EOF");
                            break AttachConnectionExit::Reconnect;
                        }
                        Some(Err(error)) => {
                            log_attach_event(
                                session_id,
                                "reconnect",
                                &format!("websocket read error: {error}"),
                            );
                            break AttachConnectionExit::Reconnect;
                        }
                        Some(Ok(message)) => message,
                    };
                    match message {
                        TungsteniteMessage::Text(text) => {
                            if let Ok(frame) = serde_json::from_str::<Json>(&text)
                                && frame.get("type").and_then(Json::as_str)
                                    == Some("term.input.ack")
                                && frame.get("session_id").and_then(Json::as_str)
                                    == Some(wire_session_id.as_str())
                                && frame.get("stream_id").and_then(Json::as_str)
                                    == Some(input_stream_id.as_str())
                                && let Some(acked) = frame.get("input_seq").and_then(Json::as_u64)
                            {
                                while input_replay.pending
                                    .front()
                                    .is_some_and(|(input_seq, _)| *input_seq <= acked)
                                {
                                    input_replay.pending.pop_front();
                                }
                                continue;
                            }
                            if let Ok(frame) = serde_json::from_str::<Json>(&text)
                                && frame.get("type").and_then(Json::as_str)
                                    == Some("term.input.reset")
                                && frame.get("session_id").and_then(Json::as_str)
                                    == Some(wire_session_id.as_str())
                                && frame.get("stream_id").and_then(Json::as_str)
                                    == Some(input_stream_id.as_str())
                                && let Some(mut next_input_seq) =
                                    frame.get("next_input_seq").and_then(Json::as_u64)
                            {
                                input_stream_id =
                                    format!("term:{}", crate::federation::random_hex(12));
                                for (input_seq, _) in &mut input_replay.pending {
                                    *input_seq = next_input_seq;
                                    next_input_seq = next_input_seq.saturating_add(1);
                                }
                                input_replay.next_seq = next_input_seq;
                                if replay_pending_input(
                                    &mut ws_tx,
                                    &wire_session_id,
                                    &input_stream_id,
                                    &input_replay.pending,
                                )
                                .await
                                .is_err()
                                {
                                    break AttachConnectionExit::Reconnect;
                                }
                                continue;
                            }
                            match handle_ws_text(view, &text)? {
                                WsTextAction::Continue => {
                                    if let Err(error) = view.render(false) {
                                        log_attach_event(
                                            session_id,
                                            "render_error",
                                            &format!("{error:#}"),
                                        );
                                        break AttachConnectionExit::Stop;
                                    }
                                }
                                WsTextAction::Stop(detail) => {
                                    log_attach_event(session_id, "daemon_error_notice", &detail);
                                    break AttachConnectionExit::Error(detail);
                                }
                                WsTextAction::Reconnect(detail) => {
                                    log_attach_event(session_id, "reconnect", &detail);
                                    break AttachConnectionExit::Reconnect;
                                }
                            }
                        }
                        TungsteniteMessage::Binary(_) => {}
                        TungsteniteMessage::Ping(bytes) => {
                            if let Err(error) = ws_tx.send(TungsteniteMessage::Pong(bytes)).await {
                                log_attach_event(
                                    session_id,
                                    "reconnect",
                                    &format!("websocket pong write error: {error}"),
                                );
                                break AttachConnectionExit::Reconnect;
                            }
                        }
                        TungsteniteMessage::Pong(_) | TungsteniteMessage::Frame(_) => {}
                        TungsteniteMessage::Close(frame) => {
                            let detail = frame.map_or_else(
                                || "websocket close without frame".to_string(),
                                |frame| format!(
                                    "websocket close code={:?} reason={}",
                                    frame.code, frame.reason
                                ),
                            );
                            log_attach_event(session_id, "reconnect", &detail);
                            break AttachConnectionExit::Reconnect;
                        }
                    }
                }
                _ = resize_tick.tick() => {
                    let Ok(next) = terminal::size() else {
                        continue;
                    };
                    if next.0 == 0 || next.1 == 0 || next == *viewport {
                        continue;
                    }
                    *viewport = next;
                    view.resize(viewport.0, viewport.1);
                    if send_ws_json(
                        &mut ws_tx,
                        session_id,
                        "term.resize",
                        json!({
                            "op": "term.resize",
                            "session": session_id,
                            "viewport": { "cols": viewport.0, "rows": viewport.1 },
                        }),
                    ).await.is_err() {
                        break AttachConnectionExit::Reconnect;
                    }
                }
                _ = liveness_tick.tick() => {
                    if shutdown_requested() {
                        log_attach_event(session_id, "signal", "shutdown requested");
                        break AttachConnectionExit::Stop;
                    }
                    if session_ended() {
                        log_attach_event(session_id, "session_ended", "liveness check");
                        break AttachConnectionExit::Stop;
                    }
                }
                _ = render_tick.tick() => {
                    if let Err(error) = view.maintain_chrome() {
                        log_attach_event(
                            session_id,
                            "render_error",
                            &format!("{error:#}"),
                        );
                        break AttachConnectionExit::Stop;
                    }
                    if let Err(error) = view.render(false) {
                        log_attach_event(
                            session_id,
                            "render_error",
                            &format!("{error:#}"),
                        );
                        break AttachConnectionExit::Stop;
                    }
                }
            }
        };

        if matches!(exit, AttachConnectionExit::Stop) {
            send_ws_json(
                &mut ws_tx,
                session_id,
                "term.detach",
                json!({ "op": "term.detach", "session": session_id }),
            )
            .await
            .ok();
            return Ok(());
        }

        if let AttachConnectionExit::Error(detail) = exit {
            bail!("terminal attach rejected: {detail}");
        }

        if !reconnect_allowed(reached_ready) {
            return Ok(());
        }
        if wait_to_reconnect(
            session_id,
            &mut *view,
            input_rx,
            viewport,
            &mut resize_tick,
            &mut liveness_tick,
            &|| shutdown_requested() || session_ended(),
            &mut input_replay,
        )
        .await
        {
            return Ok(());
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn wait_to_reconnect<W, F>(
    session_id: &str,
    view: &mut AttachView<W>,
    input_rx: &mut mpsc::UnboundedReceiver<AttachInput>,
    viewport: &mut (u16, u16),
    resize_tick: &mut tokio::time::Interval,
    liveness_tick: &mut tokio::time::Interval,
    should_stop: &F,
    input_replay: &mut AttachInputReplay,
) -> bool
where
    W: Write,
    F: Fn() -> bool,
{
    let delay = tokio::time::sleep(DAEMON_RECONNECT_DELAY);
    tokio::pin!(delay);
    loop {
        tokio::select! {
            _ = &mut delay => return false,
            Some(input) = input_rx.recv() => {
                match input {
                    AttachInput::Detach => {
                        log_attach_event(session_id, "user_detached", "F12 or Ctrl+B D");
                        return true;
                    }
                    AttachInput::Bytes(bytes) if !bytes.is_empty() => {
                        // The wheel stays a viewport scroll across the gap:
                        // queueing it would replay a scroll as child input
                        // once the new handshake lands.
                        let child = match decode_remote_input(
                            view,
                            remote_page_rows(*viewport),
                            &bytes,
                        ) {
                            Ok(child) => child,
                            Err(error) => {
                                log_attach_event(
                                    session_id,
                                    "render_error",
                                    &format!("{error:#}"),
                                );
                                return true;
                            }
                        };
                        if child.is_empty() {
                            continue;
                        }
                        let bytes_b64 =
                            base64::engine::general_purpose::STANDARD.encode(child);
                        input_replay.pending.push_back((input_replay.next_seq, bytes_b64));
                        input_replay.next_seq = input_replay.next_seq.saturating_add(1);
                    }
                    AttachInput::Bytes(_) => {}
                    AttachInput::Status => {}
                }
            }
            _ = resize_tick.tick() => {
                if let Ok(next) = terminal::size()
                    && next.0 > 0
                    && next.1 > 0
                {
                    *viewport = next;
                }
            }
            _ = liveness_tick.tick() => {
                if should_stop() {
                    log_attach_event(session_id, "stop_requested", "while reconnecting");
                    return true;
                }
            }
        }
    }
}

async fn replay_pending_input<S>(
    sink: &mut S,
    session_id: &str,
    input_stream_id: &str,
    pending: &VecDeque<(u64, String)>,
) -> Result<()>
where
    S: futures::Sink<TungsteniteMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    for (input_seq, bytes_b64) in pending {
        send_ws_json(
            sink,
            session_id,
            "term.input replay",
            json!({
                "op": "term.input",
                "session": session_id,
                "stream_id": input_stream_id,
                "input_seq": input_seq,
                "bytes_b64": bytes_b64,
            }),
        )
        .await?;
    }
    Ok(())
}

async fn send_ws_json<S>(
    sink: &mut S,
    session_id: &str,
    operation: &str,
    payload: Json,
) -> Result<()>
where
    S: futures::Sink<TungsteniteMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    if let Err(error) = sink
        .send(TungsteniteMessage::Text(payload.to_string().into()))
        .await
    {
        log_attach_event(
            session_id,
            "reconnect",
            &format!("websocket {operation} write error: {error}"),
        );
        return Err(error).context("send daemon websocket frame");
    }
    Ok(())
}

enum WsTextAction {
    Continue,
    Stop(String),
    Reconnect(String),
}

fn handle_ws_text<W: Write>(view: &mut AttachView<W>, text: &str) -> Result<WsTextAction> {
    let Ok(frame) = serde_json::from_str::<Json>(text) else {
        return Ok(WsTextAction::Continue);
    };
    match frame.get("type").and_then(Json::as_str) {
        Some("term.output") => {
            if let Some(bytes_b64) = frame.get("bytes_b64").and_then(Json::as_str) {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(bytes_b64)
                    .context("decode terminal output bytes")?;
                view.push_output(&bytes);
            }
        }
        Some("term.scrollback") => {
            let (Some(start_row), Some(end_row), Some(bytes_b64)) = (
                frame.get("start_row").and_then(Json::as_u64),
                frame.get("end_row").and_then(Json::as_u64),
                frame.get("bytes_b64").and_then(Json::as_str),
            ) else {
                return Ok(WsTextAction::Reconnect(
                    "terminal backfill chunk is missing its rows".to_string(),
                ));
            };
            let ansi = base64::engine::general_purpose::STANDARD
                .decode(bytes_b64)
                .context("decode terminal backfill chunk")?;
            view.push_history_chunk(start_row, end_row, ansi);
        }
        Some("term.scrollback.end") => {
            if view.finish_history().is_err() {
                return Ok(WsTextAction::Reconnect(
                    "terminal history ended before its model was built".to_string(),
                ));
            }
        }
        Some("term.resize") => {
            if let (Some(cols), Some(rows)) = (
                frame
                    .get("cols")
                    .and_then(Json::as_u64)
                    .and_then(|cols| u16::try_from(cols).ok()),
                frame
                    .get("rows")
                    .and_then(Json::as_u64)
                    .and_then(|rows| u16::try_from(rows).ok()),
            ) {
                view.resize(cols, rows);
            }
        }
        Some("term.state") | Some("term.ready") => {
            return Ok(WsTextAction::Reconnect(
                "wrapper restarted its terminal handshake".to_string(),
            ));
        }
        Some("term.stream.end") => {
            return Ok(WsTextAction::Reconnect(
                frame
                    .get("message")
                    .and_then(Json::as_str)
                    .unwrap_or("wrapper terminal stream ended")
                    .to_string(),
            ));
        }
        Some("notice") if frame.get("level").and_then(Json::as_str) == Some("error") => {
            return Ok(WsTextAction::Stop(frame.to_string()));
        }
        _ => {}
    }
    Ok(WsTextAction::Continue)
}

#[cfg(not(test))]
pub(crate) fn log_attach_event(session_id: &str, kind: &str, detail: &str) {
    let Ok(path) = crate::home_layout::ATTACH_LOG.prepare() else {
        return;
    };
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let build = crate::build_info::current();
    let entry = json!({
        "ts_ms": crate::session::now_ms(),
        "pid": std::process::id(),
        "session_id": session_id,
        "client_build": build.git_sha_short,
        "client_dirty": build.git_dirty,
        "kind": kind,
        "detail": detail,
    });
    // One write per line. The attach output thread and the input loop both log,
    // and `writeln!` reaches the file in several small writes, so O_APPEND only
    // keeps lines intact when the whole line is a single write. Interleaved
    // bytes from two threads produced unparseable entries.
    let _ = file.write_all(format!("{entry}\n").as_bytes());
}

#[cfg(test)]
pub(crate) fn log_attach_event(_session_id: &str, _kind: &str, _detail: &str) {}

/// route alternate-scroll wheel sequences and page keys to this attach's own
/// viewport, and let everything else through to the child untouched. attach
/// owns an alternate screen, so the outer terminal has no scrollback to move.
/// mouse reporting cannot be used because ghostty assigns the whole mouse to
/// the application whenever any reporting mode is active, which removes normal
/// drag selection. decset 1007 instead converts the wheel to legacy cursor
/// sequences while kitty event annotations keep physical arrow keys distinct.
fn local_attach_inputs(bytes: &[u8]) -> Vec<LocalAttachInput> {
    const PAGE_UP: &[u8] = b"\x1b[5~";
    const PAGE_DOWN: &[u8] = b"\x1b[6~";

    let mut inputs = Vec::new();
    let mut plain_start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if let Some((direction, sequence_len)) = if bytes[index..].starts_with(PAGE_UP) {
            Some((-1isize, PAGE_UP.len()))
        } else if bytes[index..].starts_with(PAGE_DOWN) {
            Some((1isize, PAGE_DOWN.len()))
        } else {
            None
        } {
            if plain_start < index {
                inputs.push(LocalAttachInput::Bytes(bytes[plain_start..index].to_vec()));
            }
            inputs.push(LocalAttachInput::ScrollPage(direction));
            index += sequence_len;
            plain_start = index;
            continue;
        }
        if let Some((rows, sequence_len)) = [
            (b"\x1b[A".as_slice(), -LOCAL_SCROLL_ROWS_PER_WHEEL),
            (b"\x1b[B".as_slice(), LOCAL_SCROLL_ROWS_PER_WHEEL),
            (b"\x1bOA".as_slice(), -LOCAL_SCROLL_ROWS_PER_WHEEL),
            (b"\x1bOB".as_slice(), LOCAL_SCROLL_ROWS_PER_WHEEL),
        ]
        .into_iter()
        .find_map(|(sequence, rows)| {
            bytes[index..]
                .starts_with(sequence)
                .then_some((rows, sequence.len()))
        }) {
            if plain_start < index {
                inputs.push(LocalAttachInput::Bytes(bytes[plain_start..index].to_vec()));
            }
            inputs.push(LocalAttachInput::ScrollRows(rows));
            index += sequence_len;
            plain_start = index;
            continue;
        }
        index += 1;
    }
    if plain_start < bytes.len() {
        inputs.push(LocalAttachInput::Bytes(bytes[plain_start..].to_vec()));
    }
    inputs
}

/// Rows one page key moves the remote viewport: the visible page minus the
/// overlap row, so consecutive pages share one context row.
fn remote_page_rows(viewport: (u16, u16)) -> isize {
    isize::try_from(viewport.1.saturating_sub(1)).unwrap_or(1)
}

/// Split one remote input batch into viewport scrolls and child-bound bytes.
/// Wheel and page keys scroll the view immediately — the view holds them
/// until its history model exists — and only real keystrokes come back for
/// the caller to queue or forward. A scroll paint failure means the outer
/// terminal is gone, so the caller ends the attach.
fn decode_remote_input<W: Write>(
    view: &mut AttachView<W>,
    page_rows: isize,
    bytes: &[u8],
) -> Result<Vec<u8>> {
    let mut child = Vec::new();
    for input in local_attach_inputs(bytes) {
        match input {
            LocalAttachInput::ScrollRows(rows) => view.scroll(rows)?,
            LocalAttachInput::ScrollPage(direction) => {
                view.scroll(direction.saturating_mul(page_rows))?
            }
            LocalAttachInput::Bytes(bytes) => child.extend_from_slice(&bytes),
        }
    }
    Ok(child)
}

/// Read the outer terminal and hand each keystroke batch to `send`. The sink
/// is a closure so the local attach (a std channel it drains synchronously)
/// and the federated attach (a tokio channel inside a select) share one
/// reader, one detach detector, and one kitty-key translation.
fn spawn_input_thread<S>(done: Arc<AtomicBool>, send: S) -> thread::JoinHandle<()>
where
    S: Fn(AttachInput) -> bool + Send + 'static,
{
    thread::spawn(move || {
        let mut detach = DetachDetector::default();
        let mut buf = [0u8; 128];
        let Some(mut tty_input) = open_tty_for_input() else {
            while !done.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
            }
            return;
        };

        loop {
            if done.load(Ordering::Relaxed) {
                break;
            }
            match tty_input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => match detach.accept(&translate_kitty_keys(&buf[..n])) {
                    DetachAction::Detach => {
                        send(AttachInput::Detach);
                        break;
                    }
                    DetachAction::Status => {
                        if !send(AttachInput::Status) {
                            break;
                        }
                    }
                    DetachAction::Forward(bytes) => {
                        if !send(AttachInput::Bytes(bytes)) {
                            break;
                        }
                    }
                },
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if let Some(bytes) = detach.take_expired_prefix()
                        && !send(AttachInput::Bytes(bytes))
                    {
                        break;
                    }
                    // Wait on the tty itself rather than sleeping between
                    // polls. A fixed sleep put its full interval in front of
                    // every keystroke — the dominant term in typing latency
                    // once the daemon relay was gone. The timeout only bounds
                    // how long an idle reader waits before rechecking `done`
                    // and the pending Ctrl+B prefix, both of which tolerate it.
                    // A hung-up terminal ends the attach; it can never produce
                    // the byte this loop is waiting for.
                    if !wait_for_tty_input(&tty_input, IDLE_INPUT_WAIT) {
                        break;
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })
}

/// rewrite kitty-keyboard `CSI u` key events back into the legacy bytes the
/// agent expects. the outer terminal only emits these because attach set the
/// disambiguate and report-event flags (see `KITTY_KEYBOARD_SET`); the agents
/// themselves run in legacy mode, so the annotations must not reach them.
///
/// The one behavior we actually want is shift+enter -> `\n` (newline insert,
/// verified against live claude and codex composers) while plain enter stays
/// `\r` (submit). Everything else is decoded back to its legacy byte so ctrl+c,
/// the `ctrl+b` detach prefix, alt-combos, tab, esc, and backspace keep working
/// even on terminals that route those through `CSI u`.
///
/// functional keys carry an event annotation such as `CSI 1;1:1 A`. remove the
/// annotation while retaining an explicit modifier field on cursor keys. that
/// keeps physical arrows distinct from alternate-scroll's `CSI A/B` wheel
/// sequences. a key sequence split across two reads is not reassembled, but
/// interactive keystrokes arrive atomically in practice.
fn translate_kitty_keys(chunk: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(chunk.len());
    let mut i = 0;
    while i < chunk.len() {
        if chunk[i] == 0x1b
            && let Some(end) = csi_u_len(&chunk[i..])
        {
            decode_csi_u(&chunk[i..i + end], &mut out);
            i += end;
            continue;
        }
        if chunk[i] == 0x1b
            && let Some(end) = kitty_functional_event_len(&chunk[i..])
        {
            decode_kitty_functional_event(&chunk[i..i + end], &mut out);
            i += end;
            continue;
        }
        out.push(chunk[i]);
        i += 1;
    }
    out
}

/// return the length of one kitty functional-key sequence carrying an event
/// type. the final byte stays in the traditional cursor/function-key family;
/// the `:<event>` field is what distinguishes it from alternate-scroll output.
fn kitty_functional_event_len(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 6 || bytes[0] != 0x1b || bytes[1] != b'[' {
        return None;
    }
    let mut has_event = false;
    let mut index = 2;
    while index < bytes.len() {
        match bytes[index] {
            b'0'..=b'9' | b';' => index += 1,
            b':' => {
                has_event = true;
                index += 1;
            }
            b'A' | b'B' | b'C' | b'D' | b'E' | b'F' | b'H' | b'P' | b'Q' | b'R' | b'S' | b'~'
                if has_event =>
            {
                return Some(index + 1);
            }
            _ => return None,
        }
    }
    None
}

fn decode_kitty_functional_event(seq: &[u8], out: &mut Vec<u8>) {
    let params = &seq[2..seq.len() - 1];
    let Some(separator) = params.iter().position(|byte| *byte == b';') else {
        out.extend_from_slice(seq);
        return;
    };
    let key = &params[..separator];
    let mut modifier_event = params[separator + 1..].split(|byte| *byte == b':');
    let modifiers = modifier_event.next().unwrap_or_default();
    let event = modifier_event.next().unwrap_or_default();
    if key.is_empty()
        || modifiers.is_empty()
        || modifier_event.next().is_some()
        || !key.iter().all(u8::is_ascii_digit)
        || !modifiers.iter().all(u8::is_ascii_digit)
        || !event.iter().all(u8::is_ascii_digit)
    {
        out.extend_from_slice(seq);
        return;
    }
    if event == b"3" {
        return;
    }
    if event != b"1" && event != b"2" {
        out.extend_from_slice(seq);
        return;
    }

    out.extend_from_slice(b"\x1b[");
    out.extend_from_slice(key);
    if seq[seq.len() - 1] != b'~' || modifiers != b"1" {
        out.push(b';');
        out.extend_from_slice(modifiers);
    }
    out.push(seq[seq.len() - 1]);
}

/// If `bytes` starts with a complete `CSI <params> u` sequence (params limited
/// to digits, `;`, `:`), return its length including the final `u`. Any other
/// final byte (or an overlong/unterminated run) returns `None` so the sequence
/// passes through untouched.
fn csi_u_len(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 3 || bytes[0] != 0x1b || bytes[1] != b'[' {
        return None;
    }
    let mut j = 2;
    while j < bytes.len() {
        match bytes[j] {
            b'0'..=b'9' | b';' | b':' => j += 1,
            b'u' => return Some(j + 1),
            _ => return None,
        }
    }
    None
}

/// Decode one `CSI u` sequence (`\x1b[ <codepoint>[:..][;<mods>[:<event>]] u`)
/// into legacy bytes appended to `out`.
fn decode_csi_u(seq: &[u8], out: &mut Vec<u8>) {
    // strip the `\x1b[` prefix and trailing `u`.
    let params = &seq[2..seq.len() - 1];
    let mut fields = params.split(|&b| b == b';');
    let key_field = fields.next().unwrap_or(&[]);
    let mod_field = fields.next();

    // a field may carry `:`-separated sub-values; the first is the one we want.
    let first_num = |field: &[u8]| -> Option<u32> {
        let head = field.split(|&b| b == b':').next().unwrap_or(&[]);
        std::str::from_utf8(head).ok()?.parse().ok()
    };
    let Some(codepoint) = first_num(key_field) else {
        return;
    };
    // kitty encodes modifiers as 1 + bitmask; drop release/repeat events.
    let mods = mod_field.and_then(first_num).unwrap_or(1).saturating_sub(1);
    let event = mod_field
        .and_then(|f| f.split(|&b| b == b':').nth(1))
        .and_then(|e| std::str::from_utf8(e).ok())
        .and_then(|e| e.parse::<u32>().ok());
    if event == Some(3) {
        return; // key release
    }
    let shift = mods & 1 != 0;
    let alt = mods & 2 != 0;
    let ctrl = mods & 4 != 0;

    match codepoint {
        13 => out.extend_from_slice(if shift { b"\n" } else { b"\r" }),
        9 if shift => out.extend_from_slice(b"\x1b[Z"),
        9 => out.push(b'\t'),
        27 => out.push(0x1b),
        127 => out.push(0x7f),
        _ => {
            if alt {
                out.push(0x1b);
            }
            if codepoint < 128 {
                let mut byte = codepoint as u8;
                if ctrl && (0x40..0x7f).contains(&byte.to_ascii_uppercase()) {
                    byte = byte.to_ascii_uppercase() & 0x1f;
                }
                out.push(byte);
            } else if let Some(ch) = char::from_u32(codepoint) {
                let mut b = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
            }
        }
    }
}

#[derive(Default)]
struct DetachDetector {
    pending_prefix_at: Option<Instant>,
    pending_function_key: Option<(Instant, Vec<u8>)>,
}

#[derive(Debug, PartialEq, Eq)]
enum DetachAction {
    Detach,
    Status,
    Forward(Vec<u8>),
}

impl DetachDetector {
    fn accept(&mut self, chunk: &[u8]) -> DetachAction {
        let now = Instant::now();
        let mut bytes = self
            .pending_function_key
            .take()
            .map(|(_, bytes)| bytes)
            .unwrap_or_default();
        bytes.extend_from_slice(chunk);

        if contains_bytes(&bytes, b"\x1b[24~") {
            self.pending_prefix_at = None;
            return DetachAction::Detach;
        }
        if contains_bytes(&bytes, crate::pty::LOCAL_SESSION_STATUS_KEY) {
            self.pending_prefix_at = None;
            return DetachAction::Status;
        }

        let mut pending_len = 0;
        for key in [b"\x1b[24~".as_slice(), crate::pty::LOCAL_SESSION_STATUS_KEY] {
            for prefix_len in 1..key.len() {
                if bytes.ends_with(&key[..prefix_len]) {
                    pending_len = pending_len.max(prefix_len);
                }
            }
        }
        if pending_len > 0 {
            let pending = bytes.split_off(bytes.len() - pending_len);
            self.pending_function_key = Some((now, pending));
        }

        let mut out = Vec::with_capacity(bytes.len() + 1);
        for byte in bytes {
            if let Some(prefix_at) = self.pending_prefix_at.take() {
                if now.duration_since(prefix_at) <= TMUX_DETACH_TIMEOUT {
                    if matches!(byte, b'd' | b'D') {
                        return DetachAction::Detach;
                    }
                    if matches!(byte, b's' | b'S') {
                        return DetachAction::Status;
                    }
                }
                out.push(TMUX_PREFIX);
            }

            if byte == TMUX_PREFIX {
                self.pending_prefix_at = Some(now);
            } else {
                out.push(byte);
            }
        }

        DetachAction::Forward(out)
    }

    fn take_expired_prefix(&mut self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        if self
            .pending_function_key
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() > FUNCTION_KEY_TIMEOUT)
            && let Some((_, pending)) = self.pending_function_key.take()
        {
            bytes.extend(pending);
        }
        if self
            .pending_prefix_at
            .is_some_and(|at| at.elapsed() > TMUX_DETACH_TIMEOUT)
        {
            self.pending_prefix_at = None;
            bytes.push(TMUX_PREFIX);
        }
        (!bytes.is_empty()).then_some(bytes)
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Block until the terminal has a byte to read or the timeout expires.
///
/// Returns `false` once the terminal is gone, which ends the attach.
///
/// the hangup case is why this reports anything at all. A closed terminal is
/// readable with zero bytes available, while a live keypress is readable with
/// at least one byte. Checking both conditions ends a dead reader without
/// confusing a timeout with a hangup.
///
/// use `select`, not `poll`: Darwin reports `POLLNVAL` for a valid descriptor
/// opened through `/dev/tty`, which made every local attach exit immediately.
#[cfg(unix)]
fn wait_for_tty_input(tty: &fs::File, timeout: Duration) -> bool {
    let fd = tty.as_raw_fd();
    let mut read_fds: libc::fd_set = unsafe { std::mem::zeroed() };
    // safety: `fd` belongs to the live file borrowed for this call.
    unsafe {
        libc::FD_SET(fd, &mut read_fds);
    }
    let mut timeout = libc::timeval {
        tv_sec: timeout.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    // safety: `read_fds` contains only the live descriptor above, and select
    // mutates both stack values only for the duration of this call.
    let rc = unsafe {
        libc::select(
            fd + 1,
            &mut read_fds,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut timeout,
        )
    };
    if rc < 0 {
        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            return true;
        }
        return false;
    }
    if rc == 0 {
        return true;
    }

    let mut available: libc::c_int = 0;
    // safety: `available` is writable for the duration of the ioctl.
    let ioctl_rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut available) };
    ioctl_rc == 0 && available > 0
}

#[cfg(not(unix))]
fn wait_for_tty_input(_tty: &fs::File, timeout: Duration) -> bool {
    thread::sleep(timeout);
    true
}

/// Open `/dev/tty` write-only for the attached screen. Attach already refuses
/// to run without an interactive terminal, so this is the same device as
/// stdout — but it is an owned handle with no line buffering, which lets the
/// output thread own the screen guard and write whole PTY frames in one call.
fn open_tty_for_output() -> Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .context("open the controlling terminal for attach output")
}

/// Open `/dev/tty` read-only and put it in non-blocking mode. Returns
/// `None` when no controlling tty is available.
#[cfg(unix)]
fn open_tty_for_input() -> Option<fs::File> {
    let file = fs::OpenOptions::new().read(true).open("/dev/tty").ok()?;
    let fd = file.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return None;
    }
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc < 0 {
        return None;
    }
    Some(file)
}

#[cfg(not(unix))]
fn open_tty_for_input() -> Option<fs::File> {
    None
}

#[cfg(test)]
mod tests {
    use super::{
        AttachConnection, AttachInput, AttachScreen, AttachView, attach_loop, contains_bytes,
    };

    /// A remote attach view with `seed` already on its grid, ready for
    /// `term.output` frames. Returns the writer (for paint assertions) and
    /// the view.
    fn view_with_seed(
        rows: u16,
        cols: u16,
        seed: &[u8],
    ) -> (SharedWriter, AttachView<SharedWriter>) {
        let mut source = crate::terminal_engine::TerminalEngine::new(rows, cols, 1024 * 1024)
            .expect("source terminal");
        source.feed(seed);
        let baseline = source.rehydrate().expect("source baseline");
        let writer = SharedWriter::default();
        let screen = AttachScreen::enter(writer.clone(), "test-session").expect("attach screen");
        let mut view = AttachView::new(screen, "test-session", "test-session".to_string());
        view.install_initial(baseline.cols, baseline.rows, baseline.ansi)
            .expect("initial paint");
        (writer, view)
    }

    /// Feed raw child bytes as one `term.output` frame, as the bridge would
    /// deliver them.
    fn feed_output_frame(view: &mut AttachView<SharedWriter>, chunk: &[u8]) {
        use base64::Engine;

        let frame = serde_json::json!({
            "type": "term.output",
            "bytes_b64": base64::engine::general_purpose::STANDARD.encode(chunk),
        })
        .to_string();
        super::handle_ws_text(view, &frame).expect("output frame");
    }

    use crate::test_loopback::accept_fixture_websocket;
    use base64::Engine as _;
    use futures::{SinkExt, StreamExt};
    use serde_json::Value as Json;
    use std::io::{self, Write};

    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;

    #[derive(Clone, Default)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn terminal_render_preserves_decoded_text_and_filters_child_mouse_modes() {
        {
            // The child enables mouse reporting (split across frames, as live
            // output chunks split anywhere). The engine consumes the modes and
            // snapshots never carry them, so the outer terminal keeps native
            // selection: no enable may appear, and every frame ends mouse-free.
            let (writer, mut view) = view_with_seed(4, 24, b"before");
            for chunk in [
                b"\x1b".as_slice(),
                b"[?",
                b"1000",
                b"hvisible\x1b[?1006h",
                b"\x1b[?1003lafter",
            ] {
                feed_output_frame(&mut view, chunk);
            }
            view.render(true).expect("render");
            let output = writer.0.lock().unwrap().clone();
            for enable in [
                b"\x1b[?9h".as_slice(),
                b"\x1b[?1000h",
                b"\x1b[?1001h",
                b"\x1b[?1002h",
                b"\x1b[?1003h",
                b"\x1b[?1005h",
                b"\x1b[?1006h",
                b"\x1b[?1015h",
                b"\x1b[?1016h",
            ] {
                assert!(
                    !contains_bytes(&output, enable),
                    "child mouse enable must not reach the outer terminal: {enable:?}"
                );
            }
            assert!(
                contains_bytes(&output, b"visibleafter"),
                "the grid text around the modes must still paint"
            );
        }

        {
            // Box drawing character '─' is \xe2\x94\x80 (3 bytes).
            // Split chunk 1: prefix + first 2 bytes of '─'
            // Split chunk 2: 3rd byte of '─' + rest
            let (writer, mut view) = view_with_seed(24, 80, b"");
            feed_output_frame(&mut view, b"box-start: \xe2\x94");
            feed_output_frame(&mut view, b"\x80 \xe2\x94\x80\xe2\x94\x80 box-end");
            view.render(true).expect("render");
            let output = writer.0.lock().unwrap().clone();

            let valid_utf8 =
                std::str::from_utf8(&output).expect("output stream must be valid UTF-8");
            assert!(
                !valid_utf8.contains('\u{FFFD}'),
                "Output must not contain unicode replacement character, but got: {valid_utf8:?}"
            );
            assert!(
                valid_utf8.contains("box-start: ─ ── box-end"),
                "Box-drawing glyphs must be intact, but got: {valid_utf8:?}"
            );
        }
    }

    #[tokio::test]
    async fn acknowledged_input_is_not_replayed_when_attached_by_slug() {
        // attach by slug; the daemon answers with the canonical id. Input the
        // daemon acknowledged must not be replayed on reconnect, or a daemon
        // restart re-types everything the user sent since attach.
        let first_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_url = format!("ws://{}", first_listener.local_addr().unwrap());
        let second_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_url = format!("ws://{}", second_listener.local_addr().unwrap());
        let state = serde_json::json!({
            "type": "term.state",
            "cols": 80,
            "rows": 24,
            "session_id": "p-canonical",
            "screen_b64": base64::engine::general_purpose::STANDARD.encode(b"\x1bcscreen"),
        })
        .to_string();

        let first_state = state.clone();
        let first = tokio::spawn(async move {
            let mut ws = accept_fixture_websocket(&first_listener).await;
            ws.next().await.unwrap().unwrap();
            ws.send(Message::Text(first_state.into())).await.unwrap();
            ws.send(Message::Text(r#"{"type":"term.ready"}"#.into()))
                .await
                .unwrap();
            let input: Json =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            ws.send(Message::Text(
                serde_json::json!({
                    "type": "term.input.ack",
                    "session_id": "p-canonical",
                    "stream_id": input["stream_id"],
                    "input_seq": input["input_seq"],
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            // let the ack land before the connection drops, as a restart would.
            tokio::time::sleep(Duration::from_millis(100)).await;
            input
        });
        let second = tokio::spawn(async move {
            let mut ws = accept_fixture_websocket(&second_listener).await;
            ws.next().await.unwrap().unwrap();
            ws.send(Message::Text(state.into())).await.unwrap();
            ws.send(Message::Text(r#"{"type":"term.ready"}"#.into()))
                .await
                .unwrap();
            let mut replayed = Vec::new();
            while let Ok(Some(Ok(message))) =
                tokio::time::timeout(Duration::from_millis(300), ws.next()).await
            {
                let frame: Json = serde_json::from_str(message.to_text().unwrap()).unwrap();
                if frame["op"] == "term.input" {
                    replayed.push(frame);
                }
            }
            ws.send(Message::Text(r#"{"type":"notice","level":"error"}"#.into()))
                .await
                .unwrap();
            replayed
        });

        let mut refresh_url = || -> anyhow::Result<String> { Ok(second_url.clone()) };
        let (input_tx, mut input_rx) = mpsc::unbounded_channel();
        input_tx
            .send(AttachInput::Bytes(b"typed-once".to_vec()))
            .unwrap();
        let mut viewport = (80, 24);
        let writer = SharedWriter::default();
        let screen = AttachScreen::enter(writer.clone(), "test-session").expect("attach screen");
        let mut view = AttachView::new(screen, "test-session", "test-session".to_string());
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            attach_loop(
                AttachConnection {
                    session_id: "native-apps-lead",
                    url: &first_url,
                    refresh_url: Some(&mut refresh_url),
                    actor_credentials: None,
                    federation_credentials: None,
                    connect_timeout: None,
                    connect_retry_timeout: None,
                    handshake_timeout: Duration::from_secs(10),
                    retry_initial_failure: true,
                    reconnect_after_ready: true,
                },
                &mut view,
                &mut input_rx,
                &mut viewport,
                || false,
                || false,
            ),
        )
        .await
        .expect("attach should end on the second connection's error notice");
        let input = first.await.unwrap();
        let replayed = second.await.unwrap();
        assert!(
            replayed.is_empty(),
            "acknowledged input replayed: {replayed:?}"
        );
        assert_eq!(input["session"], "p-canonical");
    }

    #[tokio::test]
    async fn terminal_attach_preserves_input_and_output_across_reconnect() {
        {
            let first_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let first_url = format!("ws://{}", first_listener.local_addr().unwrap());
            let second_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let second_url = format!("ws://{}", second_listener.local_addr().unwrap());

            let first = tokio::spawn(async move {
                let mut ws = accept_fixture_websocket(&first_listener).await;
                ws.next().await.unwrap().unwrap();
                ws.send(Message::Text(
                serde_json::json!({
                    "type": "term.state",
                    "cols": 80,
                    "rows": 24,
                    "screen_b64": base64::engine::general_purpose::STANDARD.encode(b"\x1bcfirst"),
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
                ws.send(Message::Text(r#"{"type":"term.ready"}"#.into()))
                    .await
                    .unwrap();
                let input: Json =
                    serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                        .unwrap();
                input
            });
            let second = tokio::spawn(async move {
                let mut ws = accept_fixture_websocket(&second_listener).await;
                let mut operations = Vec::new();
                let frame: Json =
                    serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                        .unwrap();
                operations.push(frame["op"].as_str().unwrap().to_string());
                ws.send(Message::Text(
                serde_json::json!({
                    "type": "term.state",
                    "cols": 80,
                    "rows": 24,
                    "screen_b64": base64::engine::general_purpose::STANDARD.encode(b"\x1bcsecond"),
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
                ws.send(Message::Text(r#"{"type":"term.ready"}"#.into()))
                    .await
                    .unwrap();
                let replay: Json =
                    serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                        .unwrap();
                ws.send(Message::Text(r#"{"type":"notice","level":"error"}"#.into()))
                    .await
                    .unwrap();
                (operations, replay)
            });

            let mut refreshes = 0;
            let mut refresh_url = || -> anyhow::Result<String> {
                refreshes += 1;
                Ok(second_url.clone())
            };
            let (input_tx, mut input_rx) = mpsc::unbounded_channel();
            input_tx
                .send(AttachInput::Bytes(b"held-input".to_vec()))
                .unwrap();
            let mut viewport = (80, 24);
            let writer = SharedWriter::default();
            let screen =
                AttachScreen::enter(writer.clone(), "test-session").expect("attach screen");
            let mut view = AttachView::new(screen, "test-session", "test-session".to_string());
            let error = tokio::time::timeout(
                Duration::from_secs(3),
                attach_loop(
                    AttachConnection {
                        session_id: "ab-capability-refresh-test",
                        url: &first_url,
                        refresh_url: Some(&mut refresh_url),
                        actor_credentials: None,
                        federation_credentials: None,
                        connect_timeout: None,
                        connect_retry_timeout: None,
                        handshake_timeout: Duration::from_secs(10),
                        retry_initial_failure: true,
                        reconnect_after_ready: true,
                    },
                    &mut view,
                    &mut input_rx,
                    &mut viewport,
                    || false,
                    || false,
                ),
            )
            .await
            .expect("attach should reach the refreshed capability")
            .unwrap_err();
            assert!(
                error.to_string().contains("terminal attach rejected"),
                "unexpected attach result: {error:#}"
            );
            assert_eq!(refreshes, 1);
            let first_input = first.await.unwrap();
            let (operations, replay) = second.await.unwrap();
            assert_eq!(operations, ["term.attach"]);
            assert_eq!(first_input["op"], "term.input");
            assert_eq!(replay["op"], "term.input");
            assert_eq!(replay["stream_id"], first_input["stream_id"]);
            assert_eq!(replay["input_seq"], first_input["input_seq"]);
            assert_eq!(replay["bytes_b64"], first_input["bytes_b64"]);
        }

        {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let (observed_tx, mut observed_rx) = mpsc::unbounded_channel();
            let server = tokio::spawn(async move {
                let mut ws = accept_fixture_websocket(&listener).await;
                ws.next().await.unwrap().unwrap();
                ws.send(Message::Text(
                serde_json::json!({
                    "type": "term.state",
                    "cols": 80,
                    "rows": 24,
                    "screen_b64": base64::engine::general_purpose::STANDARD.encode(b"\x1bcstate"),
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
                ws.send(Message::Text(r#"{"type":"term.ready"}"#.into()))
                    .await
                    .unwrap();

                for input_index in 0..4 {
                    let frame: Json =
                        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                            .unwrap();
                    observed_tx.send(frame.clone()).unwrap();
                    let response = if input_index == 1 {
                        serde_json::json!({
                            "type": "term.input.reset",
                            "session_id": frame["session"],
                            "stream_id": frame["stream_id"],
                            "next_input_seq": 1,
                        })
                    } else {
                        serde_json::json!({
                            "type": "term.input.ack",
                            "session_id": frame["session"],
                            "stream_id": frame["stream_id"],
                            "input_seq": frame["input_seq"],
                        })
                    };
                    ws.send(Message::Text(response.to_string().into()))
                        .await
                        .unwrap();
                }
                ws.send(Message::Text(
                    r#"{"type":"notice","level":"error","message":"test complete"}"#.into(),
                ))
                .await
                .unwrap();
            });

            let (input_tx, mut input_rx) = mpsc::unbounded_channel();
            let attach = async {
                let mut viewport = (80, 24);
                let writer = SharedWriter::default();
                let screen =
                    AttachScreen::enter(writer.clone(), "test-session").expect("attach screen");
                let mut view = AttachView::new(screen, "test-session", "test-session".to_string());
                attach_loop(
                    AttachConnection {
                        session_id: "ab-input-reset-test",
                        url: &url,
                        refresh_url: None,
                        actor_credentials: None,
                        federation_credentials: None,
                        connect_timeout: None,
                        connect_retry_timeout: None,
                        handshake_timeout: Duration::from_secs(10),
                        retry_initial_failure: false,
                        reconnect_after_ready: true,
                    },
                    &mut view,
                    &mut input_rx,
                    &mut viewport,
                    || false,
                    || false,
                )
                .await
            };
            let drive_input = async {
                input_tx.send(AttachInput::Bytes(b"A".to_vec())).unwrap();
                let first = tokio::time::timeout(Duration::from_secs(1), observed_rx.recv())
                    .await
                    .expect("first input should reach the daemon")
                    .unwrap();
                input_tx.send(AttachInput::Bytes(b"B".to_vec())).unwrap();
                let rejected = tokio::time::timeout(Duration::from_secs(1), observed_rx.recv())
                    .await
                    .expect("second input should reach the restarted daemon")
                    .unwrap();
                let replay = tokio::time::timeout(Duration::from_secs(1), observed_rx.recv())
                    .await
                    .expect("reset input should be replayed on a new lane")
                    .unwrap();
                input_tx.send(AttachInput::Bytes(b"C".to_vec())).unwrap();
                let later = tokio::time::timeout(Duration::from_secs(1), observed_rx.recv())
                    .await
                    .expect("later input should follow the reset sequence")
                    .unwrap();
                (first, rejected, replay, later)
            };
            let (attach, (first, rejected, replay, later)) = tokio::join!(attach, drive_input);

            assert_eq!(first["input_seq"], 1);
            assert_eq!(first["bytes_b64"], "QQ==");
            assert_eq!(rejected["stream_id"], first["stream_id"]);
            assert_eq!(rejected["input_seq"], 2);
            assert_eq!(rejected["bytes_b64"], "Qg==");
            assert_ne!(replay["stream_id"], rejected["stream_id"]);
            assert_eq!(replay["input_seq"], 1);
            assert_eq!(replay["bytes_b64"], "Qg==");
            assert_eq!(later["stream_id"], replay["stream_id"]);
            assert_eq!(later["input_seq"], 2);
            assert_eq!(later["bytes_b64"], "Qw==");

            let error = attach.unwrap_err();
            assert!(error.to_string().contains("terminal attach rejected"));
            server.await.unwrap();
        }
    }
}
