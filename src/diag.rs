//! status lines print only when stderr is captured (parents parse the `session <id>` handshake)
//! or `diagnostics.verbose` is set; errors and warnings always use `eprintln!`.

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

const STARTUP_PATH_LINE_LIMIT: usize = 40;

pub(crate) fn with_startup_progress<T>(run: impl FnOnce() -> T) -> T {
    let _restore = startup_progress_scope();
    run()
}

pub(crate) struct StartupProgressScope {
    previous: bool,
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

/// completion means the operation returned, including an IO error, never a timer heartbeat.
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

pub(crate) fn in_startup_progress() -> bool {
    STARTUP_PROGRESS.get()
}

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

pub fn strip_message_prefix(value: &str) -> Option<&str> {
    value.strip_prefix(MESSAGE_PREFIX)
}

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

pub fn show_status() -> bool {
    !std::io::stderr().is_terminal() || verbose()
}

struct Palette {
    label_fg: u8,
    label_bg: u8,
    id_fg: u8,
    id_bg: u8,
    account_fg: u8,
    account_bg: u8,
}

/// dark unconditionally: detecting a light background needs a blocking OSC-11 round-trip that stalls startup.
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

/// startup badge: a powerline segment with a Team Machine chip then the id chip. needs a
/// Nerd/Powerline font for the tips, hence the plain `Team Machine › <id>` fallback
/// when `color` is off.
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

/// mirror of [`render_session_banner`] with left-pointing tips; plain `<id> ‹ Team Machine`
/// fallback when `color` is off.
fn render_session_exit_banner(id: &str, color: bool) -> String {
    if !color {
        return format!("{id} \u{2039} Team Machine");
    }
    let p = dark_palette();
    let tip = '\u{e0b2}';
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

/// chip and chevron prefixing a live status line; callers gate on an interactive stderr.
pub fn status_chip() -> String {
    if std::env::var_os("NO_COLOR").is_some() {
        return "Team Machine \u{203a}".to_string();
    }
    let p = dark_palette();
    let tip = '\u{e0b0}';
    format!(
        "\x1b[0;38;5;{lfg};48;5;{lbg}m Team Machine \x1b[0;49;38;5;{lbg}m{tip}\x1b[0m",
        lfg = p.label_fg,
        lbg = p.label_bg,
    )
}

/// print the startup badge at an interactive terminal only; captured stderr gets the
/// prefixed `session <id>` handshake instead, so the two never collide.
pub fn print_session_banner(id: &str, account: Option<&str>) {
    if !std::io::stderr().is_terminal() {
        return;
    }
    if std::env::var_os("NO_COLOR").is_some() {
        eprintln!("{}", render_session_banner(id, false, account));
        return;
    }
    eprintln!("{}", render_session_banner(id, true, account));
}

/// exit counterpart to [`print_session_banner`], same gating.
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

pub fn verbose() -> bool {
    settings().verbose
}

/// informational status line, silent where it would be clutter (see [`show_status`]).
#[macro_export]
macro_rules! note {
    ($($arg:tt)*) => {
        if $crate::diag::show_status() {
            eprintln!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! tm_message {
    ($($arg:tt)*) => {
        format!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! tm_println {
    ($($arg:tt)*) => {
        println!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! tm_eprintln {
    ($($arg:tt)*) => {
        eprintln!("{} {}", $crate::diag::MESSAGE_PREFIX, format_args!($($arg)*))
    };
}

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

/// verbose-only debug line (`diagnostics.verbose`), silent in interactive and daemon modes.
#[macro_export]
macro_rules! vnote {
    ($($arg:tt)*) => {
        if $crate::diag::verbose() {
            eprintln!($($arg)*);
        }
    };
}
