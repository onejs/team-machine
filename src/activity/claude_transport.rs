//! claude live activity transport, the runtime half of the hook bridge (`plans/r3-api-spike.md`) that feeds the pure decoder [`ClaudeNativeAdapter`] (`claude_native.rs`).
//! 1. `tm _session claude` writes a temporary `--settings` JSON ([`build_hook_settings`]) registering a `tm _harness-hook <id>` shim for lifecycle, tool and display events. claude concatenates hooks across settings sources, so the user's own hooks keep firing.
//! 2. [`HookBridge`] binds a per-session unix socket; each `_harness-hook` ([`forward_hook_payload`]) writes its stdin payload and exits 0 fast: fail-open, never blocking a tool call.
//! 3. indexed MessageDisplay batches feed the live draft; lifecycle hooks re-read newly appended rows of `transcript_path` ([`TranscriptTailer`]), decode them and emit into the [`ActivitySink`].
//!
//! the bridge runs alongside the PTY and leaves claude's TUI and the terminal and transcript lenses untouched.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::Shutdown;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::mail_ride::{
    ClaimedMail, PendingRide, RIDE_CONFIRM_WINDOW, Rides, claim_held_mail, restore_claimed_mail,
};
use super::{Activity, ActivitySink, ClaudeNativeAdapter, ToolResult, ToolStatus, TurnTracker};
use crate::activity::claude_native::ClaudeHookPayload;
use crate::events::{Confidence, TurnStatus, TurnTrigger};
use crate::mailbox;
use crate::policy::{self, Action, Verdict};

/// hooks the shim registers for. every one carries `transcript_path`, so each firing lets the bridge re-read the transcript. `StopFailure` replaces `Stop` when an API error ends the turn; `Notification` fires when claude needs input.
pub const HOOK_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Stop",
    "StopFailure",
    "UserPromptSubmit",
    "Notification",
    "MessageDisplay",
    "SubagentStop",
];

const TRANSCRIPT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// `exe` is the absolute path to this binary and `id` the session id the shim forwards under. the document holds only a `hooks` block: claude merges it with the user's settings, so it adds hooks rather than replacing them.
pub fn build_hook_settings(exe: &Path, id: &str, shell_hook: Option<&Path>) -> serde_json::Value {
    let command = format!(
        "{} _harness-hook {}",
        shell_quote(exe.to_string_lossy().as_ref()),
        id
    );
    let mut hooks = serde_json::Map::new();
    for event in HOOK_EVENTS {
        let mut groups = vec![serde_json::json!({
            "hooks": [ { "type": "command", "command": command, "timeout": tm_policy::hooks::PROVIDER_WATCHDOG_SECS } ]
        })];
        if *event == "PreToolUse"
            && let Some(path) = shell_hook
        {
            groups.push(serde_json::json!({
                "matcher": "Bash|Monitor",
                "hooks": [ { "type": "command", "command": shell_hook_command(path) } ]
            }));
        }
        hooks.insert((*event).to_string(), serde_json::Value::Array(groups));
    }
    serde_json::json!({ "hooks": hooks })
}

pub fn shell_hook_command(path: &Path) -> String {
    format!("{} hook", shell_quote(path.to_string_lossy().as_ref()))
}

/// a hook `command` runs through a shell in claude (`--settings`) and codex (`$SHELL -lc`), and the path can contain spaces.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_'))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// keyed by session id under the state dir; cleaned up when the session ends.
pub fn write_hook_settings_file(
    exe: &Path,
    id: &str,
    shell_hook: Option<&Path>,
) -> Result<PathBuf> {
    let settings = build_hook_settings(exe, id, shell_hook);
    let path = crate::paths::hook_settings_path(id)?;
    let json = serde_json::to_vec_pretty(&settings).context("serialize hook settings")?;
    std::fs::write(&path, json).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(path)
}

pub fn cleanup_hook_settings(id: &str) {
    if let Ok(path) = crate::paths::hook_settings_path(id) {
        let _ = std::fs::remove_file(path);
    }
}

/// `tm _harness-hook <id>`: forwards the hook payload to the session's bridge socket and reads back the policy verdict (roles.md §4). a `PreToolUse` block emits claude's `permissionDecision: "deny"`; everything else is observe-only.
/// fail-open by contract: any error (no bridge, timeout, parse failure) allows the tool and exits 0, bounded by short timeouts.
pub fn forward_hook_payload(session_id: &str) -> i32 {
    let mut payload = Vec::new();
    if std::io::stdin().read_to_end(&mut payload).is_err() {
        return 0;
    }
    if payload.is_empty() {
        return 0;
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&payload)
        && value
            .get("hook_event_name")
            .and_then(serde_json::Value::as_str)
            == Some("PiUsage")
    {
        if let Err(error) = super::pi_transport::record_usage(session_id, &value) {
            tracing::warn!("record pi usage: {error:#}");
        }
        return 0;
    }
    let Ok(socket_path) = crate::paths::hook_socket_path(session_id) else {
        return 0;
    };
    let Ok(mut stream) = UnixStream::connect(&socket_path) else {
        return 0;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(
        tm_policy::hooks::PROVIDER_WATCHDOG_SECS,
    )));
    payload.push(b'\n');
    if stream.write_all(&payload).is_err() {
        return 0;
    }
    let _ = stream.flush();
    // half-close the write side so the bridge's read-to-end returns and it can send the verdict back.
    let _ = stream.shutdown(Shutdown::Write);

    let mut line = String::new();
    if BufReader::new(&stream).read_line(&mut line).is_err() {
        return 0;
    }
    let mut verdict: serde_json::Value = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(_) => return 0,
    };
    let event = serde_json::from_slice::<serde_json::Value>(&payload)
        .ok()
        .and_then(|p| {
            p.get("hook_event_name")
                .and_then(|e| e.as_str())
                .map(String::from)
        })
        .unwrap_or_default();
    // a deploy replaces this shim while the session process keeps the build it started with, so the installed build judges the tool call.
    if event == "PreToolUse"
        && verdict.get("build").and_then(|build| build.as_str())
            != Some(crate::build_info::current().git_sha.as_str())
    {
        let (Some(hook), Ok(dir)) = (
            ClaudeNativeAdapter::parse_hook(&payload),
            std::env::current_dir(),
        ) else {
            return 0;
        };
        let cwd = hook.cwd.as_deref().map(Path::new).unwrap_or(&dir);
        let own = policy_verdict(&policy::Policy::load_for(cwd), session_id, &hook, cwd);
        verdict = verdict_reply(&own);
    }
    // held mail the bridge claimed rides the turn as hook context. a failed write must not panic the hook (`println!` would): the bridge restores the mail when the transcript never records it.
    if event == "UserPromptSubmit"
        && let Some(context) = verdict.get("context").and_then(|c| c.as_str())
    {
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{}", user_prompt_context_output(context));
        let _ = stdout.flush();
    }
    if verdict.get("decision").and_then(|d| d.as_str()) != Some("block") {
        return 0;
    }

    // claude lets a hook refuse only `PreToolUse` (structured deny) and `Stop` (`{"decision":"block"}` keeps the turn going); every other block is observe-only.
    let reason = verdict
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or("blocked by Team Machine policy");
    if event == "Stop" {
        println!("{}", stop_block_output(reason));
        return 0;
    }
    if event != "PreToolUse" {
        return 0;
    }
    println!("{}", policy::pre_tool_use_deny_output(reason));
    0
}

/// printed to stdout with exit 0 to keep the turn going: claude re-prompts with `reason`, so it names the concrete next step, not the machinery.
pub fn stop_block_output(reason: &str) -> serde_json::Value {
    serde_json::json!({
        "decision": "block",
        "reason": reason,
    })
}

/// claude wraps `context` in a system reminder beside the prompt and records it as a `hook_additional_context` attachment.
pub fn user_prompt_context_output(context: &str) -> serde_json::Value {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": context,
        }
    })
}

struct TranscriptTailer {
    offsets: HashMap<PathBuf, u64>,
    prompts: VecDeque<PromptObservation>,
    last_assistant: Option<(String, String)>,
    stop_assistant: Option<(String, String)>,
    prompt_at_ms: u64,
    permission_mode: Option<&'static str>,
}

struct PromptObservation {
    path: PathBuf,
    text: String,
    from_hook: bool,
    seen_at: Instant,
}

impl TranscriptTailer {
    fn new() -> Self {
        TranscriptTailer {
            offsets: HashMap::new(),
            prompts: VecDeque::new(),
            last_assistant: None,
            stop_assistant: None,
            prompt_at_ms: 0,
            permission_mode: None,
        }
    }

    fn first_prompt_observation(&mut self, path: &Path, text: &str, from_hook: bool) -> bool {
        // claude can write a prompt after its stop hook, or as a queued command read in a different turn: pair observations independently of turn ids.
        let now = Instant::now();
        let window = Duration::from_millis(crate::events::UserMessageDedup::WINDOW_MS);
        self.prompts
            .retain(|prompt| now.duration_since(prompt.seen_at) < window);
        if let Some(index) = self.prompts.iter().position(|prompt| {
            prompt.path == path && prompt.text == text && prompt.from_hook != from_hook
        }) {
            self.prompts.remove(index);
            return false;
        }
        self.prompts.push_back(PromptObservation {
            path: path.to_path_buf(),
            text: text.to_string(),
            from_hook,
            seen_at: now,
        });
        if self.prompts.len() > 32 {
            self.prompts.pop_front();
        }
        true
    }

    /// primed to the current end before any read, so a transcript already holding a prior conversation (`claude --resume` / `--continue` appends to the same file) is not re-ingested into a fresh `events.jsonl`. only sets the baseline on first sight; a nonexistent transcript primes to 0.
    fn prime_to_end(&mut self, path: &Path) {
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        self.prime_to_offset(path, len);
    }

    /// primed at the size captured before the hook verdict returned, so rows the just-allowed tool appends are not lost to later processing.
    fn prime_to_offset(&mut self, path: &Path, offset: u64) {
        if self.offsets.contains_key(path) {
            return;
        }
        self.offsets.insert(path.to_path_buf(), offset);
    }

    /// returns rows appended since the last call as owned lines; a truncated or rotated file (shorter than the stored offset) is re-read from the start.
    fn new_rows(&mut self, path: &Path) -> Vec<String> {
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(_) => return Vec::new(),
        };
        let len = match file.metadata() {
            Ok(metadata) => metadata.len(),
            Err(_) => return Vec::new(),
        };
        let entry = self.offsets.entry(path.to_path_buf()).or_insert(0);
        let start = if *entry > len { 0 } else { *entry };
        if file.seek(SeekFrom::Start(start)).is_err() {
            return Vec::new();
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        let Some(last_newline) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return Vec::new();
        };
        let complete = &bytes[..=last_newline];
        *entry = start.saturating_add(complete.len() as u64);
        String::from_utf8_lossy(complete)
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn known_paths(&self) -> Vec<PathBuf> {
        self.offsets.keys().cloned().collect()
    }
}

/// transcript-only capture for isolated claude sessions: safe mode disables hooks, so the pinned transcript uuid is the activity source.
pub struct ClaudeTranscriptTransport {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ClaudeTranscriptTransport {
    pub fn start(
        session_id: &str,
        config_dir: &Path,
        transcript_session_id: &str,
        sink: ActivitySink,
    ) -> Result<Self> {
        if transcript_session_id.is_empty() {
            anyhow::bail!("claude transcript session id is empty");
        }
        let projects_dir = config_dir.join("projects");
        let transcript_session_id = transcript_session_id.to_string();
        let session_id = session_id.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut transcript_path = None;
            let mut tailer = TranscriptTailer::new();
            let mut turn_state = TurnTracker::new(&session_id);
            loop {
                if transcript_path.is_none() {
                    transcript_path = crate::headless_cli::locate_claude_transcript(
                        &projects_dir,
                        &transcript_session_id,
                    );
                    if let Some(path) = transcript_path.as_deref() {
                        let _ = crate::artifacts::register_provider_raw_file(
                            &session_id,
                            "claude",
                            path,
                        );
                    }
                }
                if let Some(path) = transcript_path.as_deref() {
                    let rows = tailer.new_rows(path);
                    process_transcript_rows(&rows, &mut turn_state, &sink, &session_id);
                }
                if thread_stop.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(TRANSCRIPT_POLL_INTERVAL);
            }
            if let Some(turn_id) = turn_state.close() {
                sink.emit_turn_end(&turn_id, TurnStatus::Interrupted, "claude_transcript");
            }
        });
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn process_transcript_rows(
    rows: &[String],
    turn_state: &mut TurnTracker,
    sink: &ActivitySink,
    session_id: &str,
) {
    for row in rows {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(row) else {
            continue;
        };
        let activities = ClaudeNativeAdapter::decode_transcript_rows([row.as_str()]);
        if activities
            .iter()
            .any(|activity| matches!(activity, Activity::UserMessage { .. }))
        {
            let (turn_id, previous) = turn_state.open(None);
            if let Some(previous) = previous {
                sink.emit_turn_end(&previous, TurnStatus::Unknown, "claude_transcript");
            }
            sink.emit_turn_start(&turn_id, None, TurnTrigger::UserPrompt, "claude_transcript");
        }
        let turn_id = turn_state.current_or_last();
        emit_activities(
            sink,
            activities,
            "claude_transcript",
            turn_id.as_deref(),
            session_id,
        );
        if let Some(thinking) = transcript_thinking(&record) {
            sink.thinking(&format!("{thinking}\n"));
        }
        for activity in transcript_tool_calls(&record) {
            sink.emit_with(
                activity,
                "claude_transcript",
                Confidence::Exact,
                turn_id.as_deref(),
            );
        }
        if record.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
            && record
                .get("message")
                .and_then(|message| message.get("stop_reason"))
                .and_then(serde_json::Value::as_str)
                == Some("end_turn")
            && let Some(turn_id) = turn_state.close()
        {
            sink.emit_turn_end(&turn_id, TurnStatus::Completed, "claude_transcript");
        }
    }
}

/// claude often records a thinking block with its text left out; that says nothing.
fn transcript_thinking(record: &serde_json::Value) -> Option<&str> {
    if record["type"] != "assistant"
        || record["isSidechain"] == true
        || record.get("agentId").is_some_and(|id| !id.is_null())
    {
        return None;
    }
    record["message"]["content"]
        .as_array()?
        .iter()
        .filter_map(|block| block["thinking"].as_str())
        .rfind(|thinking| !thinking.trim().is_empty())
}

fn transcript_tool_calls(record: &serde_json::Value) -> Vec<Activity> {
    if record.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    record
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("tool_use"))
        .map(|block| Activity::ToolCall {
            call_id: block
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            tool: block
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool")
                .to_string(),
            args_preview: super::args_preview(
                &serde_json::to_string(block.get("input").unwrap_or(&serde_json::Value::Null))
                    .unwrap_or_default(),
            ),
            status: ToolStatus::Running,
            result: None,
        })
        .collect()
}

/// held mail claimed to ride a submitted prompt as hook context. a person typing into claude's TUI never passes through `tm send`; the `UserPromptSubmit` hook fires for an accepted prompt and its context joins that turn without touching the prompt text. the claim is `serve.rs`'s ([`mailbox::claim_ride_along`]): only an entirely held queue rides, so due mail, order and the idle nudge are unchanged.
/// the hook cannot report whether claude used its output (timeout, a sibling hook blocking the prompt, the shim dying): rows stay claimed until the transcript shows a `hook_additional_context` attachment and return to the queue if it never does. a crash in that window leaves them in `consumed/`, as for other ride-along paths.
struct HookRide {
    scope: String,
    session_id: String,
    rows: Vec<mailbox::Message>,
    context: String,
    transcript: PathBuf,
    scanned: u64,
    deadline: Instant,
}

impl PendingRide for HookRide {
    /// whether claude recorded this exact context in the turn, scanning rows since the last look. batches share one attachment and equal-size batches open with the same line, so only the whole context, stored verbatim, tells them apart.
    fn recorded(&mut self) -> bool {
        let Ok(mut file) = std::fs::File::open(&self.transcript) else {
            return false;
        };
        if file.seek(SeekFrom::Start(self.scanned)).is_err() {
            return false;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return false;
        }
        let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return false;
        };
        self.scanned += (end + 1) as u64;
        String::from_utf8_lossy(&bytes[..end]).lines().any(|line| {
            let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else {
                return false;
            };
            let attachment = &row["attachment"];
            attachment["type"] == "hook_additional_context"
                && attachment["hookEvent"] == "UserPromptSubmit"
                && attachment["content"].as_array().is_some_and(|parts| {
                    parts.iter().any(|part| {
                        part.as_str()
                            .is_some_and(|text| text.contains(self.context.as_str()))
                    })
                })
        })
    }

    fn restore(&self) {
        restore_claimed_mail(&self.scope, &self.session_id, &self.rows, "claude");
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }
}

type HookRides = Rides<HookRide>;

/// a subagent or side agent hook is not a turn of the session, and a payload without a transcript could never be confirmed.
fn claim_prompt_mail(
    ctx: &PolicyCtx,
    payload: &ClaudeHookPayload,
    transcript: Option<&(PathBuf, u64)>,
) -> Option<HookRide> {
    if payload.hook_event_name != "UserPromptSubmit" || payload.agent_id.is_some() {
        return None;
    }
    let (transcript, scanned) = transcript?;
    let ClaimedMail { rows, context } = claim_held_mail(&ctx.scope, &ctx.session_id, "claude")?;
    Some(HookRide {
        scope: ctx.scope.clone(),
        session_id: ctx.session_id.clone(),
        context,
        rows,
        transcript: transcript.clone(),
        scanned: *scanned,
        deadline: Instant::now() + RIDE_CONFIRM_WINDOW,
    })
}

/// owns the unix socket the shim posts to, plus the transcript tailer and turn tracker shared with the event worker and poller, so [`HookBridge::cleanup`] can drain and attribute to the last turn.
pub struct HookBridge {
    draft_path: PathBuf,
    socket_path: PathBuf,
    // the same lock `start_with_policy` holds, so cleanup cannot unlink a successor's socket
    lock_path: PathBuf,
    socket_identity: (u64, u64),
    tailer: Arc<Mutex<TranscriptTailer>>,
    turn_state: Arc<Mutex<TurnTracker>>,
    activity_gate: Arc<Mutex<()>>,
    sink: ActivitySink,
    rides: Arc<HookRides>,
    transcript_stop: Arc<AtomicBool>,
    listener_thread: Mutex<Option<thread::JoinHandle<()>>>,
    event_thread: Mutex<Option<thread::JoinHandle<()>>>,
    session_id: String,
}

#[derive(Clone)]
struct PolicyCtx {
    policy: Arc<policy::LivePolicy>,
    session_id: String,
    scope: String,
    cwd: PathBuf,
}

impl HookBridge {
    /// binds the socket and starts the listener. each payload is adjudicated against the policy (the verdict goes back so the shim can deny), then triggers a transcript re-read emitted into `sink`. `session_cwd` is the session's own directory, not the wrapper's `current_dir()`, which sent policy side-effects to the wrong project; the session record cannot be consulted because the transport starts before `create_record`.
    pub fn start(session_id: &str, session_cwd: &Path, sink: ActivitySink) -> Result<Self> {
        let ctx = PolicyCtx {
            policy: Arc::new(policy::LivePolicy::load_for(session_cwd)),
            session_id: session_id.to_string(),
            scope: crate::scope::resolve(session_cwd),
            cwd: session_cwd.to_path_buf(),
        };
        Self::start_with_policy(session_id, sink, ctx)
    }

    fn start_with_policy(session_id: &str, sink: ActivitySink, ctx: PolicyCtx) -> Result<Self> {
        let socket_path = crate::paths::hook_socket_path(session_id)?;
        let lock_path = crate::paths::session_locks_dir()?.join(format!("{session_id}.hk.lock"));
        let _lock = crate::session_id::FileLock::acquire(&lock_path)?;
        match UnixStream::connect(&socket_path) {
            Ok(_) => bail!("claude capture for {session_id} already has a live hook bridge"),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) => {}
            Err(error) => return Err(error).context("check existing claude hook bridge"),
        }
        // a stale socket from a crashed run would block the bind.
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)
            .with_context(|| format!("failed to bind hook socket {}", socket_path.display()))?;
        let metadata = std::fs::metadata(&socket_path)?;
        let socket_identity = (metadata.dev(), metadata.ino());
        let draft_path = crate::paths::streaming_text_path(&ctx.scope, session_id)?;
        let mut display = ClaudeDisplayDraft::new(draft_path.clone());

        let tailer = Arc::new(Mutex::new(TranscriptTailer::new()));
        let turn_state = Arc::new(Mutex::new(TurnTracker::new(session_id)));
        // a transcript row has no native turn id: serialize its capture with hook lifecycle changes so a late row cannot cross a new prompt's turn boundary.
        let activity_gate = Arc::new(Mutex::new(()));

        let transcript_for_polls = Arc::new(Mutex::new(None::<PathBuf>));
        let transcript_stop = Arc::new(AtomicBool::new(false));
        spawn_transcript_activity_poll(
            Arc::clone(&transcript_for_polls),
            Arc::clone(&tailer),
            Arc::clone(&turn_state),
            Arc::clone(&activity_gate),
            sink.clone(),
            session_id.to_string(),
            Arc::clone(&transcript_stop),
        );

        let (hook_tx, hook_rx) = std::sync::mpsc::channel();
        let event_tailer = Arc::clone(&tailer);
        let event_turn_state = Arc::clone(&turn_state);
        let event_activity_gate = Arc::clone(&activity_gate);
        let event_sink = sink.clone();
        let event_transcript_for_polls = Arc::clone(&transcript_for_polls);
        let event_ctx = ctx.clone();
        let event_stop = Arc::clone(&transcript_stop);
        let rides = Arc::new(HookRides::default());
        let event_rides = Arc::clone(&rides);
        let event_thread = thread::spawn(move || {
            loop {
                event_rides.settle(false);
                let item = match hook_rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(item) => item,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        if event_stop.load(Ordering::Acquire) =>
                    {
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                };
                match item {
                    HookQueueItem::Display(batch) => {
                        let turn = event_turn_state
                            .lock()
                            .expect("turn state poisoned")
                            .current();
                        if let Some(turn) = turn {
                            display.update(batch, &turn);
                        }
                    }
                    HookQueueItem::Flush(done) => {
                        let _ = done.send(());
                    }
                    HookQueueItem::Work(work) => {
                        if work.payload.agent_id.is_none()
                            && matches!(
                                work.payload.hook_event_name.as_str(),
                                "UserPromptSubmit" | "Stop" | "StopFailure"
                            )
                        {
                            display.clear();
                        }
                        process_hook_event(
                            *work,
                            &event_tailer,
                            &event_turn_state,
                            &event_activity_gate,
                            &event_sink,
                            &event_ctx,
                            &event_transcript_for_polls,
                        );
                    }
                }
            }
        });

        let listener_hook_tx = hook_tx.clone();
        let listener_stop = Arc::clone(&transcript_stop);
        let listener_rides = Arc::clone(&rides);
        let listener_tailer = Arc::clone(&tailer);
        let listener_turn_state = Arc::clone(&turn_state);
        let listener_activity_gate = Arc::clone(&activity_gate);
        let listener_sink = sink.clone();
        let listener_thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if listener_stop.load(Ordering::Acquire) {
                    break;
                }
                match stream {
                    Ok(stream) => handle_hook_stream(
                        stream,
                        &listener_hook_tx,
                        &ctx,
                        &listener_rides,
                        &listener_tailer,
                        &listener_turn_state,
                        &listener_activity_gate,
                        &listener_sink,
                    ),
                    Err(_) => break,
                }
            }
        });
        drop(hook_tx);

        Ok(HookBridge {
            draft_path,
            socket_path,
            lock_path,
            socket_identity,
            tailer,
            turn_state,
            activity_gate,
            sink,
            rides,
            transcript_stop,
            listener_thread: Mutex::new(Some(listener_thread)),
            event_thread: Mutex::new(Some(event_thread)),
            session_id: session_id.to_string(),
        })
    }

    /// the `Stop` hook subprocess races claude's exit and `tm _session` may reach teardown first: a brief grace and a final re-read of every known path keeps the last assistant message and tool result.
    pub fn cleanup(&self) {
        // stop the transcript poll so no stale rows follow the final events.jsonl entry.
        if self.transcript_stop.swap(true, Ordering::SeqCst) {
            return;
        }
        let owns_socket = self.owns_socket();
        if owns_socket {
            let _ = UnixStream::connect(&self.socket_path);
        }
        if let Some(thread) = self
            .listener_thread
            .lock()
            .expect("hook listener poisoned")
            .take()
            && owns_socket
        {
            let _ = thread.join();
        }
        if let Some(thread) = self
            .event_thread
            .lock()
            .expect("hook event worker poisoned")
            .take()
        {
            let _ = thread.join();
        }
        // let an in-flight Stop-hook subprocess land its payload; this also lets the polling thread finish its iteration.
        thread::sleep(Duration::from_millis(300));
        let paths = {
            let tailer = self.tailer.lock().expect("hook tailer poisoned");
            tailer.known_paths()
        };
        for path in paths {
            drain_hook_transcript(
                &path,
                &self.activity_gate,
                &self.tailer,
                &self.turn_state,
                &self.sink,
                &self.session_id,
            );
        }
        // nothing is left to confirm mail riding the last prompts: keep what claude recorded and requeue the rest.
        self.rides.settle(true);
        if let Ok(_lock) = crate::session_id::FileLock::acquire(&self.lock_path)
            && self.owns_socket()
        {
            let _ = std::fs::remove_file(&self.draft_path);
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }

    fn owns_socket(&self) -> bool {
        std::fs::metadata(&self.socket_path)
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.socket_identity)
    }
}

impl Drop for HookBridge {
    fn drop(&mut self) {
        self.cleanup();
    }
}

enum HookQueueItem {
    Work(Box<HookEventWork>),
    Display(DisplayBatch),
    Flush(std::sync::mpsc::SyncSender<()>),
}

#[derive(Deserialize)]
struct DisplayBatch {
    message_id: String,
    index: usize,
    #[serde(rename = "final")]
    finished: bool,
    delta: String,
}

struct ClaudeDisplayDraft {
    path: PathBuf,
    message_id: Option<String>,
    next_index: usize,
    offset: usize,
}

impl ClaudeDisplayDraft {
    fn new(path: PathBuf) -> Self {
        let _ = std::fs::remove_file(&path);
        Self {
            path,
            message_id: None,
            next_index: 0,
            offset: 0,
        }
    }

    fn update(&mut self, batch: DisplayBatch, turn: &str) {
        if batch.index == 0 && self.message_id.as_ref() != Some(&batch.message_id) {
            self.clear();
            self.message_id = Some(batch.message_id.clone());
        }
        if self.message_id.as_ref() != Some(&batch.message_id) || batch.index < self.next_index {
            return;
        }
        if batch.finished || batch.index != self.next_index {
            self.clear();
            return;
        }
        if !batch.delta.is_empty() {
            if super::streaming_text::append(&self.path, self.offset, &batch.delta, Some(turn))
                .is_err()
            {
                self.clear();
                return;
            }
            self.offset += batch.delta.len();
        }
        self.next_index += 1;
    }

    fn clear(&mut self) {
        if self.message_id.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
        self.offset = 0;
        self.next_index = 0;
    }
}

struct HookEventWork {
    payload: ClaudeHookPayload,
    verdict: Verdict,
    transcript_baseline: Option<(PathBuf, u64)>,
}

/// answer before queuing transcript and activity work: the provider hook is on the tool's critical path and transcript processing can take far longer than the policy decision.
#[allow(clippy::too_many_arguments)]
fn handle_hook_stream(
    mut stream: UnixStream,
    work_tx: &std::sync::mpsc::Sender<HookQueueItem>,
    ctx: &PolicyCtx,
    rides: &HookRides,
    tailer: &Mutex<TranscriptTailer>,
    turn_state: &Mutex<TurnTracker>,
    activity_gate: &Mutex<()>,
    sink: &ActivitySink,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut raw = Vec::new();
    if let Err(error) = stream.read_to_end(&mut raw)
        && !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        )
    {
        return;
    }
    let Some(payload) = ClaudeNativeAdapter::parse_hook(&raw) else {
        return;
    };
    if payload.hook_event_name == "MessageDisplay" {
        if payload.agent_id.is_none()
            && let Ok(batch) = serde_json::from_slice(&raw)
        {
            let _ = work_tx.send(HookQueueItem::Display(batch));
        }
        return;
    }

    // capture the resume boundary before allowing the tool to run and apply it in the ordered event worker, avoiding the shared tailer lock while a poll reads.
    let transcript_baseline = payload.transcript_path.as_deref().map(|path| {
        let path = PathBuf::from(path);
        let offset = std::fs::metadata(&path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        (path, offset)
    });

    // flush prior hook work and drain the transcript before evaluating Stop, so a wrap-up usage-limit row wedges the session before `untyped_turn_end` decides whether to block.
    if payload.hook_event_name == "Stop" && !payload.stop_hook_active {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if work_tx.send(HookQueueItem::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
        if let Some(transcript_path) = payload.transcript_path.as_deref() {
            drain_hook_transcript(
                Path::new(transcript_path),
                activity_gate,
                tailer,
                turn_state,
                sink,
                &ctx.session_id,
            );
        }
    }

    let verdict = evaluate_payload(ctx, &payload);
    let ride = claim_prompt_mail(ctx, &payload, transcript_baseline.as_ref());
    let mut response = verdict_reply(&verdict);
    response["context"] = ride.as_ref().map(|ride| ride.context.as_str()).into();
    // pending before the answer leaves, so a settle racing the reply still restores it; an unanswered ride is never recorded and restores at its deadline.
    if let Some(ride) = ride {
        rides.add(ride);
    }
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = writeln!(stream, "{response}").and_then(|()| stream.flush());

    let _ = work_tx.send(HookQueueItem::Work(Box::new(HookEventWork {
        payload,
        verdict,
        transcript_baseline,
    })));
}

/// the baseline offset was sampled before the verdict, so appends from the newly allowed tool stay visible.
fn process_hook_event(
    work: HookEventWork,
    tailer: &Mutex<TranscriptTailer>,
    turn_state: &Mutex<TurnTracker>,
    activity_gate: &Mutex<()>,
    sink: &ActivitySink,
    ctx: &PolicyCtx,
    transcript_for_polls: &Mutex<Option<PathBuf>>,
) {
    let HookEventWork {
        payload,
        verdict,
        transcript_baseline,
    } = work;
    if let Some((path, offset)) = transcript_baseline {
        tailer
            .lock()
            .expect("hook tailer poisoned")
            .prime_to_offset(&path, offset);
    }

    perform_side_effects(ctx, &payload, &verdict);
    if let Some(transcript_path) = payload.transcript_path.as_deref() {
        let _ = crate::artifacts::register_provider_raw_file(
            &ctx.session_id,
            "claude",
            Path::new(transcript_path),
        );
    }
    process_hook_payload_with_gate(
        &payload,
        tailer,
        turn_state,
        activity_gate,
        sink,
        &ctx.session_id,
        verdict
            .is_block()
            .then(|| verdict.reason.clone().unwrap_or_default()),
    );

    note_permission_mode(&payload, tailer, &ctx.session_id);

    // `process_hook_payload_with_gate` primes the shared tailer before exposing a resumed transcript to either poller, so a resumed conversation is not replayed as new activity.
    if let Some(transcript_path) = payload.transcript_path.as_deref() {
        let mut guard = transcript_for_polls
            .lock()
            .expect("transcript for polls poisoned");
        if guard.is_none() {
            *guard = Some(PathBuf::from(transcript_path));
        }
    }
}

/// an approved plan or a key pressed in the terminal moves the mode without asking us, and the record is what the app shows and a resume uses.
fn note_permission_mode(
    payload: &ClaudeHookPayload,
    tailer: &Mutex<TranscriptTailer>,
    session_id: &str,
) {
    let Some(mode) = payload
        .permission_mode
        .as_deref()
        .filter(|_| payload.agent_id.is_none())
        .and_then(crate::codex_modal::claude_mode_from_hook)
    else {
        return;
    };
    let previous = tailer
        .lock()
        .expect("hook tailer poisoned")
        .permission_mode
        .replace(mode);
    if previous.is_none_or(|previous| previous == mode) {
        return;
    }
    if let Err(error) = crate::session::mutate_record(session_id, |record| {
        record.runner_options.insert(
            "approval".to_string(),
            crate::config_engine::OptionValue::String(mode.to_string()),
        );
    }) {
        tracing::warn!("record Claude's permission mode: {error:#}");
    }
}

/// claude can append its final assistant row after `Stop`; without this poll it stays invisible until another prompt triggers a hook read.
fn spawn_transcript_activity_poll(
    transcript_path_arc: Arc<Mutex<Option<PathBuf>>>,
    tailer: Arc<Mutex<TranscriptTailer>>,
    turn_state: Arc<Mutex<TurnTracker>>,
    activity_gate: Arc<Mutex<()>>,
    sink: ActivitySink,
    session_id: String,
    stop: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let transcript_path = transcript_path_arc
                .lock()
                .expect("transcript path for activity capture poisoned")
                .clone();
            if let Some(transcript_path) = transcript_path {
                drain_hook_transcript(
                    &transcript_path,
                    &activity_gate,
                    &tailer,
                    &turn_state,
                    &sink,
                    &session_id,
                );
            }
            thread::sleep(TRANSCRIPT_POLL_INTERVAL);
        }
    });
}

/// hook handlers and the poll serialize here, so each row is visible once and the previous turn is kept for a late final assistant message.
fn drain_hook_transcript(
    transcript_path: &Path,
    activity_gate: &Mutex<()>,
    tailer: &Mutex<TranscriptTailer>,
    turn_state: &Mutex<TurnTracker>,
    sink: &ActivitySink,
    session_id: &str,
) {
    let _activity_gate = activity_gate.lock().expect("activity gate poisoned");
    drain_hook_transcript_locked(transcript_path, tailer, turn_state, sink, session_id);
}

fn drain_hook_transcript_locked(
    transcript_path: &Path,
    tailer: &Mutex<TranscriptTailer>,
    turn_state: &Mutex<TurnTracker>,
    sink: &ActivitySink,
    session_id: &str,
) {
    let mut tailer = tailer.lock().expect("hook tailer poisoned");
    tailer.prime_to_end(transcript_path);
    let rows = tailer.new_rows(transcript_path);
    if rows.is_empty() {
        return;
    }
    let activities = ClaudeNativeAdapter::decode_transcript_rows(rows.iter().map(String::as_str));
    // an unmatched prompt read between turns can precede its submit hook; compaction continuations have no submit hook and stay with the last turn.
    let (turn, prompt_turn) = {
        let state = turn_state.lock().expect("turn state poisoned");
        (
            state.current_or_last(),
            state.current().unwrap_or_else(|| state.next_turn_id()),
        )
    };
    for activity in activities {
        let turn = match &activity {
            Activity::UserMessage { text, .. }
                if !crate::title::is_compaction_or_continuation(text) =>
            {
                if !tailer.first_prompt_observation(transcript_path, text, false) {
                    continue;
                }
                Some(prompt_turn.as_str())
            }
            _ => turn.as_deref(),
        };
        if let (Activity::AssistantMessage { text, .. }, Some(turn_id)) = (&activity, turn) {
            let matches_stop = tailer
                .stop_assistant
                .as_ref()
                .is_some_and(|(id, stop_text)| id == turn_id && stop_text.trim() == text.trim());
            if matches_stop {
                tailer.stop_assistant = None;
                continue;
            }
            tailer.last_assistant = Some((turn_id.to_string(), text.clone()));
        }
        emit_activities(sink, vec![activity], "claude_transcript", turn, session_id);
    }
    // no hook fires for an interrupt. one read after the next prompt opened belongs to the turn before it.
    let interrupted = rows
        .iter()
        .filter_map(|row| interrupted_at_ms(row))
        .any(|at| at > tailer.prompt_at_ms);
    if interrupted && let Some(turn_id) = turn_state.lock().expect("turn state poisoned").close() {
        sink.emit_turn_end(&turn_id, TurnStatus::Interrupted, "claude_transcript");
    }
}

fn interrupted_at_ms(row: &str) -> Option<u64> {
    const NOTICE: &str = "[Request interrupted by user";
    if !row.contains(NOTICE) {
        return None;
    }
    let row: serde_json::Value = serde_json::from_str(row).ok()?;
    let own = row["type"] == "user" && row["isSidechain"] != true && row["agentId"].is_null();
    let text = row
        .pointer("/message/content/0/text")
        .or_else(|| row.pointer("/message/content"))?
        .as_str()?;
    (own && text.starts_with(NOTICE))
        .then(|| crate::timeutil::parse_rfc3339_ms(row["timestamp"].as_str()?))?
}

fn emit_activities(
    sink: &ActivitySink,
    activities: Vec<Activity>,
    source: &str,
    turn: Option<&str>,
    session_id: &str,
) {
    for activity in activities {
        if let Activity::AccountQuotaRefusal { message } = &activity {
            record_quota_refusal_for_session(session_id, message);
        }
        sink.emit_with(activity, source, Confidence::Exact, turn);
    }
}

/// best effort: routing losing one hint is cheaper than a transcript row failing to record.
fn record_quota_refusal_for_session(session_id: &str, message: &str) {
    let Ok(record) = crate::session::load_record(session_id) else {
        return;
    };
    let Some(account) = record.launch_account.as_ref() else {
        return;
    };
    if let Err(error) = crate::accounts::record_quota_refusal(account, message, true, None) {
        crate::vnote!("[team-machine] {session_id}: could not record quota refusal: {error:#}");
    }
}

fn policy_verdict(
    policy: &policy::Policy,
    session_id: &str,
    payload: &ClaudeHookPayload,
    cwd: &Path,
) -> Verdict {
    policy::evaluate_hook_with_caller(
        policy,
        &payload.hook_event_name,
        payload.tool_name.as_deref(),
        &policy::command_haystack(payload.tool_input.as_ref()),
        cwd,
        Some(policy::PrivilegeCaller::from_session(session_id)),
    )
}

/// the bridge's answer to the shim; `build` lets a newer shim see that it outlived this process.
fn verdict_reply(verdict: &Verdict) -> serde_json::Value {
    serde_json::json!({
        "decision": if verdict.is_block() { "block" } else { "allow" },
        "reason": verdict.reason,
        "build": crate::build_info::current().git_sha,
    })
}

fn evaluate_payload(ctx: &PolicyCtx, payload: &ClaudeHookPayload) -> Verdict {
    // a continued stop may fire again: never turn a policy block into a loop.
    if payload.hook_event_name == "Stop" && payload.stop_hook_active {
        return Verdict::allow();
    }
    let cwd = payload.cwd.as_deref().map(Path::new).unwrap_or(&ctx.cwd);
    let verdict = policy_verdict(&ctx.policy.current(cwd), &ctx.session_id, payload, cwd);
    if payload.hook_event_name == "Stop" && !verdict.is_block() && untyped_turn_end(&ctx.session_id)
    {
        return Verdict {
            action: Action::Block,
            reason: Some(UNTYPED_TURN_END.to_string()),
            message_to: None,
        };
    }
    verdict
}

/// the stop continuation for a turn ending in none of the contract's states. it names the legal endings and never the offered action, so it grants nothing: approval stays with `tm share --question` and the pre-tool guards.
const UNTYPED_TURN_END: &str = "Your turn is ending without finishing, waiting or asking, and nobody is attached to this session. Approved lane work continues now: do the next step yourself instead of offering it. A decision only the human can make (stable release, force-push to a protected branch, credentials, money, a shared mainline, a product choice) goes through `tm share --question`. A real wait is one `tm wait`. Finished work ends with `tm finish`.";

/// true when a detached, unwatched session ends its turn in none of the contract's typed states (finished, open wait, pending question, provider wedge, agent session). a person attached, typing or messaging within the conversation window may be owed a plain answer, so those stops stand, as does anything unreadable.
fn untyped_turn_end(session_id: &str) -> bool {
    let Ok(record) = crate::session::load_record(session_id) else {
        return false;
    };
    if !record.headless
        || matches!(record.state, crate::state::State::Exited)
        || record.finished_at_ms.is_some()
        || record.awaiting_answer
        || record.pending_question.is_some()
        || record.provider_limit_wedge.is_some()
    {
        return false;
    }
    if record.agent.is_some() {
        return false;
    }
    let now = crate::session::now_ms();
    if crate::commands::wait::has_open_wait(&record.id, now) {
        return false;
    }
    if record.socket_path.exists() {
        match crate::control::probe_presence(&record.socket_path) {
            Ok(presence) if presence.attached_clients == 0 && !presence.unsubmitted_input => {}
            _ => return false,
        }
    }
    let since = now.saturating_sub(crate::events::HUMAN_CONVERSATION_MS);
    matches!(
        crate::events::human_send_since(&record.events_path, since),
        Ok(None)
    )
}

/// non-block verdict effects: `message` delivers mailbox mail to the rule's target (agent id or session reference); `interrupt` injects the harness interrupt key. `block` is enforced by the shim; `warn`/`log`/`allow` are observation-only here.
fn perform_side_effects(ctx: &PolicyCtx, payload: &ClaudeHookPayload, verdict: &Verdict) {
    match verdict.action {
        Action::Message => {
            if let Some(target) = verdict.message_to.as_deref() {
                let body = verdict
                    .reason
                    .clone()
                    .unwrap_or_else(|| format!("policy trigger on {}", payload.hook_event_name));
                deliver_to_target(&ctx.scope, &ctx.session_id, target, &body);
            } else {
                tracing::warn!("policy: message action with no `to` target — skipped");
            }
        }
        Action::Interrupt => {
            let target = crate::commands::control_verbs::Target::Session(ctx.session_id.clone());
            if let Err(e) = crate::commands::control_verbs::interrupt(&target) {
                tracing::warn!("policy: interrupt side-effect failed: {e:#}");
            }
        }
        Action::Warn | Action::Log | Action::Block | Action::Allow => {}
    }
}

/// a configured agent id selects its newest live session in the scope; any other value is a literal session id.
fn deliver_to_target(scope: &str, from: &str, target: &str, body: &str) {
    let recipient = crate::session::list_records(crate::session::ScopeFilter {
        scope: Some(scope),
        all_scopes: false,
        include_exited: false,
    })
    .unwrap_or_default()
    .into_iter()
    .filter(crate::session::is_record_live)
    .filter(|record| {
        record.agent.as_deref().is_some_and(|agent| {
            agent == target
                || agent
                    .split_once(':')
                    .is_some_and(|(_, name)| name == target)
        })
    })
    .max_by_key(|record| record.last_state_change_ms)
    .map(|record| record.id)
    .unwrap_or_else(|| target.to_string());
    if recipient != from
        && let Err(error) = crate::mailbox::deliver(scope, from, &recipient, body, None, None)
    {
        tracing::warn!("policy: message delivery to {recipient} failed: {error:#}");
    }
}

/// drives turn-lifecycle transitions and emits activity from one parsed payload, split from [`handle_hook_stream`] so tests need no unix socket.
/// `UserPromptSubmit` opens a fresh turn (closing any previous) and emits `TurnStart` before the payload's activity. transcript activity carries `source="claude_transcript"`, hook activity `source="claude_hook"`, both with the current `turn_id`. `Stop` closes the turn after its own activity.
#[cfg(test)]
fn process_hook_payload(
    payload: &ClaudeHookPayload,
    tailer: &Mutex<TranscriptTailer>,
    turn_state: &Mutex<TurnTracker>,
    sink: &ActivitySink,
    session_id: &str,
) {
    // unit callers are single-threaded; the bridge supplies one shared gate so its poller cannot observe a half-applied lifecycle transition.
    let activity_gate = Mutex::new(());
    process_hook_payload_with_gate(
        payload,
        tailer,
        turn_state,
        &activity_gate,
        sink,
        session_id,
        None,
    );
}

fn process_hook_payload_with_gate(
    payload: &ClaudeHookPayload,
    tailer: &Mutex<TranscriptTailer>,
    turn_state: &Mutex<TurnTracker>,
    activity_gate: &Mutex<()>,
    sink: &ActivitySink,
    session_id: &str,
    refusal: Option<String>,
) {
    let _activity_gate = activity_gate.lock().expect("activity gate poisoned");

    // a final assistant row may land after Stop and wait in the transcript until the next UserPromptSubmit: drain it against the closed turn before opening the new one. the first prompt has no prior turn, so its transcript copy dedups normally.
    let drain_closed_turn_before_prompt =
        payload.hook_event_name == "UserPromptSubmit" && payload.transcript_path.is_some() && {
            let state = turn_state.lock().expect("turn state poisoned");
            state.current().is_none() && state.current_or_last().is_some()
        };
    if drain_closed_turn_before_prompt
        && let Some(transcript_path) = payload.transcript_path.as_deref()
    {
        drain_hook_transcript_locked(
            Path::new(transcript_path),
            tailer,
            turn_state,
            sink,
            session_id,
        );
    }

    if payload.hook_event_name == "UserPromptSubmit" {
        let (new_turn_id, previous) = {
            let mut state = turn_state.lock().expect("turn state poisoned");
            state.open(None)
        };
        tailer.lock().expect("hook tailer poisoned").prompt_at_ms = crate::session::now_ms();
        if let Some(prev) = previous {
            sink.emit_turn_end(&prev, TurnStatus::Unknown, "claude_hook");
        }
        sink.emit_turn_start(&new_turn_id, None, TurnTrigger::UserPrompt, "claude_hook");
        if let Some(prompt) = payload
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            && payload.transcript_path.as_deref().is_none_or(|path| {
                tailer
                    .lock()
                    .expect("hook tailer poisoned")
                    .first_prompt_observation(Path::new(path), prompt, true)
            })
        {
            sink.emit_with(
                Activity::UserMessage {
                    text: prompt.to_string(),
                    session_id: payload.session_id.clone(),
                    message_id: None,
                },
                "claude_hook",
                Confidence::Exact,
                Some(&new_turn_id),
            );
        }
    }

    // a prompt sent while claude writes its final reply fires UserPromptSubmit at once, the
    // finishing run's Stop then closes that turn, and claude runs the prompt with no further
    // hook: a main-agent tool call with no open turn is that queued prompt's run.
    if payload.hook_event_name == "PreToolUse" && payload.agent_id.is_none() {
        let reopened = {
            let mut state = turn_state.lock().expect("turn state poisoned");
            (state.current().is_none() && state.current_or_last().is_some())
                .then(|| state.open(None).0)
        };
        if let Some(turn_id) = reopened {
            sink.emit_turn_start(&turn_id, None, TurnTrigger::UserPrompt, "claude_hook");
        }
    }

    let mut hook_activities = Vec::new();

    if ClaudeNativeAdapter::hook_triggers_reread(&payload.hook_event_name)
        && let Some(transcript_path) = payload.transcript_path.as_deref()
    {
        drain_hook_transcript_locked(
            Path::new(transcript_path),
            tailer,
            turn_state,
            sink,
            session_id,
        );
    }
    hook_activities.extend(ClaudeNativeAdapter::decode_hook_activity(payload));
    match payload.hook_event_name.as_str() {
        "PermissionRequest" => sink.expect_permission(
            !payload
                .tool_name
                .as_deref()
                .is_some_and(super::is_question_tool),
        ),
        "PreToolUse" | "Notification" => {}
        // a helper's hook can land before the main agent's prompt is read, and must not hide it.
        _ if payload.agent_id.is_some() => {}
        _ => sink.expect_permission(false),
    }
    let launched = payload.tool_response.as_ref().filter(|response| {
        payload.agent_id.is_none()
            && payload.tool_name.as_deref() == Some(super::helpers::TOOL)
            && response["status"] == "async_launched"
    });
    if payload.agent_id.is_some() {
        // a helper's calls are its own; what it changed is still this session's work.
        hook_activities.retain(|activity| matches!(activity, Activity::FileChange { .. }));
        if payload.hook_event_name == "SubagentStop" {
            sink.helper_finished(
                payload.agent_id.as_deref().unwrap_or_default(),
                false,
                payload.last_assistant_message.as_deref(),
            );
        }
    } else if let Some(launched) = launched {
        // the call returned but its helper runs on, so the call stays open until `SubagentStop`.
        for activity in hook_activities.drain(..) {
            if let Activity::ToolCall {
                call_id: Some(call_id),
                args_preview,
                ..
            } = activity
            {
                sink.helper_launched(
                    launched["agentId"].as_str().unwrap_or_default(),
                    &call_id,
                    &args_preview,
                    "claude_hook",
                    turn_state
                        .lock()
                        .expect("turn state poisoned")
                        .current_or_last()
                        .as_deref(),
                );
            }
        }
    } else if let Some((call_id, text)) = ClaudeNativeAdapter::hook_output(payload) {
        sink.tool_output(call_id, &text, false);
    }
    // claude fires no PostToolUse for a call our policy denied, so the refused call ends at its open edge or later idle nudges read the session as busy.
    if payload.hook_event_name == "PreToolUse"
        && let Some(reason) = refusal.as_deref()
    {
        for activity in &mut hook_activities {
            if let Activity::ToolCall { status, result, .. } = activity {
                *status = ToolStatus::Done;
                *result = Some(ToolResult::Error {
                    exit_code: None,
                    message: Some(reason.to_string()).filter(|reason| !reason.is_empty()),
                });
            }
        }
    }

    let current_turn = {
        let state = turn_state.lock().expect("turn state poisoned");
        state.current()
    };
    let turn_ref = current_turn.as_deref();
    for activity in hook_activities {
        sink.emit_with(activity, "claude_hook", Confidence::Exact, turn_ref);
    }

    // a blocked Stop makes claude continue the same turn with no new UserPromptSubmit: the continued Stop closes it, or a working session reads idle.
    if payload.hook_event_name == "Stop" && refusal.is_none() {
        let closed = {
            let mut state = turn_state.lock().expect("turn state poisoned");
            state.close()
        };
        if let Some(turn_id) = closed {
            if let Some(text) = payload
                .last_assistant_message
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let mut tailer = tailer.lock().expect("hook tailer poisoned");
                let already_captured = tailer
                    .last_assistant
                    .as_ref()
                    .is_some_and(|(id, seen)| id == &turn_id && seen.trim() == text.trim());
                if !already_captured {
                    tailer.stop_assistant = Some((turn_id.clone(), text.to_string()));
                    sink.emit_with(
                        Activity::AssistantMessage {
                            text: text.to_string(),
                            model: None,
                            effort: None,
                        },
                        "claude_hook",
                        Confidence::Exact,
                        Some(&turn_id),
                    );
                }
            }
            sink.emit_turn_end(&turn_id, TurnStatus::Completed, "claude_hook");
        }
    }
    // an API error ends the turn without `Stop`; left open it kept the idle nudge away.
    if payload.hook_event_name == "StopFailure" {
        let closed = {
            let mut state = turn_state.lock().expect("turn state poisoned");
            state.close()
        };
        if let Some(turn_id) = closed {
            let error = [payload.error.as_ref(), payload.error_details.as_ref()]
                .into_iter()
                .flatten()
                .map(|value| {
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_string)
                })
                .collect::<Vec<_>>()
                .join(": ");
            sink.emit_turn_failed(&turn_id, &error, "claude_hook");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_bridge_keeps_the_hook_and_transcript_in_one_session() {
        {
            use crate::events::{Event, EventLog};
            use serde_json::json;

            let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
            let events = dir.path().join("events.jsonl");
            let sink = ActivitySink::new(EventLog::create(events.clone()).unwrap());
            let id = "display-test";
            let bridge = HookBridge::start(id, dir.path(), sink).unwrap();
            let post = |payload: serde_json::Value| {
                let mut socket = UnixStream::connect(&bridge.socket_path).unwrap();
                serde_json::to_writer(&mut socket, &payload).unwrap();
                socket.shutdown(Shutdown::Write).unwrap();
                socket.read_to_end(&mut Vec::new()).unwrap();
            };
            post(json!({"hook_event_name":"UserPromptSubmit","prompt":"write two lines"}));
            let send = |index, delta, finished| {
                post(json!({
                    "hook_event_name":"MessageDisplay", "message_id":"msg", "index":index, "delta":delta, "final":finished
                }))
            };
            let mut reader = super::super::streaming_text::DraftTail::default();
            let mut expect_text = |text| {
                assert!(wait_until(|| {
                    reader.read(&bridge.draft_path).unwrap();
                    reader.current().is_some_and(|draft| draft.text == text)
                }));
                reader.current().unwrap().turn_id.clone().unwrap()
            };

            send(0, "Première ligne.\n", false);
            let turn = expect_text("Première ligne.\n");
            send(0, "Première ligne.\n", false);
            send(1, "Deuxième.\n", false);
            let complete = "Première ligne.\nDeuxième.\n";
            assert_eq!(expect_text(complete), turn);
            send(2, "", true);
            post(
                json!({"hook_event_name":"Stop","stop_hook_active":true,"last_assistant_message":complete}),
            );
            bridge.cleanup();
            assert!(!bridge.draft_path.exists());
            let messages = crate::events::read_all(&events)
                .unwrap()
                .into_iter()
                .filter_map(|event| match event {
                    Event::Activity {
                        activity: Activity::AssistantMessage { text, .. },
                        turn_id,
                        ..
                    } => Some((text, turn_id)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(messages, [(complete.into(), Some(turn))]);
        }

        {
            let exe = Path::new("/usr/local/bin/tm");
            let v = build_hook_settings(exe, "ab-test-1", Some(Path::new("/h/remote shell.ts")));
            let hooks = v.get("hooks").and_then(|h| h.as_object()).expect("hooks");
            for event in HOOK_EVENTS {
                assert!(hooks.contains_key(*event), "missing {event}");
            }
            assert_eq!(v.as_object().unwrap().len(), 1);
            let cmd = hooks["PreToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert!(cmd.contains("_harness-hook ab-test-1"), "cmd: {cmd}");
            assert_eq!(hooks["PreToolUse"][1]["matcher"], "Bash|Monitor");
            assert_eq!(
                hooks["PreToolUse"][1]["hooks"][0]["command"],
                "'/h/remote shell.ts' hook"
            );
            assert_eq!(hooks["PostToolUse"].as_array().unwrap().len(), 1);
        }
    }

    fn wait_until(mut ready: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if ready() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// a `PreToolUse` for `git reset` posted to the bridge comes back `block`, a safe command `allow`: exercises the real shim wire contract (write payload, half-close, read the verdict line).
    #[test]
    fn claude_bridge_enforces_policy_and_poll_guard() {
        use crate::events::EventLog;

        let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
        let repo = dir.path().join("repo");
        let rules = repo.join(".team-machine/rules");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::copy(
            crate::scripts::defaults_dir()
                .unwrap()
                .join("rules/tool-call.ts"),
            rules.join("tool-call.ts"),
        )
        .unwrap();

        let events_path = dir.path().join("e.events.jsonl");
        let log = EventLog::create(events_path).unwrap();
        let sink = ActivitySink::new(log);

        let id = format!("ab-policy-test-{}", std::process::id());
        let bridge = HookBridge::start(&id, dir.path(), sink).expect("bridge starts");

        let ask = |command: &str| -> String {
            let payload = serde_json::json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "cwd": repo,
                "tool_input": { "command": command },
            });
            let socket = crate::paths::hook_socket_path(&id).unwrap();
            let mut stream = UnixStream::connect(&socket).expect("connect hook socket");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
                .unwrap();
            stream.write_all(b"\n").unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let v: serde_json::Value = serde_json::from_str(line.trim()).expect("verdict json");
            v.get("decision")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .to_string()
        };

        assert_eq!(ask("git reset --hard HEAD~1"), "block");
        assert_eq!(ask("rm -rf /"), "block");
        assert_eq!(ask("sudo rm -rf build"), "block");
        assert_eq!(ask("rm -rf build"), "allow");
        assert_eq!(ask("git status"), "allow");
        assert_eq!(
            ask("tm run --wait --machine linux-builder-2 --wait-timeout 5m -- make engine"),
            "block"
        );
        assert_eq!(
            ask(
                "tm wait --exec 'tm run --wait --machine linux-builder-2 --wait-timeout 5m -- make engine' --timeout 6m"
            ),
            "allow"
        );
        for (command, expected) in [
            ("true; tm wait --exec 'x' --timeout 3m", "allow"),
            (
                "cd /repo && tm wait --board t --digest 20m --timeout 90m",
                "allow",
            ),
            (
                "x >/dev/null 2>&1; tm wait --exec 'x' --timeout 90m",
                "allow",
            ),
            ("tm wait --exec 'x' 2>&1 --timeout 90m", "allow"),
            (
                "tm run --wait --machine linux-builder-2 -- cargo build",
                "block",
            ),
            ("runner --timeout=120s", "block"),
            (
                "tm wait --exec 'true' --timeout 13m; runner --timeout=120s",
                "block",
            ),
        ] {
            assert_eq!(ask(command), expected, "{command}");
        }

        bridge.cleanup();
    }

    #[test]
    fn claude_delivery_and_recovery_preserve_pending_turns() {
        // held mail rides a submitted prompt as `UserPromptSubmit` context and is kept only once claude's transcript records it; otherwise (hook timeout, sibling hook blocking the prompt) it returns to the queue. due mail, a subagent's hook and a payload without a transcript leave the queue alone.
        {
            use crate::events::EventLog;

            let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
            let sink =
                ActivitySink::new(EventLog::create(dir.path().join("e.events.jsonl")).unwrap());
            let id = format!("ab-ride-test-{}", std::process::id());
            let ctx = PolicyCtx {
                policy: Arc::new(policy::LivePolicy::fixed(policy::Policy::empty())),
                session_id: id.clone(),
                scope: "test-scope".to_string(),
                cwd: dir.path().to_path_buf(),
            };
            let bridge = HookBridge::start_with_policy(&id, sink, ctx).expect("bridge starts");
            let transcript = dir.path().join("claude.jsonl");
            std::fs::write(&transcript, "{\"type\":\"user\"}\n").unwrap();

            let prompt = |extra: serde_json::Value| -> Option<String> {
                let mut payload = serde_json::json!({
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "typed by a person",
                    "transcript_path": transcript,
                });
                payload
                    .as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                let socket = crate::paths::hook_socket_path(&id).unwrap();
                let mut stream = UnixStream::connect(&socket).expect("connect hook socket");
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(payload.to_string().as_bytes()).unwrap();
                stream.write_all(b"\n").unwrap();
                stream.shutdown(Shutdown::Write).unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let verdict: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                assert_eq!(
                    verdict["decision"], "allow",
                    "mail never changes the verdict"
                );
                verdict["context"].as_str().map(str::to_string)
            };
            let unread = || mailbox::read_unread("test-scope", &id).unwrap().len();
            let hold = |body: &str, deliver_after: Option<u64>| {
                mailbox::deliver("test-scope", "ab-from", &id, body, None, deliver_after).unwrap();
            };
            let record = |context: &str| {
                let row = serde_json::json!({
                    "type": "attachment",
                    "attachment": {
                        "type": "hook_additional_context",
                        "content": [context],
                        "hookName": "UserPromptSubmit",
                        "hookEvent": "UserPromptSubmit",
                    },
                });
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&transcript)
                    .unwrap();
                writeln!(file, "{row}").unwrap();
            };

            hold("DUE-ROW", None);
            hold("HELD-ROW", Some(mailbox::NEXT_WAKE));
            assert_eq!(prompt(serde_json::json!({})), None);
            assert_eq!(unread(), 2);
            let seqs: Vec<u64> = mailbox::read_unread("test-scope", &id)
                .unwrap()
                .iter()
                .map(|message| message.seq)
                .collect();
            mailbox::consume_seqs("test-scope", &id, &seqs).unwrap();
            hold("NOTICE-ONE", Some(mailbox::NEXT_WAKE));
            assert_eq!(prompt(serde_json::json!({ "agent_id": "sub" })), None);
            assert_eq!(prompt(serde_json::json!({ "transcript_path": null })), None);
            assert_eq!(unread(), 1);

            let context = prompt(serde_json::json!({})).expect("held mail rides the prompt");
            assert!(context.contains("NOTICE-ONE"), "{context}");
            assert_eq!(unread(), 0, "a claimed row cannot ride a second prompt");
            assert_eq!(prompt(serde_json::json!({})), None);
            record(&context);
            bridge.rides.settle(true);
            assert_eq!(unread(), 0, "recorded mail is delivered");

            hold("NOTICE-TWO", Some(mailbox::NEXT_WAKE));
            let lost = prompt(serde_json::json!({})).expect("held mail rides the prompt");
            assert_eq!(unread(), 0);
            bridge.rides.settle(true);
            assert_eq!(unread(), 1, "unrecorded mail is queued again");
            let again = prompt(serde_json::json!({})).expect("restored mail rides the next prompt");
            assert!(again.contains("NOTICE-TWO") && lost.contains("NOTICE-TWO"));

            bridge.cleanup();
            assert_eq!(
                unread(),
                1,
                "closing the bridge returns what claude did not record"
            );
        }
    }

    #[test]
    fn pretool_hook_verdict_does_not_wait_for_transcript_processing() {
        use crate::events::{Event, EventLog};

        let (_env, dir) = crate::test_env::EnvGuard::temp_state_home();
        let id = format!("ab-hook-contention-{}", std::process::id());
        let (record, _session_guard) = crate::session::create_record_full(
            id,
            std::process::id(),
            &["claude".into()],
            dir.path().to_path_buf(),
            "hook-contention".into(),
            crate::harness::Harness::Claude,
            crate::session::SessionKind::Worker,
            crate::session::SessionBinding {
                permissions: Some("global:worker".into()),
                ..Default::default()
            },
            Some("ab-hook-parent".into()),
        )
        .unwrap();
        let events_path = record.events_path.clone();
        let sink = ActivitySink::new(EventLog::create(events_path.clone()).unwrap());
        let ctx = PolicyCtx {
            policy: Arc::new(policy::LivePolicy::fixed(
                crate::test_policy::recommended_guardrails(),
            )),
            session_id: record.id.clone(),
            scope: record.scope.clone(),
            cwd: PathBuf::from(&record.cwd),
        };
        let bridge = HookBridge::start_with_policy(&record.id, sink, ctx).unwrap();
        crate::session::detach_parent(&record.id).unwrap();
        assert_eq!(
            crate::session::load_record(&record.id).unwrap().parent_id,
            None
        );
        let transcript = dir.path().join("contention.jsonl");
        std::fs::write(
            &transcript,
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"prior resume context\"}]}}\n",
        )
        .unwrap();
        let append_transcript = |text: &str| {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .unwrap();
            writeln!(
                file,
                "{}",
                serde_json::json!({
                    "type": "assistant",
                    "message": {
                        "stop_reason": "end_turn",
                        "content": [{"type": "text", "text": text}],
                    },
                })
            )
            .unwrap();
        };
        let tailer_guard = bridge.tailer.lock().unwrap();
        let invoke = |event: &str, path: &Path| {
            let mut stream = UnixStream::connect(&bridge.socket_path).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let payload = serde_json::json!({
                "hook_event_name": event,
                "transcript_path": transcript,
                "tool_name": "Read",
                "tool_input": {"file_path": path},
                "cwd": record.cwd,
            });
            stream
                .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
                .unwrap();
            stream.write_all(b"\n").unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let verdict: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            verdict["decision"].as_str().unwrap().to_string()
        };

        for (name, contents, transcript_text) in [
            (
                "first.txt",
                "first read returned",
                "first native transcript result",
            ),
            (
                "second.txt",
                "second read returned",
                "second native transcript result",
            ),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, contents).unwrap();
            assert_eq!(invoke("PreToolUse", &path), "allow");
            assert_eq!(std::fs::read(&path).unwrap(), contents.as_bytes());
            append_transcript(transcript_text);
            assert_eq!(invoke("PostToolUse", &path), "allow");
        }
        drop(tailer_guard);
        bridge.cleanup();

        let events = crate::events::read_all(&events_path).unwrap();
        let completed_reads = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    Event::Activity {
                        source,
                        activity: Activity::ToolCall {
                            tool,
                            status: ToolStatus::Done,
                            result: Some(crate::activity::ToolResult::Ok { .. }),
                            ..
                        },
                        ..
                    } if source == "claude_hook" && tool == "Read"
                )
            })
            .count();
        assert_eq!(completed_reads, 2, "both hook results must be recorded");
        let assistant_texts = events
            .iter()
            .filter_map(|event| match event {
                Event::Activity {
                    source,
                    activity: Activity::AssistantMessage { text, .. },
                    ..
                } if source == "claude_transcript" => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(!assistant_texts.contains(&"prior resume context"));
        assert!(assistant_texts.contains(&"first native transcript result"));
        assert!(assistant_texts.contains(&"second native transcript result"));
    }

    #[test]
    fn old_bridge_cleanup_preserves_a_successor_socket() {
        let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
        let sink = ActivitySink::new(
            crate::events::EventLog::create(dir.path().join("events.jsonl")).unwrap(),
        );
        let bridge = HookBridge::start("coordinator", dir.path(), sink).unwrap();
        std::fs::remove_file(&bridge.socket_path).unwrap();
        let successor = UnixListener::bind(&bridge.socket_path).unwrap();
        bridge.cleanup();
        let client =
            UnixStream::connect(&bridge.socket_path).expect("successor survives old cleanup");
        let _accepted = successor.accept().unwrap();
        drop(client);
    }

    #[test]
    fn prompt_queued_behind_a_finishing_run_keeps_an_open_turn() {
        use crate::events::{Event, EventLog, read_all};

        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_env::EnvGuard::new();
        env.set_var("TM_HOME", dir.path());
        let events_path = dir.path().join("queued.events.jsonl");
        let sink = ActivitySink::new(EventLog::create(events_path.clone()).unwrap());
        let tailer = Mutex::new(TranscriptTailer::new());
        let turn_state = Mutex::new(TurnTracker::new("queued-test"));
        let hook = |name: &str, prompt: Option<&str>| {
            process_hook_payload(
                &ClaudeHookPayload {
                    tool_use_id: None,
                    permission_mode: None,
                    hook_event_name: name.into(),
                    transcript_path: None,
                    tool_name: (name == "PreToolUse").then(|| "Bash".into()),
                    tool_input: (name == "PreToolUse")
                        .then(|| serde_json::json!({"command": "tm share"})),
                    prompt: prompt.map(Into::into),
                    session_id: None,
                    cwd: None,
                    stop_hook_active: false,
                    last_assistant_message: None,
                    agent_id: None,
                    error: None,
                    tool_response: None,
                    error_details: None,
                },
                &tailer,
                &turn_state,
                &sink,
                "queued-test",
            );
        };

        hook("UserPromptSubmit", Some("first"));
        // sent while the first run writes its final reply
        hook("UserPromptSubmit", Some("second"));
        hook("Stop", None);
        hook("PreToolUse", None);

        let last = read_all(&events_path)
            .unwrap()
            .into_iter()
            .rev()
            .find(|event| matches!(event, Event::TurnStart { .. } | Event::TurnEnd { .. }));
        assert!(
            matches!(last, Some(Event::TurnStart { .. })),
            "the queued prompt's run has no open turn: {last:?}"
        );
    }

    #[test]
    fn claude_hook_and_transcript_share_one_turn() {
        // a complete turn (UserPromptSubmit → PreToolUse → PostToolUse → Stop) emits `TurnStart`, activity rows all tagged with one `turn_id`, then `TurnEnd`.
        {
            use crate::events::{Event, EventLog, read_all};

            let dir = tempfile::tempdir().unwrap();
            let mut env = crate::test_env::EnvGuard::new();
            env.set_var("TM_HOME", dir.path());
            let events_path = dir.path().join("turn.events.jsonl");
            let log = EventLog::create(events_path.clone()).unwrap();
            let sink = ActivitySink::new(log);

            let tailer = Mutex::new(TranscriptTailer::new());
            let turn_state = Mutex::new(TurnTracker::new("ab-w1a-test"));

            process_hook_payload(
                &ClaudeHookPayload {
                    tool_use_id: None,
                    permission_mode: None,
                    hook_event_name: "UserPromptSubmit".into(),
                    transcript_path: None,
                    tool_name: None,
                    tool_input: None,
                    prompt: Some("fix the failing test".into()),
                    session_id: None,
                    cwd: None,
                    stop_hook_active: false,
                    last_assistant_message: None,
                    agent_id: None,
                    error: None,
                    tool_response: None,
                    error_details: None,
                },
                &tailer,
                &turn_state,
                &sink,
                "ab-test",
            );

            process_hook_payload(
                &ClaudeHookPayload {
                    tool_use_id: None,
                    permission_mode: None,
                    hook_event_name: "PreToolUse".into(),
                    transcript_path: None,
                    tool_name: Some("Bash".into()),
                    tool_input: Some(serde_json::json!({"command": "ls"})),
                    prompt: None,
                    session_id: None,
                    cwd: None,
                    stop_hook_active: false,
                    last_assistant_message: None,
                    agent_id: None,
                    error: None,
                    tool_response: None,
                    error_details: None,
                },
                &tailer,
                &turn_state,
                &sink,
                "ab-test",
            );

            process_hook_payload(
                &ClaudeHookPayload {
                    tool_use_id: None,
                    permission_mode: None,
                    hook_event_name: "PostToolUse".into(),
                    transcript_path: None,
                    tool_name: Some("Bash".into()),
                    tool_input: Some(serde_json::json!({"command": "ls"})),
                    prompt: None,
                    session_id: None,
                    cwd: None,
                    stop_hook_active: false,
                    last_assistant_message: None,
                    agent_id: None,
                    error: None,
                    tool_response: None,
                    error_details: None,
                },
                &tailer,
                &turn_state,
                &sink,
                "ab-test",
            );

            process_hook_payload(
                &ClaudeHookPayload {
                    tool_use_id: None,
                    permission_mode: None,
                    hook_event_name: "Stop".into(),
                    transcript_path: None,
                    tool_name: None,
                    tool_input: None,
                    prompt: None,
                    session_id: None,
                    cwd: None,
                    stop_hook_active: false,
                    last_assistant_message: None,
                    agent_id: None,
                    error: None,
                    tool_response: None,
                    error_details: None,
                },
                &tailer,
                &turn_state,
                &sink,
                "ab-test",
            );

            let events = read_all(&events_path).expect("read events");
            assert!(
                events.len() >= 4,
                "got {} events: {events:#?}",
                events.len()
            );

            let turn_start = events
                .iter()
                .find_map(|e| match e {
                    Event::TurnStart {
                        turn_id, trigger, ..
                    } => Some((turn_id.clone(), *trigger)),
                    _ => None,
                })
                .expect("TurnStart not emitted");
            assert!(
                turn_start.0.starts_with("turn-ab-w1a-test-"),
                "turn_id format unexpected: {}",
                turn_start.0
            );
            assert_eq!(turn_start.1, TurnTrigger::UserPrompt);

            let turn_end = events
                .iter()
                .find_map(|e| match e {
                    Event::TurnEnd {
                        turn_id, status, ..
                    } => Some((turn_id.clone(), *status)),
                    _ => None,
                })
                .expect("TurnEnd not emitted");
            assert_eq!(turn_end.0, turn_start.0, "TurnStart/TurnEnd ids differ");
            assert_eq!(turn_end.1, TurnStatus::Completed);

            let activity_rows: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    Event::Activity {
                        turn_id,
                        source,
                        confidence,
                        activity,
                        ..
                    } => Some((
                        turn_id.clone(),
                        source.clone(),
                        *confidence,
                        activity.clone(),
                    )),
                    _ => None,
                })
                .collect();
            assert_eq!(
                activity_rows.len(),
                3,
                "expected 3 activity rows (prompt + PreToolUse + PostToolUse), got {activity_rows:#?}"
            );
            for (turn_id, source, confidence, _) in &activity_rows {
                assert_eq!(
                    turn_id.as_deref(),
                    Some(turn_start.0.as_str()),
                    "activity row turn_id != TurnStart turn_id"
                );
                assert_eq!(source, "claude_hook");
                assert_eq!(*confidence, Confidence::Exact);
            }
            assert_eq!(
                activity_rows[0].3,
                crate::activity::Activity::UserMessage {
                    text: "fix the failing test".into(),
                    session_id: None,
                    message_id: None,
                },
                "UserPromptSubmit prompt must be captured as a UserMessage"
            );
        }

        // a normally-submitted message fires `UserPromptSubmit` and lands a `type:"user"` transcript record with the same text: it must be captured once.
        {
            use crate::events::EventLog;

            let dir = tempfile::tempdir().unwrap();
            let events_path = dir.path().join("dedup.events.jsonl");
            let sink = ActivitySink::new(EventLog::create(events_path.clone()).unwrap());
            let tailer = Mutex::new(TranscriptTailer::new());
            let turn_state = Mutex::new(TurnTracker::new("ab-dedup"));

            let transcript = dir.path().join("session.jsonl");
            std::fs::write(
                &transcript,
                "{\"type\":\"summary\",\"summary\":\"prior\"}\n",
            )
            .unwrap();

            process_hook_payload(
                &ClaudeHookPayload {
                    tool_use_id: None,
                    permission_mode: None,
                    hook_event_name: "UserPromptSubmit".into(),
                    transcript_path: Some(transcript.to_string_lossy().into()),
                    tool_name: None,
                    tool_input: None,
                    prompt: Some("merge that to main".into()),
                    session_id: Some("sess-1".into()),
                    cwd: None,
                    stop_hook_active: false,
                    last_assistant_message: None,
                    agent_id: None,
                    error: None,
                    tool_response: None,
                    error_details: None,
                },
                &tailer,
                &turn_state,
                &sink,
                "ab-test",
            );

            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .unwrap();
            writeln!(
            f,
            r#"{{"type":"user","uuid":"u-1","sessionId":"sess-1","message":{{"role":"user","content":"merge that to main"}}}}"#
        )
        .unwrap();
            drop(f);
            process_hook_payload(
                &ClaudeHookPayload {
                    tool_use_id: None,
                    permission_mode: None,
                    hook_event_name: "Stop".into(),
                    transcript_path: Some(transcript.to_string_lossy().into()),
                    tool_name: None,
                    tool_input: None,
                    prompt: None,
                    session_id: Some("sess-1".into()),
                    cwd: None,
                    stop_hook_active: false,
                    last_assistant_message: None,
                    agent_id: None,
                    error: None,
                    tool_response: None,
                    error_details: None,
                },
                &tailer,
                &turn_state,
                &sink,
                "ab-test",
            );

            let texts = user_message_texts(&events_path);
            assert_eq!(
                texts,
                vec!["merge that to main".to_string()],
                "normal message must appear exactly once across hook+transcript, got {texts:?}"
            );
        }
    }

    /// the hook payload's own session UUID rides onto the captured `UserMessage` so the record can map claude and Team Machine session ids.

    fn user_message_texts(path: &Path) -> Vec<String> {
        use crate::events::{Event, read_all};
        read_all(path)
            .expect("read events")
            .into_iter()
            .filter_map(|e| match e {
                Event::Activity {
                    activity: Activity::UserMessage { text, .. },
                    ..
                } => Some(text),
                _ => None,
            })
            .collect()
    }
}
