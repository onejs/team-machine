//! agy conversation ownership over `SessionStart` and mail over `PreInvocation`.
//! a person typing into the agy TUI never passes through `tm send`, so held mail (context-change notices, throttled agent mail) needs another way into that turn. agy's `PreInvocation` hook fires before every model invocation (print mode and TUI; verified on agy 1.5.0) for a prompt agy already accepted. `invocationNum` resets to 0 each user turn, so only the first firing claims the session's whole held queue ([`mailbox::claim_ride_along`]) and returns it as one `ephemeralMessage` inject step that joins and ends with that turn. [`install_session_hooks`] registers it at launch as a workspace plugin (`.agents/plugins/tm-mail/` in the session checkout); without that directory this command never runs.
//! the hook cannot learn whether agy recorded its output: the process may die first. agy records an injected step as a step-type-90 row before the next invocation, so each firing first settles the previous ride: recorded means delivered, absent after a bounded wait goes back to pending ([`mailbox::restore_claimed`]); then on invocation 0 only, it claims anew. the whole-context match tells batches apart since equal-size batches open with the same line. a wrapper that dies mid-ride leaves the rows consumed, as for other ride-along paths; a later firing reaps rides whose session is gone.
//! fail-open by contract: every error path (unowned invocation, empty or due queue, lock or db failure) prints `{}` and exits 0.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use rusqlite::OpenFlags;

/// step types for hook-injected ephemeral messages: 90 in agy 1.5.0, 101 in agy 1.5.21 (`hook_json_PreInvocation`).
const STEP_EPHEMERAL_TYPES: [i64; 2] = [90, 101];

const SETTLE_ATTEMPTS: u32 = 6;
const SETTLE_RETRY_INTERVAL: Duration = Duration::from_millis(200);

/// `tm _agy-hook`: reads the hook payload from stdin, prints only the JSON hook output to stdout (agy parses it), always exits 0. a `PreToolUse` firing comes from [`SHELL_PLUGIN`] and routes the shell command; every other firing is [`MAIL_PLUGIN`]'s `PreInvocation`.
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
            let session_id = crate::authorization::current_session();
            route_shell_command(&parsed, hook.as_deref(), bound, session_id.as_deref())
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

/// names the session's shell hook executable for its agy child: agy runs plugin hooks as its own children, so co-tenants sharing the checkout's [`SHELL_PLUGIN`] each keep their own.
pub(crate) const SHELL_HOOK_ENV: &str = "TM_SHELL_HOOK";

/// enforces Team Machine policy guards on `run_command` for TM-managed agy sessions, then translates agy's `toolCall` into the claude `PreToolUse` shape (`Bash` with `command`, optional `workdir`) and `updatedInput.command` back into `overwrite.CommandLine`. agy denies a call whose hook answers without a decision (`{}` reads as denied, verified on 1.5.18), so declining to route answers `ask`. a session bound to an execution target fails closed: it must not run the command here instead.
fn route_shell_command(
    payload: &serde_json::Value,
    hook: Option<&Path>,
    bound: bool,
    session_id: Option<&str>,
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
    let cwd = payload["cwd"]
        .as_str()
        .filter(|cwd| Path::new(cwd).is_dir());
    let policy_cwd = call["args"]["Cwd"]
        .as_str()
        .filter(|dir| Path::new(dir).is_dir())
        .or(cwd)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok());
    if let (Some(session_id), Some(policy_cwd)) = (session_id, policy_cwd.as_deref()) {
        let policy = tm_policy::Policy::load_for(policy_cwd);
        if let Some(reason) =
            block_reason_for_shell_command(&policy, command, policy_cwd, session_id)
        {
            return deny(reason);
        }
    }
    let Some(hook) = hook else {
        return if bound {
            deny("this session is bound to an execution target but has no shell hook".into())
        } else {
            pass()
        };
    };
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

fn block_reason_for_shell_command(
    policy: &tm_policy::Policy,
    command: &str,
    cwd: &Path,
    session_id: &str,
) -> Option<String> {
    let verdict = tm_policy::evaluate_hook_with_caller(
        policy,
        "PreToolUse",
        Some("Bash"),
        command,
        cwd,
        Some(tm_policy::PrivilegeCaller::from_session(session_id)),
    );
    verdict.is_block().then(|| {
        verdict
            .reason
            .unwrap_or_else(|| "blocked by Team Machine policy".into())
    })
}

fn owning_session() -> Option<crate::session::SessionRecord> {
    let record =
        crate::session::load_record_readonly(&crate::authorization::current_session()?).ok()?;
    let parent = crate::process_env::parent_pid(std::process::id())?;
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

fn inject_steps_output(context: &str) -> serde_json::Value {
    serde_json::json!({
        "injectSteps": [{ "ephemeralMessage": context }],
    })
}

fn empty_output() -> serde_json::Value {
    serde_json::json!({})
}

/// the conversation id comes from hook stdin, so anything outside a strict key charset is rejected rather than mapped into the state dir.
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

/// persisted because the hook is a one-shot process: the next firing settles this ride.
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

pub(crate) fn settle_session_ride(session_id: &str) {
    let home = super::agy_transport::agy_home(&BTreeMap::new());
    settle_ride_with_home(session_id, false, &home);
}

/// equal-size batches open with the same line, so only the whole context, which agy stores verbatim, tells them apart.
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

/// their agy is gone, so nothing will confirm them. runs every firing; the directory is normally empty.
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

/// a fixed plugin and hook name (agy merges named hooks across every `hooks.json`, so it coexists with the user's) registering `tm _agy-hook` on one event.
pub(crate) struct WorkspacePlugin {
    name: &'static str,
    description: &'static str,
    event: &'static str,
    matcher: Option<&'static str>,
    timeout_secs: u64,
}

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

/// the hook settles the previous ride (at most ~1.2s) and claims under the recipient's lock, so this only bounds a pathological stall; a timed-out hook fails open.
const HOOK_TIMEOUT_SECS: u64 = 10;

/// installs `plugin` under `<cwd>/.agents/plugins/<name>/` (`cwd` is agy's working directory). agy has no per-session hook surface (verified on 1.5.1), so a checkout-lifetime plugin directory is dropped in at launch. it holds only our two files, never merging into the user's `hooks.json`: files already holding our bytes or an earlier hook command are adopted, anything else refuses.
/// the hook command carries no session id, so concurrent sessions in one checkout write identical bytes. nothing removes the plugin: no exiting session can prove no co-tenant still fires it (a session installs before its record or socket exist), and agy never rediscovers a deleted hook file (verified on 1.5.1). the residue answers `{}` (mail) or `ask` (shell).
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
    let _ = crate::git::exclude_locally(&plugin_dir, &["plugin.json", "hooks.json"]);
    Ok(())
}

pub(crate) fn install_session_hooks(cwd: &Path) -> anyhow::Result<()> {
    install_workspace_plugin(&SESSION_PLUGIN, cwd)?;
    if let Err(error) = install_workspace_plugin(&MAIL_PLUGIN, cwd) {
        crate::note!("agy mail plugin not installed: {error:#}");
    }
    if let Err(error) = install_workspace_plugin(&SHELL_PLUGIN, cwd) {
        crate::note!("agy shell plugin not installed: {error:#}");
    }
    Ok(())
}

/// agy enables discovered plugins by default (`/hooks` lists the entry with no `config.json` record, verified on 1.5.1).
fn plugin_json_text(plugin: &WorkspacePlugin) -> anyhow::Result<String> {
    serde_json::to_string_pretty(&serde_json::json!({
        "name": plugin.name,
        "version": "0.0.0",
        "description": plugin.description,
    }))
    .with_context(|| format!("serialize {} plugin manifest", plugin.name))
}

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

/// creates `path` with `ours`, adopting it when it already holds those bytes; returns whether this call created it. `allow_old_hook` (hooks file only) also accepts our hook from another binary path. writes land via a linked temp sibling so a crash never leaves a partial target that refuses later installs.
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

/// crash orphans match `.tm-mail.*.tmp` and are ignored by later installs.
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

    /// a live session record: the socket probe times out on read, which reads live ("busy, not dead"); the record load normalizes the socket to the state-dir path, so the listener binds there and must outlive the firing.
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
                // foreign hooks alone: the manifest we would write must not be left claiming a plugin whose hooks are not ours.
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
                // our hooks shape with a user tweak beyond the binary path: the upgrade rule must not claim it.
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

    #[test]
    fn agy_pre_tool_use_enforces_policy_guards_before_shell_routing() {
        with_home(|| {
            let dir = tempfile::tempdir().expect("case dir");
            crate::config_engine::trust_repository_for_tests(dir.path());
            let rules_dir = dir.path().join(".team-machine").join("rules");
            std::fs::create_dir_all(&rules_dir).expect("rules dir");
            std::fs::write(
                rules_dir.join("tool-call.ts"),
                r#"import { defineRule } from 'team-machine'
export default defineRule<'tool-call'>({
  guards: [{
    id: 'contrast-plain-tsc',
    action: 'block',
    match: '/(?:^|[\\n;&|`(\'"]|\\$\\()\\s*(?:(?:bunx|npx|pnpm\\s+exec|bun\\s+x|bun\\s+run)\\s+)?(?:\\S*\\/)?(?:tsc|tsgo)(?:$|[\\s;&|)`\'"])/',
    unless: '/(?:^|\\s)(?:tsc|tsgo)\\s+(?:--version|-v|--lsp)\\b/',
    shell_aware: true,
    say: 'use bun scripts/check/typecheck.ts instead of plain tsc',
  }],
})
"#,
            )
            .expect("write project guard");

            let pre_tool_payload = |cmd: &str| {
                serde_json::json!({
                    "hookEventName": "PreToolUse",
                    "cwd": dir.path(),
                    "toolCall": {
                        "name": "run_command",
                        "args": { "CommandLine": cmd },
                    },
                })
            };

            let blocked = route_shell_command(
                &pre_tool_payload("bun x tsc --noEmit"),
                None,
                true,
                Some("s-agy-test"),
            );
            assert_eq!(blocked["decision"], "deny", "expected deny: {blocked}");
            assert!(
                blocked["reason"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("typecheck.ts"),
                "unexpected reason: {blocked}"
            );

            let wrapped = route_shell_command(
                &pre_tool_payload("bash -c 'bun x tsc --noEmit'"),
                None,
                true,
                Some("s-agy-test"),
            );
            assert_eq!(
                wrapped["decision"], "deny",
                "expected wrapped deny: {wrapped}"
            );

            let allowed = route_shell_command(
                &pre_tool_payload("bun scripts/check/typecheck.ts --project root"),
                None,
                false,
                Some("s-agy-test"),
            );
            assert_eq!(allowed["decision"], "ask", "expected pass: {allowed}");

            let human =
                route_shell_command(&pre_tool_payload("bun x tsc --noEmit"), None, false, None);
            assert_eq!(
                human["decision"], "ask",
                "standalone agy should not block: {human}"
            );
        });
    }

    fn plugin_dir_of(case: &Path) -> PathBuf {
        case.join(".agents").join("plugins").join("tm-mail")
    }
}
