//! Muse Code TUI activity transport.
//!
//! Interactive muse keeps the TUI and writes framed records to
//! `~/.local/share/muse/sessions/YYYY/MM/DD/<uuid>/session.jsonl`. This
//! transport tails that log the same way Grok tails `updates.jsonl`:
//! snapshot the session dirs present at spawn, claim the newcomer whose
//! early `metadata` / `route_facts` records name our cwd (or the resumed
//! native id directly), and feed the unwrapped records into the same
//! activity sink. `muse exec --json` is a separate one-shot path and is
//! never tailed.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rand::RngCore;
use serde_json::Value as Json;

use super::ActivitySink;
use super::muse_native::{MuseNativeState, process_record};
use crate::mailbox;

use super::mail_ride::{
    ClaimedMail, PendingRide, RIDE_CONFIRM_WINDOW, Rides, claim_held_mail, restore_claimed_mail,
};
use super::native_log_claim;
use super::session_log_tail::{
    LogDecoder, SessionLogStart, TailThread, harness_home, spawn_discovered_tail,
};

const CLAIM_DIRECTORY: &str = "muse-session-log-claims";
/// How many head bytes of a newcomer log the cwd match may scan. The
/// `metadata` and `route_facts` records land in the first frames at
/// startup, so a bounded head read keeps discovery cheap.
const CWD_MATCH_HEAD_BYTES: u64 = 128 * 1024;

pub struct MuseSessionLogTransport(TailThread);

impl MuseSessionLogTransport {
    pub fn start(
        session_id: &str,
        cwd: &Path,
        provider_env: &std::collections::BTreeMap<String, String>,
        command: &[std::ffi::OsString],
        sink: ActivitySink,
    ) -> Result<Self> {
        let sessions_dir = muse_home(provider_env).join("sessions");
        let existing_dirs = collect_muse_session_dirs(&sessions_dir);
        spawn_discovered_tail(
            "muse",
            CLAIM_DIRECTORY,
            SessionLogStart {
                session_id: session_id.to_string(),
                sessions_dir,
                cwd: cwd.to_path_buf(),
                resume_native_id: crate::harness::Harness::Muse.native_resume_id(command),
                existing_dirs,
            },
            MuseNativeState::new(session_id),
            select_session_path,
            sink,
        )
        .map(Self)
    }

    pub fn shutdown(self) {
        self.0.shutdown();
    }
}

impl LogDecoder for MuseNativeState {
    fn native_session_id(&self) -> Option<&str> {
        MuseNativeState::native_session_id(self)
    }

    fn decode_line(&mut self, session_id: &str, line: &str, sink: &ActivitySink) {
        for record in unwrap_session_records(line) {
            if let Some(reason) = crate::activity::muse_native::quota_refusal_reason(&record)
                && let Err(error) =
                    crate::session::record_quota_refusal_for_session(session_id, reason, true)
            {
                crate::note!("muse quota refusal not recorded: {error:#}");
            }
            for emit in process_record(self, &record) {
                emit.send_to(sink);
            }
        }
    }

    fn close_open_turn(&mut self, sink: &ActivitySink) {
        if let Some(emit) = MuseNativeState::close_open_turn(self) {
            emit.send_to(sink);
        }
    }
}

fn select_session_path(
    session_id: &str,
    sessions_dir: &Path,
    cwd: &Path,
    resume_native_id: Option<&str>,
    existing_dirs: &mut HashSet<PathBuf>,
) -> Option<PathBuf> {
    if let Some(native_id) = resume_native_id {
        if let Some(path) = find_session_path_by_native_id(sessions_dir, native_id)
            && native_log_claim::claim(CLAIM_DIRECTORY, &path, session_id)
        {
            return Some(path);
        }
        return None;
    }

    let discovered = collect_muse_session_dirs(sessions_dir);
    existing_dirs.retain(|dir| discovered.contains(dir));
    let mut newcomers: Vec<PathBuf> = discovered.difference(existing_dirs).cloned().collect();
    // never bulk-forget newcomers here. a session dir appears before its
    // session.jsonl names the workspace: metadata lands about 170ms after the
    // team machine session_start (p48745), while the first discovery poll can
    // see the dir without it. forgetting at that point blinds the transport
    // for good: run.started hits disk and the TUI shows working/thinking, but
    // no turnstart is ever emitted and the spawn gate kills a live turn. only
    // dirs with a decisive outcome join existing; the rest stay candidates.
    newcomers.sort_by_key(|dir| {
        std::fs::metadata(dir)
            .and_then(|meta| meta.created().or_else(|_| meta.modified()))
            .ok()
    });
    for dir in newcomers.into_iter().rev() {
        let path = dir.join("session.jsonl");
        if !path.is_file() {
            continue;
        }
        if !session_dir_matches_cwd(&path, cwd) {
            if session_log_has_workspace_identity(&path) {
                existing_dirs.insert(dir);
            }
            continue;
        }
        if native_log_claim::claim(CLAIM_DIRECTORY, &path, session_id) {
            existing_dirs.insert(dir);
            return Some(path);
        }
        // claim lost (a live other owns this log, or a transient claim io
        // error): stay a candidate so a transient failure can still bind on
        // the next poll. the loser's own newcomer is still unclaimed, so the
        // next poll binds there instead of spinning here.
    }
    None
}

/// Locate `<uuid>/session.jsonl` under the date-sharded sessions root.
/// Newest day first so a resumed id that somehow exists twice binds the
/// latest log.
fn find_session_path_by_native_id(sessions_dir: &Path, native_id: &str) -> Option<PathBuf> {
    let mut years = sorted_dir_entries(sessions_dir);
    years.reverse();
    for year in years {
        let mut months = sorted_dir_entries(&year);
        months.reverse();
        for month in months {
            let mut days = sorted_dir_entries(&month);
            days.reverse();
            for day in days {
                let candidate = day.join(native_id).join("session.jsonl");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn sorted_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    out.sort();
    out
}

/// Every muse session uuid dir under the date-sharded root.
fn collect_muse_session_dirs(sessions_dir: &Path) -> HashSet<PathBuf> {
    let mut out = HashSet::new();
    for year in sorted_dir_entries(sessions_dir) {
        for month in sorted_dir_entries(&year) {
            for day in sorted_dir_entries(&month) {
                let Ok(sessions) = std::fs::read_dir(&day) else {
                    continue;
                };
                for session in sessions.flatten() {
                    let path = session.path();
                    if path.is_dir() && is_uuid_dir_name(path.file_name()) {
                        out.insert(path);
                    }
                }
            }
        }
    }
    out
}

fn is_uuid_dir_name(name: Option<&std::ffi::OsStr>) -> bool {
    let Some(name) = name.and_then(|name| name.to_str()) else {
        return false;
    };
    name.len() == 36 && name.bytes().filter(|&byte| byte == b'-').count() == 4
}

/// Whether the newcomer's log belongs to `cwd`. Only the head is scanned:
/// `metadata` (workspace root) and `route_facts` (cwd) are written at
/// startup, before any model traffic.
fn session_dir_matches_cwd(path: &Path, cwd: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = BufReader::new(file.take(CWD_MATCH_HEAD_BYTES));
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(read) = reader.read_line(&mut line) else {
            return false;
        };
        if read == 0 {
            return false;
        }
        for record in unwrap_session_records(&line) {
            if let Some(root) = record
                .pointer("/payload/record/workspace_root")
                .and_then(Json::as_str)
                && paths_match(root, cwd)
            {
                return true;
            }
            if let Some(recorded) = record.pointer("/payload/record/cwd").and_then(Json::as_str)
                && paths_match(recorded, cwd)
            {
                return true;
            }
        }
    }
}

/// Whether the log already names any workspace, regardless of match.
/// A newcomer without identity is undecided (metadata not yet written) and
/// must be retried; one with identity for another workspace is decisive and
/// can be forgotten.
fn session_log_has_workspace_identity(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = BufReader::new(file.take(CWD_MATCH_HEAD_BYTES));
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(read) = reader.read_line(&mut line) else {
            return false;
        };
        if read == 0 {
            return false;
        }
        for record in unwrap_session_records(&line) {
            if record
                .pointer("/payload/record/workspace_root")
                .and_then(Json::as_str)
                .is_some_and(|root| !root.trim().is_empty())
            {
                return true;
            }
            if record
                .pointer("/payload/record/cwd")
                .and_then(Json::as_str)
                .is_some_and(|recorded| !recorded.trim().is_empty())
            {
                return true;
            }
        }
    }
}

fn paths_match(recorded: &str, cwd: &Path) -> bool {
    let recorded = Path::new(recorded.trim());
    if recorded == cwd {
        return true;
    }
    match (std::fs::canonicalize(recorded), std::fs::canonicalize(cwd)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Unwrap one `session.jsonl` line into the inner records the decoder
/// consumes: transaction frames fan out through `children[].record_json`,
/// bare records pass through as-is.
pub(crate) fn unwrap_session_records(line: &str) -> Vec<Json> {
    let Ok(value) = serde_json::from_str::<Json>(line.trim_end()) else {
        return Vec::new();
    };
    if let Some(children) = value.get("children").and_then(Json::as_array) {
        return children
            .iter()
            .filter_map(|child| child.get("record_json").and_then(Json::as_str))
            .filter_map(|raw| serde_json::from_str::<Json>(raw).ok())
            .collect();
    }
    vec![value]
}

fn muse_home(provider_env: &std::collections::BTreeMap<String, String>) -> PathBuf {
    harness_home(
        provider_env,
        ["MUSE_HOME", "TM_MUSE_HOME"],
        ".local/share/muse",
    )
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Muse subcommands that never produce an interactive session log.
const MUSE_NON_SESSION_SUBCOMMANDS: &[&str] = &[
    "auth",
    "config",
    "exec",
    "export",
    "init",
    "login",
    "logout",
    "mcp",
    "plugins",
    "sandbox",
    "schema",
    "serve",
    "session-message",
    "skills",
    "trace",
];

/// Root options that consume the following argv element, so it is never a
/// subcommand position.
const MUSE_VALUE_FLAGS: &[&str] = &[
    "--agents",
    "--approval-mode",
    "--base-url",
    "--echo-delay-ms",
    "--image",
    "--model",
    "--permission-profile",
    "--preset",
    "--prompt-file",
    "--provider",
    "--reasoning-effort",
    "--sandbox-network",
    "--worktree-base",
    "--worktree-existing",
    "--workspace",
];

pub(crate) fn command_supports_muse_session_log(command: &[std::ffi::OsString]) -> bool {
    let args: Vec<String> = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let mut rest = args.iter().peekable();
    // Skip the program itself: the first element, or a leading run of
    // elements resolving to the muse binary.
    while rest.peek().is_some_and(|arg| {
        Path::new(arg).file_name().and_then(|name| name.to_str()) == Some("muse")
    }) {
        rest.next();
    }
    let mut skip_next = false;
    for arg in rest {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            if MUSE_VALUE_FLAGS.contains(&arg.as_str()) {
                skip_next = true;
            }
            continue;
        }
        // The first positional is the subcommand slot (`resume`, `exec`,
        // …) or the interactive prompt itself. Anything else is prompt
        // text, never a subcommand.
        return !MUSE_NON_SESSION_SUBCOMMANDS.contains(&arg.as_str());
    }
    // No positional at all: a bare interactive launch.
    true
}

/// Muse subcommands that only perform configuration, auth, inspection, or setup
/// and never execute agent tools.
const MUSE_NON_AGENT_SUBCOMMANDS: &[&str] = &[
    "auth",
    "config",
    "export",
    "init",
    "login",
    "logout",
    "mcp",
    "plugins",
    "sandbox",
    "schema",
    "session-message",
    "skills",
    "trace",
];

/// Returns true when `command` can execute agent tool calls and needs the pre-tool
/// policy hook. Subcommands that only inspect, authenticate, or print help are skipped.
pub(crate) fn command_supports_muse_policy_hook(command: &[std::ffi::OsString]) -> bool {
    let args: Vec<String> = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help" | "-V" | "--version"))
    {
        return false;
    }
    let mut rest = args.iter().peekable();
    while rest.peek().is_some_and(|arg| {
        Path::new(arg).file_name().and_then(|name| name.to_str()) == Some("muse")
    }) {
        rest.next();
    }
    let mut skip_next = false;
    for arg in rest {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            if MUSE_VALUE_FLAGS.contains(&arg.as_str()) {
                skip_next = true;
            }
            continue;
        }
        return !MUSE_NON_AGENT_SUBCOMMANDS.contains(&arg.as_str());
    }
    true
}

/// Merge Team Machine's pre-tool policy hook into a base settings document (if present),
/// preserving user options and existing hooks.
///
/// `model` is the launch's `--model` and is pinned into the settings. Muse 1.4.0
/// treats a settings file with no `model` key as a first run: a few seconds after
/// boot the TUI switches to the catalog default (`muse-spark-1.3-contributor`,
/// "Model set to ...") and saves it, overriding `--model`. With any `model` key
/// present, `--model` wins. RAN: pty probes on primary-128 with `--model
/// muse-spark-1.3` switched with no key and stayed put with the key.
pub(crate) fn merge_muse_hook_settings(
    base: Option<serde_json::Value>,
    exe: &Path,
    model: Option<&str>,
    mail_hook_session: Option<&str>,
) -> serde_json::Value {
    let mut root = match base {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    if !root.contains_key("schema_version") {
        root.insert("schema_version".to_string(), serde_json::json!(1));
    }
    if let Some(model) = model {
        root.insert("model".to_string(), serde_json::json!(model));
    }
    let quoted_exe = crate::activity::shell_quote(exe.to_string_lossy().as_ref());
    let policy_command = format!("{quoted_exe} _policy-check --muse-hook");
    let mail_command = mail_hook_session.map(|id| format!("{quoted_exe} _muse-mail-hook {id}"));

    let hooks = root
        .entry("hooks")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));

    if let serde_json::Value::Object(hooks_map) = hooks {
        ensure_hook_group(hooks_map, "PreToolUse", &policy_command);
        if let Some(command) = mail_command.as_deref() {
            ensure_hook_group(hooks_map, "UserPromptSubmit", command);
        }
    }
    serde_json::Value::Object(root)
}

/// Append one matcher-less command group for `event` unless that exact
/// command is already registered: re-merging never duplicates, and the
/// user's own groups for the event keep firing untouched.
fn ensure_hook_group(
    hooks_map: &mut serde_json::Map<String, serde_json::Value>,
    event: &str,
    command: &str,
) {
    let mut hook = serde_json::json!({ "type": "command", "command": command });
    if event == "PreToolUse" {
        hook["timeout"] = tm_policy::hooks::PROVIDER_WATCHDOG_SECS.into();
    }
    let group = serde_json::json!({ "matcher": "*", "hooks": [hook] });
    let entry = hooks_map
        .entry(event.to_string())
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    if let serde_json::Value::Array(groups) = entry {
        let already_registered = groups.iter().any(|group| {
            group
                .get("hooks")
                .and_then(|hooks| hooks.as_array())
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|hook| hook.get("command").and_then(|c| c.as_str()) == Some(command))
                })
        });
        if !already_registered {
            groups.push(group);
        }
    }
}

/// Write a per-session Muse config directory containing `muse/settings.json`
/// configured with Team Machine's pre-tool policy hook (plus the
/// `UserPromptSubmit` mail hook when `mail_hook_session` names the session
/// the mail bridge serves), and symlinks to base credentials/configuration.
///
/// Top-level entries from the base config directory (`~/.config` and any active
/// account config dir) are mirrored into the session config root (except `muse/`),
/// so tools spawned by Muse (like `gh`, `git`, `uv`, `mise`) resolve their
/// configs normally under inherited `$XDG_CONFIG_HOME`.
pub(crate) fn write_muse_hook_settings(
    exe: &Path,
    session_id: &str,
    provider_env: &std::collections::BTreeMap<String, String>,
    model: Option<&str>,
    mail_hook_session: Option<&str>,
) -> Result<PathBuf> {
    let session_config_dir = crate::paths::muse_session_config_dir(session_id)?;

    if session_config_dir.exists() {
        let _ = std::fs::remove_dir_all(&session_config_dir);
    }
    std::fs::create_dir_all(&session_config_dir)
        .with_context(|| format!("failed to create {}", session_config_dir.display()))?;

    let user_config_dir = dirs_home().map(|home| home.join(".config"));
    let account_config_dir = provider_env
        .get("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from));

    // Mirror user config dir entries into session config root, skipping muse/.
    if let Some(ref user_dir) = user_config_dir
        && user_dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(user_dir)
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == "muse" {
                continue;
            }
            let target = session_config_dir.join(&name);
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(entry.path(), &target);
        }
    }

    // Overlay account config dir entries if distinct from user config dir.
    if let Some(ref acct_dir) = account_config_dir
        && acct_dir.is_dir()
        && user_config_dir.as_ref() != Some(acct_dir)
        && let Ok(entries) = std::fs::read_dir(acct_dir)
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == "muse" {
                continue;
            }
            let target = session_config_dir.join(&name);
            remove_symlink_or_entry(&target);
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(entry.path(), &target);
        }
    }

    // Create session muse/ directory.
    let session_muse_dir = session_config_dir.join("muse");
    std::fs::create_dir_all(&session_muse_dir)
        .with_context(|| format!("failed to create {}", session_muse_dir.display()))?;

    // Determine base muse directory (preferring account config dir over user config dir).
    let base_muse_dir = account_config_dir
        .as_ref()
        .map(|d| d.join("muse"))
        .filter(|d| d.is_dir())
        .or_else(|| {
            user_config_dir
                .as_ref()
                .map(|d| d.join("muse"))
                .filter(|d| d.is_dir())
        });

    if let Some(ref base_dir) = base_muse_dir
        && let Ok(entries) = std::fs::read_dir(base_dir)
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == "settings.json" {
                continue;
            }
            let target = session_muse_dir.join(&name);
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(entry.path(), &target);
        }
    }

    // Symlink auth.json if not already present.
    let session_auth_path = session_muse_dir.join("auth.json");
    if !session_auth_path.exists()
        && std::fs::symlink_metadata(&session_auth_path).is_err()
        && let Some(auth_path) = provider_env
            .get("MUSE_AUTH_PATH")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("MUSE_AUTH_PATH").map(PathBuf::from))
        && auth_path.exists()
    {
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&auth_path, &session_auth_path);
    }

    let base_settings = base_muse_dir
        .as_ref()
        .map(|d| d.join("settings.json"))
        .filter(|p| p.is_file())
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());

    let merged_settings = merge_muse_hook_settings(base_settings, exe, model, mail_hook_session);
    let settings_path = session_muse_dir.join("settings.json");
    let json =
        serde_json::to_vec_pretty(&merged_settings).context("serialize muse hook settings")?;
    std::fs::write(&settings_path, json)
        .with_context(|| format!("failed to write {}", settings_path.display()))?;

    Ok(session_config_dir)
}

fn remove_symlink_or_entry(path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || meta.is_file() {
            let _ = std::fs::remove_file(path);
        } else if meta.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// Remove the per-session Muse config directory (best-effort, on exit).
pub(crate) fn cleanup_muse_hook_settings(session_id: &str) {
    if let Ok(path) = crate::paths::muse_session_config_dir(session_id) {
        let _ = std::fs::remove_dir_all(path);
    }
}

// --- the per-session muse mail bridge -------------------------------------

/// Settle cadence for pending rides.
const RIDE_SETTLE_INTERVAL: Duration = Duration::from_millis(50);

/// Marker line the shim prints to hook stderr next to the context: muse
/// records hook stderr verbatim in `hook_run_terminal` (hook stdout is
/// dropped on success), so the marker is the ride's durable identity.
/// RAN: muse 1.4.14 TUI.
const RIDE_MARKER_PREFIX: &str = "tm-mail-ride:";

/// Held mail claimed to ride a typed prompt as hook context.
///
/// A person typing into muse's TUI never passes through `tm send`, so the
/// session's held mail (a context-change notice, throttled agent mail) had no
/// way into that turn. The `UserPromptSubmit` hook fires for the prompt muse
/// has already accepted, so drafts and dialogs never reach it, and its
/// `additionalContext` joins that same turn without touching the prompt text.
/// RAN: a TUI turn answered a marker word that appeared only in hook context.
///
/// The claim is the one `serve.rs` takes for every other submitted prompt
/// ([`mailbox::claim_ride_along`]): only an entirely held queue rides, so due
/// mail, its order and the idle nudge are unchanged, and the rows are consumed
/// under the recipient's lock so no other consumer delivers them twice.
///
/// The hook cannot report whether muse used its output: it may time out or
/// the shim may die first (a submit hook cannot block the turn: muse 1.4.14
/// rejects `decision` in `UserPromptSubmit` output and runs the turn
/// anyway). The rows stay claimed until the session log shows both the
/// ride's stderr marker on a completed context-effect hook record and the
/// turn the prompt opened, and go back to the queue if it never does. A
/// process crash inside that window leaves them in `consumed/`, as for the
/// other ride-along paths.
struct MusePendingRide {
    scope: String,
    session_id: String,
    rows: Vec<mailbox::Message>,
    context: String,
    /// unique stderr marker line for this ride.
    marker: String,
    /// the hook invocation's turn id: muse writes it as the outer
    /// `payload.run_id` on that turn's hook records and its `started`
    /// record alike (RAN: 1.4.14 exec + TUI, single- and multi-hook).
    /// both confirmation records must carry it, so an abandoned prompt
    /// can never be confirmed by a same-text prompt in another run.
    run_id: String,
    /// verbatim invocation prompt; the turn it opened must follow the marker.
    prompt: String,
    native_session_id: String,
    sessions_dir: PathBuf,
    log_path: Option<PathBuf>,
    /// log bytes already scanned for the confirmation.
    scanned: u64,
    /// file offset of the marker record, once seen.
    marker_offset: Option<u64>,
    deadline: Instant,
}

impl PendingRide for MusePendingRide {
    /// Whether muse has recorded this exact ride and opened its turn: scans
    /// the log bytes appended since the last look for the ride's stderr
    /// marker on a completed context-effect `UserPromptSubmit` record plus a
    /// later `run.started` carrying the invocation prompt verbatim. The
    /// marker is unique per ride, so equal-sized batches can never confirm
    /// each other; the turn edge keeps a recorded-but-never-opened prompt
    /// from reading as delivered. Both records must also carry the ride's
    /// outer run id, so a same-text prompt in another run cannot confirm
    /// an abandoned one.
    fn recorded(&mut self) -> bool {
        if self.log_path.is_none() {
            self.log_path =
                find_session_path_by_native_id(&self.sessions_dir, &self.native_session_id);
        }
        let Some(path) = self.log_path.as_ref() else {
            return false;
        };
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        if std::fs::metadata(path).is_ok_and(|meta| meta.len() < self.scanned) {
            self.scanned = 0;
            self.marker_offset = None;
        }
        if file.seek(SeekFrom::Start(self.scanned)).is_err() {
            return false;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return false;
        };
        let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return false;
        };
        let mut offset = self.scanned;
        for line in String::from_utf8_lossy(&bytes[..end]).split_inclusive('\n') {
            let line_start = offset;
            offset += line.len() as u64;
            for record in unwrap_session_records(line) {
                let payload = record.get("payload");
                let event = payload.and_then(|payload| payload.get("event"));
                let kind = event
                    .and_then(|event| event.get("kind"))
                    .and_then(Json::as_str);
                // the outer run id is the turn's identity: the hook payload's
                // `turn_id` arrives as this value on both confirmation
                // records. (the inner `event.run_id` on hook records is the
                // hook-key path, not the turn.)
                let run_matches = payload
                    .and_then(|payload| payload.get("run_id"))
                    .and_then(Json::as_str)
                    == Some(self.run_id.as_str());
                match kind {
                    Some("hook_run_terminal") => {
                        let event_name = event
                            .and_then(|event| event.get("event"))
                            .and_then(Json::as_str);
                        let status = event
                            .and_then(|event| event.get("status"))
                            .and_then(Json::as_str);
                        let stderr = event
                            .and_then(|event| event.get("stderr"))
                            .and_then(Json::as_str);
                        let context_effect = event
                            .and_then(|event| event.get("effects"))
                            .and_then(Json::as_array)
                            .is_some_and(|effects| {
                                effects
                                    .iter()
                                    .any(|effect| effect.as_str() == Some("context"))
                            });
                        if event_name == Some("UserPromptSubmit")
                            && status == Some("completed")
                            && context_effect
                            && stderr.is_some_and(|stderr| stderr.contains(&self.marker))
                            && run_matches
                        {
                            self.marker_offset = Some(line_start);
                        }
                    }
                    Some("started") => {
                        let prompt = event
                            .and_then(|event| event.get("prompt"))
                            .and_then(Json::as_str);
                        if prompt == Some(self.prompt.as_str())
                            && run_matches
                            && self.marker_offset.is_some_and(|marker| line_start > marker)
                        {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
        self.scanned += (end + 1) as u64;
        false
    }

    fn restore(&self) {
        restore_claimed_mail(&self.scope, &self.session_id, &self.rows, "muse");
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }
}

type MuseMailRides = Rides<MusePendingRide>;

/// The identity a mail verdict needs: mailbox scope, session, and the
/// sessions root the confirmation scans.
#[derive(Clone)]
struct MuseMailCtx {
    session_id: String,
    scope: String,
    sessions_dir: PathBuf,
}

/// One unique stderr marker line per ride.
fn new_ride_marker() -> String {
    let mut bytes = [0_u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    format!(
        "{RIDE_MARKER_PREFIX}{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

/// Claim the session's held mail for the prompt a `UserPromptSubmit` hook
/// announces. Anything but a main-turn submit leaves the queue alone:
/// subagent turns never fire the hook (RAN: a spawned subagent's turn
/// produced no invocation), and a payload without the verbatim prompt, the
/// native session id or the turn id could never be confirmed.
fn claim_muse_prompt_mail(ctx: &MuseMailCtx, payload: &Json) -> Option<MusePendingRide> {
    if payload.get("hook_event_name").and_then(Json::as_str) != Some("UserPromptSubmit") {
        return None;
    }
    let prompt = payload
        .get("prompt")
        .and_then(Json::as_str)
        .filter(|prompt| !prompt.trim().is_empty())?;
    let native_session_id = payload
        .get("session_id")
        .and_then(Json::as_str)
        .filter(|id| !id.trim().is_empty())?;
    let run_id = payload
        .get("turn_id")
        .and_then(Json::as_str)
        .filter(|id| !id.trim().is_empty())?;
    let ClaimedMail { rows, context } = claim_held_mail(&ctx.scope, &ctx.session_id, "muse")?;
    let log_path = find_session_path_by_native_id(&ctx.sessions_dir, native_session_id);
    let scanned = log_path
        .as_ref()
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.len())
        .unwrap_or(0);
    let ride = MusePendingRide {
        scope: ctx.scope.clone(),
        session_id: ctx.session_id.clone(),
        context,
        rows,
        marker: new_ride_marker(),
        run_id: run_id.to_string(),
        prompt: prompt.to_string(),
        native_session_id: native_session_id.to_string(),
        sessions_dir: ctx.sessions_dir.clone(),
        log_path,
        scanned,
        marker_offset: None,
        deadline: Instant::now() + RIDE_CONFIRM_WINDOW,
    };
    Some(ride)
}

/// Serve one mail-hook connection: read the payload the shim forwards,
/// answer the verdict line, and track the claimed ride — or restore it at
/// once when the answer never reaches the shim.
fn handle_muse_mail_stream(mut stream: UnixStream, ctx: &MuseMailCtx, rides: &MuseMailRides) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    // the complete json object frames the request; do not wait for a later half-close.
    let Some(Ok(payload)) = serde_json::Deserializer::from_reader(BufReader::new(&mut stream))
        .into_iter::<Json>()
        .next()
    else {
        return;
    };
    let ride = claim_muse_prompt_mail(ctx, &payload);
    let response = serde_json::json!({
        "context": ride.as_ref().map(|ride| ride.context.as_str()),
        "token": ride.as_ref().map(|ride| ride.marker.as_str()),
    });
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let answered = writeln!(stream, "{response}").and_then(|()| stream.flush());
    if let Some(ride) = ride {
        if answered.is_ok() {
            rides.add(ride);
        } else {
            // the shim never saw the context.
            ride.restore();
        }
    }
}

/// The per-session muse mail bridge. Owns a unix socket the
/// `_muse-mail-hook` shim posts to; the session-log tailer keeps owning
/// activity, so the bridge only serves verdicts and settles rides.
pub struct MuseMailBridge {
    socket_path: PathBuf,
    // the same lock `start` holds, so cleanup cannot unlink a successor's socket
    lock_path: PathBuf,
    socket_identity: (u64, u64),
    rides: Arc<MuseMailRides>,
    stop: Arc<AtomicBool>,
    listener_thread: Mutex<Option<JoinHandle<()>>>,
    settle_thread: Mutex<Option<JoinHandle<()>>>,
}

impl MuseMailBridge {
    /// Bind the bridge socket and start the listener and settle threads.
    /// `session_cwd` is the session's own directory, the one `run` resolves
    /// its scope from; nothing may consult the session record here, because
    /// the transport starts before `create_record`.
    pub fn start(
        session_id: &str,
        session_cwd: &Path,
        provider_env: &std::collections::BTreeMap<String, String>,
    ) -> Result<Self> {
        let ctx = MuseMailCtx {
            session_id: session_id.to_string(),
            scope: crate::scope::resolve(session_cwd),
            sessions_dir: muse_home(provider_env).join("sessions"),
        };
        let socket_path = crate::paths::hook_socket_path(session_id)?;
        let lock_path = crate::paths::session_locks_dir()?.join(format!("{session_id}.hk.lock"));
        let _lock = crate::session_id::FileLock::acquire(&lock_path)?;
        match UnixStream::connect(&socket_path) {
            Ok(_) => bail!("muse capture for {session_id} already has a live mail bridge"),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) => {}
            Err(error) => return Err(error).context("check existing muse mail bridge"),
        }
        // a stale socket from a crashed prior run would block the bind.
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)
            .with_context(|| format!("failed to bind mail socket {}", socket_path.display()))?;
        let metadata = std::fs::metadata(&socket_path)?;
        let socket_identity = (metadata.dev(), metadata.ino());

        let rides = Arc::new(MuseMailRides::default());
        let stop = Arc::new(AtomicBool::new(false));

        let settle_rides = Arc::clone(&rides);
        let settle_stop = Arc::clone(&stop);
        let settle_thread = thread::spawn(move || {
            loop {
                settle_rides.settle(false);
                if settle_stop.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(RIDE_SETTLE_INTERVAL);
            }
        });

        let listener_rides = Arc::clone(&rides);
        let listener_stop = Arc::clone(&stop);
        let listener_thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if listener_stop.load(Ordering::Acquire) {
                    break;
                }
                match stream {
                    Ok(stream) => handle_muse_mail_stream(stream, &ctx, &listener_rides),
                    Err(_) => break,
                }
            }
        });

        Ok(MuseMailBridge {
            socket_path,
            lock_path,
            socket_identity,
            rides,
            stop,
            listener_thread: Mutex::new(Some(listener_thread)),
            settle_thread: Mutex::new(Some(settle_thread)),
        })
    }

    fn owns_socket(&self) -> bool {
        std::fs::metadata(&self.socket_path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == self.socket_identity)
    }

    /// Stop the threads, settle what muse recorded, queue the rest again,
    /// and remove the bridge socket.
    pub fn cleanup(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // wake accept before retiring this attempt's endpoint.
        let owns_socket = self.owns_socket();
        if owns_socket {
            let _ = UnixStream::connect(&self.socket_path);
        }
        if let Some(thread) = self
            .listener_thread
            .lock()
            .expect("mail listener poisoned")
            .take()
            && owns_socket
        {
            let _ = thread.join();
        }
        if let Some(thread) = self
            .settle_thread
            .lock()
            .expect("mail settler poisoned")
            .take()
        {
            let _ = thread.join();
        }
        // nothing is left to confirm mail riding the last prompts: keep what
        // muse recorded and queue the rest again.
        self.rides.settle(true);
        if let Ok(_lock) = crate::session_id::FileLock::acquire(&self.lock_path)
            && self.owns_socket()
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

/// `tm _muse-mail-hook <id>` entry point. Reads the muse hook payload from
/// stdin, forwards it to the session's mail-bridge socket, and reads back
/// the verdict. Held mail the bridge claimed rides the submitted turn as
/// hook `additionalContext`, with the ride's marker on stderr for the
/// session log to confirm by.
///
/// Fail-open by contract: the shim must never block or fail a prompt. Every
/// error path (no bridge, timeout, parse failure, no held mail) prints
/// nothing and exits 0, which muse reads as "no opinion".
pub fn forward_muse_mail_payload(session_id: &str) -> i32 {
    let mut payload = Vec::new();
    if std::io::stdin().read_to_end(&mut payload).is_err() {
        return 0;
    }
    if payload.is_empty() {
        return 0;
    }
    let event = serde_json::from_slice::<Json>(&payload)
        .ok()
        .and_then(|payload| {
            payload
                .get("hook_event_name")
                .and_then(Json::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    if event != "UserPromptSubmit" {
        return 0;
    }
    let Ok(socket_path) = crate::paths::hook_socket_path(session_id) else {
        return 0;
    };
    // best-effort, short-bounded — a slow or dead bridge never stalls muse.
    let Ok(mut stream) = UnixStream::connect(&socket_path) else {
        return 0;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    if stream.write_all(&payload).is_err() {
        return 0;
    }

    // read one verdict line; fail-open on any error/timeout.
    let mut line = String::new();
    if BufReader::new(&stream).read_line(&mut line).is_err() {
        return 0;
    }
    let verdict: Json = match serde_json::from_str(line.trim()) {
        Ok(verdict) => verdict,
        Err(_) => return 0,
    };
    let (Some(context), Some(token)) = (
        verdict.get("context").and_then(Json::as_str),
        verdict.get("token").and_then(Json::as_str),
    ) else {
        return 0;
    };
    // a failed write must not panic the hook: the bridge restores the mail
    // when muse's session log never records it.
    let output = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": context,
        },
    });
    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "{output}");
    let _ = stdout.flush();
    let mut stderr = std::io::stderr();
    let _ = writeln!(stderr, "{token}");
    let _ = stderr.flush();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_log_fixture(dir: &Path, uuid: &str, lines: &[&str]) -> PathBuf {
        let session_dir = dir.join(uuid);
        std::fs::create_dir_all(&session_dir).expect("fixture session dir");
        let path = session_dir.join("session.jsonl");
        std::fs::write(&path, lines.join("\n")).expect("fixture session log");
        path
    }

    #[test]
    fn muse_transport_preserves_native_binding_and_user_hooks() {
        {
            // p48745/p48751: the dir appears before metadata names the workspace.
            // a first poll that sees the bare log must retry it, not blind the
            // transport for good.
            use std::io::Write as _;

            let _home = crate::machine::TempStateHome::new();
            let root = tempfile::tempdir().expect("sessions root");
            let sessions_dir = root.path().join("sessions");
            let day = sessions_dir.join("2026/09/15");
            std::fs::create_dir_all(&day).expect("day dir");
            let cwd = root.path().join("proj");
            std::fs::create_dir_all(&cwd).expect("cwd");
            let mut existing = collect_muse_session_dirs(&sessions_dir);
            let uuid = "03a0a891-946c-71e2-8809-766c2c6c0265";
            let bare = serde_json::json!({
                "retained_frame": "session_permission_transaction",
                "children": [
                    {"record_json": serde_json::json!({
                        "payload_type": "runtime.session.permission_format_declared",
                        "stream": {"kind": "session", "id": uuid},
                        "payload": {"format": "profile_v1"},
                    }).to_string()},
                ],
            })
            .to_string();
            let path = session_log_fixture(&day, uuid, &[&bare]);
            assert!(
                select_session_path("ab-test", &sessions_dir, &cwd, None, &mut existing).is_none()
            );
            assert!(
                !existing.contains(&day.join(uuid)),
                "bare newcomer stays a candidate"
            );
            let metadata = serde_json::json!({
            "payload_type": "runtime.session",
            "stream": {"kind": "session", "id": uuid},
            "payload": {"kind": "metadata", "record": {"workspace_root": cwd.to_string_lossy()}},
        })
        .to_string();
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("open log")
                .write_all(format!("\n{metadata}").as_bytes())
                .expect("append metadata");
            assert_eq!(
                select_session_path("ab-test", &sessions_dir, &cwd, None, &mut existing),
                Some(path)
            );
        }

        {
            let exe = Path::new("/bin/tm");
            let base = serde_json::json!({
                "schema_version": 1,
                "hooks": {
                    "UserPromptSubmit": [
                        { "hooks": [ { "type": "command", "command": "echo prompt" } ] }
                    ]
                }
            });
            let merged = merge_muse_hook_settings(Some(base), exe, None, Some("ab-mail-1"));
            // the user's own submit group survives, ours is appended.
            let submit = merged["hooks"]["UserPromptSubmit"].as_array().unwrap();
            assert_eq!(submit.len(), 2);
            assert_eq!(submit[0]["hooks"][0]["command"], "echo prompt");
            let mail_command = submit[1]["hooks"][0]["command"].as_str().unwrap();
            assert!(
                mail_command.contains("_muse-mail-hook ab-mail-1"),
                "mail cmd: {mail_command}"
            );
            // the policy hook is untouched.
            assert!(
                merged["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
                    .as_str()
                    .unwrap()
                    .contains("_policy-check --muse-hook")
            );
            // re-merging duplicates neither hook.
            let re_merged = merge_muse_hook_settings(Some(merged), exe, None, Some("ab-mail-1"));
            assert_eq!(
                re_merged["hooks"]["UserPromptSubmit"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
            assert_eq!(
                re_merged["hooks"]["PreToolUse"].as_array().unwrap().len(),
                1
            );
            // one-shot commands register no mail hook at all.
            let plain = merge_muse_hook_settings(None, exe, None, None);
            assert!(
                plain
                    .get("hooks")
                    .unwrap()
                    .get("UserPromptSubmit")
                    .is_none()
            );
            assert!(plain.get("hooks").unwrap().get("PreToolUse").is_some());
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let session_id = "01a0a891-946c-71e2-8809-766c2c6c0265";
            let exe = Path::new("/bin/tm");

            let fake_config = tempfile::tempdir().unwrap();
            let fake_gh = fake_config.path().join("gh");
            std::fs::create_dir_all(&fake_gh).unwrap();
            let gh_hosts = fake_gh.join("hosts.yml");
            std::fs::write(&gh_hosts, "github.com: {token: secret}").unwrap();

            let fake_git = fake_config.path().join("git");
            std::fs::create_dir_all(&fake_git).unwrap();
            let git_ignore = fake_git.join("ignore");
            std::fs::write(&git_ignore, "*.secret").unwrap();

            let fake_muse = fake_config.path().join("muse");
            std::fs::create_dir_all(&fake_muse).unwrap();
            let auth_file = fake_muse.join("auth.json");
            std::fs::write(&auth_file, "{\"auth\":\"token\"}").unwrap();

            let mut provider_env = std::collections::BTreeMap::new();
            provider_env.insert(
                "XDG_CONFIG_HOME".to_string(),
                fake_config.path().to_string_lossy().to_string(),
            );

            let session_cfg = write_muse_hook_settings(exe, session_id, &provider_env, None, None)
                .expect("write muse hook settings");

            // Verify mirrored entries exist and resolve
            assert!(session_cfg.join("gh/hosts.yml").is_file());
            assert!(session_cfg.join("git/ignore").is_file());
            assert_eq!(
                std::fs::read_to_string(session_cfg.join("gh/hosts.yml")).unwrap(),
                "github.com: {token: secret}"
            );
            assert_eq!(
                std::fs::read_to_string(session_cfg.join("git/ignore")).unwrap(),
                "*.secret"
            );
            assert!(session_cfg.join("muse/settings.json").is_file());
            assert!(session_cfg.join("muse/auth.json").is_file());

            // Perform cleanup
            cleanup_muse_hook_settings(session_id);

            // Verify session config dir was removed
            assert!(!session_cfg.exists());

            // Verify original target files in fake config dir were NEVER deleted or modified
            assert!(fake_gh.is_dir());
            assert!(gh_hosts.is_file());
            assert_eq!(
                std::fs::read_to_string(&gh_hosts).unwrap(),
                "github.com: {token: secret}"
            );
            assert!(fake_git.is_dir());
            assert!(git_ignore.is_file());
            assert_eq!(std::fs::read_to_string(&git_ignore).unwrap(), "*.secret");
            assert!(fake_muse.is_dir());
            assert!(auth_file.is_file());
            assert_eq!(
                std::fs::read_to_string(&auth_file).unwrap(),
                "{\"auth\":\"token\"}"
            );
        }

        // A typed prompt carries the held queue as hook context; anything else
        // leaves the queue alone. An oversized queue stays held rather than
        // riding half-read.
        {
            let fx = MailBridgeFixture::new("claim");
            // a queue with a due row keeps its order for the idle nudge.
            fx.hold("DUE-ROW", None);
            fx.hold("HELD-ROW", Some(mailbox::NEXT_WAKE));
            assert_eq!(fx.prompt(serde_json::json!({})), (None, None));
            assert_eq!(fx.unread(), 2);
            let seqs: Vec<u64> = mailbox::read_unread(&fx.ctx.scope, &fx.ctx.session_id)
                .unwrap()
                .iter()
                .map(|message| message.seq)
                .collect();
            mailbox::consume_seqs(&fx.ctx.scope, &fx.ctx.session_id, &seqs).unwrap();

            // other events and unconfirmable payloads never claim.
            fx.hold("NOTICE-ONE", Some(mailbox::NEXT_WAKE));
            assert_eq!(
                fx.prompt(serde_json::json!({ "hook_event_name": "PreToolUse" })),
                (None, None)
            );
            assert_eq!(
                fx.prompt(serde_json::json!({ "prompt": null })),
                (None, None)
            );
            assert_eq!(
                fx.prompt(serde_json::json!({ "session_id": "  " })),
                (None, None)
            );
            assert_eq!(
                fx.prompt(serde_json::json!({ "turn_id": null })),
                (None, None)
            );
            assert_eq!(fx.unread(), 1);

            // the prompt carries the held mail with a unique marker.
            let (context, token) = fx.prompt(serde_json::json!({}));
            let (context, token) = (context.expect("held mail rides"), token.expect("marker"));
            assert!(context.contains("NOTICE-ONE"), "{context}");
            assert!(token.starts_with(RIDE_MARKER_PREFIX), "{token}");
            assert_eq!(fx.unread(), 0, "a claimed row cannot ride a second prompt");
            assert_eq!(fx.prompt(serde_json::json!({})), (None, None));

            // an oversized queue stays held.
            fx.rides.settle(true);
            assert_eq!(fx.unread(), 1, "unrecorded mail is queued again");
            let seqs: Vec<u64> = mailbox::read_unread(&fx.ctx.scope, &fx.ctx.session_id)
                .unwrap()
                .iter()
                .map(|message| message.seq)
                .collect();
            mailbox::consume_seqs(&fx.ctx.scope, &fx.ctx.session_id, &seqs).unwrap();
            // bodies truncate to 8,000 chars each in the nudge text, so two
            // full rows overflow the 9,000-char ride bound together.
            fx.hold(&"N".repeat(8_000), Some(mailbox::NEXT_WAKE));
            fx.hold(&"M".repeat(8_000), Some(mailbox::NEXT_WAKE));
            assert_eq!(fx.prompt(serde_json::json!({})), (None, None));
            assert_eq!(fx.unread(), 2, "oversized mail stays held");
        }

        // A ride is delivered only once the session log shows its marker on a
        // completed context-effect record plus the turn its prompt opened;
        // anything else returns the mail to the queue.
        {
            let fx = MailBridgeFixture::new("confirm");
            fx.hold("NOTICE-ONE", Some(mailbox::NEXT_WAKE));
            let (context, token) = fx.prompt(serde_json::json!({}));
            let (context, token) = (context.expect("held mail rides"), token.expect("marker"));
            assert!(context.contains("NOTICE-ONE"));

            // a failed hook run plus the turn is not a delivery.
            fx.append_log(&fx.terminal_row("", "failed", false));
            fx.append_log(&fx.started_row());
            fx.rides.settle(false);
            assert_eq!(fx.unread(), 0, "failed hook keeps the ride pending");

            // neither is another ride's marker.
            fx.append_log(&fx.terminal_row("tm-mail-ride:other", "completed", true));
            fx.append_log(&fx.started_row());
            fx.rides.settle(false);
            assert_eq!(fx.unread(), 0, "another marker cannot confirm this ride");

            // the ride's own marker plus its turn delivers it.
            fx.append_log(&fx.terminal_row(&token, "completed", true));
            fx.append_log(&fx.started_row());
            fx.rides.settle(false);
            assert_eq!(fx.unread(), 0, "recorded mail stays delivered");

            // a turn that opened before the marker does not count: the next
            // ride needs its own later turn.
            fx.hold("NOTICE-TWO", Some(mailbox::NEXT_WAKE));
            let (_, token2) = fx.prompt(serde_json::json!({}));
            let token2 = token2.expect("marker");
            fx.append_log(&fx.terminal_row(&token2, "completed", true));
            fx.rides.settle(true);
            assert_eq!(fx.unread(), 1, "a marker without its turn is queued again");
        }
    }

    struct MailBridgeFixture {
        _guard: crate::test_env::EnvGuard,
        ctx: MuseMailCtx,
        rides: MuseMailRides,
        native: String,
        log: PathBuf,
    }

    impl MailBridgeFixture {
        fn new(tag: &str) -> Self {
            let (guard, dir) = crate::test_env::EnvGuard::temp_state_home();
            let id = format!("ab-muse-{tag}-{}", std::process::id());
            let native = "01a0a891-946c-71e2-8809-766c2c6c0265";
            let sessions_dir = dir.path().join("muse-home/sessions");
            let log = sessions_dir
                .join("2026/11/04")
                .join(native)
                .join("session.jsonl");
            std::fs::create_dir_all(log.parent().unwrap()).unwrap();
            std::fs::write(&log, "").unwrap();
            Self {
                _guard: guard,
                ctx: MuseMailCtx {
                    session_id: id,
                    scope: crate::scope::resolve(dir.path()),
                    sessions_dir,
                },
                rides: MuseMailRides::default(),
                native: native.to_string(),
                log,
            }
        }

        /// Post one hook payload over the real socket wire; returns the
        /// verdict's context and marker, if the bridge claimed mail.
        fn prompt(&self, extra: serde_json::Value) -> (Option<String>, Option<String>) {
            let mut payload = serde_json::json!({
                "hook_event_name": "UserPromptSubmit",
                "prompt": "typed by a person",
                "session_id": self.native,
                "turn_id": "run-1",
            });
            payload
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let raw = serde_json::to_string_pretty(&payload).unwrap();
            let (mut client, server) = UnixStream::pair().unwrap();
            client.write_all(raw.as_bytes()).unwrap();
            // keep the write side open to exercise json framing. finish the handler
            // before settling so its verdict and pending ride are both available.
            handle_muse_mail_stream(server, &self.ctx, &self.rides);
            let mut line = String::new();
            BufReader::new(client).read_line(&mut line).unwrap();
            let verdict: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            (
                verdict["context"].as_str().map(str::to_string),
                verdict["token"].as_str().map(str::to_string),
            )
        }

        fn unread(&self) -> usize {
            mailbox::read_unread(&self.ctx.scope, &self.ctx.session_id)
                .unwrap()
                .len()
        }

        fn hold(&self, body: &str, deliver_after: Option<u64>) {
            mailbox::deliver(
                &self.ctx.scope,
                "ab-from",
                &self.ctx.session_id,
                body,
                None,
                deliver_after,
            )
            .unwrap();
        }

        fn append_log(&self, row: &serde_json::Value) {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.log)
                .unwrap();
            writeln!(file, "{row}").unwrap();
        }

        fn terminal_row(&self, stderr: &str, status: &str, effects: bool) -> serde_json::Value {
            let mut event = serde_json::json!({
                "kind": "hook_run_terminal",
                "run_id": "k:1",
                "hook_key": "k",
                "event": "UserPromptSubmit",
                "status": status,
                "stderr": stderr,
            });
            if effects {
                event["effects"] = serde_json::json!(["context"]);
            }
            serde_json::json!({
                "payload_type": "runtime.session",
                "stream": {"kind": "session", "id": self.native},
                "payload": {"kind": "run", "run_id": "run-1", "event": event},
            })
        }

        fn started_row(&self) -> serde_json::Value {
            serde_json::json!({
                "payload_type": "runtime.session",
                "stream": {"kind": "session", "id": self.native},
                "payload": {"kind": "run", "run_id": "run-1",
                    "event": {"kind": "started", "prompt": "typed by a person"}},
            })
        }
    }
}
