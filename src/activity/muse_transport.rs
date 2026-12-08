//! tails muse's interactive session.jsonl (muse exec --json is one-shot and not tailed).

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
    // never bulk-forget newcomers without workspace metadata; the dir appears before metadata is written.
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
        // keep candidate on lost claim so transient failures retry and another dir can still bind.
    }
    None
}

/// newest day first so duplicate native ids bind the latest log.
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

/// distinguishes undecided newcomers (no metadata yet) from another workspace's dir.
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
        // first positional is either a subcommand or the interactive prompt itself.
        return !MUSE_NON_SESSION_SUBCOMMANDS.contains(&arg.as_str());
    }
    true
}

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

/// muse treats a settings file without a `model` key as first-run and overrides `--model` with its default; pin `model` when given.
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

/// idempotent append preserving existing hook groups.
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

/// write per-session muse settings.json and mirror non-muse XDG config entries so child tools (gh, git, etc.) keep their configs.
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

    let session_muse_dir = session_config_dir.join("muse");
    std::fs::create_dir_all(&session_muse_dir)
        .with_context(|| format!("failed to create {}", session_muse_dir.display()))?;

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

pub(crate) fn cleanup_muse_hook_settings(session_id: &str) {
    if let Ok(path) = crate::paths::muse_session_config_dir(session_id) {
        let _ = std::fs::remove_dir_all(path);
    }
}

const RIDE_SETTLE_INTERVAL: Duration = Duration::from_millis(50);

/// muse drops hook stdout on success and records stderr verbatim in hook_run_terminal.
const RIDE_MARKER_PREFIX: &str = "tm-mail-ride:";

/// mail claimed via UserPromptSubmit hook; kept until session log shows both the stderr marker and opened turn.
/// UserPromptSubmit cannot block in muse (rejects `decision`), so unconfirmed rides restore to pending.
struct MusePendingRide {
    scope: String,
    session_id: String,
    rows: Vec<mailbox::Message>,
    context: String,
    marker: String,
    /// outer payload.run_id matching both hook and started records so an abandoned prompt cannot match another run.
    run_id: String,
    prompt: String,
    native_session_id: String,
    sessions_dir: PathBuf,
    log_path: Option<PathBuf>,
    scanned: u64,
    marker_offset: Option<u64>,
    deadline: Instant,
}

impl PendingRide for MusePendingRide {
    /// confirms both the stderr marker on a completed context hook and a subsequent run.started with matching run_id and prompt.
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
                // outer payload.run_id identifies the turn; inner event.run_id is the hook-key path.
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

#[derive(Clone)]
struct MuseMailCtx {
    session_id: String,
    scope: String,
    sessions_dir: PathBuf,
}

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

/// claim held mail for main-turn prompts only (subagents do not fire UserPromptSubmit).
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

fn handle_muse_mail_stream(mut stream: UnixStream, ctx: &MuseMailCtx, rides: &MuseMailRides) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    // frame by complete json object instead of waiting for half-close.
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
    // pending before the answer leaves, so a settle racing the reply still restores it; an unanswered ride is never recorded and restores at its deadline.
    if let Some(ride) = ride {
        rides.add(ride);
    }
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = writeln!(stream, "{response}").and_then(|()| stream.flush());
}

/// per-session unix socket bridge serving UserPromptSubmit mail verdicts and settling rides.
pub struct MuseMailBridge {
    socket_path: PathBuf,
    // shared lock with start prevents cleanup from unlinking a successor's socket.
    lock_path: PathBuf,
    socket_identity: (u64, u64),
    rides: Arc<MuseMailRides>,
    stop: Arc<AtomicBool>,
    listener_thread: Mutex<Option<JoinHandle<()>>>,
    settle_thread: Mutex<Option<JoinHandle<()>>>,
}

impl MuseMailBridge {
    /// bind bridge socket using session_cwd directly since transport starts before create_record.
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

    pub fn cleanup(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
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
        self.rides.settle(true);
        if let Ok(_lock) = crate::session_id::FileLock::acquire(&self.lock_path)
            && self.owns_socket()
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

/// `tm _muse-mail-hook <id>` shim; fail-open (prints nothing, exits 0) so a dead or slow bridge never blocks prompts.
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
    let Ok(mut stream) = UnixStream::connect(&socket_path) else {
        return 0;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    if stream.write_all(&payload).is_err() {
        return 0;
    }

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
            let submit = merged["hooks"]["UserPromptSubmit"].as_array().unwrap();
            assert_eq!(submit.len(), 2);
            assert_eq!(submit[0]["hooks"][0]["command"], "echo prompt");
            let mail_command = submit[1]["hooks"][0]["command"].as_str().unwrap();
            assert!(
                mail_command.contains("_muse-mail-hook ab-mail-1"),
                "mail cmd: {mail_command}"
            );
            assert!(
                merged["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
                    .as_str()
                    .unwrap()
                    .contains("_policy-check --muse-hook")
            );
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

            cleanup_muse_hook_settings(session_id);

            assert!(!session_cfg.exists());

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

        {
            let fx = MailBridgeFixture::new("claim");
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

            let (context, token) = fx.prompt(serde_json::json!({}));
            let (context, token) = (context.expect("held mail rides"), token.expect("marker"));
            assert!(context.contains("NOTICE-ONE"), "{context}");
            assert!(token.starts_with(RIDE_MARKER_PREFIX), "{token}");
            assert_eq!(fx.unread(), 0, "a claimed row cannot ride a second prompt");
            assert_eq!(fx.prompt(serde_json::json!({})), (None, None));

            fx.rides.settle(true);
            assert_eq!(fx.unread(), 1, "unrecorded mail is queued again");
            let seqs: Vec<u64> = mailbox::read_unread(&fx.ctx.scope, &fx.ctx.session_id)
                .unwrap()
                .iter()
                .map(|message| message.seq)
                .collect();
            mailbox::consume_seqs(&fx.ctx.scope, &fx.ctx.session_id, &seqs).unwrap();
            fx.hold(&"N".repeat(8_000), Some(mailbox::NEXT_WAKE));
            fx.hold(&"M".repeat(8_000), Some(mailbox::NEXT_WAKE));
            assert_eq!(fx.prompt(serde_json::json!({})), (None, None));
            assert_eq!(fx.unread(), 2, "oversized mail stays held");
        }

        {
            let fx = MailBridgeFixture::new("confirm");
            fx.hold("NOTICE-ONE", Some(mailbox::NEXT_WAKE));
            let (context, token) = fx.prompt(serde_json::json!({}));
            let (context, token) = (context.expect("held mail rides"), token.expect("marker"));
            assert!(context.contains("NOTICE-ONE"));

            fx.append_log(&fx.terminal_row("", "failed", false));
            fx.append_log(&fx.started_row());
            fx.rides.settle(false);
            assert_eq!(fx.unread(), 0, "failed hook keeps the ride pending");

            fx.append_log(&fx.terminal_row("tm-mail-ride:other", "completed", true));
            fx.append_log(&fx.started_row());
            fx.rides.settle(false);
            assert_eq!(fx.unread(), 0, "another marker cannot confirm this ride");

            fx.append_log(&fx.terminal_row(&token, "completed", true));
            fx.append_log(&fx.started_row());
            fx.rides.settle(false);
            assert_eq!(fx.unread(), 0, "recorded mail stays delivered");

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
            // keep write side open to test json framing; finish handler before settling.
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
