//! Diagnostic status output.
//!
//! Benign `[team-machine] …` status lines (transport selection, session banner,
//! sidecar spawn) are noise in an interactive terminal — the user asked for
//! them to be silent by default. They are still meaningful when the process
//! is being driven by another one: `commands::spawn` and `tui::pty_bridge`
//! parse the prefixed `session <id> …` handshake off the child's stderr,
//! and the daemon integration test asserts on `registered worker`.
//!
//! So the single rule for a status line is: emit it when stderr is captured
//! (not a TTY) or when the user opted in with `diagnostics.verbose`. Genuine
//! errors and warnings bypass this and always use `eprintln!`.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::sync::OnceLock;

thread_local! {
    static STARTUP_PROGRESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static STARTUP_PATH_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static STARTUP_MEMO: RefCell<HashMap<String, Box<dyn Any>>> = RefCell::new(HashMap::new());
}

/// per-path progress lines printed per startup; a refusal after a wide config
/// scan otherwise dumps one line per file read into the caller's context.
const STARTUP_PATH_LINE_LIMIT: usize = 40;

/// scope filesystem progress to wrapper initialization, keeping daemon config reads quiet.
pub(crate) fn with_startup_progress<T>(run: impl FnOnce() -> T) -> T {
    let _restore = startup_progress_scope();
    run()
}

pub(crate) struct StartupProgressScope {
    previous: bool,
    // the thread-local state must be restored on the initializing thread.
    _thread: std::marker::PhantomData<*mut ()>,
}

impl Drop for StartupProgressScope {
    fn drop(&mut self) {
        STARTUP_PROGRESS.set(self.previous);
    }
}

pub(crate) fn startup_progress_scope() -> StartupProgressScope {
    let previous = STARTUP_PROGRESS.replace(true);
    STARTUP_PATH_LINES.set(0);
    // a fresh startup must not reuse another scope's directory answers.
    if !previous {
        STARTUP_MEMO.with(|memo| memo.borrow_mut().clear());
    }
    StartupProgressScope {
        previous,
        _thread: std::marker::PhantomData,
    }
}

fn startup_memo_key(bucket: &str, key: &str) -> String {
    let mut combined = String::with_capacity(bucket.len() + 1 + key.len());
    combined.push_str(bucket);
    combined.push('\u{1}');
    combined.push_str(key);
    combined
}

/// one filesystem answer from this thread's current startup scope.
/// outside startup this is always a miss, so a daemon read stays fresh.
pub(crate) fn startup_memo_get<T: Clone + 'static>(bucket: &'static str, key: &str) -> Option<T> {
    if !in_startup_progress() {
        return None;
    }
    let map_key = startup_memo_key(bucket, key);
    STARTUP_MEMO.with(|memo| {
        memo.borrow()
            .get(&map_key)
            .and_then(|value| value.downcast_ref::<T>().cloned())
    })
}

pub(crate) fn startup_memo_insert<T: 'static>(bucket: &'static str, key: &str, value: T) {
    if !in_startup_progress() {
        return;
    }
    let map_key = startup_memo_key(bucket, key);
    STARTUP_MEMO.with(|memo| {
        memo.borrow_mut().insert(map_key, Box::new(value));
    });
}

/// operation boundaries stay visible after the per-path detail limit. completion
/// means the operation returned, including an IO error, never a timer heartbeat.
pub(crate) fn startup_operation<T>(
    operation: &str,
    path: &std::path::Path,
    run: impl FnOnce() -> T,
) -> T {
    let active = in_startup_progress();
    if active {
        crate::note!("phase {operation} {}", path.display());
    }
    let result = run();
    if active {
        crate::note!("phase {operation}_complete {}", path.display());
    }
    result
}

pub(crate) fn startup_path(operation: &str, path: &std::path::Path) {
    if STARTUP_PROGRESS.get() {
        let printed = STARTUP_PATH_LINES.get();
        STARTUP_PATH_LINES.set(printed.saturating_add(1));
        if printed < STARTUP_PATH_LINE_LIMIT {
            crate::note!("phase {operation} {}", path.display());
        } else if printed == STARTUP_PATH_LINE_LIMIT {
            crate::note!("phase further config paths not listed");
        }
    }
}

/// True while this thread initializes a session wrapper. Configuration reads
/// on this path bound filesystem access the daemon's routine reads skip.
pub(crate) fn in_startup_progress() -> bool {
    STARTUP_PROGRESS.get()
}

/// Prefix written on Team Machine status, relay, and handshake messages.
pub const MESSAGE_PREFIX: &str = "[team-machine]";

pub(crate) const WRAPPER_HANDSHAKE_ENV: &str = "TM_WRAPPER_HANDSHAKE";

pub(crate) fn wake_wrapper_launcher() {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(b"\n").and_then(|()| stdout.flush());
}

pub(crate) fn session_ready(id: &str, scope: &str, handshake: bool) {
    crate::note!("session {id} (scope={scope})");
    if handshake {
        wake_wrapper_launcher();
    }
}

/// Remove the Team Machine message prefix.
pub fn strip_message_prefix(value: &str) -> Option<&str> {
    value.strip_prefix(MESSAGE_PREFIX)
}

/// Whether a value begins with the Team Machine message prefix.
pub fn has_message_prefix(value: &str) -> bool {
    strip_message_prefix(value).is_some()
}

pub(crate) fn settings() -> &'static crate::config_engine::DiagnosticsSettings {
    static SETTINGS: OnceLock<crate::config_engine::DiagnosticsSettings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        crate::config_engine::runtime_global_snapshot()
            .ok()
            .and_then(|snapshot| Some(snapshot.engine.as_ref()?.value.diagnostics.clone()))
            .unwrap_or_default()
    })
}

pub(crate) fn tracing_filter(default: &str) -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::new(settings().log_filter.as_deref().unwrap_or(default))
}

/// Whether a benign Team Machine status line should be written to stderr.
pub fn show_status() -> bool {
    !std::io::stderr().is_terminal() || verbose()
}

/// 256-color fg/bg for the two badge segments. Monochrome and soft on purpose —
/// the separation reads from the chips, not from a saturated hue.
struct Palette {
    label_fg: u8,
    label_bg: u8,
    id_fg: u8,
    id_bg: u8,
    account_fg: u8,
    account_bg: u8,
}

/// The dark-terminal palette: a light Team Machine tag, then a dark-grey chip
/// carrying light-grey id text. Used unconditionally: detecting a light
/// background needs a blocking OSC-11 round-trip that stalls startup, and dark
/// is the common terminal default (a light terminal just gets a darker chip).
fn dark_palette() -> Palette {
    Palette {
        label_fg: 236,
        label_bg: 253,
        id_fg: 250,
        id_bg: 238,
        account_fg: 236,
        account_bg: 250,
    }
}

/// Render the one-time startup badge naming the session id: a single-line
/// powerline/nerdfont segment with a Team Machine chip, a `` tip, then the id chip.
///
/// ```text
///  Team Machine  ab-mq4fvmw3-50977
/// ```
///
/// Pure (no env / no TTY / no I/O) so it is unit-testable. Needs a Nerd/
/// Powerline font for the `` (U+E0B0) tips, hence the plain `Team Machine › <id>`
/// fallback when `color` is off (`NO_COLOR`), which never emits glyphs a stock
/// font can't draw.
pub(crate) fn render_session_banner(id: &str, color: bool, account: Option<&str>) -> String {
    if !color {
        return match account {
            Some(account) => {
                format!("Team Machine \u{203a} {id} \u{203a} {account} \u{203a}")
            }
            None => format!("Team Machine \u{203a} {id}"),
        };
    }
    let p = dark_palette();
    let tip = '\u{e0b0}';
    // each segment fully resets then sets fg+bg, so no attribute bleeds across
    // the tips or into the agent UI that follows.
    let base = format!(
        "\x1b[0;38;5;{lfg};48;5;{lbg}m Team Machine \
         \x1b[0;38;5;{lbg};48;5;{ibg}m{tip}\
         \x1b[0;38;5;{ifg};48;5;{ibg}m {id} ",
        lfg = p.label_fg,
        lbg = p.label_bg,
        ifg = p.id_fg,
        ibg = p.id_bg,
    );
    match account {
        Some(account) => format!(
            "{base}\
             \x1b[0;38;5;{ibg};48;5;{abg}m{tip}\
             \x1b[0;38;5;{afg};48;5;{abg}m {account} \
             \x1b[0;38;5;{abg}m{tip}\x1b[0m",
            ibg = p.id_bg,
            afg = p.account_fg,
            abg = p.account_bg,
        ),
        None => format!("{base}\x1b[0;38;5;{ibg}m{tip}\x1b[0m", ibg = p.id_bg),
    }
}

/// The mirror of [`render_session_banner`] shown when the session exits: the
/// same two chips with the powerline tips flipped to point *left* (`` U+E0B2),
/// so the badge reads as a closing bookend to the opening one. The whole thing
/// is mirrored, so the id chip leads and the Team Machine chip trails:
///
/// ```text
///  ab-mq4fvmw3-50977  Team Machine
/// ```
///
/// Pure (no env / no TTY / no I/O) so it is unit-testable. Falls back to a
/// glyphless `<id> ‹ Team Machine` (`‹` U+2039) when `color` is off (`NO_COLOR`).
fn render_session_exit_banner(id: &str, color: bool) -> String {
    if !color {
        return format!("{id} \u{2039} Team Machine");
    }
    let p = dark_palette();
    let tip = '\u{e0b2}';
    // mirror of the startup layout: a left tip introduces the id chip out of the
    // default background, a left tip carries it into the label chip, then reset.
    // each left tip's foreground is the chip it points *into* (to its right).
    format!(
        "\x1b[0;38;5;{ibg}m{tip}\
         \x1b[0;38;5;{ifg};48;5;{ibg}m {id} \
         \x1b[0;38;5;{lbg};48;5;{ibg}m{tip}\
         \x1b[0;38;5;{lfg};48;5;{lbg}m Team Machine \x1b[0m",
        ibg = p.id_bg,
        ifg = p.id_fg,
        lbg = p.label_bg,
        lfg = p.label_fg,
    )
}

/// The Team Machine chip and chevron used as the prefix of a live status line
/// (e.g. resume's matcher marquee), in the same soft monochrome as the session
/// banner. The caller appends its own dynamic content (spinner + preview) after
/// it. Honors `NO_COLOR` with a plain `Team Machine ›` fallback. Callers gate on an
/// interactive stderr themselves.
pub fn status_chip() -> String {
    if std::env::var_os("NO_COLOR").is_some() {
        return "Team Machine \u{203a}".to_string();
    }
    let p = dark_palette();
    let tip = '\u{e0b0}';
    // the chip, then a chevron in the chip's colour bleeding onto the default
    // background so nothing follows it on a coloured field.
    format!(
        "\x1b[0;38;5;{lfg};48;5;{lbg}m Team Machine \x1b[0;49;38;5;{lbg}m{tip}\x1b[0m",
        lfg = p.label_fg,
        lbg = p.label_bg,
    )
}

/// Print the startup badge ([`render_session_banner`]) for the human at an
/// interactive terminal. This is the inverse of the prefixed `session <id>`
/// `note!` handshake (parsed by `commands::spawn` / `tui::pty_bridge`): that line
/// fires only when stderr is *captured*, this badge only when stderr is an
/// interactive TTY — so the two never collide and the badge never pollutes piped
/// output. Honors `NO_COLOR`.
pub fn print_session_banner(id: &str, account: Option<&str>) {
    if !std::io::stderr().is_terminal() {
        return;
    }
    if std::env::var_os("NO_COLOR").is_some() {
        eprintln!("{}", render_session_banner(id, false, account));
        return;
    }
    // Dark unconditionally — see `status_chip`. Detecting a light terminal
    // needs a blocking OSC-11 round-trip that stalls startup; not worth it for
    // a one-line badge. A light terminal just gets a slightly darker chip.
    eprintln!("{}", render_session_banner(id, true, account));
}

/// The exit counterpart to [`print_session_banner`] — the left-pointing mirror
/// badge ([`render_session_exit_banner`]), shown to a human at an interactive
/// terminal when the wrapped session ends. Same TTY/`NO_COLOR` gating as the
/// startup badge so it never pollutes piped output.
pub fn print_session_exit_banner(id: &str) {
    if !std::io::stderr().is_terminal() {
        return;
    }
    if std::env::var_os("NO_COLOR").is_some() {
        eprintln!("{}", render_session_exit_banner(id, false));
        return;
    }
    eprintln!("{}", render_session_exit_banner(id, true));
}

/// Whether high-frequency verbose debug lines should be written to stderr.
pub fn verbose() -> bool {
    settings().verbose
}

/// Write an informational Team Machine status line to stderr, but only when
/// it would not just be clutter on an interactive terminal (see [`show_status`]).
/// Keep plain `eprintln!` for errors and warnings that must always surface.
#[macro_export]
macro_rules! note {
    ($($arg:tt)*) => {
        if $crate::diag::show_status() {
            eprintln!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*));
        }
    };
}

/// Format a Team Machine message with the shared prefix.
#[macro_export]
macro_rules! tm_message {
    ($($arg:tt)*) => {
        format!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*))
    };
}

/// Write a Team Machine message to stdout with the shared prefix.
#[macro_export]
macro_rules! tm_println {
    ($($arg:tt)*) => {
        println!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*))
    };
}

/// Write a Team Machine message to stderr with the shared prefix.
#[macro_export]
macro_rules! tm_eprintln {
    ($($arg:tt)*) => {
        eprintln!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*))
    };
}

/// Write a Team Machine message to an arbitrary writer with the shared prefix.
#[macro_export]
macro_rules! tm_writeln {
    ($writer:expr, $($arg:tt)*) => {
        writeln!(
            $writer,
            "{} {}",
            $crate::diag::MESSAGE_PREFIX,
            format_args!($($arg)*)
        )
    };
}

/// Write a high-frequency verbose debug line to stderr, but only when the user
/// opted into `diagnostics.verbose` (see [`verbose`]). For developer tracing such
/// as per-chunk sidecar progress that must stay silent by default in both
/// interactive and daemon (captured-stderr) modes. Genuine errors and warnings
/// keep plain `eprintln!` so they always surface.
#[macro_export]
macro_rules! vnote {
    ($($arg:tt)*) => {
        if $crate::diag::verbose() {
            eprintln!($($arg)*);
        }
    };
}
