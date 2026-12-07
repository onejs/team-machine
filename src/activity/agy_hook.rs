//! agy conversation ownership over `SessionStart` and mail over `PreInvocation`.
//!
//! A person typing into the agy TUI never passes through `tm send`, so the
//! session's held mail (a context-change notice, throttled agent mail) had no
//! way into that turn. agy's `PreInvocation` hook fires before every model
//! invocation — print mode and the interactive TUI alike, RAN against agy
//! 1.5.0 — for a prompt agy already accepted, so drafts and dialogs never
//! reach it. `invocationNum` counts 0,1.. within one user turn and resets to 0
//! on the next turn (RAN print mode; TUI inferred from the same contract), so
//! only the turn's first firing claims the session's entirely held queue
//! ([`mailbox::claim_ride_along`]) and returns it as one `ephemeralMessage`
//! inject step, which joins that same turn and is dropped after it. Due mail
//! arriving mid-turn is also submitted by the wrapper. Team Machine registers it
//! at launch as a workspace plugin ([`install_session_hooks`] drops a
//! checkout-lifetime `.agents/plugins/tm-mail/` into the session checkout,
//! where agy auto-discovers it); without that directory this command never
//! runs.
//!
//! The hook cannot learn whether agy recorded its output: the process may die
//! first. agy records an injected step in the conversation database as a
//! step-type-90 row before the next invocation fires, so each firing first
//! settles the previous firing's ride — recorded means delivered, absent after
//! a bounded wait goes back to pending with [`mailbox::restore_claimed`] — and
//! then, on invocation 0 only, claims anew. The whole-context match tells one
//! batch from another:
//! batches of equal size open with the same line. A wrapper that dies with a
//! ride unsettled leaves the rows consumed, as for the other ride-along paths;
//! a later firing reaps rides whose session is gone.
//!
//! Fail-open by contract: the hook must never break a turn. Every error path
//! (unowned invocation, empty or due queue, lock or db
//! failure) prints `{}` and exits 0.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use rusqlite::OpenFlags;

/// agy conversation step types for hook-injected ephemeral messages:
/// 90 in agy 1.5.0, 101 in agy 1.5.21 (`hook_json_PreInvocation`).
const STEP_EPHEMERAL_TYPES: [i64; 2] = [90, 101];

/// How long a firing waits for the previous firing's injected step to appear
/// in the conversation database before restoring the ride to pending.
const SETTLE_ATTEMPTS: u32 = 6;
const SETTLE_RETRY_INTERVAL: Duration = Duration::from_millis(200);

/// `tm _agy-hook` entry point. Reads the hook payload from stdin, prints the
/// hook output document to stdout, and always exits 0. stdout carries only
/// that document: agy parses it as JSON. A `PreToolUse` firing comes from the
/// [`SHELL_PLUGIN`] and routes the shell command; every other firing is the
/// [`MAIL_PLUGIN`]'s `PreInvocation` (`injectSteps` or `{}`).
pub fn run_agy_hook() -> i32 {
    let mut payload = Vec::new();
    if std::io::stdin().read_to_end(&mut payload).is_err() {
        return 0;
    }
    let parsed: serde_json::Value =
        serde_json::from_slice(&payload).unwrap_or(serde_json::Value::Null);
    let output = match parsed["hookEventName"].as_str() {
        Some("PreToolUse") => {
            let hook = std::env::var_os(SHELL_HOOK_ENV)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from);
            let bound = std::env::var_os(crate::execution_target::ENV).is_some();
            route_shell_command(&parsed, hook.as_deref(), bound)
        }
        Some("SessionStart" | "PreInvocation") => {
            owning_session().map_or_else(empty_output, |record| {
                let home = super::agy_transport::agy_home(&BTreeMap::new());
                handle_session_hook(&parsed, &record, &home)
            })
        }
        _ => empty_output(),
    };
    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "{output}");
    let _ = stdout.flush();
    0
}

/// Env var naming the session's resolved shell hook executable for its agy
/// child. agy runs workspace-plugin hooks as its own children, so the hook
/// inherits the session's value while co-tenants sharing the checkout's
/// [`SHELL_PLUGIN`] each keep their own.
pub(crate) const SHELL_HOOK_ENV: &str = "TM_SHELL_HOOK";

/// Route one agy `run_command` through the session's shell hook.
///
/// The shell hook speaks the claude `PreToolUse` shape (a `Bash` tool with
/// `command` and optional `workdir`), so this translates agy's `toolCall`
/// into it and the hook's `updatedInput.command` back into agy's
/// `overwrite.CommandLine`. agy denies a call whose hook answers without a
/// decision (RAN 1.5.18: `{}` reads as "tool call denied by pre-tool hook"),
/// so declining to route answers `ask`, which keeps agy's own permission
/// flow. A session bound to an execution target fails closed: a hook that
/// cannot run must not let the command run on this machine instead.
fn route_shell_command(
    payload: &serde_json::Value,
    hook: Option<&Path>,
    bound: bool,
) -> serde_json::Value {
    let pass = || serde_json::json!({ "decision": "ask" });
    let deny = |reason: String| serde_json::json!({ "decision": "deny", "reason": reason });
    let call = &payload["toolCall"];
    let Some(command) = call["args"]["CommandLine"].as_str() else {
        return pass();
    };
    if call["name"].as_str() != Some("run_command") {
        return pass();
    }
    let Some(hook) = hook else {
        return if bound {
            deny("this session is bound to an execution target but has no shell hook".into())
        } else {
            pass()
        };
    };
    let cwd = payload["cwd"]
        .as_str()
        .filter(|cwd| Path::new(cwd).is_dir());
    let mut tool_input = serde_json::json!({ "command": command });
    if let Some(workdir) = call["args"]["Cwd"].as_str() {
        tool_input["workdir"] = workdir.into();
    }
    let input = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": tool_input,
        "cwd": cwd,
    });
    let mut child = std::process::Command::new(hook);
    child
        .arg("hook")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    if let Some(cwd) = cwd {
        child.current_dir(cwd);
    }
    let output = child.spawn().and_then(|mut child| {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input.to_string().as_bytes())?;
        }
        child.wait_with_output()
    });
    let reply = match output {
        Ok(output) if output.status.success() => output.stdout,
        Ok(output) if bound => {
            return deny(format!(
                "shell hook {} exited {}",
                hook.display(),
                output.status
            ));
        }
        Err(error) if bound => {
            return deny(format!(
                "shell hook {} did not run: {error}",
                hook.display()
            ));
        }
        _ => return pass(),
    };
    if reply.iter().all(u8::is_ascii_whitespace) {
        return pass();
    }
    let answer: serde_json::Value = match serde_json::from_slice(&reply) {
        Ok(answer) => answer,
        Err(error) if bound => {
            return deny(format!("shell hook answered unreadable JSON: {error}"));
        }
        Err(_) => return pass(),
    };
    let decision = &answer["hookSpecificOutput"];
    let reason = decision["permissionDecisionReason"]
        .as_str()
        .unwrap_or_default();
    match decision["permissionDecision"].as_str() {
        Some("deny") => deny(reason.to_string()),
        Some("allow") => match decision["updatedInput"]["command"].as_str() {
            Some(routed) => serde_json::json!({
                "decision": "allow",
                "reason": reason,
                "overwrite": { "CommandLine": routed },
            }),
            None => pass(),
        },
        _ => pass(),
    }
}

fn owning_session() -> Option<crate::session::SessionRecord> {
    let record =
        crate::session::load_record_readonly(&crate::authorization::current_session()?).ok()?;
    let parent = crate::process_env::parent_pid(std::process::id())?;
    // a nested agy can inherit TM_SESSION. only the TUI this wrapper launched
    // (possibly through the hook command's shell) can select its conversation.
    let from_tui = parent == record.pid
        || (crate::process_env::parent_pid(parent) == Some(record.pid)
            && crate::process_env::process_arguments(parent).is_ok_and(|argv| {
                matches!(argv.first().map(Vec::as_slice), Some(b"sh" | b"/bin/sh"))
                    && argv.get(1).is_some_and(|arg| arg == b"-c")
            }));
    (from_tui && record.harness == crate::harness::Harness::Agy).then_some(record)
}

fn handle_session_hook(
    parsed: &serde_json::Value,
    record: &crate::session::SessionRecord,
    home: &Path,
) -> serde_json::Value {
    let Some(native_id) = parsed["conversationId"].as_str().and_then(safe_file_key) else {
        return empty_output();
    };
    if parsed["rootConversationId"]
        .as_str()
        .is_some_and(|root| root != native_id)
    {
        return empty_output();
    }
    let session_id = &record.id;
    let new_conversation = parsed["hookEventName"] == "SessionStart";
    let first_invocation = parsed["invocationNum"].as_u64() == Some(0);
    // a previous conversation can still have model invocations after /clear.
    if (new_conversation
        || (first_invocation && record.harness_session_id.as_deref() == Some(native_id)))
        && let Err(error) = super::agy_transport::publish_conversation(
            session_id,
            native_id,
            home,
            new_conversation,
        )
    {
        crate::tm_eprintln!("could not record agy conversation for {session_id}: {error:#}");
    }
    if new_conversation {
        return empty_output();
    }
    settle_ride_with_home(session_id, true, home);
    if !first_invocation {
        return empty_output();
    }
    let now_ms = crate::events::now_ms();
    let rows = crate::mailbox::claim_ride_along(
        &record.scope,
        &record.id,
        now_ms,
        crate::mailbox::RIDE_ALONG_MARGIN_MS,
    )
    .unwrap_or_default();
    if rows.is_empty() {
        return empty_output();
    }
    let context =
        crate::mail_nudge::mail_nudge_text(&rows, now_ms, crate::control::team_machine_source_ref);
    if write_ride_file(&record.scope, session_id, native_id, &context, &rows).is_err() {
        restore_rows(&record.scope, &record.id, &rows);
        return empty_output();
    }
    reap_foreign_rides_with_home(session_id, home);
    inject_steps_output(&context)
}

/// The hook output document that adds `context` to the turn agy is about to
/// run. agy records it as an ephemeral conversation step beside the prompt.
fn inject_steps_output(context: &str) -> serde_json::Value {
    serde_json::json!({
        "injectSteps": [{ "ephemeralMessage": context }],
    })
}

fn empty_output() -> serde_json::Value {
    serde_json::json!({})
}

/// A hook or session id safe to use as a file name. The conversation id comes
/// from hook stdin, so anything outside a strict key charset is rejected
/// rather than mapped into the state dir.
fn safe_file_key(id: &str) -> Option<&str> {
    if !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        Some(id)
    } else {
        None
    }
}

fn hook_rides_dir() -> Option<PathBuf> {
    crate::paths::transport_dir()
        .map(|dir| dir.join("agy-hook-rides"))
        .ok()
}

/// Held mail claimed to ride an agy turn as hook context, persisted because
/// the hook is a one-shot process: the next firing settles this one.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct HookRide {
    scope: String,
    session_id: String,
    conversation_id: String,
    context: String,
    rows: Vec<crate::mailbox::Message>,
    claimed_at_ms: u64,
}

fn ride_path(session_id: &str) -> Option<PathBuf> {
    let session_id = safe_file_key(session_id)?;
    hook_rides_dir().map(|dir| dir.join(session_id))
}

fn write_ride_file(
    scope: &str,
    session_id: &str,
    conversation_id: &str,
    context: &str,
    rows: &[crate::mailbox::Message],
) -> anyhow::Result<()> {
    let Some(dir) = hook_rides_dir() else {
        anyhow::bail!("no transport dir for agy hook rides");
    };
    std::fs::create_dir_all(&dir)?;
    let ride = HookRide {
        scope: scope.to_string(),
        session_id: session_id.to_string(),
        conversation_id: conversation_id.to_string(),
        context: context.to_string(),
        rows: rows.to_vec(),
        claimed_at_ms: crate::events::now_ms(),
    };
    let Some(path) = ride_path(session_id) else {
        anyhow::bail!("unsafe session id for agy hook ride");
    };
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("ride"),
        std::process::id()
    ));
    std::fs::write(&tmp, serde_json::to_vec(&ride)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn read_ride_file(session_id: &str) -> Option<HookRide> {
    let path = ride_path(session_id)?;
    let bytes = std::fs::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn remove_ride_file(session_id: &str) {
    if let Some(path) = ride_path(session_id) {
        let _ = std::fs::remove_file(path);
    }
}

/// Settle the session's unsettled ride, if any: a ride agy recorded stays
/// delivered, one it never recorded goes back to pending. `retry` waits for a
/// just-injected step to land; a closing settle takes one look.
fn settle_ride_with_home(session_id: &str, retry: bool, home: &Path) {
    let Some(ride) = read_ride_file(session_id) else {
        return;
    };
    let attempts = if retry { SETTLE_ATTEMPTS } else { 1 };
    for attempt in 0..attempts {
        if ride_recorded(home, &ride.conversation_id, &ride.context) {
            remove_ride_file(session_id);
            return;
        }
        if attempt + 1 < attempts {
            std::thread::sleep(SETTLE_RETRY_INTERVAL);
        }
    }
    restore_rows(&ride.scope, session_id, &ride.rows);
    remove_ride_file(session_id);
}

/// Settle the session's ride once without waiting, for tailer shutdown: the
/// session is ending with nobody left to confirm it.
pub(crate) fn settle_session_ride(session_id: &str) {
    let home = super::agy_transport::agy_home(&BTreeMap::new());
    settle_ride_with_home(session_id, false, &home);
}

/// Whether agy recorded this exact context as an ephemeral step. Batches of
/// equal size open with the same line, so only the whole context tells one
/// batch from another; agy stores it verbatim.
fn ride_recorded(home: &Path, conversation_id: &str, context: &str) -> bool {
    if context.is_empty() || safe_file_key(conversation_id).is_none() {
        return false;
    }
    let path = home
        .join("conversations")
        .join(format!("{conversation_id}.db"));
    let Ok(conn) = rusqlite::Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_millis(200));
    let Ok(mut scan) = conn.prepare("SELECT step_payload FROM steps WHERE step_type IN (?1, ?2)")
    else {
        return false;
    };
    let needle = context.as_bytes();
    let Ok(rows) = scan.query_map(
        rusqlite::params![STEP_EPHEMERAL_TYPES[0], STEP_EPHEMERAL_TYPES[1]],
        |row| row.get::<_, Vec<u8>>(0),
    ) else {
        return false;
    };
    rows.flatten().any(|payload| {
        payload.len() >= needle.len() && payload.windows(needle.len()).any(|w| w == needle)
    })
}

/// Restore rides whose session is gone: their agy is gone too, so nothing
/// will ever confirm them. Runs on every firing; the directory is normally
/// empty.
fn reap_foreign_rides_with_home(current_session_id: &str, home: &Path) {
    let Some(dir) = hook_rides_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == current_session_id {
            continue;
        }
        let live = safe_file_key(&name).is_some_and(|session_id| {
            crate::session::load_record(session_id)
                .is_ok_and(|record| crate::session::is_record_live(&record))
        });
        if !live {
            settle_ride_with_home(&name, false, home);
        }
    }
}

fn restore_rows(scope: &str, session_id: &str, rows: &[crate::mailbox::Message]) {
    if crate::mailbox::restore_claimed(scope, session_id, rows).is_err() {
        crate::tm_eprintln!(
            "mail riding an agy turn for {session_id} could not be restored; it is in consumed/"
        );
    }
}

// --- per-session `tm-mail` plugin install ------------------------------------

/// One of Team Machine's agy workspace plugins: a fixed plugin and hook name
/// (agy merges named hooks across every loaded `hooks.json`, so the entry
/// coexists with the user's own hooks) registering `tm _agy-hook` on one event.
pub(crate) struct WorkspacePlugin {
    name: &'static str,
    description: &'static str,
    event: &'static str,
    /// tool matcher for the grouped tool events; `None` for flat events.
    matcher: Option<&'static str>,
    timeout_secs: u64,
}

/// Held-mail ride-along. agy waits [`HOOK_TIMEOUT_SECS`] for a firing.
pub(crate) const MAIL_PLUGIN: WorkspacePlugin = WorkspacePlugin {
    name: "tm-mail",
    description: "Team Machine held-mail ride-along (PreInvocation)",
    event: "PreInvocation",
    matcher: None,
    timeout_secs: HOOK_TIMEOUT_SECS,
};

const SESSION_PLUGIN: WorkspacePlugin = WorkspacePlugin {
    name: "tm-conversation",
    description: "Team Machine conversation tracking (SessionStart)",
    event: "SessionStart",
    matcher: None,
    timeout_secs: HOOK_TIMEOUT_SECS,
};

/// Shell routing through the session's shell hook ([`route_shell_command`]).
/// Installed only for a session with a shell hook; its bound on one firing
/// matches claude's default hook timeout, since the shell hook may resolve a
/// remote workspace before it answers.
pub(crate) const SHELL_PLUGIN: WorkspacePlugin = WorkspacePlugin {
    name: "tm-shell",
    description: "Team Machine shell routing (PreToolUse)",
    event: "PreToolUse",
    matcher: Some("run_command"),
    timeout_secs: 60,
};

pub(crate) fn shell_env(cwd: &Path, hook: &Path) -> anyhow::Result<(String, std::ffi::OsString)> {
    if let Err(error) = install_workspace_plugin(&SHELL_PLUGIN, cwd) {
        if std::env::var_os(crate::execution_target::ENV).is_some() {
            return Err(error.context("the agy shell plugin is required by this execution target"));
        }
        crate::note!("agy shell plugin not installed: {error:#}");
    }
    Ok((SHELL_HOOK_ENV.to_string(), hook.as_os_str().to_owned()))
}

const PLUGINS: [&WorkspacePlugin; 3] = [&MAIL_PLUGIN, &SESSION_PLUGIN, &SHELL_PLUGIN];

/// Whether `relative` (a checkout-relative path) is one of our generated
/// plugin files holding our own bytes, so cleanliness checks may ignore it.
pub(crate) fn is_generated_agy_plugin_file(path: &Path, relative: &[u8]) -> bool {
    if !path
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.file_type().is_file())
    {
        return false;
    }
    let Ok(relative) = std::str::from_utf8(relative) else {
        return false;
    };
    let Some(plugin) = PLUGINS.iter().find(|plugin| {
        relative
            .strip_prefix(".agents/plugins/")
            .and_then(|rest| rest.strip_prefix(plugin.name))
            .is_some_and(|rest| rest == "/plugin.json" || rest == "/hooks.json")
    }) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    if relative.ends_with("/plugin.json") {
        plugin_json_text(plugin).is_ok_and(|ours| bytes == ours.as_bytes())
    } else {
        hooks_json_text(plugin).is_ok_and(|ours| {
            bytes == ours.as_bytes() || is_ours_from_another_binary(plugin, &bytes, ours.as_bytes())
        })
    }
}

/// How long agy waits for one `_agy-hook` firing. The hook settles the
/// previous ride (at most ~1.2s) and claims under the recipient's lock, so
/// this only bounds a pathological stall; a timed-out hook fails open.
const HOOK_TIMEOUT_SECS: u64 = 10;

/// Install `plugin` under `<cwd>/.agents/plugins/<name>/`.
///
/// agy offers no per-session hook surface (no env override, no settings key;
/// RAN 1.5.1), so Team Machine drops a checkout-lifetime plugin directory into
/// the session's checkout at launch, where agy auto-discovers it. `cwd` must
/// be agy's working directory. The directory holds only our two files, so
/// installing never merges into the user's `hooks.json`; files that already
/// hold our bytes or an earlier hook command are adopted, and anything else
/// refuses the install rather than overwriting it.
///
/// The hook command carries no session id (mail firings route by the
/// wrapped child process, shell firings read the inherited
/// [`SHELL_HOOK_ENV`]), so concurrent sessions in one checkout write
/// identical bytes and converge. Nothing removes the plugin: it is a checkout
/// singleton, and no exiting session can prove no live co-tenant still fires
/// it — a session installs before its child spawns, while its record and
/// control socket appear only after, so a liveness check cannot see a session
/// that already installed. agy also never rediscovers a deleted hook file
/// (RAN 1.5.1: deleting the loaded `hooks.json` mid-run silences later turns
/// even with an identical plugin beside it). The residue answers `{}` (mail)
/// or `ask` (shell, no hook in a bare agy run).
pub(crate) fn install_workspace_plugin(plugin: &WorkspacePlugin, cwd: &Path) -> anyhow::Result<()> {
    let plugin_dir = cwd.join(".agents").join("plugins").join(plugin.name);
    std::fs::create_dir_all(&plugin_dir)
        .with_context(|| format!("create {}", plugin_dir.display()))?;
    let manifest_path = plugin_dir.join("plugin.json");
    let hooks_path = plugin_dir.join("hooks.json");
    if hooks_path.exists() && !manifest_path.exists() {
        anyhow::bail!("{} already exists without a manifest", hooks_path.display());
    }
    write_shared_file(
        plugin,
        &manifest_path,
        plugin_json_text(plugin)?.as_bytes(),
        false,
    )?;
    write_shared_file(
        plugin,
        &hooks_path,
        hooks_json_text(plugin)?.as_bytes(),
        true,
    )?;
    let _ = ensure_git_info_exclude(plugin, cwd);
    Ok(())
}

pub(crate) fn install_session_hooks(cwd: &Path) -> anyhow::Result<()> {
    install_workspace_plugin(&SESSION_PLUGIN, cwd)?;
    if let Err(error) = install_workspace_plugin(&MAIL_PLUGIN, cwd) {
        crate::note!("agy mail plugin not installed: {error:#}");
    }
    Ok(())
}

fn ensure_git_info_exclude(plugin: &WorkspacePlugin, cwd: &Path) -> anyhow::Result<()> {
    let output = crate::git::git_output(
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
            "--show-prefix",
        ],
    )?;
    if !output.status.success() {
        return Ok(());
    }
    let reply = std::str::from_utf8(&output.stdout)?;
    let Some((exclude, prefix)) = reply
        .strip_suffix('\n')
        .and_then(|out| out.split_once('\n'))
    else {
        return Ok(());
    };
    if !Path::new(exclude).is_absolute() || prefix.contains(['\r', '\n']) {
        return Ok(());
    }
    let mut escaped = String::new();
    for ch in prefix.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    let Some(_lock) = crate::session_id::FileLock::try_acquire(
        &Path::new(exclude).with_extension(format!("{}.lock", plugin.name)),
    )?
    else {
        return Ok(());
    };
    let existing = match std::fs::read_to_string(exclude) {
        Ok(existing) => existing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let mut append = String::new();
    for name in ["plugin.json", "hooks.json"] {
        let pattern = format!("/{escaped}.agents/plugins/{}/{name}", plugin.name);
        if !existing.lines().any(|line| line == pattern) {
            append.push_str(&pattern);
            append.push('\n');
        }
    }
    if !append.is_empty() {
        use std::io::Write;
        if !existing.is_empty() && !existing.ends_with('\n') {
            append.insert(0, '\n');
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(exclude)?
            .write_all(append.as_bytes())?;
    }
    Ok(())
}

/// The plugin manifest. agy enables discovered plugins by default (RAN 1.5.1:
/// `/hooks` lists the entry enabled with no `config.json` record).
fn plugin_json_text(plugin: &WorkspacePlugin) -> anyhow::Result<String> {
    serde_json::to_string_pretty(&serde_json::json!({
        "name": plugin.name,
        "version": "0.0.0",
        "description": plugin.description,
    }))
    .with_context(|| format!("serialize {} plugin manifest", plugin.name))
}

/// The plugin's `hooks.json`: one named entry shelling back out to this
/// binary, flat for invocation events and matcher-grouped for tool events.
/// No session id, so every session writes identical bytes.
fn hooks_json_text(plugin: &WorkspacePlugin) -> anyhow::Result<String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(crate::paths::BINARY_NAME));
    let command = format!(
        "{} _agy-hook",
        crate::activity::shell_quote(exe.to_string_lossy().as_ref())
    );
    let handler = serde_json::json!({ "type": "command", "command": command, "timeout": plugin.timeout_secs });
    let entry = match plugin.matcher {
        Some(matcher) => serde_json::json!({ "matcher": matcher, "hooks": [handler] }),
        None => handler,
    };
    let hooks = serde_json::json!({ plugin.name: { plugin.event: [entry] } });
    serde_json::to_string_pretty(&hooks).with_context(|| format!("serialize {} hooks", plugin.name))
}

/// Create `path` with `ours`, adopting it when it already holds those bytes.
/// Returns whether this call created the file. `allow_old_hook` (the hooks
/// file only) also accepts our hook from another binary path without replacing
/// it; anything else refuses. Every write lands via a temp sibling linked into
/// place, so a crash leaves at most an ignored temp file, never a partial
/// target that would refuse every later install.
fn write_shared_file(
    plugin: &WorkspacePlugin,
    path: &Path,
    ours: &[u8],
    allow_old_hook: bool,
) -> anyhow::Result<bool> {
    match std::fs::read(path) {
        Ok(existing) if existing == ours => Ok(false),
        Ok(existing) if allow_old_hook && is_ours_from_another_binary(plugin, &existing, ours) => {
            Ok(false)
        }
        Ok(_) => anyhow::bail!("{} holds foreign content; leaving it be", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let tmp = write_tmp_sibling(path, ours)?;
            match std::fs::hard_link(&tmp, path) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&tmp);
                    Ok(true)
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    // lost the create race: whoever won decides.
                    let _ = std::fs::remove_file(&tmp);
                    write_shared_file(plugin, path, ours, allow_old_hook)
                }
                Err(err) => {
                    let _ = std::fs::remove_file(&tmp);
                    Err(err).with_context(|| format!("create {}", path.display()))
                }
            }
        }
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

/// Write `ours` to a uniquely named temp sibling of `path`. Crash orphans
/// match `.tm-mail.*.tmp` and are ignored by every later install.
fn write_tmp_sibling(path: &Path, ours: &[u8]) -> anyhow::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let Some(parent) = path.parent() else {
        anyhow::bail!("{} has no parent directory", path.display());
    };
    loop {
        let attempt = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".tm-mail.{}.{}.tmp", std::process::id(), attempt));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(mut file) => {
                file.write_all(ours)
                    .with_context(|| format!("write {}", tmp.display()))?;
                return Ok(tmp);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err).with_context(|| format!("write {}", tmp.display())),
        }
    }
}

/// Whether `existing` is our own hooks file from another binary path: the
/// same JSON with only the hook command differing, and that command still
/// shelling out to a `_agy-hook`. Anything else belongs to its writer.
fn is_ours_from_another_binary(plugin: &WorkspacePlugin, existing: &[u8], ours: &[u8]) -> bool {
    let (Ok(mut existing_json), Ok(mut ours_json)) = (
        serde_json::from_slice::<serde_json::Value>(existing),
        serde_json::from_slice::<serde_json::Value>(ours),
    ) else {
        return false;
    };
    let (Some(existing_commands), Some(ours_commands)) = (
        hook_commands(plugin, &mut existing_json),
        hook_commands(plugin, &mut ours_json),
    ) else {
        return false;
    };
    if existing_commands.len() != ours_commands.len() {
        return false;
    }
    if !existing_commands
        .iter()
        .all(|command| command.ends_with(" _agy-hook"))
    {
        return false;
    }
    for command in existing_commands.into_iter().chain(ours_commands) {
        *command = String::new();
    }
    existing_json == ours_json
}

/// The hook commands in one of our hooks documents, when it has our shape.
fn hook_commands<'a>(
    plugin: &WorkspacePlugin,
    hooks: &'a mut serde_json::Value,
) -> Option<Vec<&'a mut String>> {
    let entries = hooks.get_mut(plugin.name)?.get_mut(plugin.event)?;
    let mut commands = Vec::new();
    for entry in entries.as_array_mut()? {
        let handlers = match plugin.matcher {
            Some(_) => entry.get_mut("hooks")?.as_array_mut()?.iter_mut().collect(),
            None => vec![entry],
        };
        for handler in handlers {
            match handler.get_mut("command")? {
                serde_json::Value::String(command) => commands.push(command),
                _ => return None,
            }
        }
    }
    Some(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_home<T>(body: impl FnOnce() -> T) -> T {
        crate::test_env::with_temp_team_machine_home(|_| body())
    }

    fn hook_payload(conversation_id: &str) -> serde_json::Value {
        serde_json::json!({
            "conversationId": conversation_id,
            "rootConversationId": conversation_id,
            "hookEventName": "PreInvocation",
            "invocationNum": 0,
        })
    }

    /// a live session record: the control socket probe connects, writes, and
    /// times out on the read, which reads live ("busy, not dead"). the record
    /// load normalizes the socket to its canonical state-dir path, so the
    /// listener binds there; it must outlive the hook firing.
    fn write_live_record(id: &str, scope: &str, dir: &Path) -> std::os::unix::net::UnixListener {
        let record: crate::session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": id,
            "pid": std::process::id(),
            "command": ["agy"],
            "cwd": dir,
            "scope": scope,
            "harness": "agy",
            "started_at_ms": crate::events::now_ms(),
            "socket_path": dir.join(format!("{id}.sock")),
            "pty_log_path": dir.join(format!("{id}.pty.log")),
            "events_path": dir.join(format!("{id}.events.jsonl")),
            "summary_path": dir.join(format!("{id}.md")),
        }))
        .expect("record json");
        crate::session::write_record(&record).expect("write record");
        let socket_path = crate::paths::socket_path(id).expect("canonical socket path");
        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent).expect("socket dir");
        }
        std::os::unix::net::UnixListener::bind(&socket_path).expect("bind live socket")
    }

    fn hold_mail(scope: &str, to: &str, bodies: &[&str]) {
        let deadline = crate::events::now_ms() + 15 * 60_000;
        for (index, body) in bodies.iter().enumerate() {
            crate::mailbox::deliver(
                scope,
                &format!("ab-w{index}"),
                to,
                body,
                None,
                Some(deadline),
            )
            .expect("hold mail");
        }
    }

    #[test]
    fn agy_mail_plugin_rejects_unsafe_ids_and_preserves_user_files() {
        {
            assert!(safe_file_key("").is_none());
            assert!(safe_file_key("../escape").is_none());
            assert!(safe_file_key("a/b").is_none());
            assert!(safe_file_key("a.b").is_none());
            assert_eq!(
                safe_file_key("0d01746c-7cdd-40a4-9541-7f212055557d"),
                Some("0d01746c-7cdd-40a4-9541-7f212055557d")
            );
        }

        {
            with_home(|| {
                let case = tempfile::tempdir().expect("case dir");
                let dir = plugin_dir_of(case.path());
                std::fs::create_dir_all(&dir).expect("plugin dir");
                // foreign hooks alone: the manifest we would write must not be
                // left behind claiming a plugin whose hooks are not ours.
                std::fs::write(dir.join("hooks.json"), r#"{"mine": {}}"#).expect("user hooks");
                assert!(install_workspace_plugin(&MAIL_PLUGIN, case.path()).is_err());
                assert!(
                    !dir.join("plugin.json").exists(),
                    "a refused install leaves no manifest"
                );
                assert_eq!(
                    std::fs::read_to_string(dir.join("hooks.json")).expect("user hooks"),
                    r#"{"mine": {}}"#,
                    "user hooks untouched"
                );
                // foreign manifest: nothing is written at all.
                std::fs::write(dir.join("plugin.json"), r#"{"name": "mine"}"#)
                    .expect("user manifest");
                assert!(install_workspace_plugin(&MAIL_PLUGIN, case.path()).is_err());
                assert_eq!(
                    std::fs::read_to_string(dir.join("plugin.json")).expect("user manifest"),
                    r#"{"name": "mine"}"#,
                    "user manifest untouched"
                );
            });
        }

        {
            with_home(|| {
                let case = tempfile::tempdir().expect("case dir");
                let dir = plugin_dir_of(case.path());
                std::fs::create_dir_all(&dir).expect("plugin dir");
                std::fs::write(
                    dir.join("plugin.json"),
                    plugin_json_text(&MAIL_PLUGIN).expect("manifest"),
                )
                .expect("manifest");
                // our hooks shape with a user tweak beyond the binary path: the
                // upgrade rule must not claim it.
                let mut ours: serde_json::Value =
                    serde_json::from_str(&hooks_json_text(&MAIL_PLUGIN).expect("hooks"))
                        .expect("hooks parse");
                ours["tm-mail"]["PreInvocation"][0]["timeout"] = serde_json::json!(99);
                let edited = serde_json::to_string_pretty(&ours).expect("edited hooks");
                std::fs::write(dir.join("hooks.json"), &edited).expect("edited hooks");
                assert!(install_workspace_plugin(&MAIL_PLUGIN, case.path()).is_err());
                assert_eq!(
                    std::fs::read_to_string(dir.join("hooks.json")).expect("user hooks"),
                    edited,
                    "user-edited hooks touched"
                );
            });
        }
    }

    #[test]
    fn live_session_held_mail_rides_one_fire() {
        with_home(|| {
            let dir = tempfile::tempdir().expect("case dir");
            let agy_home_dir = tempfile::tempdir().expect("agy home");
            let home = agy_home_dir.path().to_path_buf();
            let _live = write_live_record("ab-agy-1", "scope", dir.path());
            let record = crate::session::load_record_readonly("ab-agy-1").unwrap();
            hold_mail("scope", "ab-agy-1", &["notice one", "notice two"]);

            let out = handle_session_hook(&hook_payload("conv-1"), &record, &home);
            let steps = out["injectSteps"].as_array().expect("inject steps");
            assert_eq!(steps.len(), 1);
            let context = steps[0]["ephemeralMessage"].as_str().expect("context");
            assert!(context.contains("notice one"), "context: {context}");
            assert!(context.contains("notice two"), "context: {context}");
            assert_eq!(
                out,
                serde_json::json!({"injectSteps": [{"ephemeralMessage": context}]}),
            );
            assert!(
                crate::mailbox::read_unread("scope", "ab-agy-1")
                    .expect("read queue")
                    .is_empty(),
                "claimed rows leave pending"
            );
            let ride = read_ride_file("ab-agy-1").expect("ride recorded");
            assert_eq!(ride.context, context);
            assert_eq!(ride.rows.len(), 2);
        });
    }

    fn plugin_dir_of(case: &Path) -> PathBuf {
        case.join(".agents").join("plugins").join("tm-mail")
    }
}
