//! codex live activity transport.
//!
//! [`CodexNativeAdapter`] (in `codex_native.rs`) is the pure decoder.
//! This module combines the durable session-log decoder with an app-server
//! relay that exposes live assistant deltas while leaving the PTY-wrapped TUI
//! unchanged.
//!
//! ## current topology
//!
//! The PTY-wrapped TUI connects through Team Machine's app-server relay. The relay
//! coalesces `item/agentMessage/delta` notifications into `stream.jsonl` for
//! transient WebSocket frames and records the provider's turn boundaries and
//! failures. The Codex session JSONL supplies exact user, assistant and tool
//! activities, with the same native turn ids. It omits provider errors and
//! cannot own turn outcomes.
//!
//! Per the spike, Team Machine is *the* app-server — not a second client —
//! so it observes every JSON-RPC frame by construction:
//!
//! ```text
//!   codex --remote unix://<relay>   (PTY-wrapped TUI, the terminal lens)
//!            │  websocket over a unix socket
//!            ▼
//!   tm codex relay  ──parses every server notification──▶ ActivitySink
//!            │  newline-delimited JSON-RPC over stdio
//!            ▼
//!   codex app-server      (the real codex backend, a Team Machine child)
//! ```
//!
//! Team Machine binds the relay unix socket, spawns `codex app-server` as a
//! stdio child, and relays frames in both directions. Every frame flowing
//! app-server → TUI is also parsed: server notifications are decoded by
//! [`CodexNativeAdapter`] and emitted into the session's [`ActivitySink`].
//! The TUI is unaware of the relay — the terminal lens is untouched.
//!
//! stdio (not `--listen unix://`/`ws://`) is used for the child because
//! the listener transports make the app-server apply its own sandbox,
//! which fails inside Team Machine's own sandbox; stdio has no such issue and
//! is the recommended transport anyway.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader as StdBufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::UnixListener;
use tokio::process::Command as TokioCommand;
use tokio_tungstenite::tungstenite::Message;

use super::{Activity, ActivitySink, FileChangeKind, ModelUsage, ToolResult, ToolStatus};
use crate::events::{Confidence, TurnStatus, TurnTrigger};
use crate::mailbox;

mod wake_recovery;
use wake_recovery::WakeRecovery;

pub const MODEL_API_HISTORY_ENV: &str = "TM_MODEL_API_CODEX_HISTORY";
pub const MODEL_API_DYNAMIC_TOOLS_ENV: &str = "TM_MODEL_API_CODEX_TOOLS";
pub const MODEL_API_INSTRUCTIONS_ENV: &str = "TM_MODEL_API_CODEX_INSTRUCTIONS";
const CODEX_DYNAMIC_TOOL_SOURCE: &str = "codex_app_server_dynamic_tool";

/// Exact caller-catalog names from the authoritative launch input
/// (`TM_MODEL_API_CODEX_TOOLS`). The relay owns projection for these names;
/// the session-log journal suppresses the same native mirror so one caller
/// call projects exactly once. Matching is exact and case-sensitive: never
/// by timestamp, argument text, or substring.
pub(crate) fn model_api_tool_names(tools: &[serde_json::Value]) -> HashSet<String> {
    tools
        .iter()
        .filter_map(|tool| tool.get("name").and_then(serde_json::Value::as_str))
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// W1a row-level `source` for every current Codex session-log row.
const CODEX_SESSION_LOG_SOURCE: &str = "codex_session_log";
const CODEX_APP_SERVER_SOURCE: &str = "codex_app_server";

fn emit_codex_turn_failure(sink: &ActivitySink, turn_id: &str, error: Option<&serde_json::Value>) {
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(serde_json::Value::as_str)
        .filter(|message| !message.trim().is_empty())
        .unwrap_or("Codex turn failed");
    if matches!(
        error
            .and_then(|error| error.get("codexErrorInfo"))
            .and_then(serde_json::Value::as_str),
        Some("usageLimitExceeded" | "rateLimitExceeded")
    ) {
        sink.emit_with(
            Activity::AccountQuotaRefusal {
                message: message.to_string(),
            },
            CODEX_APP_SERVER_SOURCE,
            Confidence::Exact,
            Some(turn_id),
        );
    }
    sink.emit_turn_failed(turn_id, message, CODEX_APP_SERVER_SOURCE);
}

/// one decoded session-log row to emit.
#[derive(Debug, PartialEq)]
enum CodexEmit {
    TurnStart {
        turn_id: String,
        native_turn_id: Option<String>,
        trigger: TurnTrigger,
    },
    TurnEnd {
        turn_id: String,
        status: TurnStatus,
    },
    Activity {
        activity: super::Activity,
        turn_id: Option<String>,
    },
}

impl CodexEmit {
    fn send_journal_activity(self, sink: &ActivitySink, source: &str) {
        match self {
            // journal boundaries maintain decoder attribution only. the relay
            // owns outcomes, including errors absent from the journal.
            CodexEmit::TurnStart { .. } | CodexEmit::TurnEnd { .. } => {}
            CodexEmit::Activity { activity, turn_id } => sink.emit_with(
                activity,
                source,
                crate::events::Confidence::Exact,
                turn_id.as_deref(),
            ),
        }
    }
}

pub struct CodexSessionLogTransport {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

struct CodexSessionLogStart {
    session_id: String,
    sessions_dir: PathBuf,
    native_session_id: Arc<Mutex<Option<String>>>,
    selected_path: Option<PathBuf>,
    offset: u64,
    has_model_api_tools: bool,
    model_api_tools: HashSet<String>,
}

impl CodexSessionLogTransport {
    pub fn start(
        session_id: &str,
        provider_env: &std::collections::BTreeMap<String, String>,
        native_session_id: Arc<Mutex<Option<String>>>,
        sink: ActivitySink,
        downgrade_witness: Arc<AtomicU64>,
        has_model_api_tools: bool,
        model_api_tools: HashSet<String>,
    ) -> Result<Self> {
        let sessions_dir =
            crate::external_codex::codex_home_for_provider_env(provider_env).join("sessions");
        Self::spawn(
            CodexSessionLogStart {
                session_id: session_id.to_string(),
                sessions_dir,
                native_session_id,
                selected_path: None,
                offset: 0,
                has_model_api_tools,
                model_api_tools,
            },
            sink,
            downgrade_witness,
        )
    }

    pub fn start_resume(
        session_id: &str,
        native_session_id: String,
        path: PathBuf,
        sink: ActivitySink,
        downgrade_witness: Arc<AtomicU64>,
        has_model_api_tools: bool,
        model_api_tools: HashSet<String>,
    ) -> Result<Self> {
        if !claim_codex_session_file(&path, session_id) {
            anyhow::bail!(
                "codex session log {} is owned by another live Team Machine session",
                path.display()
            );
        }
        let offset = match std::fs::metadata(&path) {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                release_codex_session_file_claim(&path, session_id);
                return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
            }
        };
        let sessions_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let native_session_id = Arc::new(Mutex::new(Some(native_session_id)));
        match Self::spawn(
            CodexSessionLogStart {
                session_id: session_id.to_string(),
                sessions_dir,
                native_session_id,
                selected_path: Some(path.clone()),
                offset,
                has_model_api_tools,
                model_api_tools,
            },
            sink,
            downgrade_witness,
        ) {
            Ok(transport) => Ok(transport),
            Err(error) => {
                release_codex_session_file_claim(&path, session_id);
                Err(error)
            }
        }
    }

    fn spawn(
        start: CodexSessionLogStart,
        sink: ActivitySink,
        downgrade_witness: Arc<AtomicU64>,
    ) -> Result<Self> {
        let sink = sink
            .with_session_id(start.session_id.clone())
            .with_native_session_id(Arc::clone(&start.native_session_id));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("codex-session-log".to_string())
            .spawn(move || tail_codex_session_log(start, thread_stop, sink, downgrade_witness))
            .context("failed to spawn codex session-log tailer")?;

        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Debug)]
struct CodexSessionLogState {
    session_id: String,
    native_session_id: Option<String>,
    current_turn: Option<String>,
    next_synthetic_turn: u64,
    tool_calls: HashMap<String, (String, String)>,
    question_calls: HashSet<String>,
    has_model_api_tools: bool,
    /// Exact caller-catalog tool names owned by the relay. The journal
    /// suppresses only these names (open and close halves by call id);
    /// every other native tool stays visible.
    model_api_tools: HashSet<String>,
    dynamic_wrapper_calls: HashSet<String>,
    /// apply_patch file changes parsed at the call, keyed by `call_id`, held
    /// until the matching output closes the call so the `file_change` rows
    /// are emitted only once the edit actually applied (mirrors claude's
    /// PostToolUse semantics — see `claude_native.rs`).
    pending_patch_changes: HashMap<String, Vec<CodexPatchChange>>,
    /// Latest model id seen in a `turn_context` row, stamped onto the
    /// assistant messages of that turn so the session's model surfaces.
    model: Option<String>,
    /// Effective reasoning effort from the same turn context.
    effort: Option<String>,
    /// Shared witness (stamped by the state machine when a downgrade PROMPT
    /// appears) used to tell an INVOLUNTARY model tier drop from a deliberate
    /// `/model` switch. Defaults to a never-stamped `0` so unit tests don't
    /// alert; the live tailer wires in the real one.
    downgrade_witness: Arc<AtomicU64>,
    /// Detected involuntary model downgrades the tailer should raise a loud user
    /// alert for, drained after each batch of rows. A queue (not one slot) so two
    /// genuinely-separate drops in the same batch each alert rather than the
    /// second clobbering the first.
    pending_alerts: Vec<crate::codex_modal::ModelDowngrade>,
    /// Consecutive short-yield polls of code-mode cells.
    short_polls: HashMap<String, u32>,
    /// Exec polls persist across unrelated tool calls in the same turn.
    exec_polls: HashMap<u64, u32>,
    /// Native `sleep` calls in the current turn. A sleep-then-check loop
    /// alternates with other calls, so it never grows `short_polls`.
    turn_sleeps: u32,
    /// Short-yield polls this session has made in all, loop or not. Most are
    /// one read right after a command started with a short yield, which the
    /// loop steer never sees; one hint covers them.
    short_reads: u32,
    /// Steers the tailer should deliver into the running turn, drained after
    /// each batch of rows like `pending_alerts`.
    pending_poll_steers: Vec<String>,
    log_row_index: u64,
    recent_messages: VecDeque<RecentCodexMessage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexMessageRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexMessageSource {
    Event,
    Response,
}

#[derive(Debug)]
struct RecentCodexMessage {
    role: CodexMessageRole,
    turn_id: Option<String>,
    text: String,
    source: CodexMessageSource,
    row_index: u64,
}

const CODEX_MESSAGE_DEDUP_ROW_WINDOW: u64 = 32;

/// One file affected by a codex `apply_patch` envelope hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexPatchChange {
    path: String,
    change: FileChangeKind,
    additions: u64,
    deletions: u64,
}

impl CodexSessionLogState {
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            native_session_id: None,
            current_turn: None,
            next_synthetic_turn: 0,
            tool_calls: HashMap::new(),
            question_calls: HashSet::new(),
            has_model_api_tools: false,
            model_api_tools: HashSet::new(),
            dynamic_wrapper_calls: HashSet::new(),
            pending_patch_changes: HashMap::new(),
            model: None,
            effort: None,
            downgrade_witness: Arc::new(AtomicU64::new(0)),
            pending_alerts: Vec::new(),
            short_polls: HashMap::new(),
            exec_polls: HashMap::new(),
            turn_sleeps: 0,
            short_reads: 0,
            pending_poll_steers: Vec::new(),
            log_row_index: 0,
            recent_messages: VecDeque::new(),
        }
    }

    fn admit_message(
        &mut self,
        role: CodexMessageRole,
        source: CodexMessageSource,
        text: &str,
    ) -> bool {
        self.recent_messages.retain(|message| {
            self.log_row_index.saturating_sub(message.row_index) <= CODEX_MESSAGE_DEDUP_ROW_WINDOW
        });
        if let Some(index) = self.recent_messages.iter().position(|message| {
            message.role == role
                && message.turn_id == self.current_turn
                && message.text == text
                && message.source != source
        }) {
            self.recent_messages.remove(index);
            return false;
        }
        self.recent_messages.push_back(RecentCodexMessage {
            role,
            turn_id: self.current_turn.clone(),
            text: text.to_string(),
            source,
            row_index: self.log_row_index,
        });
        true
    }

    fn note_tool_call(&mut self, tool: &str, args: &str) {
        if tool == "sleep" {
            self.short_polls.clear();
            self.turn_sleeps += 1;
            let count = self.turn_sleeps;
            if count >= 2 && (count - 2).is_multiple_of(CODEX_POLL_STEER_EVERY) {
                self.pending_poll_steers.push(format!(
                    "Team Machine: you have called sleep {count} times this turn to wait for \
                     something. Every wake resends your whole context and keeps this turn open, \
                     so mail cannot reach you. Arm one `tm wait --exec '<check for the exact \
                     condition>' --timeout <dur>` and end the turn, or continue other work in scope."
                ));
            }
            return;
        }
        let args = serde_json::from_str::<serde_json::Value>(args).unwrap_or_default();
        let yield_ms = args
            .get("yield_time_ms")
            .and_then(serde_json::Value::as_u64);
        if tool == "write_stdin" {
            if args
                .get("chars")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
                && let Some(id) = args.get("session_id").and_then(serde_json::Value::as_u64)
            {
                self.note_exec_polls([(id, yield_ms)]);
            }
            self.short_polls.clear();
            return;
        }
        let key = (tool == "wait")
            .then(|| args.get("cell_id").map(|cell| format!("cell {cell}")))
            .flatten();
        let Some(key) = key else {
            self.short_polls.clear();
            return;
        };
        if yield_ms.is_some_and(|ms| ms >= CODEX_LONG_POLL_YIELD_MS) {
            self.short_polls.clear();
            return;
        }
        self.note_short_read();
        let count = self.short_polls.entry(key.clone()).or_default();
        *count += 1;
        let count = *count;
        if count >= CODEX_POLL_STEER_AT
            && (count - CODEX_POLL_STEER_AT).is_multiple_of(CODEX_POLL_STEER_EVERY)
        {
            self.pending_poll_steers.push(format!(
                "Team Machine: you have polled {key} {count} times in a row with a short yield. \
                 Every poll resends your whole context and keeps this turn open, so mail cannot \
                 reach you. Wait once with yield_time_ms {CODEX_LONG_POLL_YIELD_MS}, or run the \
                 slow thing under `tm wait --exec '<cmd>' --timeout <dur>`; continue other work \
                 and end the turn only when nothing else in scope can move."
            ));
        }
    }

    fn note_exec_polls(&mut self, polls: impl IntoIterator<Item = (u64, Option<u64>)>) {
        let mut repeated = Vec::new();
        let mut short = false;
        for (id, yield_ms) in polls {
            if yield_ms.is_some_and(|ms| ms >= CODEX_LONG_POLL_YIELD_MS) {
                continue;
            }
            short = true;
            let count = self.exec_polls.entry(id).or_default();
            *count += 1;
            if *count == CODEX_POLL_STEER_AT {
                repeated.push(id.to_string());
            }
        }
        if short {
            self.note_short_read();
        }
        if !repeated.is_empty() {
            self.pending_poll_steers.push(format!(
                "Team Machine: you have polled exec session(s) {} {CODEX_POLL_STEER_AT} times with short yields. \
                 For a running command, use one empty write_stdin with yield_time_ms \
                 {CODEX_LONG_POLL_YIELD_MS}, or `tm wait --pid` if you know the exact local PID. \
                 Do not restart it. Start new slow commands with `tm wait --exec '<command>' \
                 --timeout <duration>` to get their exit status in one wake.",
                repeated.join(", ")
            ));
        }
    }

    fn note_short_read(&mut self) {
        self.short_reads += 1;
        if self.short_reads == CODEX_SHORT_READ_HINT_AT {
            self.pending_poll_steers.push(format!(
                "Team Machine: this session has made {CODEX_SHORT_READ_HINT_AT} short-yield reads of \
                 running commands, each a full model call. Start slow commands with \
                 `tm wait --exec '<command>' --timeout <duration>`. For a running command, use one \
                 empty write_stdin with yield_time_ms {CODEX_LONG_POLL_YIELD_MS}."
            ));
        }
    }

    fn ensure_turn(&mut self) -> (Vec<CodexEmit>, String) {
        if let Some(turn_id) = &self.current_turn {
            return (Vec::new(), turn_id.clone());
        }
        self.next_synthetic_turn += 1;
        let turn_id = format!(
            "{}-codex-turn-{}",
            self.session_id, self.next_synthetic_turn
        );
        self.current_turn = Some(turn_id.clone());
        (
            vec![CodexEmit::TurnStart {
                turn_id: turn_id.clone(),
                native_turn_id: None,
                trigger: TurnTrigger::UserPrompt,
            }],
            turn_id,
        )
    }

    fn open_turn(&mut self, native_turn_id: String) -> Vec<CodexEmit> {
        if self.current_turn.as_deref() == Some(native_turn_id.as_str()) {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some(turn_id) = self.current_turn.take() {
            out.push(CodexEmit::TurnEnd {
                turn_id,
                status: TurnStatus::Unknown,
            });
        }
        self.current_turn = Some(native_turn_id.clone());
        self.short_polls.clear();
        self.exec_polls.clear();
        self.turn_sleeps = 0;
        out.push(CodexEmit::TurnStart {
            turn_id: native_turn_id.clone(),
            native_turn_id: Some(native_turn_id),
            trigger: TurnTrigger::UserPrompt,
        });
        out
    }

    /// Close the open turn. A terminal row names the turn it ended, so a row
    /// for any other turn is stale and closes nothing: taking the open turn on
    /// a stale row would end the turn that is actually running. Closing an
    /// already-closed turn emits nothing, which is what makes a second
    /// terminal report harmless.
    fn close_turn(&mut self, turn_id: Option<String>, status: TurnStatus) -> Vec<CodexEmit> {
        let Some(open_turn) = self.current_turn.as_deref() else {
            return Vec::new();
        };
        if let Some(named) = turn_id.as_deref()
            && named != open_turn
        {
            return Vec::new();
        }
        let turn_id = self.current_turn.take().expect("open turn checked above");
        vec![CodexEmit::TurnEnd { turn_id, status }]
    }
}

fn collect_codex_session_files(root: &Path) -> HashSet<PathBuf> {
    let mut out = HashSet::new();
    collect_codex_session_files_into(root, &mut out);
    out
}

fn collect_codex_session_files_into(root: &Path, out: &mut HashSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_codex_session_files_into(&path, out);
        } else if file_type.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
        {
            out.insert(path);
        }
    }
}

/// Raise the loud "your codex model was silently downgraded" alert for a
/// detected involuntary tier drop, once. Fired off-thread so the alert's
/// subprocess/HTTP work never stalls the tailer loop. This is the safety net's
/// only side effect — detection + alert, never auto-revert.
fn fire_pending_downgrade_alert(session_id: &str, state: &mut CodexSessionLogState) {
    for downgrade in std::mem::take(&mut state.pending_alerts) {
        crate::note!(
            "ALERT: codex model downgrade for {} — {} → {} (slipped past prevention)",
            session_id,
            downgrade.from,
            downgrade.to
        );
        let session_id = session_id.to_string();
        thread::spawn(move || {
            let mut request = crate::commands::alert::AlertRequest {
                require_coordinator: false,
                title: "Codex model downgraded".to_string(),
                message: format!(
                    "Session {session_id} dropped from {} to {}. A downgrade prompt slipped past prevention — its output may be degraded. Check the session.",
                    downgrade.from, downgrade.to
                ),
                tier: crate::commands::alert::AlertTier::Strong,
                // `severity()` derives `warn` from Strong.
                severity: None,
                reference: None,
                session_id: Some(session_id.clone()),
                session_label: None,
                machine: None,
                project: None,
            };
            let _ = crate::commands::alert::deliver(&mut request, true);
        });
    }
}

/// Longest a single wait or empty `write_stdin` poll can block (codex's
/// `background_terminal_max_timeout`); a loop of anything shorter is the
/// pattern the steer interrupts.
const CODEX_LONG_POLL_YIELD_MS: u64 = 300_000;
/// a quick look followed by one bounded wait is the normal way to read a
/// build, so the steer starts at the third short poll of the same target.
const CODEX_POLL_STEER_AT: u32 = 3;
const CODEX_POLL_STEER_EVERY: u32 = 5;
const CODEX_SHORT_READ_HINT_AT: u32 = 10;

/// Recover literal polls from code-mode source. Dynamic IDs and yields are
/// opaque to the rollout, except for literal ID lists mapped over a poll.
fn code_mode_stdin_polls(code: &str) -> impl Iterator<Item = (u64, Option<u64>)> + '_ {
    static POLL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"(?x)
            (?:\[(?P<ids>[0-9,\s]+)\]\.map\(\s*(?:async\s+)?\(?session_id\)?\s*=>[^\n;]*?)?
            \btools\.write_stdin\(\{\s*session_id(?:\s*:\s*(?P<id>\d+))?
            \s*,\s*chars\s*:\s*(?:""|'')\s*,\s*yield_time_ms\s*:\s*(?P<ms>\d+)\s*[,}]
            "#,
        )
        .expect("valid poll pattern")
    });
    POLL.captures_iter(code).flat_map(|found| {
        let ids = found.name("id").or_else(|| found.name("ids"));
        let yield_ms = found["ms"].parse().ok();
        ids.into_iter()
            .flat_map(move |ids| ids.as_str().split(','))
            .filter_map(move |id| Some((id.trim().parse().ok()?, yield_ms)))
    })
}

/// Steer a session out of a short-yield poll loop. Off-thread, like the
/// downgrade alert, so delivery never stalls the tailer.
fn fire_pending_poll_steers(session_id: &str, state: &mut CodexSessionLogState) {
    for message in std::mem::take(&mut state.pending_poll_steers) {
        let session_id = session_id.to_string();
        thread::spawn(move || {
            let _ = crate::commands::wait::deliver_wake(&session_id, &message, false);
        });
    }
}

fn tail_codex_session_log(
    start: CodexSessionLogStart,
    stop: Arc<AtomicBool>,
    sink: ActivitySink,
    downgrade_witness: Arc<AtomicU64>,
) {
    let CodexSessionLogStart {
        session_id,
        sessions_dir,
        native_session_id,
        mut selected_path,
        mut offset,
        has_model_api_tools,
        model_api_tools,
    } = start;
    let mut candidates = HashSet::new();
    let mut seen_candidates = HashSet::new();
    let mut next_candidate_scan = Instant::now();
    let mut state = CodexSessionLogState::new(session_id.clone());
    state.has_model_api_tools = has_model_api_tools;
    state.model_api_tools = model_api_tools;
    state.native_session_id = native_session_id
        .lock()
        .expect("codex native session id poisoned")
        .clone();
    state.downgrade_witness = downgrade_witness;

    if let Some(path) = &selected_path {
        let _ = crate::artifacts::register_provider_raw_file(&session_id, "codex", path);
    }

    while !stop.load(Ordering::SeqCst) {
        if selected_path.is_none() {
            let now = Instant::now();
            if now >= next_candidate_scan {
                for path in collect_codex_session_files(&sessions_dir) {
                    if seen_candidates.insert(path.clone()) {
                        candidates.insert(path);
                    }
                }
                let scan_interval = if candidates.is_empty() {
                    CODEX_SESSION_EMPTY_DISCOVERY_INTERVAL
                } else {
                    CODEX_SESSION_DISCOVERY_INTERVAL
                };
                next_candidate_scan = now + scan_interval;
            }
            let exact_native_id = native_session_id
                .lock()
                .expect("codex native session id poisoned")
                .clone();
            selected_path = exact_native_id.as_deref().and_then(|native_id| {
                find_codex_session_file_by_native_id(&session_id, &mut candidates, native_id)
            });
            if let Some(path) = &selected_path {
                let _ = crate::artifacts::register_provider_raw_file(&session_id, "codex", path);
            }
        }
        if let Some(path) = &selected_path {
            read_new_codex_session_rows(path, &mut offset, &mut state, &sink);
            fire_pending_downgrade_alert(&session_id, &mut state);
            fire_pending_poll_steers(&session_id, &mut state);
        }
        let interval = if selected_path.is_some() {
            CODEX_SESSION_TAIL_INTERVAL
        } else if candidates.is_empty() {
            CODEX_SESSION_EMPTY_DISCOVERY_INTERVAL
        } else {
            CODEX_SESSION_MATCH_INTERVAL
        };
        thread::sleep(interval);
    }

    if let Some(path) = &selected_path {
        read_new_codex_session_rows(path, &mut offset, &mut state, &sink);
        fire_pending_downgrade_alert(&session_id, &mut state);
        fire_pending_poll_steers(&session_id, &mut state);
        release_codex_session_file_claim(path, &session_id);
    }
}

fn find_codex_session_file_by_native_id(
    session_id: &str,
    files: &mut HashSet<PathBuf>,
    native_session_id: &str,
) -> Option<PathBuf> {
    let mut pending = std::mem::take(files).into_iter().collect::<Vec<_>>();
    // rollout filenames begin with their timestamp, so try the new session first.
    pending.sort_by(|left, right| right.cmp(left));
    for path in pending {
        match crate::external_codex::session_native_id(&path) {
            Some(id) if id == native_session_id => {
                if claim_codex_session_file(&path, session_id) {
                    return Some(path);
                }
                files.insert(path);
            }
            Some(_) => {}
            None => {
                files.insert(path);
            }
        }
    }
    None
}

const CODEX_SESSION_EMPTY_DISCOVERY_INTERVAL: Duration = Duration::from_secs(1);
const CODEX_SESSION_DISCOVERY_INTERVAL: Duration = Duration::from_secs(5);
const CODEX_SESSION_MATCH_INTERVAL: Duration = Duration::from_millis(250);
const CODEX_SESSION_TAIL_INTERVAL: Duration = Duration::from_millis(150);

fn claim_codex_session_file(path: &Path, session_id: &str) -> bool {
    let Ok(claim_path) = crate::external_codex::session_log_claim_path(path) else {
        return false;
    };
    let Some(claim_dir) = claim_path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(claim_dir).is_err() {
        return false;
    }
    let create_claim = || {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claim_path)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(file, "{session_id}")
            })
    };
    match create_claim() {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let Ok(owner) = std::fs::read_to_string(&claim_path) else {
                return false;
            };
            let owner = owner.trim();
            if owner == session_id {
                return true;
            }
            if crate::session::load_record(owner)
                .is_ok_and(|record| crate::session::is_record_live(&record))
            {
                return false;
            }
            std::fs::remove_file(&claim_path).is_ok() && create_claim().is_ok()
        }
        Err(_) => false,
    }
}

fn release_codex_session_file_claim(path: &Path, session_id: &str) {
    let Ok(claim_path) = crate::external_codex::session_log_claim_path(path) else {
        return;
    };
    if std::fs::read_to_string(&claim_path).is_ok_and(|owner| owner.trim() == session_id) {
        let _ = std::fs::remove_file(claim_path);
    }
}

fn read_new_codex_session_rows(
    path: &Path,
    offset: &mut u64,
    state: &mut CodexSessionLogState,
    sink: &ActivitySink,
) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let Ok(metadata) = file.metadata() else {
        return;
    };
    if metadata.len() < *offset {
        *offset = 0;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut reader = StdBufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(read) = reader.read_line(&mut line) else {
            return;
        };
        if read == 0 {
            return;
        }
        if !line.ends_with('\n') {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim_end()) else {
            *offset += read as u64;
            continue;
        };
        *offset += read as u64;
        for emit in codex_process_session_log_row(state, &value) {
            emit.send_journal_activity(sink, CODEX_SESSION_LOG_SOURCE);
        }
    }
}

fn codex_process_session_log_row(
    state: &mut CodexSessionLogState,
    value: &serde_json::Value,
) -> Vec<CodexEmit> {
    state.log_row_index = state.log_row_index.saturating_add(1);
    let row_type = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");

    match row_type {
        "session_meta" => {
            if let Some(id) = value
                .pointer("/payload/id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                state.native_session_id = Some(id.to_string());
            }
            Vec::new()
        }
        "turn_context" => {
            // the turn context carries the model driving this turn — keep it
            // so the turn's assistant messages can be stamped with it.
            if let Some(model) = value
                .pointer("/payload/model")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                // Safety net: an INVOLUNTARY tier drop from the previous turn's
                // model (one correlated with a recently-seen downgrade prompt —
                // the "slipped past prevention" case) arms a loud user alert. A
                // deliberate `/model` switch, an upgrade, or an unrankable model
                // does not. Reads codex's authoritative turn_context.model, not
                // the rendered footer.
                //
                // Consume the witness one-shot (swap to 0): the FIRST
                // post-prompt turn_context reveals whether prevention held. If it
                // did (same model), the witness is now spent, so a LATER
                // deliberate downward /model switch never sees a stale witness and
                // never cries wolf.
                let downgrade_seen = state.downgrade_witness.swap(0, Ordering::Relaxed);
                if let Some(previous) = state.model.as_deref()
                    && previous != model
                    && let Some(downgrade) = crate::codex_modal::involuntary_downgrade(
                        previous,
                        model,
                        downgrade_seen,
                        crate::events::now_ms(),
                    )
                {
                    state.pending_alerts.push(downgrade);
                }
                state.model = Some(model.to_string());
            }
            if let Some(effort) = value
                .pointer("/payload/effort")
                .or_else(|| value.pointer("/payload/collaboration_mode/settings/reasoning_effort"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|effort| !effort.is_empty())
            {
                state.effort = Some(effort.to_string());
            }
            let Some(turn_id) = value
                .pointer("/payload/turn_id")
                .and_then(serde_json::Value::as_str)
            else {
                return Vec::new();
            };
            state.open_turn(turn_id.to_string())
        }
        "event_msg" => codex_process_session_event_msg(state, value),
        "response_item" => codex_process_session_response_item(state, value),
        _ => Vec::new(),
    }
}

fn codex_process_session_event_msg(
    state: &mut CodexSessionLogState,
    value: &serde_json::Value,
) -> Vec<CodexEmit> {
    let event_type = value
        .pointer("/payload/type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match event_type {
        "user_message" => {
            let Some(text) = value
                .pointer("/payload/message")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            else {
                return Vec::new();
            };
            let (mut out, turn_id) = state.ensure_turn();
            if !state.admit_message(CodexMessageRole::User, CodexMessageSource::Event, text) {
                return out;
            }
            let native_session_id = state.native_session_id.clone();
            out.push(CodexEmit::Activity {
                activity: Activity::UserMessage {
                    text: text.to_string(),
                    session_id: native_session_id,
                    message_id: None,
                },
                turn_id: Some(turn_id),
            });
            out
        }
        "agent_message" => {
            let Some(text) = value
                .pointer("/payload/message")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            else {
                return Vec::new();
            };
            let (mut out, turn_id) = state.ensure_turn();
            if !state.admit_message(CodexMessageRole::Assistant, CodexMessageSource::Event, text) {
                return out;
            }
            let model = state.model.clone();
            let effort = state.effort.clone();
            out.push(CodexEmit::Activity {
                activity: Activity::AssistantMessage {
                    text: text.to_string(),
                    model,
                    effort,
                },
                turn_id: Some(turn_id),
            });
            out
        }
        "token_count" => {
            let Some(last) = value.pointer("/payload/info/last_token_usage") else {
                return Vec::new();
            };
            let (mut out, turn_id) = state.ensure_turn();
            out.push(CodexEmit::Activity {
                activity: Activity::ModelUsage {
                    usage: ModelUsage {
                        input_tokens: last
                            .get("input_tokens")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        cached_input_tokens: last
                            .get("cached_input_tokens")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        output_tokens: last
                            .get("output_tokens")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        reasoning_output_tokens: last
                            .get("reasoning_output_tokens")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                    },
                    provider_message_id: value.pointer("/payload/info/total_token_usage").map(
                        |total| {
                            format!(
                                "codex:{}:{}",
                                state
                                    .native_session_id
                                    .as_deref()
                                    .unwrap_or(&state.session_id),
                                total
                            )
                        },
                    ),
                },
                turn_id: Some(turn_id),
            });
            out
        }
        "patch_apply_end" => {
            if value
                .pointer("/payload/success")
                .and_then(serde_json::Value::as_bool)
                == Some(false)
            {
                return Vec::new();
            }
            let Some(changes) = value
                .pointer("/payload/changes")
                .and_then(serde_json::Value::as_object)
            else {
                return Vec::new();
            };
            let call_id = value
                .pointer("/payload/call_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let native_session_id = state.native_session_id.clone();
            let (mut out, turn_id) = state.ensure_turn();
            // serde_json's object ordering is a property of the BUILD, not of
            // the value: any dependency turning on its `preserve_order` feature
            // switches every map in the graph from sorted to insertion order.
            // emit by source path so the file-change order a user sees never
            // depends on that.
            let mut changes: Vec<_> = changes.iter().collect();
            changes.sort_by(|left, right| left.0.cmp(right.0));
            for (source_path, details) in changes {
                let path = details
                    .get("move_path")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(source_path)
                    .to_string();
                let change = match details.get("type").and_then(serde_json::Value::as_str) {
                    Some("add") | Some("create") => FileChangeKind::Added,
                    Some("delete") | Some("remove") => FileChangeKind::Deleted,
                    Some("update") | Some("modify") | Some("move") => FileChangeKind::Modified,
                    _ => FileChangeKind::Unknown,
                };
                let diff = details
                    .get("unified_diff")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                let (additions, deletions) = diff.as_deref().map_or((0, 0), |diff| {
                    diff.lines().fold((0, 0), |(adds, dels), line| {
                        if line.starts_with("+++") || line.starts_with("---") {
                            (adds, dels)
                        } else if line.starts_with('+') {
                            (adds + 1, dels)
                        } else if line.starts_with('-') {
                            (adds, dels + 1)
                        } else {
                            (adds, dels)
                        }
                    })
                });
                out.push(CodexEmit::Activity {
                    activity: Activity::FileChange {
                        path,
                        change,
                        diff,
                        additions: Some(additions),
                        deletions: Some(deletions),
                        tool_call_id: call_id.clone(),
                        session_id: native_session_id.clone(),
                    },
                    turn_id: Some(turn_id.clone()),
                });
            }
            out
        }
        "task_complete" => {
            let turn_id = value
                .pointer("/payload/turn_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            state.close_turn(turn_id, TurnStatus::Completed)
        }
        // codex writes this row when a turn ends without completing. it is the
        // provider's own record that the turn stopped, so it is the only thing
        // that may close a turn after an interrupt — an accepted interrupt is
        // not termination. `reason` is only trusted where it is observed:
        // "interrupted" is what a cancel produces, anything else stays Unknown
        // rather than being guessed into Errored.
        "turn_aborted" => {
            let turn_id = value
                .pointer("/payload/turn_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let status = match value
                .pointer("/payload/reason")
                .and_then(serde_json::Value::as_str)
            {
                Some("interrupted") => TurnStatus::Interrupted,
                _ => TurnStatus::Unknown,
            };
            state.close_turn(turn_id, status)
        }
        _ => Vec::new(),
    }
}

fn is_codex_injected_context_item(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("# AGENTS.md instructions")
        || trimmed.starts_with("<environment_context>")
        || trimmed.starts_with("<codex_internal_context")
        || trimmed.starts_with("<permissions instructions>")
        || trimmed.starts_with("<collaboration_mode>")
        || trimmed.starts_with("<turn_aborted>")
}

fn codex_process_session_response_item(
    state: &mut CodexSessionLogState,
    value: &serde_json::Value,
) -> Vec<CodexEmit> {
    let payload = value.get("payload").unwrap_or(value);
    let item = payload.get("payload").unwrap_or(payload);
    let item_type = item
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");

    match item_type {
        "message" => {
            let Some(turn_id) = state.current_turn.clone() else {
                // codex records injected startup context before turn_context;
                // it is model input, not a human chat message.
                return Vec::new();
            };
            let role = item
                .get("role")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let content_type = match role {
                "user" => "input_text",
                "assistant" => "output_text",
                _ => return Vec::new(),
            };
            let text = item
                .get("content")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter(|content| {
                    content.get("type").and_then(serde_json::Value::as_str) == Some(content_type)
                })
                .filter_map(|content| content.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("\n\n");
            let text = text.trim();
            if text.is_empty() {
                return Vec::new();
            }
            let role = if role == "user" {
                CodexMessageRole::User
            } else {
                CodexMessageRole::Assistant
            };
            // codex hot-reloads AGENTS.md and internal world-state snapshots
            // mid-turn as synthetic user response_items without an event_msg;
            // keep model-input injections out of the chat timeline.
            if role == CodexMessageRole::User && is_codex_injected_context_item(text) {
                return Vec::new();
            }
            if !state.admit_message(role, CodexMessageSource::Response, text) {
                return Vec::new();
            }
            let activity = match role {
                CodexMessageRole::User => Activity::UserMessage {
                    text: text.to_string(),
                    session_id: state.native_session_id.clone(),
                    message_id: item
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string),
                },
                CodexMessageRole::Assistant => Activity::AssistantMessage {
                    text: text.to_string(),
                    model: state.model.clone(),
                    effort: state.effort.clone(),
                },
            };
            vec![CodexEmit::Activity {
                activity,
                turn_id: Some(turn_id),
            }]
        }
        // a freeform `apply_patch` arrives as a `custom_tool_call` whose
        // `input` is the raw patch envelope (no JSON wrap) — codex's
        // apply_patch tool is declared freeform. Treat it like a tool call
        // and parse the patch into `file_change` rows held until the close.
        "custom_tool_call" => {
            let tool = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool")
                .to_string();
            state.note_tool_call(&tool, "");
            if let Some(code) = item
                .get("input")
                .and_then(serde_json::Value::as_str)
                .filter(|_| tool == "exec" && !state.has_model_api_tools)
            {
                state.note_exec_polls(code_mode_stdin_polls(code));
            }
            // codex records model-api relay functions internally as a
            // code-mode `exec` item. The relay has the exact public function
            // name and arguments and emits that event directly, so keeping
            // this internal wrapper too would create a duplicate, mislabeled
            // tool event.
            // native code tools also use exec/wait and can declare codex_tui.
            // only the launch's model-api relay owns replacement activities.
            if state.has_model_api_tools && is_codex_dynamic_wrapper_tool(&tool) {
                if let Some(call_id) = item.get("call_id").and_then(serde_json::Value::as_str) {
                    state.dynamic_wrapper_calls.insert(call_id.to_string());
                }
                return Vec::new();
            }
            if suppress_relay_owned_open(state, item, &tool) {
                return Vec::new();
            }
            let patch = item.get("input").and_then(serde_json::Value::as_str);
            codex_open_tool_call(state, item, tool, String::new(), patch)
        }
        "function_call" => {
            let tool = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool")
                .to_string();
            state.note_tool_call(
                &tool,
                item.get("arguments")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(""),
            );
            if state.has_model_api_tools && is_codex_dynamic_wrapper_tool(&tool) {
                if let Some(call_id) = item.get("call_id").and_then(serde_json::Value::as_str) {
                    state.dynamic_wrapper_calls.insert(call_id.to_string());
                }
                return Vec::new();
            }
            if suppress_relay_owned_open(state, item, &tool) {
                return Vec::new();
            }
            let args = item
                .get("arguments")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let questions = codex_questions_from_function_call(&tool, item);
            if !questions.is_empty() {
                if let Some(call_id) = item.get("call_id").and_then(serde_json::Value::as_str) {
                    state.question_calls.insert(call_id.to_string());
                }
                let (mut out, turn_id) = state.ensure_turn();
                for question in questions {
                    out.push(CodexEmit::Activity {
                        activity: question,
                        turn_id: Some(turn_id.clone()),
                    });
                }
                return out;
            }
            // a JSON-shaped `apply_patch` function call carries the patch
            // envelope as a string in its `arguments` (`{"input": "*** Begin
            // Patch …"}`). Extract it so the edit surfaces as file changes.
            let patch = codex_apply_patch_text_from_function_args(&tool, &args);
            codex_open_tool_call(state, item, tool, args, patch.as_deref())
        }
        "function_call_output" => codex_close_tool_call(state, item),
        // the close half of a freeform tool call (apply_patch's output).
        "custom_tool_call_output" => codex_close_tool_call(state, item),
        _ => Vec::new(),
    }
}

fn is_codex_dynamic_wrapper_tool(tool: &str) -> bool {
    matches!(tool, "exec" | "wait")
}

/// Whether the journal must stay silent for this exact tool name because the
/// relay owns its projection. Exact caller-catalog match only: never a
/// substring, argument, or timestamp comparison.
fn is_relay_owned_tool(state: &CodexSessionLogState, tool: &str) -> bool {
    state.has_model_api_tools && state.model_api_tools.contains(tool)
}

/// Suppress the open half of a relay-owned caller call. Records the call id
/// so the matching close half is suppressed too; returns true when suppressed.
fn suppress_relay_owned_open(
    state: &mut CodexSessionLogState,
    item: &serde_json::Value,
    tool: &str,
) -> bool {
    if !is_relay_owned_tool(state, tool) {
        return false;
    }
    if let Some(call_id) = item.get("call_id").and_then(serde_json::Value::as_str) {
        state.dynamic_wrapper_calls.insert(call_id.to_string());
    }
    true
}

/// Open half of a codex tool call (`function_call` or `custom_tool_call`).
/// Records the call for pairing with its output, parses an `apply_patch`
/// envelope into pending `file_change` rows, and emits the running tool call.
fn codex_open_tool_call(
    state: &mut CodexSessionLogState,
    item: &serde_json::Value,
    tool: String,
    args: String,
    patch: Option<&str>,
) -> Vec<CodexEmit> {
    let preview = if args.is_empty() {
        patch.unwrap_or("")
    } else {
        &args
    };
    let args_preview = super::args_preview(preview);
    let call_id = item.get("call_id").and_then(serde_json::Value::as_str);
    if let Some(call_id) = call_id {
        state
            .tool_calls
            .insert(call_id.to_string(), (tool.clone(), args_preview.clone()));
        if is_apply_patch_tool(&tool)
            && let Some(patch) = patch
        {
            let changes = parse_apply_patch_envelope(patch);
            if !changes.is_empty() {
                state
                    .pending_patch_changes
                    .insert(call_id.to_string(), changes);
            }
        }
    }
    // keep the bounded preview for completion, including freeform code input.
    let (mut out, turn_id) = state.ensure_turn();
    out.push(CodexEmit::Activity {
        activity: Activity::ToolCall {
            call_id: call_id.map(str::to_string),
            tool,
            args_preview,
            status: ToolStatus::Running,
            result: None,
        },
        turn_id: Some(turn_id),
    });
    out
}

/// Close half of a codex tool call (`function_call_output` or
/// `custom_tool_call_output`). Emits the answer for a question call, the
/// `done` tool call for a normal call, and one `file_change` per file an
/// `apply_patch` touched — unless the output reports failure.
fn codex_close_tool_call(
    state: &mut CodexSessionLogState,
    item: &serde_json::Value,
) -> Vec<CodexEmit> {
    let call_id = item.get("call_id").and_then(serde_json::Value::as_str);
    if call_id.is_some_and(|call_id| state.dynamic_wrapper_calls.remove(call_id)) {
        return Vec::new();
    }
    if call_id.is_some_and(|call_id| state.question_calls.remove(call_id)) {
        let (mut out, turn_id) = state.ensure_turn();
        let native_session_id = state.native_session_id.clone();
        out.push(CodexEmit::Activity {
            activity: Activity::UserMessage {
                text: codex_question_answer_from_function_output(item),
                session_id: native_session_id,
                message_id: call_id.map(str::to_string),
            },
            turn_id: Some(turn_id),
        });
        return out;
    }
    let pending_changes = call_id
        .and_then(|call_id| state.pending_patch_changes.remove(call_id))
        .unwrap_or_default();
    let (tool, args) = call_id
        .and_then(|call_id| state.tool_calls.remove(call_id))
        .unwrap_or_else(|| ("tool".to_string(), String::new()));
    let session_id = state.native_session_id.clone();
    let call_id = call_id.map(str::to_string);
    let (mut out, turn_id) = state.ensure_turn();
    out.push(CodexEmit::Activity {
        activity: Activity::ToolCall {
            call_id: call_id.clone(),
            tool,
            args_preview: args,
            status: ToolStatus::Done,
            result: Some(ToolResult::Ok { exit_code: None }),
        },
        turn_id: Some(turn_id.clone()),
    });
    // the edit only landed if the call succeeded; codex reports failure via
    // `output.success == false`. Skip the file_change rows on failure.
    if !codex_tool_output_failed(item) {
        for change in pending_changes {
            out.push(CodexEmit::Activity {
                activity: Activity::FileChange {
                    path: change.path,
                    change: change.change,
                    diff: None,
                    additions: Some(change.additions),
                    deletions: Some(change.deletions),
                    tool_call_id: call_id.clone(),
                    session_id: session_id.clone(),
                },
                turn_id: Some(turn_id.clone()),
            });
        }
    }
    out
}

/// Whether a tool-output item reports failure. Codex carries this as
/// `output.success` (a bool, or `{ "success": false, ... }`). Absent ⇒
/// treated as success (fail-open: a missing flag never drops a real edit).
fn codex_tool_output_failed(item: &serde_json::Value) -> bool {
    item.pointer("/output/success")
        .or_else(|| item.get("success"))
        .and_then(serde_json::Value::as_bool)
        == Some(false)
}

fn is_apply_patch_tool(tool: &str) -> bool {
    let normalized = tool
        .trim()
        .trim_start_matches("mcp__")
        .replace(['-', '/', ':'], "_")
        .to_ascii_lowercase();
    normalized == "apply_patch" || normalized.ends_with("_apply_patch")
}

/// Extract the patch envelope from a JSON-shaped `apply_patch` function call.
/// The model passes the patch as a string in `arguments`, e.g.
/// `{"input": "*** Begin Patch …"}` (codex also accepts a `patch` key).
fn codex_apply_patch_text_from_function_args(tool: &str, args: &str) -> Option<String> {
    if !is_apply_patch_tool(tool) {
        return None;
    }
    let parsed = serde_json::from_str::<serde_json::Value>(args).ok()?;
    parsed
        .get("input")
        .or_else(|| parsed.get("patch"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Parse a codex `apply_patch` envelope into the files it touches. The
/// format is the OpenAI apply_patch grammar (codex-rs `apply-patch/parser`):
///
/// ```text
/// *** Begin Patch
/// *** Add File: <path>          (+ lines follow)
/// *** Delete File: <path>
/// *** Update File: <path>       (optional *** Move to: <path>, then @@/-/+ chunks)
/// *** End Patch
/// ```
///
/// Total and panic-free: a malformed envelope yields whatever hunks parsed
/// cleanly (possibly none). Counts are `+`/`-` body lines per hunk; a rename
/// reports the destination path (where the file ends up).
fn parse_apply_patch_envelope(patch: &str) -> Vec<CodexPatchChange> {
    const ADD: &str = "*** Add File: ";
    const DELETE: &str = "*** Delete File: ";
    const UPDATE: &str = "*** Update File: ";
    const MOVE: &str = "*** Move to: ";
    const END: &str = "*** End Patch";

    let mut out: Vec<CodexPatchChange> = Vec::new();
    let mut current: Option<CodexPatchChange> = None;

    let flush = |current: &mut Option<CodexPatchChange>, out: &mut Vec<CodexPatchChange>| {
        if let Some(change) = current.take() {
            out.push(change);
        }
    };

    for raw in patch.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(path) = line.strip_prefix(ADD) {
            flush(&mut current, &mut out);
            current = Some(CodexPatchChange {
                path: path.trim().to_string(),
                change: FileChangeKind::Added,
                additions: 0,
                deletions: 0,
            });
        } else if let Some(path) = line.strip_prefix(DELETE) {
            flush(&mut current, &mut out);
            current = Some(CodexPatchChange {
                path: path.trim().to_string(),
                change: FileChangeKind::Deleted,
                additions: 0,
                deletions: 0,
            });
        } else if let Some(path) = line.strip_prefix(UPDATE) {
            flush(&mut current, &mut out);
            current = Some(CodexPatchChange {
                path: path.trim().to_string(),
                change: FileChangeKind::Modified,
                additions: 0,
                deletions: 0,
            });
        } else if let Some(dest) = line.strip_prefix(MOVE) {
            // a rename inside an update hunk — report the destination path.
            if let Some(change) = current.as_mut() {
                change.path = dest.trim().to_string();
            }
        } else if line == END {
            flush(&mut current, &mut out);
        } else if let Some(change) = current.as_mut() {
            // body lines: `+` added, `-` removed. context (` `) and the `@@`
            // chunk markers don't count. an `Add File` hunk is all `+` lines.
            match line.as_bytes().first() {
                Some(b'+') => change.additions += 1,
                Some(b'-') => change.deletions += 1,
                _ => {}
            }
        }
    }
    flush(&mut current, &mut out);
    out.retain(|change| !change.path.is_empty());
    out
}

fn codex_question_answer_from_function_output(item: &serde_json::Value) -> String {
    let Some(output) = item.get("output") else {
        return String::new();
    };
    answer_text_from_value(output).unwrap_or_else(|| output.to_string())
}

fn answer_text_from_value(value: &serde_json::Value) -> Option<String> {
    if let Some(raw) = value.as_str() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Some(String::new());
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
            && let Some(text) = answer_text_from_value(&parsed)
        {
            return Some(text);
        }
        return Some(trimmed.to_string());
    }
    for key in ["answer", "text", "output", "value", "response"] {
        if let Some(text) = value.get(key).and_then(answer_text_from_value) {
            return Some(text);
        }
    }
    None
}

fn codex_questions_from_function_call(tool: &str, item: &serde_json::Value) -> Vec<Activity> {
    if !is_question_tool_name(tool) {
        return Vec::new();
    }
    let Some(args) = item.get("arguments") else {
        return Vec::new();
    };
    let parsed_args = if let Some(raw) = args.as_str() {
        match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(value) => value,
            Err(_) => return Vec::new(),
        }
    } else {
        args.clone()
    };
    decode_question_args(&parsed_args)
}

fn is_question_tool_name(tool: &str) -> bool {
    let normalized = tool
        .trim()
        .trim_start_matches("mcp__")
        .replace(['-', '/', ':'], "_")
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "request_user_input" | "requestuserinput" | "ask_user_question" | "askuserquestion"
    ) || normalized.ends_with("_request_user_input")
        || normalized.ends_with("_ask_user_question")
}

fn decode_question_args(args: &serde_json::Value) -> Vec<Activity> {
    let questions = args
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_else(|| vec![args.clone()]);
    let mut out = Vec::new();
    for question in questions {
        let prompt = question
            .get("question")
            .or_else(|| question.get("prompt"))
            .or_else(|| question.get("header"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if prompt.is_empty() {
            continue;
        }
        out.push(Activity::Question {
            approval: false,
            prompt,
            options: super::question_options_from_json(question.get("options")),
        });
    }
    out
}

/// A running codex app-server relay bound to one session. Holds the relay
/// socket path so `tm _session` can advertise it as the `--remote`
/// endpoint, plus the worker thread running the tokio relay.
#[derive(Clone)]
pub struct CodexDeliveryControl {
    tx: tokio::sync::mpsc::UnboundedSender<CodexDeliveryRequest>,
    dynamic_tool_result_tx: tokio::sync::mpsc::UnboundedSender<CodexDynamicToolResultRequest>,
    dynamic_tool_calls: Arc<Mutex<CodexModelApiState>>,
    serial: Arc<Mutex<()>>,
    ready: Arc<AtomicBool>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodexDynamicToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// one atomic wrapper snapshot for the current API segment. native totals
/// are thread cumulative; the baseline advances only when a caller resumes.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CodexModelApiSnapshot {
    pub turn_id: Option<String>,
    pub tool_calls: Vec<CodexDynamicToolCall>,
    pub usage: Option<ModelUsage>,
    pub completed: bool,
}

#[derive(Default)]
struct CodexModelApiState {
    calls: Vec<PendingCodexDynamicToolCall>,
    turn_id: Option<String>,
    total: ModelUsage,
    baseline: ModelUsage,
    usage: Option<ModelUsage>,
    completed: bool,
    receipt: Option<serde_json::Value>,
    raw_ids: HashSet<String>,
    raw_usage: ModelUsage,
    /// usage already handed out through a snapshot while sibling calls are
    /// still outstanding. snapshots expose only the unreported remainder, so
    /// one sealed receipt is never charged twice.
    reported: ModelUsage,
    /// upstream-declared function calls not yet sealed by their
    /// `rawResponse/completed`. a `rawResponseItem/completed` frame carries
    /// no response id, so entries accumulate until the seal binds them to
    /// that response's exact usage.
    declaring: Vec<DeclaredCodexCall>,
    /// declared calls from sealed responses whose results have not arrived
    /// yet. native declares the whole batch before sealing, then dispatches
    /// one `item/tool/call` at a time, sending the next only after the
    /// previous result; the segment closes only once every sealed call is
    /// answered, so an early delivery can never close it or recharge it.
    sealed_pending: Vec<DeclaredCodexCall>,
}

/// one upstream-declared response call: the exact call id native will later
/// dispatch as `item/tool/call`. names and arguments ride the authoritative
/// capture and result frames unmodified; the declaration only marks batch
/// membership so the segment outlives early deliveries.
#[derive(Debug, Clone)]
struct DeclaredCodexCall {
    call_id: String,
}

/// add two usage totals without overflow.
fn add_usage(left: ModelUsage, right: ModelUsage) -> ModelUsage {
    ModelUsage {
        input_tokens: left.input_tokens.saturating_add(right.input_tokens),
        cached_input_tokens: left
            .cached_input_tokens
            .saturating_add(right.cached_input_tokens),
        output_tokens: left.output_tokens.saturating_add(right.output_tokens),
        reasoning_output_tokens: left
            .reasoning_output_tokens
            .saturating_add(right.reasoning_output_tokens),
    }
}

/// the sealed usage not yet handed out through a snapshot. per-field
/// saturation keeps a stale or reordered receipt from underflowing.
fn unreported_usage(sealed: ModelUsage, handed: ModelUsage) -> ModelUsage {
    ModelUsage {
        input_tokens: sealed.input_tokens.saturating_sub(handed.input_tokens),
        cached_input_tokens: sealed
            .cached_input_tokens
            .saturating_sub(handed.cached_input_tokens),
        output_tokens: sealed.output_tokens.saturating_sub(handed.output_tokens),
        reasoning_output_tokens: sealed
            .reasoning_output_tokens
            .saturating_sub(handed.reasoning_output_tokens),
    }
}

impl CodexModelApiState {
    fn snapshot(&self) -> CodexModelApiSnapshot {
        CodexModelApiSnapshot {
            turn_id: self.turn_id.clone(),
            tool_calls: self
                .calls
                .iter()
                .map(|pending| pending.call.clone())
                .collect(),
            usage: self.usage,
            completed: self.completed,
        }
    }

    fn resume_segment(&mut self) {
        // every usage total handed out through a snapshot must stay covered
        // by the next baseline, even when the cumulative native total has
        // not arrived yet. otherwise a late cumulative receipt would charge
        // the closed segment again. a batch answered while sibling calls
        // were still outstanding already moved its share into `reported`,
        // so the baseline covers that plus the exposed remainder.
        if let Some(current) = self.usage {
            let handed = add_usage(self.reported, current);
            self.baseline.input_tokens = self
                .baseline
                .input_tokens
                .saturating_add(handed.input_tokens)
                .max(self.total.input_tokens);
            self.baseline.cached_input_tokens = self
                .baseline
                .cached_input_tokens
                .saturating_add(handed.cached_input_tokens)
                .max(self.total.cached_input_tokens);
            self.baseline.output_tokens = self
                .baseline
                .output_tokens
                .saturating_add(handed.output_tokens)
                .max(self.total.output_tokens);
            self.baseline.reasoning_output_tokens = self
                .baseline
                .reasoning_output_tokens
                .saturating_add(handed.reasoning_output_tokens)
                .max(self.total.reasoning_output_tokens);
        } else {
            self.baseline = self.total;
        }
        self.usage = None;
        self.completed = false;
        self.reported = ModelUsage::default();
        self.declaring.clear();
        self.sealed_pending.clear();
        // the per-segment raw sum resets, but seen upstream response ids
        // stay for the turn: ids are unique per response, so a repeated id
        // after the boundary is a stale duplicate, never a new receipt.
        self.raw_usage = ModelUsage::default();
    }

    fn observe(&mut self, value: &serde_json::Value) {
        match value["method"].as_str() {
            Some("turn/started") => {
                let Some(turn_id) = value
                    .pointer("/params/turn/id")
                    .and_then(serde_json::Value::as_str)
                else {
                    return;
                };
                if self.turn_id.as_deref() != Some(turn_id) {
                    self.calls.clear();
                    self.resume_segment();
                    self.turn_id = Some(turn_id.to_string());
                    self.receipt = None;
                    self.raw_ids.clear();
                }
            }
            Some("thread/tokenUsage/updated") => {
                if self.completed
                    || self.turn_id.is_none()
                    || value
                        .pointer("/params/turnId")
                        .and_then(serde_json::Value::as_str)
                        != self.turn_id.as_deref()
                {
                    return;
                }
                let Some(total) = value.pointer("/params/tokenUsage/total") else {
                    return;
                };
                let read = |key: &str| total.get(key).and_then(serde_json::Value::as_u64);
                let (
                    Some(input_tokens),
                    Some(cached_input_tokens),
                    Some(output_tokens),
                    Some(reasoning_output_tokens),
                ) = (
                    read("inputTokens"),
                    read("cachedInputTokens"),
                    read("outputTokens"),
                    read("reasoningOutputTokens"),
                )
                else {
                    return;
                };
                let total = ModelUsage {
                    input_tokens,
                    cached_input_tokens,
                    output_tokens,
                    reasoning_output_tokens,
                };
                // stale cumulative receipts cannot move accounting backwards.
                if total.input_tokens < self.total.input_tokens
                    || total.cached_input_tokens < self.total.cached_input_tokens
                    || total.output_tokens < self.total.output_tokens
                    || total.reasoning_output_tokens < self.total.reasoning_output_tokens
                {
                    return;
                }
                let receipt = serde_json::json!({"total": value.pointer("/params/tokenUsage/total"), "last": value.pointer("/params/tokenUsage/last")});
                if self.receipt.as_ref() == Some(&receipt) {
                    return;
                }
                self.receipt = Some(receipt);
                self.total = total;
                // per-response raw receipts own a segment once seen; a late
                // cumulative total for the same responses must not replace or
                // double them.
                if !self.raw_ids.is_empty() {
                    return;
                }
                // snapshots expose only usage not already handed out: a batch
                // answered while sibling calls were outstanding moved its
                // share into `reported`, so a later cumulative for the same
                // thread total must not recharge it.
                let delta = ModelUsage {
                    input_tokens: total
                        .input_tokens
                        .saturating_sub(self.baseline.input_tokens),
                    cached_input_tokens: total
                        .cached_input_tokens
                        .saturating_sub(self.baseline.cached_input_tokens),
                    output_tokens: total
                        .output_tokens
                        .saturating_sub(self.baseline.output_tokens),
                    reasoning_output_tokens: total
                        .reasoning_output_tokens
                        .saturating_sub(self.baseline.reasoning_output_tokens),
                };
                self.usage = Some(unreported_usage(delta, self.reported));
            }
            Some("rawResponse/completed") => {
                // exact per-response usage arrives before the item/tool/call
                // it authorizes. only the current generation counts: the
                // response id dedups repeats, and the turn filter drops stale
                // receipts from an earlier generation.
                if self.completed
                    || value
                        .pointer("/params/turnId")
                        .and_then(serde_json::Value::as_str)
                        != self.turn_id.as_deref()
                {
                    return;
                }
                let Some(response_id) = value
                    .pointer("/params/responseId")
                    .and_then(serde_json::Value::as_str)
                else {
                    return;
                };
                let Some(usage) = value.pointer("/params/usage") else {
                    return;
                };
                if usage.is_null() {
                    return;
                }
                let read = |key: &str| usage.get(key).and_then(serde_json::Value::as_u64);
                let (
                    Some(input_tokens),
                    Some(cached_input_tokens),
                    Some(output_tokens),
                    Some(reasoning_output_tokens),
                ) = (
                    read("inputTokens"),
                    read("cachedInputTokens"),
                    read("outputTokens"),
                    read("reasoningOutputTokens"),
                )
                else {
                    return;
                };
                if !self.raw_ids.insert(response_id.to_string()) {
                    return;
                }
                let sealed = ModelUsage {
                    input_tokens,
                    cached_input_tokens,
                    output_tokens,
                    reasoning_output_tokens,
                };
                self.raw_usage = add_usage(self.raw_usage, sealed);
                // the seal binds every call declared since the previous seal
                // to this exact usage. native declares the whole batch before
                // sealing, then dispatches one call at a time.
                self.sealed_pending
                    .extend(std::mem::take(&mut self.declaring));
                self.usage = Some(unreported_usage(self.raw_usage, self.reported));
            }
            Some("rawResponseItem/completed") => {
                // upstream declares each response call before sealing it. the
                // declaration carries no response id, so it waits for the
                // sealing `rawResponse/completed`. only the current turn
                // counts, and only function calls can become tool calls.
                if self.completed
                    || value
                        .pointer("/params/turnId")
                        .and_then(serde_json::Value::as_str)
                        != self.turn_id.as_deref()
                {
                    return;
                }
                let item = value.pointer("/params/item");
                if item
                    .and_then(|item| item.get("type"))
                    .and_then(serde_json::Value::as_str)
                    != Some("function_call")
                {
                    return;
                }
                let Some(call_id) = item
                    .and_then(|item| item.get("call_id"))
                    .and_then(serde_json::Value::as_str)
                else {
                    return;
                };
                if self
                    .declaring
                    .iter()
                    .chain(self.sealed_pending.iter())
                    .any(|declared| declared.call_id == call_id)
                {
                    return;
                }
                self.declaring.push(DeclaredCodexCall {
                    call_id: call_id.to_string(),
                });
            }
            Some("turn/completed")
                if value
                    .pointer("/params/turn/id")
                    .and_then(serde_json::Value::as_str)
                    == self.turn_id.as_deref() =>
            {
                self.completed = true;
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
struct PendingCodexDynamicToolCall {
    request_id: serde_json::Value,
    turn_id: Option<String>,
    call: CodexDynamicToolCall,
}

const CODEX_DELIVERY_RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

impl CodexDeliveryControl {
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn deliver(
        &self,
        text: &str,
        client_message_id: Option<&str>,
        urgent: bool,
        recover_wake: bool,
    ) -> Result<(), String> {
        self.deliver_with_timeout(
            text,
            client_message_id,
            urgent,
            CODEX_DELIVERY_RESPONSE_TIMEOUT,
            false,
            recover_wake,
        )
    }

    pub(crate) fn deliver_idle(&self, text: &str) -> Result<(), String> {
        self.deliver_with_timeout(
            text,
            None,
            false,
            CODEX_DELIVERY_RESPONSE_TIMEOUT,
            true,
            false,
        )
    }

    fn deliver_with_timeout(
        &self,
        text: &str,
        client_message_id: Option<&str>,
        urgent: bool,
        timeout: Duration,
        idle_only: bool,
        recover_wake: bool,
    ) -> Result<(), String> {
        if !self.is_ready() {
            return Err("codex app-server is still starting".to_string());
        }
        let _serial = self
            .serial
            .lock()
            .map_err(|_| "codex delivery lock is poisoned".to_string())?;
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(CodexDeliveryRequest {
                text: text.to_string(),
                client_message_id: client_message_id.map(str::to_string),
                reply,
                urgent,
                settings: None,
                interrupt_only: false,
                idle_only,
                recover_wake,
            })
            .map_err(|_| "codex app-server relay is not running".to_string())?;
        match received.recv_timeout(timeout) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // the backend answered the thread handshake and then went
                // silent: it holds the relay connection but acks nothing, so
                // every later delivery would funnel into the same dead native
                // path while the session sits idle. stop advertising
                // readiness: the next observed backend frame re-arms it, and
                // until then delivery rides the startup path instead of
                // failing here.
                self.ready.store(false, Ordering::Release);
                Err(format!(
                    "codex app-server did not acknowledge delivery within {timeout:?}"
                ))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err("codex app-server relay stopped before acknowledging the message".to_string())
            }
        }
    }

    /// Cancel the active turn with the provider's own `turn/interrupt`. This is
    /// the only cancellation path for an app-server session: it never falls
    /// back to a PTY escape, and it never starts a turn.
    ///
    /// A successful reply means codex ACCEPTED the interrupt. It is not
    /// evidence the turn stopped; the caller confirms that from the provider's
    /// own terminal record.
    pub fn interrupt_turn(&self) -> Result<(), String> {
        if !self.is_ready() {
            return Err("codex app-server is still starting".to_string());
        }
        let _serial = self
            .serial
            .lock()
            .map_err(|_| "codex delivery lock is poisoned".to_string())?;
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(CodexDeliveryRequest {
                text: String::new(),
                client_message_id: None,
                reply,
                urgent: true,
                settings: None,
                interrupt_only: true,
                idle_only: false,
                recover_wake: false,
            })
            .map_err(|_| "codex app-server relay is not running".to_string())?;
        match received.recv_timeout(CODEX_DELIVERY_RESPONSE_TIMEOUT) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err("codex app-server did not acknowledge the interrupt".to_string())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err("codex app-server relay stopped before acknowledging the interrupt".to_string())
            }
        }
    }

    pub fn update_settings(
        &self,
        model: Option<String>,
        effort: Option<String>,
        service_tier: Option<String>,
    ) -> Result<(), String> {
        if !self.is_ready() {
            return Err("codex app-server is still starting".to_string());
        }
        let _serial = self
            .serial
            .lock()
            .map_err(|_| "codex delivery lock is poisoned".to_string())?;
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(CodexDeliveryRequest {
                text: String::new(),
                client_message_id: None,
                reply,
                urgent: false,
                settings: Some(CodexSettingsUpdate {
                    model,
                    effort,
                    service_tier,
                }),
                interrupt_only: false,
                idle_only: false,
                recover_wake: false,
            })
            .map_err(|_| "codex app-server relay is not running".to_string())?;
        match received.recv_timeout(CODEX_DELIVERY_RESPONSE_TIMEOUT) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(
                "codex app-server did not acknowledge the settings update within 60s".to_string(),
            ),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(
                "codex app-server relay stopped before acknowledging the settings update"
                    .to_string(),
            ),
        }
    }

    pub fn model_api_snapshot(&self) -> Result<CodexModelApiSnapshot, String> {
        self.dynamic_tool_calls
            .lock()
            .map(|state| state.snapshot())
            .map_err(|_| "codex model API lock is poisoned".to_string())
    }

    pub fn complete_dynamic_tool(
        &self,
        call_id: &str,
        output: &str,
        success: bool,
    ) -> Result<(), String> {
        let _serial = self
            .serial
            .lock()
            .map_err(|_| "codex delivery lock is poisoned".to_string())?;
        if !self
            .dynamic_tool_calls
            .lock()
            .map_err(|_| "codex dynamic tool lock is poisoned".to_string())?
            .calls
            .iter()
            .any(|pending| pending.call.call_id == call_id)
        {
            return Err(format!(
                "codex has no pending dynamic tool call `{call_id}`"
            ));
        }
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        self.dynamic_tool_result_tx
            .send(CodexDynamicToolResultRequest {
                call_id: call_id.to_string(),
                output: output.to_string(),
                success,
                reply,
            })
            .map_err(|_| "codex app-server relay is not running".to_string())?;
        match received.recv_timeout(CODEX_DELIVERY_RESPONSE_TIMEOUT) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(
                "codex app-server did not accept the dynamic tool result within 60s".to_string(),
            ),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(
                "codex app-server relay stopped before accepting the dynamic tool result"
                    .to_string(),
            ),
        }
    }

    /// Test double that accepts every delivery. It reports `urgent` alongside
    /// the text so a caller that drops the flag on the way in is visible to a
    /// test rather than silently equivalent to a normal send.
    #[cfg(test)]
    pub(crate) fn test_accepting(
        observed: std::sync::mpsc::SyncSender<(String, Option<String>, bool)>,
    ) -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CodexDeliveryRequest>();
        let (dynamic_tool_result_tx, _dynamic_tool_result_rx) =
            tokio::sync::mpsc::unbounded_channel();
        thread::spawn(move || {
            while let Some(request) = rx.blocking_recv() {
                if request.settings.is_some() {
                    let _ = request.reply.send(Ok(()));
                    continue;
                }
                let _ = observed.send((request.text, request.client_message_id, request.urgent));
                let _ = request.reply.send(Ok(()));
            }
        });
        Self {
            tx,
            dynamic_tool_result_tx,
            dynamic_tool_calls: Arc::new(Mutex::new(CodexModelApiState::default())),
            serial: Arc::new(Mutex::new(())),
            ready: Arc::new(AtomicBool::new(true)),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_starting() -> Self {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<CodexDeliveryRequest>();
        let (dynamic_tool_result_tx, _dynamic_tool_result_rx) =
            tokio::sync::mpsc::unbounded_channel();
        Self {
            tx,
            dynamic_tool_result_tx,
            dynamic_tool_calls: Arc::new(Mutex::new(CodexModelApiState::default())),
            serial: Arc::new(Mutex::new(())),
            ready: Arc::new(AtomicBool::new(false)),
        }
    }
}

struct CodexDeliveryRequest {
    text: String,
    client_message_id: Option<String>,
    reply: std::sync::mpsc::SyncSender<std::result::Result<(), String>>,
    /// Disruptive delivery: stop the active turn before submitting rather than
    /// joining it. Without this the native path silently steered.
    urgent: bool,
    settings: Option<CodexSettingsUpdate>,
    /// Cancellation: stop the active turn and stop there. An interrupt-only
    /// request never becomes a `turn/start`, so a cancel that arrives late
    /// cannot resurrect a conversation.
    interrupt_only: bool,
    idle_only: bool,
    recover_wake: bool,
}

struct CodexSettingsUpdate {
    model: Option<String>,
    effort: Option<String>,
    service_tier: Option<String>,
}

struct CodexDynamicToolResultRequest {
    call_id: String,
    output: String,
    success: bool,
    reply: std::sync::mpsc::SyncSender<std::result::Result<(), String>>,
}

struct CodexRelayControl {
    shutdown: Arc<AtomicBool>,
    delivery_rx: tokio::sync::mpsc::UnboundedReceiver<CodexDeliveryRequest>,
    dynamic_tool_result_rx: tokio::sync::mpsc::UnboundedReceiver<CodexDynamicToolResultRequest>,
    dynamic_tool_calls: Arc<Mutex<CodexModelApiState>>,
    delivery_ready: Arc<AtomicBool>,
    tui_mail: CodexTuiMail,
}

/// Held mailbox rows that ride submitted Codex turns.
///
/// A person typing into the Codex TUI never passes through `tm send`, so the
/// held mail queued for the session (a context-change notice, throttled agent
/// mail) had no way to reach that turn. The relay sees the `turn/start` or
/// `turn/steer` the composer has already accepted, so it appends the mail as one
/// more text item: the TUI's own item is untouched (its `text_elements` byte
/// ranges index into it), and drafts and dialogs never reach this frame.
///
/// The app composer also sends through this relay, as a native request with a
/// client message id. Its own text remains a separate item for row matching.
/// The claim is the one `serve.rs` takes for every other submitted prompt
/// ([`mailbox::claim_ride_along`]): only an entirely held queue rides, so due
/// mail, its order and the idle nudge stay as they are, and the rows are
/// consumed under the recipient's lock so no other consumer can deliver them
/// twice. They go back to the queue when the app-server rejects the request or
/// the relay ends before answering.
struct CodexTuiMail {
    scope: String,
    session_id: String,
    /// rows riding each in-flight TUI request, keyed by its json-rpc id.
    claimed: HashMap<String, Vec<mailbox::Message>>,
}

impl CodexTuiMail {
    fn new(scope: String, session_id: String) -> Self {
        Self {
            scope,
            session_id,
            claimed: HashMap::new(),
        }
    }

    /// Append the session's held mail to a TUI `turn/start` or `turn/steer` for
    /// its own thread, or return the frame unchanged when there is none.
    fn attach(&mut self, frame: String, thread_id: Option<&str>, mail_first: bool) -> String {
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&frame) else {
            return frame;
        };
        if !matches!(
            value.get("method").and_then(serde_json::Value::as_str),
            Some("turn/start" | "turn/steer")
        ) || thread_id.is_none()
            || value
                .pointer("/params/threadId")
                .and_then(serde_json::Value::as_str)
                != thread_id
        {
            return frame;
        }
        let Some(request_id) = value.get("id").map(serde_json::Value::to_string) else {
            return frame;
        };
        let Some(input) = value
            .pointer_mut("/params/input")
            .and_then(serde_json::Value::as_array_mut)
        else {
            return frame;
        };
        // a failed claim must not hold up the person's turn.
        let rows = mailbox::claim_ride_along(
            &self.scope,
            &self.session_id,
            crate::events::now_ms(),
            mailbox::RIDE_ALONG_MARGIN_MS,
        )
        .unwrap_or_default();
        if rows.is_empty() {
            return frame;
        }
        let mail = serde_json::json!({
            "type": "text",
            "text": crate::mail_nudge::mail_nudge_text(
                &rows,
                crate::events::now_ms(),
                crate::control::team_machine_source_ref,
            ),
            "text_elements": [],
        });
        if mail_first {
            // the native activity matcher recognizes the submitted words at
            // the end of the observed prompt and retains the app's row id.
            input.insert(0, mail);
        } else {
            input.push(mail);
        }
        self.claimed.entry(request_id).or_default().extend(rows);
        value.to_string()
    }

    fn attach_app_composer(&mut self, frame: String, thread_id: Option<&str>) -> String {
        let is_composer = serde_json::from_str::<serde_json::Value>(&frame)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/params/clientUserMessageId")
                    .and_then(serde_json::Value::as_str)
                    .map(|id| crate::delivery::is_app_composer_row(Some(id)))
            })
            .unwrap_or(false);
        if is_composer {
            self.attach(frame, thread_id, true)
        } else {
            frame
        }
    }

    /// Settle the rows riding a TUI request when its response arrives. Only a
    /// response can: the app-server numbers its own requests separately, so a
    /// server-initiated request routinely carries an id that collides.
    fn settle(&mut self, frame: &serde_json::Value) {
        if frame.get("method").is_some() {
            return;
        }
        let Some(rows) = frame
            .get("id")
            .and_then(|id| self.claimed.remove(&id.to_string()))
        else {
            return;
        };
        if frame.get("error").is_some() {
            self.restore(&rows);
        }
    }

    fn restore(&self, rows: &[mailbox::Message]) {
        if mailbox::restore_claimed(&self.scope, &self.session_id, rows).is_err() {
            crate::tm_eprintln!(
                "mail riding a rejected turn for {} could not be restored; it is in consumed/",
                self.session_id
            );
        }
    }
}

impl Drop for CodexTuiMail {
    /// the relay ending leaves its in-flight requests unanswered, and the
    /// mail riding them unconfirmed: restore it, and a turn that did land is
    /// at worst read twice.
    fn drop(&mut self) {
        for rows in std::mem::take(&mut self.claimed).into_values() {
            self.restore(&rows);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexDeliveryMethod {
    Start,
    Steer,
    Settings,
    /// `turn/interrupt`, issued only for an urgent send that found an active
    /// turn. It carries no text: on success the same pending delivery is
    /// re-issued as a `Start`, so the message opens a fresh turn instead of
    /// riding the one it just stopped.
    Interrupt,
}

struct PendingCodexDelivery {
    text: String,
    client_message_id: Option<String>,
    reply: std::sync::mpsc::SyncSender<std::result::Result<(), String>>,
    method: CodexDeliveryMethod,
    attempts: u8,
    expected_turn_id: Option<String>,
    settings: Option<CodexSettingsUpdate>,
    interrupt_only: bool,
    recover_wake: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum CodexServerAction {
    Forward,
    Consumed,
    Retry(String),
}

struct CodexDeliveryState {
    initialized: bool,
    v2_capable: bool,
    thread_id: Option<String>,
    /// json-rpc id of the request that opens this tui connection's thread.
    /// other threads can be created over the same app-server connection, but
    /// they belong to model-managed work and must never replace the tui's
    /// delivery target.
    primary_thread_request: Option<String>,
    active_turn_id: Option<String>,
    // request acknowledgements update delivery before native turn edges arrive.
    event_turn_id: Option<String>,
    activity_sink: Option<ActivitySink>,
    model_api: Arc<Mutex<CodexModelApiState>>,
    next_request_id: u64,
    pending: HashMap<String, PendingCodexDelivery>,
    wake_recovery: WakeRecovery,
    ready: Arc<AtomicBool>,
}

impl CodexDeliveryState {
    fn with_ready(ready: Arc<AtomicBool>, activity_sink: Option<ActivitySink>) -> Self {
        Self {
            initialized: false,
            v2_capable: false,
            thread_id: None,
            primary_thread_request: None,
            active_turn_id: None,
            event_turn_id: None,
            activity_sink,
            model_api: Arc::new(Mutex::new(CodexModelApiState::default())),
            next_request_id: 0,
            pending: HashMap::new(),
            wake_recovery: WakeRecovery::default(),
            ready,
        }
    }

    fn publish_ready(&self) {
        let ready = self.initialized && self.v2_capable && self.thread_id.is_some();
        let was_ready = self.ready.swap(ready, Ordering::AcqRel);
        if ready
            && !was_ready
            && let Some(sink) = &self.activity_sink
        {
            sink.mark_native_input_ready();
        }
    }

    fn observe_client_frame(&mut self, value: &serde_json::Value) {
        self.wake_recovery
            .observe_client(value, self.thread_id.as_deref());
        let Some(method) = value.get("method").and_then(serde_json::Value::as_str) else {
            return;
        };
        let was_initialized = self.initialized;
        let was_v2 = self.v2_capable;
        if method == "initialized" {
            self.initialized = true;
        }
        if matches!(
            method,
            "thread/start"
                | "thread/resume"
                | "thread/fork"
                | "turn/start"
                | "turn/steer"
                | "turn/interrupt"
        ) {
            self.v2_capable = true;
        }
        if matches!(method, "thread/start" | "thread/resume" | "thread/fork")
            && self.thread_id.is_none()
            && self.primary_thread_request.is_none()
            && let Some(request_id) = value.get("id")
        {
            self.primary_thread_request = Some(request_id.to_string());
        }
        // Only a startup capability transition can complete readiness from the
        // client side; once an unacked delivery clears `ready`, a TUI client
        // frame must not re-arm it before the backend answers.
        if (!was_initialized && self.initialized) || (!was_v2 && self.v2_capable) {
            self.publish_ready();
        }
    }

    fn observe_server_frame(&mut self, value: &serde_json::Value) {
        // the session's thread comes only from the response to the first
        // thread/start|resume|fork. a codex session running multi-agent v2
        // streams its sub-agent threads' notifications over this same
        // connection, and the app-server refuses direct input to a sub-agent
        // thread, so adopting a thread id from any passing frame pointed
        // delivery at a thread that can never accept it.
        // only a response may consume the tracked id. the app-server numbers
        // its own requests from a separate counter (`next_server_request_id`,
        // an AtomicI64 from 0), so a server-initiated request collides with a
        // client request id as a matter of course. Matching on the id alone
        // let such a request eat the pending thread/start, and the real
        // response then found nothing to satisfy and never set the thread.
        if value.get("method").is_none()
            && (value.get("result").is_some() || value.get("error").is_some())
            && let Some(request_id) = value.get("id").map(serde_json::Value::to_string)
            && self.primary_thread_request.as_deref() == Some(request_id.as_str())
        {
            self.primary_thread_request = None;
            if let Some(thread_id) = value
                .pointer("/result/thread/id")
                .and_then(serde_json::Value::as_str)
            {
                self.thread_id = Some(thread_id.to_string());
            }
        }
        // Turn tracking is per thread for the same reason: a sub-agent's turn
        // is not this session's turn, and steering or interrupting it is wrong.
        if self.frame_is_for_session_thread(value) {
            if let Ok(mut state) = self.model_api.lock() {
                state.observe(value);
            }
            match value.get("method").and_then(serde_json::Value::as_str) {
                Some("turn/started") => {
                    if let Some(turn_id) = value
                        .pointer("/params/turn/id")
                        .and_then(serde_json::Value::as_str)
                    {
                        if self.event_turn_id.as_deref() != Some(turn_id) {
                            if let Some(sink) = &self.activity_sink {
                                if let Some(previous) = self.event_turn_id.as_deref() {
                                    sink.emit_turn_end(
                                        previous,
                                        TurnStatus::Unknown,
                                        CODEX_APP_SERVER_SOURCE,
                                    );
                                }
                                sink.emit_turn_start(
                                    turn_id,
                                    Some(turn_id),
                                    TurnTrigger::UserPrompt,
                                    CODEX_APP_SERVER_SOURCE,
                                );
                            }
                            self.event_turn_id = Some(turn_id.to_string());
                        }
                        self.active_turn_id = Some(turn_id.to_string());
                    }
                }
                Some("error")
                    if value
                        .pointer("/params/willRetry")
                        .and_then(serde_json::Value::as_bool)
                        == Some(false) =>
                {
                    if value
                        .pointer("/params/turnId")
                        .and_then(serde_json::Value::as_str)
                        == self.event_turn_id.as_deref()
                        && let Some(turn_id) = self.event_turn_id.take()
                    {
                        if self.active_turn_id.as_deref() == Some(&turn_id) {
                            self.active_turn_id = None;
                        }
                        if let Some(sink) = &self.activity_sink {
                            emit_codex_turn_failure(sink, &turn_id, value.pointer("/params/error"));
                        }
                    }
                }
                Some("turn/completed") => {
                    let completed = value
                        .pointer("/params/turn/id")
                        .and_then(serde_json::Value::as_str);
                    if completed.is_some() && completed == self.active_turn_id.as_deref() {
                        self.active_turn_id = None;
                    }
                    if completed.is_some()
                        && completed == self.event_turn_id.as_deref()
                        && let Some(turn_id) = self.event_turn_id.take()
                        && let Some(sink) = &self.activity_sink
                    {
                        let status = match value
                            .pointer("/params/turn/status")
                            .and_then(serde_json::Value::as_str)
                        {
                            Some("completed") => TurnStatus::Completed,
                            Some("interrupted") => TurnStatus::Interrupted,
                            Some("failed") => TurnStatus::Errored,
                            _ => TurnStatus::Unknown,
                        };
                        if matches!(status, TurnStatus::Errored) {
                            emit_codex_turn_failure(
                                sink,
                                &turn_id,
                                value.pointer("/params/turn/error"),
                            );
                        } else {
                            sink.emit_turn_end(&turn_id, status, CODEX_APP_SERVER_SOURCE);
                        }
                    }
                }
                _ => {}
            }
        }
        self.publish_ready();
    }

    fn frame_is_for_session_thread(&self, value: &serde_json::Value) -> bool {
        let Some(thread_id) = self.thread_id.as_deref() else {
            return false;
        };
        value
            .pointer("/params/threadId")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|frame_thread| frame_thread == thread_id)
    }

    fn prepare_delivery(&mut self, request: CodexDeliveryRequest) -> Option<String> {
        let unavailable = if !self.initialized {
            Some("codex app-server is not initialized")
        } else if !self.v2_capable {
            Some("codex client does not expose the v2 turn API")
        } else if self.thread_id.is_none() {
            Some("codex app-server has not opened a thread")
        } else {
            None
        };
        if let Some(reason) = unavailable {
            let _ = request.reply.send(Err(reason.to_string()));
            return None;
        }

        if request.idle_only && self.active_turn_id.is_some() {
            let _ = request.reply.send(Err("idle_busy".to_string()));
            return None;
        }

        self.wake_recovery.cancel();
        // Cancellation stops a turn or fails. With no turn running there is
        // nothing to cancel, and starting one would be the opposite of the ask.
        if request.interrupt_only && self.active_turn_id.is_none() {
            let _ = request
                .reply
                .send(Err("no active codex turn to interrupt".to_string()));
            return None;
        }

        // An urgent send must STOP the active turn, not join it. Steering
        // appends to the turn that is already running, which is the opposite of
        // what `send --urgent` means and is why the PTY path interrupts first.
        let method = match (
            request.settings.is_some(),
            self.active_turn_id.is_some(),
            request.urgent,
        ) {
            (true, _, _) => CodexDeliveryMethod::Settings,
            (false, true, true) => CodexDeliveryMethod::Interrupt,
            (false, true, false) => CodexDeliveryMethod::Steer,
            (false, false, _) => CodexDeliveryMethod::Start,
        };
        let pending = PendingCodexDelivery {
            text: request.text,
            client_message_id: request.client_message_id,
            reply: request.reply,
            method,
            attempts: 1,
            expected_turn_id: self.active_turn_id.clone(),
            settings: request.settings,
            interrupt_only: request.interrupt_only,
            recover_wake: request.recover_wake,
        };
        Some(self.insert_request(pending))
    }

    fn insert_request(&mut self, mut pending: PendingCodexDelivery) -> String {
        if pending.method == CodexDeliveryMethod::Start
            && let Ok(mut state) = self.model_api.lock()
        {
            state.resume_segment();
            state.turn_id = None;
            state.raw_ids.clear();
        }
        self.next_request_id += 1;
        let request_id = format!("team-machine-send-{}", self.next_request_id);
        if pending.recover_wake && pending.method == CodexDeliveryMethod::Start {
            let client_id = pending.client_message_id.get_or_insert_with(|| {
                format!("tm-codex-wake:{}", crate::federation::random_hex(12))
            });
            self.wake_recovery.track(&request_id, client_id);
        }
        let thread_id = self.thread_id.as_deref().expect("delivery thread checked");
        // Borrow `pending.text` rather than moving it: an Interrupt re-issues
        // this same pending delivery as a Start once the turn stops, so the
        // text has to survive building this frame.
        let (method, params) = match pending.method {
            CodexDeliveryMethod::Settings => {
                let settings = pending
                    .settings
                    .as_ref()
                    .expect("settings request has values");
                let mut params = serde_json::json!({ "threadId": thread_id });
                let params = params
                    .as_object_mut()
                    .expect("settings params are an object");
                if let Some(model) = settings.model.as_deref() {
                    params.insert("model".to_string(), serde_json::json!(model));
                }
                if let Some(effort) = settings.effort.as_deref() {
                    params.insert("effort".to_string(), serde_json::json!(effort));
                }
                if let Some(service_tier) = settings.service_tier.as_deref() {
                    params.insert("serviceTier".to_string(), serde_json::json!(service_tier));
                }
                (
                    "thread/settings/update",
                    serde_json::Value::Object(params.clone()),
                )
            }
            // turn/interrupt carries {threadId, turnId} and no input at all.
            CodexDeliveryMethod::Interrupt => (
                "turn/interrupt",
                serde_json::json!({
                    "threadId": thread_id,
                    "turnId": pending
                        .expected_turn_id
                        .as_deref()
                        .expect("interrupt delivery has active turn"),
                }),
            ),
            method => {
                let mut params = serde_json::json!({
                    "threadId": thread_id,
                    "input": [{ "type": "text", "text": pending.text.as_str() }]
                });
                if let Some(message_id) = pending.client_message_id.as_deref() {
                    params["clientUserMessageId"] =
                        serde_json::Value::String(message_id.to_string());
                }
                let name = match method {
                    CodexDeliveryMethod::Start => "turn/start",
                    CodexDeliveryMethod::Steer => {
                        params["expectedTurnId"] = serde_json::Value::String(
                            pending
                                .expected_turn_id
                                .clone()
                                .expect("steer delivery has active turn"),
                        );
                        "turn/steer"
                    }
                    CodexDeliveryMethod::Interrupt => unreachable!("handled above"),
                    CodexDeliveryMethod::Settings => unreachable!("handled above"),
                };
                (name, params)
            }
        };
        let line = serde_json::json!({
            "id": request_id,
            "method": method,
            "params": params
        })
        .to_string();
        self.pending.insert(request_id, pending);
        line
    }

    fn handle_server_frame(&mut self, value: &serde_json::Value) -> CodexServerAction {
        let own_thread = self.frame_is_for_session_thread(value);
        if self.wake_recovery.observe_server(value, own_thread) {
            return CodexServerAction::Consumed;
        }
        let Some(request_id) = value.get("id").and_then(serde_json::Value::as_str) else {
            self.observe_server_frame(value);
            return CodexServerAction::Forward;
        };
        let Some(mut pending) = self.pending.remove(request_id) else {
            self.observe_server_frame(value);
            return CodexServerAction::Forward;
        };
        self.publish_ready();

        if value.get("result").is_some() {
            // A successful interrupt has stopped the turn but delivered
            // nothing. Re-issue the same pending delivery as a Start so the
            // urgent message opens a fresh turn; the caller is not told the
            // send succeeded until that Start comes back.
            if pending.method == CodexDeliveryMethod::Interrupt {
                self.active_turn_id = None;
                if pending.interrupt_only {
                    let _ = pending.reply.send(Ok(()));
                    return CodexServerAction::Consumed;
                }
                pending.text = crate::control::urgent_interrupt_notice(&pending.text);
                pending.method = CodexDeliveryMethod::Start;
                pending.expected_turn_id = None;
                pending.attempts += 1;
                return CodexServerAction::Retry(self.insert_request(pending));
            }
            if pending.method == CodexDeliveryMethod::Start
                && let Some(turn_id) = value
                    .pointer("/result/turn/id")
                    .or_else(|| value.pointer("/result/turnId"))
                    .and_then(serde_json::Value::as_str)
            {
                self.active_turn_id = Some(turn_id.to_string());
            }
            let _ = pending.reply.send(Ok(()));
            return CodexServerAction::Consumed;
        }

        let message = value
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("codex app-server rejected the message")
            .to_string();
        // The turn can end between choosing Interrupt and the server handling
        // it. There is then nothing to stop and the right move is simply to
        // start a turn: the urgent message still gets delivered, and it is not
        // riding an active turn, which is the property urgency cares about.
        if pending.method == CodexDeliveryMethod::Interrupt && pending.interrupt_only {
            self.active_turn_id = None;
            let _ = pending.reply.send(Err(message));
            return CodexServerAction::Consumed;
        }
        if pending.method == CodexDeliveryMethod::Interrupt && pending.attempts == 1 {
            self.active_turn_id = None;
            pending.method = CodexDeliveryMethod::Start;
            pending.expected_turn_id = None;
            pending.attempts += 1;
            return CodexServerAction::Retry(self.insert_request(pending));
        }
        if pending.method == CodexDeliveryMethod::Steer && pending.attempts == 1 {
            if message == "no active turn to steer" {
                self.active_turn_id = None;
                pending.method = CodexDeliveryMethod::Start;
                pending.expected_turn_id = None;
                pending.attempts += 1;
                return CodexServerAction::Retry(self.insert_request(pending));
            }
            if message.starts_with("expected active turn id `")
                && let Some((_, actual)) = message.rsplit_once(" but found `")
                && let Some(actual) = actual.strip_suffix('`')
                && !actual.is_empty()
            {
                self.active_turn_id = Some(actual.to_string());
                pending.expected_turn_id = Some(actual.to_string());
                pending.attempts += 1;
                return CodexServerAction::Retry(self.insert_request(pending));
            }
        }
        let _ = pending.reply.send(Err(message));
        CodexServerAction::Consumed
    }

    fn prepare_wake_recovery(
        &mut self,
        now: Instant,
        can_start: impl FnOnce() -> bool,
    ) -> Option<String> {
        if self.active_turn_id.is_some() || !self.pending.is_empty() {
            return None;
        }
        let thread_id = self.thread_id.as_deref()?;
        self.wake_recovery
            .continuation(thread_id, now, can_start, || {
                self.next_request_id += 1;
                format!("team-machine-wake-recover-{}", self.next_request_id)
            })
    }

    fn fail_pending(&mut self, reason: &str) {
        self.ready.store(false, Ordering::Release);
        for (_, pending) in self.pending.drain() {
            let _ = pending.reply.send(Err(reason.to_string()));
        }
    }
}

impl Default for CodexDeliveryState {
    fn default() -> Self {
        Self::with_ready(Arc::new(AtomicBool::new(false)), None)
    }
}

pub struct CodexAppServer {
    /// `unix://<path>` — the value to pass as `codex --remote`.
    remote_url: String,
    socket_path: std::path::PathBuf,
    shutdown: Arc<AtomicBool>,
    native_session_id: Arc<Mutex<Option<String>>>,
    delivery: CodexDeliveryControl,
    handle: Option<thread::JoinHandle<()>>,
}

impl CodexAppServer {
    /// Start the relay for `session_id`: bind the relay unix socket and
    /// spawn the app-server + relay loop on a dedicated tokio runtime in
    /// its own thread. Returns once the socket is bound so the caller can
    /// safely launch `codex --remote <remote_url()>`.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        session_id: &str,
        child_cwd: &std::path::Path,
        provider_env: &std::collections::BTreeMap<String, String>,
        authorization_env: &[(String, std::ffi::OsString)],
        app_server_config_args: Vec<std::ffi::OsString>,
        app_server_permission_profile: Option<String>,
        dynamic_tools: Vec<serde_json::Value>,
        activity_sink: Option<ActivitySink>,
    ) -> Result<Self> {
        let socket_path = crate::paths::codex_relay_socket_path(session_id)?;
        // a stale socket from a crashed prior run would block the bind.
        let _ = std::fs::remove_file(&socket_path);

        let shutdown = Arc::new(AtomicBool::new(false));
        let native_session_id = Arc::new(Mutex::new(None));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let (delivery_tx, delivery_rx) = tokio::sync::mpsc::unbounded_channel();
        let (dynamic_tool_result_tx, dynamic_tool_result_rx) =
            tokio::sync::mpsc::unbounded_channel();
        let dynamic_tool_calls = Arc::new(Mutex::new(CodexModelApiState::default()));
        let delivery_ready = Arc::new(AtomicBool::new(false));

        let thread_socket = socket_path.clone();
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_native_session_id = Arc::clone(&native_session_id);
        let thread_delivery_ready = Arc::clone(&delivery_ready);
        let thread_dynamic_tool_calls = Arc::clone(&dynamic_tool_calls);
        let thread_cwd = child_cwd.to_path_buf();
        let thread_env = provider_env.clone();
        let thread_authorization_env = authorization_env.to_vec();
        let thread_app_server_config_args = app_server_config_args;
        let thread_app_server_permission_profile = app_server_permission_profile;
        // `child_cwd` is the session's own directory, so this resolves to the
        // same scope `run` records. Do not reach for the session record here:
        // the transport starts before `create_record` writes it.
        let scope = crate::scope::resolve(child_cwd);
        let streaming_path = crate::paths::streaming_text_path(&scope, session_id)?;
        let app_server_log_path = crate::paths::codex_app_server_log_path(&scope, session_id)?;
        std::fs::write(&streaming_path, b"")?;
        let tui_mail = CodexTuiMail::new(scope, session_id.to_string());
        let handle = thread::Builder::new()
            .name("codex-relay".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(anyhow::anyhow!(
                            "failed to build codex relay runtime: {err}"
                        )));
                        return;
                    }
                };
                runtime.block_on(relay_main(
                    thread_socket,
                    thread_cwd,
                    thread_env,
                    thread_authorization_env,
                    thread_app_server_config_args,
                    thread_app_server_permission_profile,
                    dynamic_tools,
                    activity_sink,
                    streaming_path,
                    app_server_log_path,
                    thread_native_session_id,
                    thread_shutdown,
                    delivery_rx,
                    dynamic_tool_result_rx,
                    thread_dynamic_tool_calls,
                    thread_delivery_ready,
                    tui_mail,
                    ready_tx,
                ));
            })
            .context("failed to spawn codex relay thread")?;

        // wait for the socket to bind (or fail) before returning.
        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(_) => anyhow::bail!("codex relay thread exited before binding"),
        }

        let remote_url = format!("unix://{}", socket_path.display());
        Ok(CodexAppServer {
            remote_url,
            socket_path,
            shutdown,
            native_session_id,
            delivery: CodexDeliveryControl {
                tx: delivery_tx,
                dynamic_tool_result_tx,
                dynamic_tool_calls,
                serial: Arc::new(Mutex::new(())),
                ready: delivery_ready,
            },
            handle: Some(handle),
        })
    }

    /// The `--remote` endpoint to hand the PTY-wrapped codex TUI.
    pub fn remote_url(&self) -> &str {
        &self.remote_url
    }

    pub fn native_session_id(&self) -> Arc<Mutex<Option<String>>> {
        Arc::clone(&self.native_session_id)
    }

    pub fn delivery_control(&self) -> CodexDeliveryControl {
        self.delivery.clone()
    }

    /// Signal the relay to stop and wait briefly for the worker thread.
    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CodexAppServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// The relay's tokio entry point. Binds the relay socket, signals ready,
/// then accepts the single TUI connection and runs the bidirectional
/// pump.
#[allow(clippy::too_many_arguments)]
async fn relay_main(
    socket_path: std::path::PathBuf,
    child_cwd: PathBuf,
    provider_env: std::collections::BTreeMap<String, String>,
    authorization_env: Vec<(String, std::ffi::OsString)>,
    app_server_config_args: Vec<std::ffi::OsString>,
    app_server_permission_profile: Option<String>,
    dynamic_tools: Vec<serde_json::Value>,
    activity_sink: Option<ActivitySink>,
    streaming_path: PathBuf,
    app_server_log_path: PathBuf,
    native_session_id: Arc<Mutex<Option<String>>>,
    shutdown: Arc<AtomicBool>,
    delivery_rx: tokio::sync::mpsc::UnboundedReceiver<CodexDeliveryRequest>,
    dynamic_tool_result_rx: tokio::sync::mpsc::UnboundedReceiver<CodexDynamicToolResultRequest>,
    dynamic_tool_calls: Arc<Mutex<CodexModelApiState>>,
    delivery_ready: Arc<AtomicBool>,
    tui_mail: CodexTuiMail,
    ready_tx: std::sync::mpsc::Sender<Result<()>>,
) {
    let listener = match UnixListener::bind(&socket_path) {
        Ok(l) => l,
        Err(err) => {
            let _ = ready_tx.send(Err(anyhow::anyhow!(
                "failed to bind codex relay socket {}: {err}",
                socket_path.display()
            )));
            return;
        }
    };
    // socket is bound, so `tm _session` may now launch the codex TUI.
    let _ = ready_tx.send(Ok(()));

    // accept the single TUI connection (the codex --remote process).
    // poll with a short timeout so a never-connecting TUI doesn't pin the
    // thread past shutdown.
    let tui = loop {
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        match tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept()).await {
            Ok(Ok((stream, _))) => break stream,
            Ok(Err(_)) => return,
            Err(_) => continue, // timeout — re-check shutdown
        }
    };

    if let Err(err) = run_relay(
        tui,
        child_cwd,
        provider_env,
        authorization_env,
        app_server_config_args,
        app_server_permission_profile,
        dynamic_tools,
        activity_sink,
        streaming_path,
        app_server_log_path,
        native_session_id,
        CodexRelayControl {
            shutdown,
            delivery_rx,
            dynamic_tool_result_rx,
            dynamic_tool_calls,
            delivery_ready,
            tui_mail,
        },
    )
    .await
    {
        crate::tm_eprintln!("codex relay ended: {err:#}");
    }
}

/// Publishes the first Codex delta as it arrives, then coalesces subsequent
/// deltas at a 200 ms cadence.
struct CodexStreamingText {
    path: PathBuf,
    item_id: Option<String>,
    turn_id: Option<String>,
    pending: String,
    sent_bytes: usize,
}

impl CodexStreamingText {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            item_id: None,
            turn_id: None,
            pending: String::new(),
            sent_bytes: 0,
        }
    }

    fn handle_server_frame(&mut self, value: &serde_json::Value) {
        match value.get("method").and_then(serde_json::Value::as_str) {
            Some("item/agentMessage/delta") => {
                let Some(item_id) = value
                    .pointer("/params/itemId")
                    .and_then(serde_json::Value::as_str)
                else {
                    return;
                };
                let Some(turn_id) = value
                    .pointer("/params/turnId")
                    .and_then(serde_json::Value::as_str)
                else {
                    return;
                };
                let Some(delta) = value
                    .pointer("/params/delta")
                    .and_then(serde_json::Value::as_str)
                else {
                    return;
                };
                if self.item_id.as_deref() != Some(item_id)
                    || self.turn_id.as_deref() != Some(turn_id)
                {
                    self.item_id = Some(item_id.to_string());
                    self.turn_id = Some(turn_id.to_string());
                    self.pending.clear();
                    self.sent_bytes = 0;
                }
                self.pending.push_str(delta);
                if self.sent_bytes == 0 {
                    self.flush();
                }
            }
            Some("item/completed") => {
                let completed_id = value
                    .pointer("/params/item/id")
                    .and_then(serde_json::Value::as_str);
                if completed_id.is_some() && completed_id == self.item_id.as_deref() {
                    self.flush();
                    self.clear();
                }
            }
            // a subsequent tool start ends the draft. tool completions may
            // still arrive for calls started before the assistant message.
            Some("item/started")
                if value
                    .pointer("/params/item/type")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|kind| !matches!(kind, "agentMessage" | "reasoning"))
                    && value
                        .pointer("/params/turnId")
                        .and_then(serde_json::Value::as_str)
                        == self.turn_id.as_deref() =>
            {
                self.clear();
            }
            Some("turn/started") => self.clear(),
            Some("turn/completed")
                if value
                    .pointer("/params/turn/id")
                    .and_then(serde_json::Value::as_str)
                    == self.turn_id.as_deref() =>
            {
                self.clear();
            }
            Some("error")
                if value
                    .pointer("/params/willRetry")
                    .and_then(serde_json::Value::as_bool)
                    == Some(false) =>
            {
                self.clear();
            }
            _ => {}
        }
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let turn_id = (self.sent_bytes == 0)
            .then_some(self.turn_id.as_deref())
            .flatten();
        if super::streaming_text::append(&self.path, self.sent_bytes, &self.pending, turn_id)
            .is_ok()
        {
            self.sent_bytes += self.pending.len();
            self.pending.clear();
        }
    }

    fn clear(&mut self) {
        self.item_id = None;
        self.turn_id = None;
        self.pending.clear();
        self.sent_bytes = 0;
        let _ = std::fs::remove_file(&self.path);
    }
}

// the first turn must wait for native history acceptance. this request belongs
// to the relay, so its acknowledgement never reaches the tui delivery state.
#[derive(Default)]
struct CodexHistorySeed {
    items: Vec<serde_json::Value>,
    pending_turn: Option<serde_json::Value>,
}

impl CodexHistorySeed {
    const REQUEST_ID: &str = "tm-model-api-history";

    fn client_frame(&mut self, line: &str, primary_thread: Option<&str>) -> Result<String> {
        if self.items.is_empty() {
            return Ok(line.to_string());
        }
        let value: serde_json::Value = serde_json::from_str(line)?;
        if value["method"] == "initialize" {
            let mut value = value;
            value["params"]["capabilities"]["experimentalApi"] = serde_json::json!(true);
            return Ok(value.to_string());
        }
        if value["method"] != "turn/start"
            || value
                .pointer("/params/threadId")
                .and_then(serde_json::Value::as_str)
                != primary_thread
        {
            return Ok(line.to_string());
        }
        anyhow::ensure!(
            self.pending_turn.is_none(),
            "history import is already pending"
        );
        let thread_id = value
            .pointer("/params/threadId")
            .and_then(serde_json::Value::as_str)
            .context("initial Codex turn has no thread id")?;
        let request = serde_json::json!({
            "id": Self::REQUEST_ID, "method": "thread/inject_items",
            "params": {"threadId": thread_id, "items": self.items},
        });
        self.pending_turn = Some(value);
        Ok(request.to_string())
    }

    fn server_frame(&mut self, value: &serde_json::Value) -> Result<Option<String>> {
        if value["id"] != Self::REQUEST_ID {
            return Ok(None);
        }
        anyhow::ensure!(
            value.get("error").is_none() && value.get("result").is_some(),
            "Codex refused model-api history: {value}"
        );
        let turn = self
            .pending_turn
            .take()
            .context("unexpected Codex history acknowledgement")?;
        self.items.clear();
        Ok(Some(turn.to_string()))
    }
}

fn inject_model_api_dynamic_tools(line: &str, dynamic_tools: &[serde_json::Value]) -> String {
    if dynamic_tools.is_empty() {
        return line.to_string();
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(line) else {
        return line.to_string();
    };
    match value.get("method").and_then(serde_json::Value::as_str) {
        Some("initialize") => {
            if !value
                .pointer("/params/capabilities")
                .is_some_and(serde_json::Value::is_object)
            {
                value["params"]["capabilities"] = serde_json::json!({});
            }
            value["params"]["capabilities"]["experimentalApi"] = serde_json::Value::Bool(true);
        }
        Some("thread/start") => {
            if value
                .pointer("/params/threadSource")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|source| source != "user")
            {
                return line.to_string();
            }
            value["params"]["dynamicTools"] = serde_json::Value::Array(dynamic_tools.to_vec());
            // per-response raw receipts carry this thread's exact usage
            // before the client tool call. opt isolated model-api threads in
            // so an API segment never waits for the post-tool cumulative.
            value["params"]["experimentalRawEvents"] = serde_json::Value::Bool(true);
            // positive receipt: without this line in the session log, a model
            // turn that ran with caller-declared API tools cannot be told apart
            // from one whose thread/start never carried them.
            crate::note!(
                "codex thread/start frame injected {} provider API tool(s)",
                dynamic_tools.len()
            );
        }
        _ => return line.to_string(),
    }
    value.to_string()
}

fn model_api_codex_config(args: &[std::ffi::OsString]) -> Result<serde_json::Value> {
    let mut config = serde_json::json!({});
    let mut args = args.iter().map(|arg| arg.to_string_lossy());
    while let Some(arg) = args.next() {
        let (option, inline) = if let Some(value) = arg.strip_prefix("--config=") {
            ("-c", Some(value))
        } else if let Some(value) = arg.strip_prefix("-c").filter(|value| !value.is_empty()) {
            ("-c", Some(value))
        } else if let Some(value) = arg.strip_prefix("--disable=") {
            ("--disable", Some(value))
        } else if let Some(value) = arg.strip_prefix("--enable=") {
            ("--enable", Some(value))
        } else {
            (arg.as_ref(), None)
        };
        if !matches!(option, "-c" | "--config" | "--disable" | "--enable") {
            continue;
        }
        let next = inline
            .map(str::to_owned)
            .or_else(|| args.next().map(|value| value.into_owned()))
            .context("Codex API configuration option has no value")?;
        let (key, value) = if matches!(option, "--disable" | "--enable") {
            (
                format!("features.{next}"),
                serde_json::json!(option == "--enable"),
            )
        } else {
            let (key, raw) = next
                .split_once('=')
                .context("Codex API configuration has no key")?;
            let value: toml::Table = toml::from_str(&format!("value={raw}"))
                .with_context(|| format!("parse Codex API configuration `{key}`"))?;
            (key.to_string(), serde_json::to_value(&value["value"])?)
        };
        config[key] = value;
    }
    Ok(config)
}

fn enforce_model_api_codex_config(
    line: &str,
    config: Option<&serde_json::Value>,
    instructions: Option<&serde_json::Value>,
) -> Result<String> {
    let Some(config) = config else {
        return Ok(line.to_string());
    };
    let mut frame: serde_json::Value = serde_json::from_str(line)?;
    if frame["method"] != "thread/start" {
        return Ok(line.to_string());
    }
    let overrides = config
        .as_object()
        .context("Codex API configuration must be an object")?;
    if !frame["params"]["config"].is_object() {
        frame["params"]["config"] = serde_json::json!({});
    }
    let target = frame["params"]["config"].as_object_mut().unwrap();
    // codex thread/start config replaces backend cli overrides. flatten the
    // incoming feature table so dotted launch keys have one authoritative value.
    if let Some(serde_json::Value::Object(features)) = target.remove("features") {
        for (key, value) in features {
            target.insert(format!("features.{key}"), value);
        }
    }
    target.extend(overrides.clone());
    if frame
        .pointer("/params/threadSource")
        .and_then(serde_json::Value::as_str)
        .is_none_or(|source| source == "user")
        && let Some(instructions) = instructions
    {
        frame["params"]["baseInstructions"] = instructions["baseInstructions"].clone();
        frame["params"]["developerInstructions"] = instructions["developerInstructions"].clone();
    }
    Ok(frame.to_string())
}

fn enforce_resumable_codex_history(line: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(line) else {
        return line.to_string();
    };
    if value.get("method").and_then(serde_json::Value::as_str) != Some("thread/start") {
        return line.to_string();
    }
    let Some(params) = value
        .get_mut("params")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return line.to_string();
    };
    params.insert(
        "historyMode".to_string(),
        serde_json::Value::String("legacy".to_string()),
    );
    value.to_string()
}

fn capture_model_api_dynamic_tool_call(
    value: &serde_json::Value,
    calls: &Arc<Mutex<CodexModelApiState>>,
) -> Option<(CodexDynamicToolCall, bool)> {
    if value.get("method").and_then(serde_json::Value::as_str) != Some("item/tool/call") {
        return None;
    }
    let request_id = value.get("id").cloned()?;
    let call_id = value
        .pointer("/params/callId")
        .and_then(serde_json::Value::as_str)?;
    let name = value
        .pointer("/params/tool")
        .and_then(serde_json::Value::as_str)?;
    let arguments = value
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let Ok(mut state) = calls.lock() else {
        return None;
    };
    let calls = &mut state.calls;
    if let Some(existing) = calls.iter().find(|pending| pending.call.call_id == call_id) {
        return Some((existing.call.clone(), false));
    }
    let call = CodexDynamicToolCall {
        call_id: call_id.to_string(),
        name: name.to_string(),
        arguments,
    };
    calls.push(PendingCodexDynamicToolCall {
        request_id,
        turn_id: value
            .pointer("/params/turnId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        call: call.clone(),
    });
    // a raw per-response receipt may already authorize this generation: it
    // arrives before the item/tool/call. keep it.
    Some((call, true))
}

/// Drop the dynamic tool calls belonging to a turn the provider has reported
/// finished. Entries are otherwise removed only when a result is delivered, so
/// a turn that ended with a call still parked would leave that call listed
/// forever and an OpenAI client would keep being handed a call whose turn is
/// gone. Only the finished turn's entries go; another turn's stay.
fn expire_model_api_dynamic_tool_calls(
    value: &serde_json::Value,
    calls: &Arc<Mutex<CodexModelApiState>>,
) {
    if value.get("method").and_then(serde_json::Value::as_str) != Some("turn/completed") {
        return;
    }
    let Some(turn_id) = value
        .pointer("/params/turn/id")
        .and_then(serde_json::Value::as_str)
    else {
        return;
    };
    let Ok(mut state) = calls.lock() else {
        return;
    };
    state
        .calls
        .retain(|pending| pending.turn_id.as_deref() != Some(turn_id));
}

fn model_api_dynamic_tool_result(
    request: &CodexDynamicToolResultRequest,
    calls: &Arc<Mutex<CodexModelApiState>>,
) -> Result<(String, CodexDynamicToolCall, Option<String>), String> {
    let mut state = calls
        .lock()
        .map_err(|_| "codex dynamic tool lock is poisoned".to_string())?;
    let Some(index) = state
        .calls
        .iter()
        .position(|pending| pending.call.call_id == request.call_id)
    else {
        return Err(format!(
            "codex has no pending dynamic tool call `{}`",
            request.call_id
        ));
    };
    let pending = state.calls.remove(index);
    let call = pending.call;
    let turn_id = pending.turn_id;
    state
        .sealed_pending
        .retain(|declared| declared.call_id != request.call_id);
    // the segment closes only once every captured call is answered and every
    // sealed declaration with it. native dispatches one call at a time, so
    // an early delivery must spend its batch's usage without closing: the
    // next batch then exposes only new receipts, as an explicit zero when
    // none arrived, instead of charging this receipt twice.
    if state.calls.is_empty() && state.sealed_pending.is_empty() {
        state.resume_segment();
    } else if let Some(current) = state.usage {
        state.reported = add_usage(state.reported, current);
        state.usage = Some(ModelUsage::default());
    }
    let line = serde_json::json!({
        "id": pending.request_id,
        "result": {
            "contentItems": [{"type": "inputText", "text": request.output}],
            "success": request.success,
        }
    })
    .to_string();
    Ok((line, call, turn_id))
}

/// Run the bidirectional relay between the TUI websocket and the
/// app-server stdio child, parsing every server frame for activity.
fn codex_app_server_command(
    child_cwd: &std::path::Path,
    provider_env: &std::collections::BTreeMap<String, String>,
    authorization_env: &[(String, std::ffi::OsString)],
    app_server_config_args: &[std::ffi::OsString],
) -> TokioCommand {
    // the session PATH below carries mise's shims first for tool shells, and
    // `codex` has a shim too: resolve the backend binary past the shims, or
    // the relay would run the shim instead of the provider binary.
    let exe = authorization_env
        .iter()
        .rfind(|(key, _)| key == "PATH")
        .and_then(|(_, path)| {
            crate::process_env::find_on_path(
                std::ffi::OsStr::new("codex"),
                path,
                crate::process_env::mise_shims_dir().as_deref(),
                child_cwd,
            )
        })
        .map(|found| found.into_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("codex"));
    let mut command = TokioCommand::new(exe);
    command
        // config overrides are global Codex options. Put them before the
        // subcommand so the remote backend applies the same process policy as
        // the TUI.
        .args(app_server_config_args)
        .arg("app-server")
        .arg("--listen")
        .arg("stdio://")
        .current_dir(child_cwd)
        // the relay owns this backend process. A normal terminal invocation of
        // `tm session resume` still has the setup-shell Codex shim on PATH; without
        // the sentinel, `codex app-server` re-enters `tm _session`, whose
        // headless PTY never forwards the relay's stdio requests. The remote TUI
        // then reports that it cannot connect even though the Unix socket bound.
        .env(crate::headless_cli::NO_WRAP_ENV, "1")
        .envs(provider_env)
        // session authorization is authoritative and must replace stale
        // provider defaults.
        .envs(authorization_env.iter().map(|(key, value)| (key, value)))
        // `tm run` makes its short-lived wrapper independent from the caller.
        // the backend belongs to the session the wrapper created, just like
        // the pty child, so it must not inherit that exemption from cleanup.
        .env_remove(crate::process_env::PROCESS_LIFETIME_ENV);
    command.kill_on_drop(true);
    command
}

#[allow(clippy::too_many_arguments)]
async fn run_relay(
    tui_stream: tokio::net::UnixStream,
    child_cwd: PathBuf,
    provider_env: std::collections::BTreeMap<String, String>,
    authorization_env: Vec<(String, std::ffi::OsString)>,
    app_server_config_args: Vec<std::ffi::OsString>,
    app_server_permission_profile: Option<String>,
    dynamic_tools: Vec<serde_json::Value>,
    activity_sink: Option<ActivitySink>,
    streaming_path: PathBuf,
    app_server_log_path: PathBuf,
    native_session_id: Arc<Mutex<Option<String>>>,
    control: CodexRelayControl,
) -> Result<()> {
    let CodexRelayControl {
        shutdown,
        mut delivery_rx,
        mut dynamic_tool_result_rx,
        dynamic_tool_calls,
        delivery_ready,
        mut tui_mail,
    } = control;
    // websocket-accept the codex TUI. `codex --remote unix://` opens with
    // a `GET /rpc HTTP/1.1` upgrade — `accept_async` completes the
    // handshake regardless of path.
    let ws = tokio_tungstenite::accept_async(tui_stream)
        .await
        .context("websocket handshake with codex TUI failed")?;
    let (mut ws_tx, mut ws_rx) = ws.split();

    // spawn the real codex backend as a stdio child. its stderr does not flow
    // through the remote tui, so persist it beside the session logs. otherwise
    // an expired login looks like a transport timeout with no causal evidence.
    let app_server_stderr = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&app_server_log_path)
        .with_context(|| format!("open {}", app_server_log_path.display()))?;
    let model_api_config = std::env::var_os("TM_MODEL_API_ISOLATED")
        .map(|_| model_api_codex_config(&app_server_config_args))
        .transpose()?;
    let model_api_instructions = std::env::var_os(MODEL_API_INSTRUCTIONS_ENV)
        .map(|path| -> Result<serde_json::Value> {
            Ok(serde_json::from_slice(&std::fs::read(path)?)?)
        })
        .transpose()?;
    let mut command = codex_app_server_command(
        &child_cwd,
        &provider_env,
        &authorization_env,
        &app_server_config_args,
    );
    // the backend runs Codex's tools, so it gets the session's computer-use
    // decision exactly as the TUI does in `_session-child` (src/tcc.rs).
    let credential = |name: &str| {
        authorization_env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    if !crate::tcc::session_may_use_computer(&credential("TM_SESSION"), &credential("TM_TOKEN"))
        && !crate::tcc::responsible_is_agent()
    {
        crate::tcc::disclaim_on_exec(command.as_std_mut())?;
    }
    let mut history_seed = CodexHistorySeed {
        items: std::env::var_os(MODEL_API_HISTORY_ENV)
            .map(|path| -> Result<Vec<serde_json::Value>> {
                Ok(serde_json::from_slice(&std::fs::read(path)?)?)
            })
            .transpose()?
            .unwrap_or_default(),
        pending_turn: None,
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(app_server_stderr))
        .spawn()
        .context("failed to spawn `codex app-server`")?;

    let mut child_stdin = child.stdin.take().context("codex app-server stdin")?;
    let child_stdout = child.stdout.take().context("codex app-server stdout")?;
    let mut child_lines = TokioBufReader::new(child_stdout).lines();

    let mut streaming = CodexStreamingText::new(streaming_path);
    let model_api_names = model_api_tool_names(&dynamic_tools);
    let mut delivery = CodexDeliveryState::with_ready(delivery_ready, activity_sink.clone());
    delivery.model_api = Arc::clone(&dynamic_tool_calls);
    let mut flush = tokio::time::interval(Duration::from_millis(200));
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        tokio::select! {
            // TUI → app-server: forward client frames into child stdin.
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let text = enforce_model_api_codex_config(&text, model_api_config.as_ref(), model_api_instructions.as_ref())?;
                        let text = enforce_resumable_codex_history(&text);
                        let text = inject_model_api_dynamic_tools(&text, &dynamic_tools);
                        let text = enforce_codex_permission_profile(
                            &text,
                            app_server_permission_profile.as_deref(),
                        );
                        let text = tui_mail.attach(text, delivery.thread_id.as_deref(), false);
                        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                            delivery.observe_client_frame(&value);
                        }
                        let text = history_seed.client_frame(&text, delivery.thread_id.as_deref())?;
                        child_stdin.write_all(text.as_bytes()).await?;
                        child_stdin.write_all(b"\n").await?;
                        child_stdin.flush().await?;
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Ok(text) = std::str::from_utf8(&bytes) {
                            let text = enforce_model_api_codex_config(text, model_api_config.as_ref(), model_api_instructions.as_ref())?;
                            let text = enforce_resumable_codex_history(&text);
                            let text = inject_model_api_dynamic_tools(&text, &dynamic_tools);
                            let text = enforce_codex_permission_profile(
                                &text,
                                app_server_permission_profile.as_deref(),
                            );
                            let text = tui_mail.attach(text, delivery.thread_id.as_deref(), false);
                            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                                delivery.observe_client_frame(&value);
                            }
                            let text = history_seed.client_frame(&text, delivery.thread_id.as_deref())?;
                            child_stdin.write_all(text.as_bytes()).await?;
                        } else {
                            child_stdin.write_all(&bytes).await?;
                        }
                        child_stdin.write_all(b"\n").await?;
                        child_stdin.flush().await?;
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = ws_tx.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {} // pong / frame — nothing to relay
                    Some(Err(_)) => break,
                }
            }
            // app-server → TUI: forward server frames, and tee them to
            // the activity decoder.
            line = child_lines.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                            tui_mail.settle(&value);
                            if let Some(turn) = history_seed.server_frame(&value)? {
                                child_stdin.write_all(turn.as_bytes()).await?;
                                child_stdin.write_all(b"\n").await?;
                                child_stdin.flush().await?;
                                continue;
                            }
                            match delivery.handle_server_frame(&value) {
                                CodexServerAction::Consumed => continue,
                                CodexServerAction::Retry(retry) => {
                                    let retry = tui_mail.attach_app_composer(retry, delivery.thread_id.as_deref());
                                    let retry = history_seed.client_frame(&retry, delivery.thread_id.as_deref())?;
                                    child_stdin.write_all(retry.as_bytes()).await?;
                                    child_stdin.write_all(b"\n").await?;
                                    child_stdin.flush().await?;
                                    continue;
                                }
                                CodexServerAction::Forward => {}
                            }
                            if delivery.frame_is_for_session_thread(&value) {
                                streaming.handle_server_frame(&value);
                                if !dynamic_tools.is_empty() {
                                    expire_model_api_dynamic_tool_calls(&value, &dynamic_tool_calls);
                                }
                            }
                            // the relay owns exactly the caller-catalog names. any
                            // other native tool rides its original path so the
                            // journal projects it once with arguments intact.
                            if !dynamic_tools.is_empty()
                                && delivery.frame_is_for_session_thread(&value)
                                && value.pointer("/params/turnId").and_then(serde_json::Value::as_str) == delivery.active_turn_id.as_deref()
                                && value.pointer("/params/tool").and_then(serde_json::Value::as_str).is_some_and(|tool| model_api_names.contains(tool))
                                && let Some((call, inserted)) = capture_model_api_dynamic_tool_call(
                                    &value,
                                    &dynamic_tool_calls,
                                )
                            {
                                if inserted && let Some(sink) = &activity_sink {
                                    sink.emit_with(
                                        Activity::ToolCall {
                                            call_id: Some(call.call_id.clone()),
                                            tool: call.name,
                                            args_preview: super::args_preview(&call.arguments.to_string()),
                                            status: ToolStatus::Running,
                                            result: None,
                                        },
                                        CODEX_DYNAMIC_TOOL_SOURCE,
                                        Confidence::Exact,
                                        value.pointer("/params/turnId").and_then(serde_json::Value::as_str),
                                    );
                                }
                                continue;
                            }
                            if let Some(thread_id) = delivery.thread_id.as_deref()
                                && let Ok(mut current) = native_session_id.lock()
                            {
                                *current = Some(thread_id.to_string());
                            }
                        } else {
                            delivery.wake_recovery.cancel();
                        }
                        if ws_tx.send(Message::Text(line.into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,   // app-server exited
                    Err(_) => break,
                }
            }
            request = delivery_rx.recv(), if !delivery.wake_recovery.awaiting_start(Instant::now()) => {
                let Some(request) = request else {
                    break;
                };
                if let Some(line) = delivery.prepare_delivery(request) {
                    let line = tui_mail.attach_app_composer(line, delivery.thread_id.as_deref());
                    let line = history_seed.client_frame(&line, delivery.thread_id.as_deref())?;
                    child_stdin.write_all(line.as_bytes()).await?;
                    child_stdin.write_all(b"\n").await?;
                    child_stdin.flush().await?;
                }
            }
            request = dynamic_tool_result_rx.recv() => {
                let Some(request) = request else {
                    break;
                };
                match model_api_dynamic_tool_result(&request, &dynamic_tool_calls) {
                    Ok((line, call, turn_id)) => {
                        child_stdin.write_all(line.as_bytes()).await?;
                        child_stdin.write_all(b"\n").await?;
                        child_stdin.flush().await?;
                        if let Some(sink) = &activity_sink {
                            sink.emit_with(
                                Activity::ToolCall {
                                    call_id: Some(call.call_id.clone()),
                                    tool: call.name,
                                    args_preview: super::args_preview(&call.arguments.to_string()),
                                    status: ToolStatus::Done,
                                    result: Some(if request.success {
                                        ToolResult::Ok { exit_code: None }
                                    } else {
                                        ToolResult::Error {
                                            exit_code: None,
                                            message: Some(request.output.clone()),
                                        }
                                    }),
                                },
                                CODEX_DYNAMIC_TOOL_SOURCE,
                                Confidence::Exact,
                                turn_id.as_deref(),
                            );
                        }
                        let _ = request.reply.send(Ok(()));
                    }
                    Err(error) => {
                        let _ = request.reply.send(Err(error));
                    }
                }
            }
            _ = flush.tick() => {
                streaming.flush();
                if let Some(line) = delivery.prepare_wake_recovery(Instant::now(), || {
                    crate::session::load_record(&tui_mail.session_id)
                        .and_then(|record| crate::pause::is_paused(&record))
                        .is_ok_and(|paused| !paused)
                }) {
                    child_stdin.write_all(line.as_bytes()).await?;
                    child_stdin.write_all(b"\n").await?;
                    child_stdin.flush().await?;
                }
            }
        }
    }

    streaming.flush();
    streaming.clear();
    if let Some(turn_id) = delivery.event_turn_id.take()
        && let Some(sink) = &activity_sink
    {
        sink.emit_turn_end(&turn_id, TurnStatus::Unknown, CODEX_APP_SERVER_SOURCE);
    }
    delivery.fail_pending("codex app-server relay stopped before acknowledging the message");
    let _ = ws_tx.send(Message::Close(None)).await;
    let _ = child.start_kill();
    let _ = child.wait().await;
    Ok(())
}

fn enforce_codex_permission_profile(line: &str, permission_profile: Option<&str>) -> String {
    let Some(permission_profile) = permission_profile else {
        return line.to_string();
    };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(line) else {
        return line.to_string();
    };
    let sandbox_field = match value.get("method").and_then(serde_json::Value::as_str) {
        Some("thread/start" | "thread/resume" | "thread/fork") => "sandbox",
        Some("thread/settings/update" | "turn/start") => "sandboxPolicy",
        _ => return line.to_string(),
    };
    let Some(params) = value
        .get_mut("params")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return line.to_string();
    };
    params.remove(sandbox_field);
    params.insert(
        "permissions".to_string(),
        serde_json::Value::String(permission_profile.to_string()),
    );
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{Activity, FileChangeKind, QuestionOption};
    use crate::events::{self, EventLog};
    use std::fs;

    #[cfg(unix)]
    #[tokio::test]
    async fn relay_turn_failures_survive_journal_completion_without_quota_wedging() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
        let fake_bin = dir.path().join("bin");
        fs::create_dir(&fake_bin).unwrap();
        let fake_codex = fake_bin.join("codex");
        fs::write(&fake_codex, r#"#!/usr/bin/env python3
import json, sys
def emit(value):
    print(json.dumps(value), flush=True)
for line in sys.stdin:
    request = json.loads(line)
    method = request.get('method')
    if method == 'thread/start':
        emit({'id': request['id'], 'result': {'thread': {'id': 'primary'}}})
    elif method == 'turn/start':
        turn = request['params']['fixtureTurn']
        emit({'id': request['id'], 'result': {'turn': {'id': turn}}})
        emit({'method': 'turn/started', 'params': {'threadId': 'primary', 'turn': {'id': turn, 'status': 'inProgress', 'items': []}}})
        if turn == 'retry':
            emit({'method': 'error', 'params': {'threadId': 'primary', 'turnId': turn, 'willRetry': True, 'error': {'message': 'Selected model is at capacity. Please try a different model.', 'codexErrorInfo': 'serverOverloaded'}}})
        if turn == 'policy':
            emit({'method': 'error', 'params': {'threadId': 'other', 'turnId': turn, 'willRetry': False, 'error': {'message': 'another thread failed'}}})
            emit({'method': 'error', 'params': {'threadId': 'primary', 'turnId': turn, 'willRetry': False, 'error': {'message': 'This content can’t be shown. We take extra care with some cybersecurity requests.', 'codexErrorInfo': 'cyberPolicy'}}})
        if turn == 'quote':
            emit({'method': 'item/agentMessage/delta', 'params': {'threadId': 'primary', 'turnId': turn, 'itemId': 'quote', 'delta': 'This content can’t be shown. Selected model is at capacity.'}})
        if turn in ('wrong-thread', 'wrong-turn', 'retry-quota'):
            emit({'method': 'error', 'params': {'threadId': 'other' if turn == 'wrong-thread' else 'primary', 'turnId': 'other-turn' if turn == 'wrong-turn' else turn, 'willRetry': turn == 'retry-quota', 'error': {'message': 'request refused', 'codexErrorInfo': 'usageLimitExceeded'}}})
        if turn == 'usage':
            emit({'method': 'error', 'params': {'threadId': 'primary', 'turnId': turn, 'willRetry': False, 'error': {'message': 'request refused', 'codexErrorInfo': 'usageLimitExceeded'}}})
        error = None
        if turn in ('usage', 'rate', 'budget'):
            error = {'message': 'request refused', 'codexErrorInfo': {'usage': 'usageLimitExceeded', 'rate': 'rateLimitExceeded', 'budget': 'sessionBudgetExceeded'}[turn]}
        elif turn == 'policy':
            error = {'message': 'This content can’t be shown. We take extra care with some cybersecurity requests.', 'codexErrorInfo': 'cyberPolicy'}
        elif turn == 'capacity':
            error = {'message': 'Selected model is at capacity. Please try a different model.', 'codexErrorInfo': 'serverOverloaded'}
        emit({'method': 'turn/completed', 'params': {'threadId': 'primary', 'turn': {'id': turn, 'status': 'failed' if error else 'completed', 'error': error, 'items': []}}})
"#).unwrap();
        fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755)).unwrap();
        let events_path = dir.path().join("events.jsonl");
        let log = EventLog::create(events_path.clone()).unwrap();
        let state = Arc::new(crate::state::StateMachine::new(
            crate::harness::Harness::Codex,
            log.clone(),
        ));
        let sink = ActivitySink::with_state_machine(log, Arc::clone(&state));
        let relay = CodexAppServer::start(
            "ab-refusal",
            dir.path(),
            &std::collections::BTreeMap::from([(
                "PATH".into(),
                format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap(),),
            )]),
            &[],
            Vec::new(),
            None,
            Vec::new(),
            Some(sink.clone()),
        )
        .unwrap();
        let socket = crate::paths::codex_relay_socket_path("ab-refusal").unwrap();
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async("ws://localhost/rpc", stream)
            .await
            .unwrap();
        ws.send(Message::Text(
            serde_json::json!({
                "id": 1, "method": "thread/start", "params": {},
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        ws.next().await.unwrap().unwrap();
        let mut journal = CodexSessionLogState::new("ab-refusal".into());
        for (index, turn) in [
            "retry",
            "policy",
            "capacity",
            "quote",
            "wrong-thread",
            "wrong-turn",
            "retry-quota",
            "budget",
            "usage",
            "rate",
        ]
        .into_iter()
        .enumerate()
        {
            let mut saw_retry = false;
            ws.send(Message::Text(
                serde_json::json!({
                    "id": index + 2, "method": "turn/start", "params": {"fixtureTurn": turn},
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            loop {
                let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let value: serde_json::Value =
                    serde_json::from_str(frame.to_text().unwrap()).unwrap();
                if value["method"] == "turn/started" {
                    for event in codex_process_session_log_row(
                        &mut journal,
                        &serde_json::json!({
                            "type": "turn_context", "payload": {"turn_id": turn},
                        }),
                    ) {
                        event.send_journal_activity(&sink, CODEX_SESSION_LOG_SOURCE);
                    }
                }
                if value["method"] == "error" && value["params"]["willRetry"] == true {
                    saw_retry = true;
                }
                if value["method"] == "turn/completed" {
                    break;
                }
            }
            // the journal omits the provider error and can drain after the relay.
            for event in codex_process_session_log_row(
                &mut journal,
                &serde_json::json!({
                    "type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn},
                }),
            ) {
                event.send_journal_activity(&sink, CODEX_SESSION_LOG_SOURCE);
            }
            state.tick();
            assert_eq!(saw_retry, matches!(turn, "retry" | "retry-quota"));
            let quota = matches!(turn, "usage" | "rate");
            let failed = quota || matches!(turn, "policy" | "capacity" | "budget");
            assert_eq!(
                state.snapshot().state,
                if quota {
                    crate::state::State::LimitWedged
                } else if failed {
                    crate::state::State::Errored
                } else {
                    crate::state::State::Idle
                },
                "{turn}"
            );
            assert_eq!(
                state.snapshot().provider_limit_wedge.is_some(),
                quota,
                "{turn}"
            );
            let recorded = events::read_all(&events_path).unwrap();
            assert_eq!(
                recorded
                    .iter()
                    .filter(|event| matches!(event,
                        crate::events::Event::TurnEnd { turn_id, .. } if turn_id == turn
                    ))
                    .count(),
                1,
                "one provider outcome for {turn}"
            );
            let turns = crate::turns::build_turns(&recorded);
            let result = turns
                .iter()
                .find(|row| row.turn_id.as_deref() == Some(turn))
                .unwrap();
            assert_eq!(
                result.status,
                Some(if failed {
                    TurnStatus::Errored
                } else {
                    TurnStatus::Completed
                })
            );
            if failed {
                assert_eq!(
                    result.error.as_deref(),
                    Some(if turn == "policy" {
                        "This content can’t be shown. We take extra care with some cybersecurity requests."
                    } else if turn == "capacity" {
                        "Selected model is at capacity. Please try a different model."
                    } else {
                        "request refused"
                    })
                );
            } else {
                assert!(result.error.is_none());
            }
            assert_eq!(recorded.iter().filter(|event| matches!(event,
                crate::events::Event::Activity { turn_id, activity: Activity::AccountQuotaRefusal { .. }, .. }
                    if turn_id.as_deref() == Some(turn)
            )).count(), usize::from(quota), "one account refusal for {turn}");
            if quota {
                sink.emit_with(
                    Activity::ModelUsage {
                        usage: ModelUsage {
                            input_tokens: 1,
                            ..ModelUsage::default()
                        },
                        provider_message_id: Some(format!("recovery-{turn}")),
                    },
                    CODEX_APP_SERVER_SOURCE,
                    Confidence::Exact,
                    Some(turn),
                );
                assert!(state.snapshot().provider_limit_wedge.is_none());
            }
        }
        ws.close(None).await.unwrap();
        relay.shutdown();
    }

    /// the person's own turns carry the mail held for the session: the relay
    /// appends it to the submitted `turn/start`, consumes it once the
    /// app-server accepts, and gives it back when the app-server refuses.
    #[cfg(unix)]
    #[tokio::test]
    async fn app_composer_and_tui_relay_held_mail_and_restore_it_on_refusal() {
        use std::os::unix::fs::PermissionsExt;
        async fn call(
            ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>,
            frame: serde_json::Value,
        ) -> serde_json::Value {
            ws.send(Message::Text(frame.to_string().into()))
                .await
                .unwrap();
            let reply = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str(reply.to_text().unwrap()).unwrap()
        }
        let turn = |id: u64, thread: &str, refuse: bool| {
            serde_json::json!({
                "id": id, "method": "turn/start",
                "params": {
                    "threadId": thread,
                    "input": [{"type": "text", "text": "hello", "text_elements": []}],
                    "fixtureRefuse": refuse,
                },
            })
        };
        let (_guard, dir) = crate::test_env::EnvGuard::temp_state_home();
        let fake_bin = dir.path().join("bin");
        fs::create_dir(&fake_bin).unwrap();
        let fake_codex = fake_bin.join("codex");
        fs::write(&fake_codex, r#"#!/usr/bin/env python3
import json, sys
def emit(value):
    print(json.dumps(value), flush=True)
for line in sys.stdin:
    request = json.loads(line)
    method = request.get('method')
    if method == 'thread/start':
        emit({'id': request['id'], 'result': {'thread': {'id': 'primary'}}})
    elif method in ('turn/start', 'turn/steer'):
        received = request['params']['input']
        if request['id'].__class__ == str:
            with open('native-input.jsonl', 'a') as out:
                out.write(json.dumps(request) + '\n')
        if request['params'].get('fixtureRefuse') or received[-1]['text'] == 'refuse':
            emit({'id': request['id'], 'error': {'code': -32000, 'message': 'refused', 'data': received}})
        else:
            emit({'id': request['id'], 'result': {'turn': {'id': 'turn'}, 'input': received}})
"#).unwrap();
        fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755)).unwrap();
        let session = "ride-along-mail";
        let scope = crate::scope::resolve(dir.path());
        let unread = || mailbox::read_unread(&scope, session).unwrap().len();
        let hold = |body: &str, at: Option<u64>| {
            mailbox::deliver_with_sender_slug(
                &scope,
                "sender",
                session,
                body,
                None,
                at,
                Some("rsi"),
            )
            .unwrap();
        };
        let relay = CodexAppServer::start(
            session,
            dir.path(),
            &std::collections::BTreeMap::from([(
                "PATH".into(),
                format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap()),
            )]),
            &[],
            Vec::new(),
            None,
            Vec::new(),
            None,
        )
        .unwrap();
        let socket = crate::paths::codex_relay_socket_path(session).unwrap();
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async("ws://localhost/rpc", stream)
            .await
            .unwrap();
        ws.send(Message::Text(
            serde_json::json!({"method": "initialized"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        call(
            &mut ws,
            serde_json::json!({"id": 1, "method": "thread/start", "params": {}}),
        )
        .await;
        hold("context changed", Some(mailbox::NEXT_WAKE));

        // a turn on another thread is not this session's: the mail stays.
        let reply = call(&mut ws, turn(2, "other", false)).await;
        assert_eq!(reply["result"]["input"].as_array().unwrap().len(), 1);
        assert_eq!(unread(), 1);

        // refused: the mail rode the turn, then went back to the queue.
        let reply = call(&mut ws, turn(3, "primary", true)).await;
        let sent = reply["error"]["data"].as_array().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["text"], "hello");
        assert!(
            sent[1]["text"]
                .as_str()
                .unwrap()
                .contains("context changed")
        );
        assert_eq!(unread(), 1);

        // accepted: the mail is consumed.
        let reply = call(&mut ws, turn(4, "primary", false)).await;
        assert_eq!(reply["result"]["input"].as_array().unwrap().len(), 2);
        assert_eq!(unread(), 0);

        // nothing held: the frame goes through as the person sent it.
        let reply = call(&mut ws, turn(5, "primary", false)).await;
        assert_eq!(reply["result"]["input"].as_array().unwrap().len(), 1);

        // app sends use the native delivery control, not the TUI websocket.
        // refusal returns the claim and an accepted send consumes it, while
        // the first item and client id remain the user's optimistic row.
        hold("app context changed", Some(mailbox::NEXT_WAKE));
        hold("ordinary held mail", Some(mailbox::NEXT_WAKE));
        let control = relay.delivery_control();
        let refused = tokio::task::spawn_blocking(move || {
            control.deliver("refuse", Some("local:session:1:1"), false, false)
        })
        .await
        .unwrap();
        assert!(refused.is_err());
        assert_eq!(unread(), 2);
        let control = relay.delivery_control();
        tokio::task::spawn_blocking(move || {
            control.deliver("app words", Some("local:session:2:1"), false, false)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(unread(), 0);
        let frames = fs::read_to_string(dir.path().join("native-input.jsonl")).unwrap();
        let frames: Vec<serde_json::Value> = frames
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(frames.len(), 2);
        for (frame, text, id) in [
            (&frames[0], "refuse", "local:session:1:1"),
            (&frames[1], "app words", "local:session:2:1"),
        ] {
            assert_eq!(frame["params"]["clientUserMessageId"], id);
            assert_eq!(frame["params"]["input"][1]["text"], text);
            let mail = frame["params"]["input"][0]["text"].as_str().unwrap();
            assert!(
                mail.find("app context changed").unwrap()
                    < mail.find("ordinary held mail").unwrap()
            );
        }
        let events_path = dir.path().join("composer.events.jsonl");
        let events = EventLog::create(events_path.clone()).unwrap();
        events.expect_user_message("local:session:2:1", "app words");
        let observed = frames[1]["params"]["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n\n");
        ActivitySink::new(events).emit_with(
            Activity::UserMessage {
                text: observed,
                session_id: None,
                message_id: None,
            },
            CODEX_SESSION_LOG_SOURCE,
            Confidence::Exact,
            None,
        );
        assert!(
            events::read_all(&events_path)
                .unwrap()
                .iter()
                .any(|event| matches!(
                    event,
                    events::Event::Activity {
                        activity: Activity::UserMessage { text, message_id, .. }, ..
                    } if text == "app words" && message_id.as_deref() == Some("local:session:2:1")
                ))
        );

        // a due message in the queue leaves all of it to the idle nudge.
        hold("due", None);
        hold("context changed", Some(mailbox::NEXT_WAKE));
        let reply = call(&mut ws, turn(6, "primary", false)).await;
        assert_eq!(reply["result"]["input"].as_array().unwrap().len(), 1);
        assert_eq!(unread(), 2);
        let control = relay.delivery_control();
        tokio::task::spawn_blocking(move || {
            control.deliver("mixed queue", Some("local:session:3:1"), false, false)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(unread(), 2);
        let frames = fs::read_to_string(dir.path().join("native-input.jsonl")).unwrap();
        let last: serde_json::Value = serde_json::from_str(frames.lines().last().unwrap()).unwrap();
        assert_eq!(last["params"]["input"].as_array().unwrap().len(), 1);

        ws.close(None).await.unwrap();
        relay.shutdown();
    }

    #[test]
    fn codex_thread_projection_keeps_provider_options_and_usage() {
        {
            let args = [
                "-c",
                "model_catalog_json=\"/tmp/isolated-models.json\"",
                "-c",
                "model_instructions_file=\"/tmp/api-system.md\"",
                "-c",
                "project_doc_max_bytes=0",
                "-c",
                "features.shell_tool=true",
                "--disable",
                "shell_tool",
                "--disable=unified_exec",
            ]
            .map(std::ffi::OsString::from);
            let config = model_api_codex_config(&args).unwrap();
            let input = serde_json::json!({"id": 1, "method": "thread/start", "params": {
                "model": "fixture", "config": {"features": {"shell_tool": true, "code_mode_host": true}, "client_setting": 7},
                "dynamicTools": [{"name": "skill_read", "inputSchema": {"type": "object", "required": ["path"]}}]
            }});
            let result: serde_json::Value = serde_json::from_str(
                &enforce_model_api_codex_config(&input.to_string(), Some(&config), None).unwrap(),
            )
            .unwrap();
            assert_eq!(
                result["params"]["dynamicTools"],
                input["params"]["dynamicTools"]
            );
            assert_eq!(result["params"]["model"], input["params"]["model"]);
            assert_eq!(
                result["params"]["config"],
                serde_json::json!({
                    "model_catalog_json": "/tmp/isolated-models.json",
                    "model_instructions_file": "/tmp/api-system.md",
                    "project_doc_max_bytes": 0,
                    "features.shell_tool": false,
                    "features.unified_exec": false,
                    "features.code_mode_host": true,
                    "client_setting": 7
                })
            );
            let turn =
                serde_json::json!({"id": 2, "method": "turn/start", "params": {"input": []}})
                    .to_string();
            assert_eq!(
                enforce_model_api_codex_config(&turn, Some(&config), None).unwrap(),
                turn
            );
            assert_eq!(
                enforce_model_api_codex_config(&input.to_string(), None, None).unwrap(),
                input.to_string()
            );
        }

        {
            let mut delivery = ready_delivery_state();
            let thread = delivery.thread_id.clone().unwrap();
            delivery.observe_server_frame(&serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": "turn-1"}}}));
            let call = |id: &str| serde_json::json!({"id": id, "method": "item/tool/call", "params": {"threadId": thread, "turnId": "turn-1", "callId": id, "tool": "lookup", "arguments": {}}});
            let state = delivery.model_api.clone();
            capture_model_api_dynamic_tool_call(&call("first"), &state).unwrap();
            assert_eq!(state.lock().unwrap().snapshot().usage, None);
            delivery.observe_server_frame(&api_usage_frame("title", "turn-1", 6207, 17));
            delivery.observe_server_frame(&api_usage_frame(&thread, "stale-turn", 8000, 20));
            assert_eq!(state.lock().unwrap().snapshot().usage, None);
            let first = api_usage_frame(&thread, "turn-1", 100, 3);
            delivery.observe_server_frame(&first);
            assert_eq!(
                state
                    .lock()
                    .unwrap()
                    .snapshot()
                    .usage
                    .unwrap()
                    .total_tokens(),
                103
            );
            let result = |id: &str| CodexDynamicToolResultRequest {
                call_id: id.to_string(),
                output: "ok".to_string(),
                success: true,
                reply: std::sync::mpsc::sync_channel(1).0,
            };
            model_api_dynamic_tool_result(&result("first"), &state).unwrap();
            capture_model_api_dynamic_tool_call(&call("second"), &state).unwrap();
            delivery.observe_server_frame(&first);
            delivery.observe_server_frame(&api_usage_frame(&thread, "turn-1", 90, 2));
            assert_eq!(
                state.lock().unwrap().snapshot().usage,
                None,
                "duplicates and stale totals must not close the next segment"
            );
            delivery.observe_server_frame(&api_usage_frame(&thread, "turn-1", 210, 8));
            let second = state.lock().unwrap().snapshot().usage.unwrap();
            assert_eq!((second.input_tokens, second.output_tokens), (110, 5));
            model_api_dynamic_tool_result(&result("second"), &state).unwrap();
            assert_eq!(state.lock().unwrap().snapshot().usage, None);
            delivery.observe_server_frame(&api_usage_frame(&thread, "turn-1", 330, 12));
            assert!(!state.lock().unwrap().snapshot().completed);
            delivery.observe_server_frame(&serde_json::json!({"method": "turn/completed", "params": {"threadId": "title", "turn": {"id": "turn-1", "status": "completed"}}}));
            assert!(!state.lock().unwrap().snapshot().completed);
            delivery.observe_server_frame(&serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": "turn-1", "status": "completed"}}}));
            let final_snapshot = state.lock().unwrap().snapshot();
            assert!(final_snapshot.completed);
            let final_usage = final_snapshot.usage.unwrap();
            assert_eq!(
                (final_usage.input_tokens, final_usage.output_tokens),
                (120, 4)
            );
            delivery.observe_server_frame(&api_usage_frame(&thread, "turn-1", 9999, 20));
            assert_eq!(state.lock().unwrap().snapshot().usage, Some(final_usage));
            delivery.observe_server_frame(&serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": "turn-2"}}}));
            delivery.observe_server_frame(&api_usage_frame(&thread, "turn-1", 9000, 40));
            assert_eq!(state.lock().unwrap().snapshot().usage, None);
            delivery.observe_server_frame(&api_usage_frame(&thread, "turn-2", 350, 14));
            let next = state.lock().unwrap().snapshot().usage.unwrap();
            assert_eq!((next.input_tokens, next.output_tokens), (20, 2));
        }

        {
            for (method, sandbox_field) in [
                ("thread/start", "sandbox"),
                ("thread/resume", "sandbox"),
                ("thread/fork", "sandbox"),
                ("thread/settings/update", "sandboxPolicy"),
                ("turn/start", "sandboxPolicy"),
            ] {
                let mut value = serde_json::json!({
                    "id": 1,
                    "method": method,
                    "params": { "input": [] },
                });
                value
                    .pointer_mut("/params")
                    .and_then(serde_json::Value::as_object_mut)
                    .unwrap()
                    .insert(
                        sandbox_field.to_string(),
                        serde_json::Value::String("read-only".to_string()),
                    );
                let rewritten =
                    enforce_codex_permission_profile(&value.to_string(), Some("reviewer"));
                let value: serde_json::Value = serde_json::from_str(&rewritten).unwrap();
                assert_eq!(
                    value
                        .pointer("/params/permissions")
                        .and_then(|v| v.as_str()),
                    Some("reviewer")
                );
                assert!(value.pointer(&format!("/params/{sandbox_field}")).is_none());
            }
        }
    }

    fn api_usage_frame(thread: &str, turn: &str, input: u64, output: u64) -> serde_json::Value {
        serde_json::json!({"method": "thread/tokenUsage/updated", "params": {
            "threadId": thread, "turnId": turn,
            "tokenUsage": {"total": {"inputTokens": input, "cachedInputTokens": 0, "outputTokens": output, "reasoningOutputTokens": 0}},
        }})
    }

    #[test]
    fn codex_session_log_decodes_turns_and_input_requests() {
        {
            let mut state = CodexSessionLogState::new("ab-test".into());
            let rows = [
                serde_json::json!({
                    "type": "turn_context",
                    "payload": { "turn_id": "019e5724-b950-7dc3-b1ca-e6bb389db436" }
                }),
                serde_json::json!({
                    "type": "event_msg",
                    "payload": { "type": "user_message", "message": "testnig" }
                }),
                serde_json::json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "agent_message",
                        "message": "Received. What should I work on in `/Users/alex/team-machine`?"
                    }
                }),
                serde_json::json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "task_complete",
                        "turn_id": "019e5724-b950-7dc3-b1ca-e6bb389db436"
                    }
                }),
            ];

            let out = rows
                .iter()
                .flat_map(|row| codex_process_session_log_row(&mut state, row))
                .collect::<Vec<_>>();

            assert_eq!(
                out,
                vec![
                    CodexEmit::TurnStart {
                        turn_id: "019e5724-b950-7dc3-b1ca-e6bb389db436".into(),
                        native_turn_id: Some("019e5724-b950-7dc3-b1ca-e6bb389db436".into()),
                        trigger: TurnTrigger::UserPrompt,
                    },
                    CodexEmit::Activity {
                        activity: Activity::UserMessage {
                            text: "testnig".into(),
                            session_id: None,
                            message_id: None,
                        },
                        turn_id: Some("019e5724-b950-7dc3-b1ca-e6bb389db436".into()),
                    },
                    CodexEmit::Activity {
                        activity: Activity::AssistantMessage {
                            text: "Received. What should I work on in `/Users/alex/team-machine`?"
                                .into(),
                            model: None,
                            effort: None,
                        },
                        turn_id: Some("019e5724-b950-7dc3-b1ca-e6bb389db436".into()),
                    },
                    CodexEmit::TurnEnd {
                        turn_id: "019e5724-b950-7dc3-b1ca-e6bb389db436".into(),
                        status: TurnStatus::Completed,
                    },
                ]
            );
        }

        {
            let mut state = CodexSessionLogState::new("ab-test".into());
            let rows = [
                serde_json::json!({
                    "type": "turn_context",
                    "payload": { "turn_id": "turn-1" }
                }),
                serde_json::json!({
                    "type": "response_item",
                    "payload": {
                        "type": "function_call",
                        "name": "request_user_input",
                        "call_id": "call-question",
                        "arguments": serde_json::json!({
                            "questions": [{
                                "header": "route",
                                "question": "alpha or beta?",
                                "options": [
                                    { "label": "alpha", "description": "alpha route" },
                                    { "label": "beta", "description": "beta route" }
                                ]
                            }]
                        }).to_string()
                    }
                }),
                serde_json::json!({
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "call_id": "call-question",
                        "output": "alpha"
                    }
                }),
            ];

            let out = rows
                .iter()
                .flat_map(|row| codex_process_session_log_row(&mut state, row))
                .collect::<Vec<_>>();

            assert_eq!(
                out,
                vec![
                    CodexEmit::TurnStart {
                        turn_id: "turn-1".into(),
                        native_turn_id: Some("turn-1".into()),
                        trigger: TurnTrigger::UserPrompt,
                    },
                    CodexEmit::Activity {
                        activity: Activity::Question {
                            approval: false,
                            prompt: "alpha or beta?".into(),
                            options: Some(vec![
                                QuestionOption::new("alpha", Some("alpha route".into())),
                                QuestionOption::new("beta", Some("beta route".into())),
                            ]),
                        },
                        turn_id: Some("turn-1".into()),
                    },
                    CodexEmit::Activity {
                        activity: Activity::UserMessage {
                            text: "alpha".into(),
                            session_id: None,
                            message_id: Some("call-question".into()),
                        },
                        turn_id: Some("turn-1".into()),
                    },
                ]
            );
        }
    }

    /// the envelope parser is the load-bearing piece: it must pull the right
    /// path + kind out of every hunk kind, and count `+`/`-` body lines.
    #[test]
    fn apply_patch_envelope_parses_add_update_delete_and_rename() {
        let patch = "*** Begin Patch\n\
*** Add File: src/subtract.js\n\
+export function subtract(a, b) {\n\
+  return Number(a) - Number(b);\n\
+}\n\
*** Update File: src/math.js\n\
@@ export function add(a, b) {\n\
-  return a + b;\n\
+  return Number(a) + Number(b);\n\
*** Delete File: src/obsolete.js\n\
*** End Patch";
        let changes = parse_apply_patch_envelope(patch);
        assert_eq!(
            changes,
            vec![
                CodexPatchChange {
                    path: "src/subtract.js".into(),
                    change: FileChangeKind::Added,
                    additions: 3,
                    deletions: 0,
                },
                CodexPatchChange {
                    path: "src/math.js".into(),
                    change: FileChangeKind::Modified,
                    additions: 1,
                    deletions: 1,
                },
                CodexPatchChange {
                    path: "src/obsolete.js".into(),
                    change: FileChangeKind::Deleted,
                    additions: 0,
                    deletions: 0,
                },
            ]
        );

        // a rename hunk reports the move destination as the affected path.
        let renamed = parse_apply_patch_envelope(
            "*** Begin Patch\n\
*** Update File: old/name.rs\n\
*** Move to: new/name.rs\n\
@@\n\
-old\n\
+new\n\
*** End Patch",
        );
        assert_eq!(
            renamed,
            vec![CodexPatchChange {
                path: "new/name.rs".into(),
                change: FileChangeKind::Modified,
                additions: 1,
                deletions: 1,
            }]
        );
    }

    fn ready_delivery_state() -> CodexDeliveryState {
        let mut state = CodexDeliveryState::default();
        state.observe_client_frame(&serde_json::json!({ "method": "initialized" }));
        state.observe_client_frame(&serde_json::json!({
            "id": 1,
            "method": "thread/start",
            "params": {}
        }));
        state.observe_server_frame(&serde_json::json!({
            "id": 1,
            "result": { "thread": { "id": "thread-1" } }
        }));
        state
    }

    fn delivery_request(
        text: &str,
        urgent: bool,
    ) -> (
        CodexDeliveryRequest,
        std::sync::mpsc::Receiver<std::result::Result<(), String>>,
    ) {
        let (reply, received) = std::sync::mpsc::sync_channel(1);
        (
            CodexDeliveryRequest {
                text: text.to_string(),
                client_message_id: Some("message-1".to_string()),
                reply,
                urgent,
                settings: None,
                interrupt_only: false,
                idle_only: false,
                recover_wake: false,
            },
            received,
        )
    }

    #[test]
    fn codex_delivery_uses_only_the_authorized_active_turn() {
        {
            let mut idle = ready_delivery_state();
            let (request, _received) = delivery_request("idle message", false);
            let line = idle.prepare_delivery(request).expect("idle delivery");
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(value["method"], "turn/start");
            assert_eq!(value["params"]["threadId"], "thread-1");
            assert_eq!(value["params"]["input"][0]["text"], "idle message");
            assert_eq!(value["params"]["clientUserMessageId"], "message-1");

            let mut active = ready_delivery_state();
            active.observe_server_frame(&serde_json::json!({
                "method": "turn/started",
                "params": {
                    "threadId": "thread-1",
                    "turn": { "id": "turn-1" }
                }
            }));
            let (request, _received) = delivery_request("steer message", false);
            let line = active.prepare_delivery(request).expect("steer delivery");
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(value["method"], "turn/steer");
            assert_eq!(value["params"]["expectedTurnId"], "turn-1");
            assert_eq!(value["params"]["input"][0]["text"], "steer message");
        }

        // P1-1: an urgent send to a Codex session with an ACTIVE turn must stop
        // that turn, not join it.
        //
        // This is the discriminating test for the native-delivery half of the
        // urgent fix. Before it, `prepare_delivery` chose purely on
        // `active_turn_id.is_some()`, so an urgent send produced `turn/steer` and
        // the message rode the very turn it was supposed to interrupt. Restoring
        // that choice fails this test at the first assert.
        //
        // The non-urgent half is asserted in the same test as a positive control:
        // identical state, identical text, only `urgent` differs, and it must
        // still steer. Without that half the test would also pass if urgent were
        // ignored and everything interrupted.
        {
            let active_state = || {
                let mut state = ready_delivery_state();
                state.observe_server_frame(&serde_json::json!({
                    "method": "turn/started",
                    "params": {
                        "threadId": "thread-1",
                        "turn": { "id": "turn-1" }
                    }
                }));
                state
            };

            let mut urgent = active_state();
            let (request, _received) = delivery_request("urgent message", true);
            let line = urgent.prepare_delivery(request).expect("urgent delivery");
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                value["method"], "turn/interrupt",
                "an urgent send with an active turn must interrupt it, not steer it"
            );
            assert_eq!(value["params"]["threadId"], "thread-1");
            assert_eq!(value["params"]["turnId"], "turn-1");
            // turn/interrupt carries no payload; the text rides the follow-up start.
            assert!(
                value["params"]["input"].is_null(),
                "turn/interrupt must not carry input, got {}",
                value["params"]
            );

            // POSITIVE CONTROL: same active turn, same text, urgent=false steers.
            let mut ordinary = active_state();
            let (request, _received) = delivery_request("urgent message", false);
            let line = ordinary.prepare_delivery(request).expect("steer delivery");
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                value["method"], "turn/steer",
                "a non-urgent send must still steer, or the test cannot tell urgency apart"
            );
            assert_eq!(value["params"]["input"][0]["text"], "urgent message");
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let provider_env = std::collections::BTreeMap::from([
                ("PATH".to_string(), "/provider/bin".to_string()),
                ("TM_SESSION".to_string(), "ab-stale".to_string()),
                (
                    crate::process_env::PROCESS_LIFETIME_ENV.to_string(),
                    crate::process_env::PROCESS_LIFETIME_INDEPENDENT.to_string(),
                ),
            ]);
            let authorization_env = [
                (
                    "TM_SESSION".to_string(),
                    std::ffi::OsString::from("ab-authoritative"),
                ),
                (
                    "TM_AGENT".to_string(),
                    std::ffi::OsString::from("global:worker"),
                ),
                (
                    "TM_PERMISSIONS".to_string(),
                    std::ffi::OsString::from("global:worker"),
                ),
                (
                    "TM_TOKEN".to_string(),
                    std::ffi::OsString::from("bearer-token"),
                ),
            ];
            let command = codex_app_server_command(
                dir.path(),
                &provider_env,
                &authorization_env,
                &[
                    std::ffi::OsString::from("-c"),
                    std::ffi::OsString::from("check_for_update_on_startup=false"),
                ],
            );
            let command = command.as_std();
            assert_eq!(
                command
                    .get_args()
                    .map(std::ffi::OsStr::to_os_string)
                    .collect::<Vec<_>>(),
                [
                    "-c",
                    "check_for_update_on_startup=false",
                    "app-server",
                    "--listen",
                    "stdio://",
                ]
                .map(std::ffi::OsString::from)
            );
            assert_eq!(command.get_current_dir(), Some(dir.path()));

            let environment = command
                .get_envs()
                .map(|(key, value)| (key.to_os_string(), value.map(std::ffi::OsStr::to_os_string)))
                .collect::<std::collections::BTreeMap<_, _>>();
            for (key, value) in [
                ("PATH", "/provider/bin"),
                ("TM_SESSION", "ab-authoritative"),
                ("TM_AGENT", "global:worker"),
                ("TM_PERMISSIONS", "global:worker"),
                ("TM_TOKEN", "bearer-token"),
                (crate::headless_cli::NO_WRAP_ENV, "1"),
            ] {
                assert_eq!(
                    environment.get(std::ffi::OsStr::new(key)),
                    Some(&Some(std::ffi::OsString::from(value)))
                );
            }
            assert_eq!(
                environment.get(std::ffi::OsStr::new(
                    crate::process_env::PROCESS_LIFETIME_ENV
                )),
                Some(&None)
            );
        }
    }
}
