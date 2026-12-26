//! the activity decoder: emits typed [`Activity`] events into `<id>.events.jsonl` alongside state-machine transitions (`tool_call` open/close, `assistant_message`, `model_usage`, `question`, and provenance rows such as `user_message`, `file_change`, `session_diff`).
//! each tier-1 harness has exactly one activity source, chosen statically, never a runtime fallback:
//! - pi: the universal PTY parser ([`PiPtyParser`]); its RPC mode is headless and its session JSONL lacks question structure.
//! - codex: session JSONL under `~/.codex/sessions`.
//! - claude: hook bridge plus transcript-JSONL tail ([`ClaudeNativeAdapter`]).
//! - opencode: injected local plugin JSONL capture ([`OpenCodeNativeAdapter`]).
//! - grok: ACP stdio for configured control sessions, the on-disk `updates.jsonl` tailer for interactive TUI wrappers.
//! - agy: the on-disk conversation sqlite under `~/.gemini/antigravity-cli/conversations`.
//! - muse: the on-disk `session.jsonl` under `~/.local/share/muse/sessions/YYYY/MM/DD/<uuid>`.
//!
//! process-backed harnesses run the decoder alongside the PTY; embedded ACP harnesses feed the same sink directly and never create a second conversation path from their synthetic terminal.

use anyhow::Result;
use serde::{Deserialize, Serialize, de};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::events::{Event, EventLog, now_ms};
use crate::harness::Harness;
use crate::state::StateMachine;

/// a semantic activity event decoded above the raw PTY stream; `type`-tagged so the wire form is `activity.tool_call` etc., carried inside [`Event::Activity`] in `events.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Activity {
    /// A tool invocation. Emitted twice per tool: once `running` when the
    /// call opens, once `done` when it closes. `args_preview` is a short,
    /// single-line summary of the arguments.
    ToolCall {
        /// native identity shared by the running and done edges.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        tool: String,
        args_preview: String,
        status: ToolStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<ToolResult>,
    },
    /// A block of assistant prose — the text between tool calls and
    /// thinking indicators. `model` carries the harness-reported model id
    /// that produced this turn (claude transcript `message.model`, codex
    /// `turn_context.model`), when the source exposes it; `None` for
    /// PTY-parsed harnesses that don't.
    AssistantMessage {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Effective reasoning effort reported for this turn. Codex exposes it
        /// in `turn_context.effort`; other harnesses currently leave it absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// Exact usage reported by the provider for one model invocation. Input
    /// tokens include cached input; `cached_input_tokens` and
    /// `reasoning_output_tokens` are subsets of their corresponding totals.
    ModelUsage {
        #[serde(flatten)]
        usage: ModelUsage,
        /// stable provider identity for deduplicating transcript rows that
        /// describe separate content blocks from the same model invocation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_message_id: Option<String>,
    },
    /// The harness is soliciting an answer. `prompt` is the question text;
    /// `options` holds any visible choices, or `None` when the question is
    /// free-form.
    Question {
        prompt: String,
        options: Option<Vec<QuestionOption>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        approval: bool,
    },
    /// a user-authored message observed through a harness-native channel, distinct from the low-level control events [`crate::events::Event::Send`], [`crate::events::Event::Command`] and [`crate::events::Event::Answer`].
    UserMessage {
        text: String,
        session_id: Option<String>,
        message_id: Option<String>,
    },
    /// A file mutation attributed to an agent tool call or harness diff
    /// stream. `diff` is a unified diff when the harness exposes one;
    /// cumulative snapshots may only provide counts.
    FileChange {
        path: String,
        change: FileChangeKind,
        diff: Option<String>,
        additions: Option<u64>,
        deletions: Option<u64>,
        tool_call_id: Option<String>,
        session_id: Option<String>,
    },
    /// The provider refused THIS session's own turn for its account: quota, or
    /// a model the account's plan cannot run. Decoded from a
    /// harness-native record the session's own process wrote about its own
    /// request, never from terminal text, so reading or quoting someone else's
    /// refusal cannot produce it. Consumers may deprioritize the account that
    /// was refused; it is an observation of one request, not a health
    /// measurement, so it must never be stored as one.
    AccountQuotaRefusal { message: String },
    /// the agent's own to-do list, restated in full each time it changes.
    Plan { steps: Vec<PlanStep> },
    /// A harness-level cumulative session diff. This is useful evidence
    /// for commit attribution, but consumers should treat per-tool
    /// [`Activity::FileChange`] rows as more precise when both exist.
    SessionDiff {
        session_id: String,
        files: Vec<FileDiffSummary>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PlanStep {
    pub title: String,
    pub status: PlanStepStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepStatus {
    Pending,
    Active,
    Done,
}

/// reads a harness's full to-do list: agy `steps`, codex `plan`, claude and opencode `todos`, acp `entries`.
pub(crate) fn plan_steps(value: &Json) -> Option<Vec<PlanStep>> {
    // a merge names only the steps it changes, so it is not a list on its own.
    if value["merge"] == true {
        return None;
    }
    let steps: Vec<PlanStep> = ["steps", "plan", "todos", "entries"]
        .iter()
        .find_map(|key| value[*key].as_array())?
        .iter()
        .filter_map(|step| {
            let title = ["title", "step", "content"]
                .iter()
                .find_map(|key| step[*key].as_str())
                .map(str::trim)
                .filter(|title| !title.is_empty())?;
            let status = match step["status"].as_str().unwrap_or_default() {
                "done" | "completed" => PlanStepStatus::Done,
                "in_progress" | "inProgress" => PlanStepStatus::Active,
                "cancelled" => return None,
                _ => PlanStepStatus::Pending,
            };
            Some(PlanStep {
                title: title.to_string(),
                status,
            })
        })
        .collect();
    (!steps.is_empty()).then_some(steps)
}

/// the list carried by a to-do tool's own arguments.
pub(crate) fn plan_tool_steps(tool: &str, args: &str) -> Option<Vec<PlanStep>> {
    let name = tool.to_ascii_lowercase().replace(['_', ' '], "");
    if !["updatesteps", "updateplan", "todowrite"]
        .iter()
        .any(|plan| name.ends_with(plan))
    {
        return None;
    }
    plan_steps(&serde_json::from_str(args).ok()?)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_output_tokens: u64,
}

impl ModelUsage {
    pub fn total_tokens(self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    pub fn fresh_tokens(self) -> u64 {
        self.input_tokens
            .saturating_sub(self.cached_input_tokens)
            .saturating_add(self.output_tokens)
    }

    /// configured dollar cost for this usage; absent prices produce no estimate.
    pub fn cost_usd(self, model_or_runner: &str, cwd: &std::path::Path) -> Option<f64> {
        let price = match crate::policy::load_model_price_for(cwd, model_or_runner) {
            Ok(price) => price,
            Err(error) => {
                tracing::warn!("model prices: {error:#}; usage has no cost estimate");
                return None;
            }
        }?;
        let (input_rate, output_rate, cache_read_rate) = (
            price.input_per_million,
            price.output_per_million,
            price.cache_read_per_million,
        );
        let non_cached_input = self.input_tokens.saturating_sub(self.cached_input_tokens);
        let cost = (non_cached_input as f64 * input_rate
            + self.cached_input_tokens as f64 * cache_read_rate
            + self.output_tokens as f64 * output_rate)
            / 1_000_000.0;
        Some(cost)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl QuestionOption {
    #[cfg(test)]
    pub fn new(label: impl Into<String>, description: Option<String>) -> Self {
        QuestionOption {
            label: label.into(),
            description,
        }
    }
}

impl<'de> Deserialize<'de> for QuestionOption {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Label(String),
            Object {
                label: Option<String>,
                title: Option<String>,
                value: Option<String>,
                description: Option<String>,
            },
        }

        match Wire::deserialize(deserializer)? {
            Wire::Label(label) => Ok(QuestionOption {
                label,
                description: None,
            }),
            Wire::Object {
                label,
                title,
                value,
                description,
            } => {
                let label = label
                    .or(title)
                    .or(value)
                    .ok_or_else(|| de::Error::missing_field("label"))?;
                Ok(QuestionOption { label, description })
            }
        }
    }
}

pub(crate) fn question_options_from_json(value: Option<&Json>) -> Option<Vec<QuestionOption>> {
    let options: Vec<QuestionOption> = value
        .and_then(Json::as_array)
        .map(|opts| opts.iter().filter_map(question_option_from_json).collect())
        .unwrap_or_default();
    (!options.is_empty()).then_some(options)
}

fn question_option_from_json(value: &Json) -> Option<QuestionOption> {
    let label = value
        .get("label")
        .or_else(|| value.get("title"))
        .or_else(|| value.get("value"))
        .and_then(Json::as_str)
        .or_else(|| value.as_str())?
        .trim()
        .to_string();
    if label.is_empty() {
        return None;
    }
    let description = value
        .get("description")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .map(str::to_string);
    Some(QuestionOption { label, description })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FileDiffSummary {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ToolResult {
    Ok {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

/// locate a native call, or an identifiable call in an older event without ids.
/// an anonymous completion without arguments can settle only one candidate.
pub(crate) fn tool_call_index<'a>(
    open: impl IntoIterator<Item = &'a Activity>,
    edge: &Activity,
) -> Option<usize> {
    let Activity::ToolCall {
        call_id,
        tool,
        args_preview,
        ..
    } = edge
    else {
        return None;
    };
    let mut anonymous = None;
    let mut ambiguous = false;
    for (index, activity) in open.into_iter().enumerate() {
        let Activity::ToolCall {
            call_id: open_id,
            tool: open_tool,
            args_preview: open_args,
            ..
        } = activity
        else {
            continue;
        };
        if let Some(id) = call_id {
            if open_id.as_ref() == Some(id) {
                return Some(index);
            }
        } else if open_id.is_none() && tool == open_tool {
            if !args_preview.is_empty() {
                if args_preview == open_args {
                    return Some(index);
                }
            } else if anonymous.replace(index).is_some() {
                ambiguous = true;
            }
        }
    }
    if ambiguous { None } else { anonymous }
}

impl Activity {
    /// Stable discriminant string (`tool_call` / `assistant_message` /
    /// `question` / ...) — the suffix of the `activity.*` wire type.
    pub fn kind_str(&self) -> &'static str {
        match self {
            Activity::ToolCall { .. } => "tool_call",
            Activity::AssistantMessage { .. } => "assistant_message",
            Activity::ModelUsage { .. } => "model_usage",
            Activity::Question { .. } => "question",
            Activity::UserMessage { .. } => "user_message",
            Activity::FileChange { .. } => "file_change",
            Activity::AccountQuotaRefusal { .. } => "account_quota_refusal",
            Activity::Plan { .. } => "plan",
            Activity::SessionDiff { .. } => "session_diff",
        }
    }
}

/// an agent's check of its own goal, recorded as a call.
pub(crate) const GOAL_TOOL: &str = "Goal";

/// a call that reads as its own row in the chat, never folded into a burst of others.
pub(crate) fn stands_alone(tool: &str) -> bool {
    tool == helpers::TOOL || tool == GOAL_TOOL
}

/// a bounded preview of tool arguments, sized to match `ACTIVITY_GROUP_ITEM_BODY_MAX` (2,000 chars); keeps multi-line formatting so commands stay legible in detail sheets.
pub(crate) fn args_preview(s: &str) -> String {
    const MAX: usize = 2_000;
    let normalized = s.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.chars().count() <= MAX {
        return trimmed.to_string();
    }
    let truncated: String = trimmed.chars().take(MAX - 1).collect();
    format!("{}…", truncated.trim_end())
}

/// which activity source a harness uses, recorded in the adapter metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivitySource {
    /// The universal PTY parser — best-effort, lossy, works for any
    /// harness.
    Pty,
    /// A native structured realtime API — exact state, exact tool-call
    /// boundaries, exact question prompt + options.
    Native,
}

impl ActivitySource {
    pub fn as_str(self) -> &'static str {
        match self {
            ActivitySource::Pty => "pty",
            ActivitySource::Native => "native",
        }
    }
}

/// the activity source for a harness; static, no runtime fallback.
pub fn source_for(harness: Harness) -> ActivitySource {
    match harness {
        // codex session JSONL, claude hooks+transcript, opencode plugin
        // hooks — all expose structured tool/user/file events.
        Harness::Codex
        | Harness::Claude
        | Harness::OpenCode
        | Harness::Grok
        | Harness::Agy
        | Harness::Muse
        | Harness::Fx => ActivitySource::Native,
        // pi failed the concurrency/completeness gates; shell and other parse off PTY.
        Harness::Pi | Harness::Shell | Harness::Other => ActivitySource::Pty,
    }
}

/// Sink for decoded activity. Wraps the session's [`EventLog`] so activity
/// rows land in the same `events.jsonl` as state transitions.
#[derive(Clone)]
pub struct ActivitySink {
    events: EventLog,
    session_id: Option<String>,
    native_session_id: Option<Arc<Mutex<Option<String>>>>,
    cwd: Option<PathBuf>,
    state_machine: Option<Arc<StateMachine>>,
    question_sync: Arc<Mutex<QuestionSync>>,
    last_usage_message_id: Arc<Mutex<Option<String>>>,
    /// the line on show and when it went up.
    thought: Arc<Mutex<Option<(String, std::time::Instant)>>>,
    /// every helper this session started; `None` once it reported back.
    helpers: Arc<Mutex<HashMap<String, Option<helpers::Helper>>>>,
}

#[derive(Default)]
struct QuestionSync {
    question_tool_open: bool,
    question_seen_for_open_tool: bool,
    suppress_late_question: bool,
}

impl ActivitySink {
    pub fn new(events: EventLog) -> Self {
        ActivitySink {
            events,
            session_id: None,
            native_session_id: None,
            cwd: None,
            state_machine: None,
            question_sync: Arc::new(Mutex::new(QuestionSync::default())),
            last_usage_message_id: Arc::new(Mutex::new(None)),
            thought: Arc::default(),
            helpers: Arc::default(),
        }
    }

    pub fn with_state_machine(events: EventLog, state_machine: Arc<StateMachine>) -> Self {
        ActivitySink {
            state_machine: Some(state_machine),
            ..Self::new(events)
        }
    }

    pub(crate) fn expect_permission(&self, expected: bool) {
        if let Some(state_machine) = &self.state_machine {
            state_machine.expect_permission(expected);
        }
    }

    pub fn with_session_id(mut self, session_id: String) -> Self {
        self.session_id = Some(session_id);
        self
    }

    pub fn with_cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }

    pub(crate) fn with_native_session_id(
        mut self,
        native_session_id: Arc<Mutex<Option<String>>>,
    ) -> Self {
        self.native_session_id = Some(native_session_id);
        self
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.clone().or_else(|| self.events.session_id())
    }

    pub(crate) fn mark_native_input_ready(&self) {
        if let Some(state_machine) = &self.state_machine {
            state_machine.mark_native_input_ready();
        }
    }

    /// Persist one activity event with default source and exact confidence.
    pub fn emit(&self, activity: Activity) {
        self.emit_with(activity, "native", crate::events::Confidence::Exact, None);
    }

    /// shows the newest finished thought in the turn's thinking so far.
    pub(crate) fn thinking(&self, thinking: &str) {
        if let Some(line) = thought::line(thinking) {
            self.set_thought(Some(line));
        }
    }

    // prose and the turn's edges end a thought; tool calls leave it up, so the line holds steady through them.
    fn set_thought(&self, line: Option<String>) {
        // grok can finish several sentences a second, too fast to read and a redraw each on a phone.
        const HELD: std::time::Duration = std::time::Duration::from_secs(2);
        let mut shown = self.thought.lock().expect("thought poisoned");
        let path = thought::file(self.events.path());
        match (&line, &*shown) {
            (None, None) => return,
            (Some(line), Some((text, since))) if line == text || since.elapsed() < HELD => return,
            (Some(line), _) => {
                let _ = crate::paths::atomic_write_private(&path, line.as_bytes());
            }
            (None, Some(_)) => {
                let _ = std::fs::remove_file(&path);
            }
        }
        *shown = line.map(|line| (line, std::time::Instant::now()));
    }

    /// keeps what a call has printed so far for the chat to read on demand. best-effort, like the log.
    pub(crate) fn tool_output(&self, call_id: &str, text: &str, running: bool) {
        if let Err(error) = tool_output::write(self.events.path(), call_id, text, running) {
            crate::tm_eprintln!("could not keep tool output: {error:#}");
        }
    }

    /// persists one activity event with explicit row-level provenance (`source`, `confidence`, optional `turn_id`). best-effort: a write failure is logged by the underlying [`EventLog`] and dropped, since the raw transcript is always ground truth.
    pub fn emit_with(
        &self,
        activity: Activity,
        source: &str,
        confidence: crate::events::Confidence,
        turn_id: Option<&str>,
    ) {
        if let Activity::ModelUsage {
            provider_message_id: Some(message_id),
            ..
        } = &activity
        {
            let mut last = self
                .last_usage_message_id
                .lock()
                .expect("model usage dedup poisoned");
            if last.as_deref() == Some(message_id) {
                return;
            }
            *last = Some(message_id.clone());
        }
        if matches!(activity, Activity::AssistantMessage { .. }) {
            self.set_thought(None);
        }
        let state_activity = activity.clone();
        let _ = self.events.write(&Event::Activity {
            ts_ms: now_ms(),
            turn_id: turn_id.map(str::to_string),
            source: source.to_string(),
            confidence,
            activity,
        });
        self.record_observed_file_change(&state_activity);
        self.sync_state_from_activity(&state_activity, turn_id);
    }

    fn record_observed_file_change(&self, activity: &Activity) {
        if let Activity::FileChange {
            path,
            session_id: act_session_id,
            ..
        } = activity
        {
            let session = act_session_id
                .as_ref()
                .map(|actor| {
                    // only a transport-bound alias belongs to this sink's owner;
                    // forwarded or unknown native actors keep their own identity.
                    let is_native_owner = self.native_session_id.as_ref().is_some_and(|native| {
                        native
                            .lock()
                            .is_ok_and(|native| native.as_ref() == Some(actor))
                    });
                    if is_native_owner {
                        self.session_id().unwrap_or_else(|| actor.clone())
                    } else {
                        actor.clone()
                    }
                })
                .or_else(|| self.session_id());
            let Some(session_id) = session else {
                return;
            };
            let candidate_path = Path::new(path);
            let raw_abs = if candidate_path.is_absolute() {
                candidate_path.to_path_buf()
            } else if let Some(cwd) = &self.cwd {
                cwd.join(candidate_path)
            } else if let Ok(cwd) = std::env::current_dir() {
                cwd.join(candidate_path)
            } else {
                return;
            };
            let abs_path = crate::policy::resolve_deepest_existing(&raw_abs).unwrap_or(raw_abs);
            let Some(repo_root) = crate::policy::find_primary_repo_root(&abs_path) else {
                return;
            };
            if let Ok(rel) = abs_path.strip_prefix(&repo_root) {
                let _ = crate::policy::record_dirty_owner(
                    &repo_root,
                    &rel.to_string_lossy(),
                    &session_id,
                );
            }
        }
    }

    fn sync_state_from_activity(&self, activity: &Activity, turn_id: Option<&str>) {
        let Some(state_machine) = &self.state_machine else {
            return;
        };
        let before = state_machine.snapshot();
        if let Activity::ToolCall { status, .. } = activity {
            state_machine.mark_native_progress(Some(matches!(status, ToolStatus::Running)));
        }
        match activity {
            Activity::Question {
                prompt,
                options,
                approval,
            } => {
                let mut sync = self.question_sync.lock().expect("question sync poisoned");
                if sync.suppress_late_question && !sync.question_tool_open {
                    return;
                }
                if sync.question_tool_open {
                    sync.question_seen_for_open_tool = true;
                }
                drop(sync);
                state_machine.mark_activity_question(prompt, options.clone(), *approval);
            }
            Activity::UserMessage { .. } => {
                let mut sync = self.question_sync.lock().expect("question sync poisoned");
                *sync = QuestionSync::default();
                drop(sync);
                state_machine.clear_question();
                state_machine.clear_provider_limit_candidate();
            }
            Activity::ToolCall { tool, status, .. } if is_question_tool(tool) => {
                let mut sync = self.question_sync.lock().expect("question sync poisoned");
                match status {
                    ToolStatus::Running => {
                        sync.question_tool_open = true;
                        sync.question_seen_for_open_tool = false;
                        sync.suppress_late_question = false;
                    }
                    ToolStatus::Done => {
                        sync.suppress_late_question = !sync.question_seen_for_open_tool;
                        sync.question_tool_open = false;
                        sync.question_seen_for_open_tool = false;
                    }
                }
                drop(sync);
                state_machine.clear_question();
            }
            Activity::ToolCall {
                status: ToolStatus::Running,
                ..
            } => {
                state_machine.clear_question();
                state_machine.mark_provider_limit_recovered_for_turn(turn_id);
            }
            Activity::AccountQuotaRefusal { message } => {
                state_machine.mark_provider_limit_wedged_for_turn(message, turn_id);
            }
            Activity::AssistantMessage { text, .. } => {
                if !text.trim().is_empty() && !crate::harness_filter::is_hard_provider_limit(text) {
                    state_machine.mark_native_progress(None);
                    state_machine.mark_provider_limit_recovered_for_turn(turn_id);
                }
            }
            Activity::Plan { .. } => {
                state_machine.mark_native_progress(None);
                state_machine.mark_provider_limit_recovered_for_turn(turn_id);
            }
            Activity::ModelUsage { usage, .. } if usage.total_tokens() > 0 => {
                state_machine.mark_native_progress(None);
                state_machine.mark_provider_limit_recovered_for_turn(turn_id);
            }
            _ => {}
        }
        let after = state_machine.snapshot();
        if before.state != after.state
            || before.awaiting_answer != after.awaiting_answer
            || before.pending_question != after.pending_question
            || before.provider_limit_wedge != after.provider_limit_wedge
        {
            self.persist_machine_state();
        }
    }

    /// writes the state machine's latest emit onto the session record. PTY harnesses get this from the wrapper ticker; embedded Grok does not, and without it `tm list` keeps the idle record for the whole ACP turn.
    fn persist_machine_state(&self) {
        let Some(state_machine) = &self.state_machine else {
            return;
        };
        let Some(session_id) = self.session_id() else {
            return;
        };
        let Ok(record) = crate::session::load_record(&session_id) else {
            return;
        };
        // the id is the events file stem. a test log named like a live session
        // must not publish its state onto that session.
        if record.events_path != self.events.path() {
            return;
        }
        crate::state::persist_state_to_record(&record, &state_machine.snapshot());
    }

    /// opens a conversation turn with an [`Event::TurnStart`] row; the turn is the grouping handle every other activity row references through `turn_id`.
    pub fn emit_turn_start(
        &self,
        turn_id: &str,
        native_turn_id: Option<&str>,
        trigger: crate::events::TurnTrigger,
        source: &str,
    ) {
        // a wrapper that died mid-thought leaves its file behind.
        let _ = std::fs::remove_file(thought::file(self.events.path()));
        if let Some(state_machine) = &self.state_machine {
            state_machine.mark_native_turn_started();
        }
        let _ = self.events.write(&crate::events::Event::TurnStart {
            ts_ms: now_ms(),
            turn_id: turn_id.to_string(),
            native_turn_id: native_turn_id.map(str::to_string),
            trigger,
            source: source.to_string(),
        });
        self.persist_machine_state();
    }

    /// Close a conversation turn — emits an [`Event::TurnEnd`].
    pub fn emit_turn_end(&self, turn_id: &str, status: crate::events::TurnStatus, source: &str) {
        self.write_turn_end(turn_id, status, source, None);
    }

    /// Close a turn the harness reported as failed, keeping its reason.
    pub fn emit_turn_failed(&self, turn_id: &str, error: &str, source: &str) {
        self.write_turn_end(
            turn_id,
            crate::events::TurnStatus::Errored,
            source,
            Some(error.to_string()),
        );
    }

    fn write_turn_end(
        &self,
        turn_id: &str,
        status: crate::events::TurnStatus,
        source: &str,
        error: Option<String>,
    ) {
        self.set_thought(None);
        if let Some(state_machine) = &self.state_machine {
            state_machine.mark_native_turn_ended(status);
        }
        let _ = self.events.write(&crate::events::Event::TurnEnd {
            ts_ms: now_ms(),
            turn_id: turn_id.to_string(),
            status,
            source: source.to_string(),
            error,
        });
        self.persist_machine_state();
    }
}

pub(crate) fn is_question_tool(tool: &str) -> bool {
    let normalized = tool
        .trim()
        .trim_start_matches("mcp__")
        .replace(['-', '/', ':'], "_")
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "ask_user_question"
            | "askuserquestion"
            | "ask_userquestion"
            | "request_user_input"
            | "requestuserinput"
    ) || normalized.ends_with("_ask_user_question")
        || normalized.ends_with("_askuserquestion")
        || normalized.ends_with("_request_user_input")
}

mod pty_parser;

pub use pty_parser::PiPtyParser;

mod turn;

pub use turn::TurnTracker;

/// the streaming activity decoder bound to one session: `tm _session` feeds it the decoded PTY byte stream. a PTY-sourced harness parses the bytes; for a native-sourced harness the native adapter feeds the sink directly and this is a no-op.
pub struct ActivityDecoder {
    inner: DecoderInner,
}

enum DecoderInner {
    /// pi (and any unknown harness) — parse the byte stream.
    Pty(Box<PiPtyParser>),
    /// Structured harnesses — activity comes from the native adapter, not the
    /// terminal byte stream. The decoder does nothing.
    Native,
}

impl ActivityDecoder {
    /// Build the decoder for a session. The source is chosen statically
    /// from the harness per the R3 spike verdicts.
    pub fn new(harness: Harness, sink: ActivitySink) -> Self {
        let inner = match source_for(harness) {
            ActivitySource::Pty => DecoderInner::Pty(Box::new(PiPtyParser::new(sink))),
            ActivitySource::Native => DecoderInner::Native,
        };
        ActivityDecoder { inner }
    }

    /// Feed a chunk of decoded PTY bytes. No-op for native-sourced
    /// harnesses.
    pub fn handle_chunk(&mut self, bytes: &[u8]) {
        match &mut self.inner {
            DecoderInner::Pty(parser) => parser.feed(bytes),
            DecoderInner::Native => {}
        }
    }

    /// Flush any buffered-but-unemitted activity. Called once on session
    /// exit so a trailing tool-call close / assistant message is not lost.
    pub fn finish(&mut self) {
        match &mut self.inner {
            DecoderInner::Pty(parser) => parser.finish(),
            DecoderInner::Native => {}
        }
    }
}

// native-API harnesses (codex, claude, grok, agy, muse, opencode): the `*_native` modules are the pure decode half, mapping a native event to an [`Activity`]; the `*_transport` modules feed the decoders from a live harness process into the session's [`ActivitySink`], alongside the PTY.

mod acp_diff;
mod agent_commands;
mod agy_hook;
mod agy_native;
mod agy_transport;
mod claude_native;
pub(crate) use claude_native::user_message as claude_user_message;
mod claude_transport;
#[cfg(test)]
mod codex_native;
mod codex_transport;
mod grok_guard;
mod grok_native;
mod grok_transport;
mod mail_ride;
mod muse_native;
pub(crate) use muse_native::MUSE_SESSION_LOG_SOURCE;
pub(crate) mod helpers;
mod muse_transport;
mod native_log_claim;
mod opencode_native;
mod opencode_transport;
mod session_log_tail;
pub(crate) mod streaming_text;
pub(crate) mod thought;
pub(crate) mod tool_output;
pub(crate) mod usage;
pub(crate) use usage::totals as usage_totals;
mod pi_transport;

pub(crate) use acp_diff::acp_file_change;
pub use agent_commands::{codex_skill_prompt, record_claude_commands};
pub(crate) use agy_hook::install_session_hooks as install_agy_session_hooks;
pub use agy_hook::run_agy_hook;
pub(crate) use agy_hook::{SHELL_HOOK_ENV as AGY_SHELL_HOOK_ENV, shell_env as agy_shell_env};
pub use agy_transport::AgySessionLogTransport;
pub(crate) use agy_transport::agy_home;
pub(crate) use agy_transport::command_supports_agy_session_log;
pub(crate) use agy_transport::helper_reports as agy_helper_reports;
pub use claude_native::ClaudeNativeAdapter;
pub use claude_transport::{
    ClaudeTranscriptTransport, HookBridge, cleanup_hook_settings, forward_hook_payload,
    shell_hook_command, shell_quote, write_hook_settings_file,
};
#[cfg(test)]
pub use codex_native::CodexNativeAdapter;
pub(crate) use codex_transport::model_api_tool_names;
pub use codex_transport::{
    CodexAppServer, CodexDeliveryControl, CodexDynamicToolCall, CodexModelApiSnapshot,
    CodexSessionLogTransport, MODEL_API_DYNAMIC_TOOLS_ENV, MODEL_API_HISTORY_ENV,
    MODEL_API_INSTRUCTIONS_ENV,
};
pub use grok_guard::{GrokSessionGuard, GrokTuiGuard};
pub use grok_transport::GrokSessionLogTransport;
pub(crate) use grok_transport::command_supports_grok_session_log;
pub(crate) use grok_transport::encode_session_group;
pub use muse_transport::{MuseMailBridge, MuseSessionLogTransport, forward_muse_mail_payload};
pub(crate) use muse_transport::{
    cleanup_muse_hook_settings, command_supports_muse_policy_hook,
    command_supports_muse_session_log, write_muse_hook_settings,
};
pub use opencode_native::OpenCodeNativeAdapter;
pub use opencode_transport::OpenCodeTransport;
pub(crate) use opencode_transport::launch_blocker as opencode_launch_blocker;
pub use pi_transport::PiGuard;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_event_log_keeps_the_type_tagged_wire_shape() {
        {
            let tc = Activity::ToolCall {
                call_id: None,
                tool: "Bash".into(),
                args_preview: "ls -la".into(),
                status: ToolStatus::Running,
                result: None,
            };
            let json = serde_json::to_value(&tc).unwrap();
            assert_eq!(json["type"], "tool_call");
            assert_eq!(json["tool"], "Bash");
            assert_eq!(json["status"], "running");
            assert!(json.get("result").is_none());

            let q = Activity::Question {
                approval: false,
                prompt: "alpha or beta?".into(),
                options: Some(vec![
                    QuestionOption::new("alpha", None),
                    QuestionOption::new("beta", None),
                ]),
            };
            let json = serde_json::to_value(&q).unwrap();
            assert_eq!(json["type"], "question");
            assert_eq!(json["options"][0]["label"], "alpha");
            let legacy: Activity =
                serde_json::from_str(r#"{"type":"question","prompt":"pick","options":["alpha"]}"#)
                    .unwrap();
            assert_eq!(
                legacy,
                Activity::Question {
                    approval: false,
                    prompt: "pick".into(),
                    options: Some(vec![QuestionOption::new("alpha", None)]),
                }
            );

            let change = Activity::FileChange {
                path: "src/lib.rs".into(),
                change: FileChangeKind::Modified,
                diff: Some("@@ -1 +1 @@".into()),
                additions: Some(1),
                deletions: Some(1),
                tool_call_id: Some("call-1".into()),
                session_id: Some("ses-1".into()),
            };
            let json = serde_json::to_value(&change).unwrap();
            assert_eq!(json["type"], "file_change");
            assert_eq!(json["change"], "modified");

            let usage = Activity::ModelUsage {
                usage: ModelUsage {
                    input_tokens: 123,
                    cached_input_tokens: 45,
                    output_tokens: 67,
                    reasoning_output_tokens: 8,
                },
                provider_message_id: Some("msg-usage-1".into()),
            };
            let json = serde_json::to_value(&usage).unwrap();
            assert_eq!(json["type"], "model_usage");
            assert_eq!(json["input_tokens"], 123);
            assert_eq!(json["cached_input_tokens"], 45);
            assert_eq!(json["provider_message_id"], "msg-usage-1");
        }

        {
            // Activity rides in the same kind-tagged Event enum; a row must
            // serialize and parse back without disturbing the other variants.
            let ev = Event::Activity {
                ts_ms: 1_700_000_000_000,
                turn_id: Some("turn-1".into()),
                source: "claude_hook".into(),
                confidence: crate::events::Confidence::Exact,
                activity: Activity::AssistantMessage {
                    text: "all done".into(),
                    model: None,
                    effort: None,
                },
            };
            let line = serde_json::to_string(&ev).unwrap();
            assert!(line.contains("\"kind\":\"activity\""));
            assert!(line.contains("\"type\":\"assistant_message\""));
            assert!(line.contains("\"turn_id\":\"turn-1\""));
            assert!(line.contains("\"source\":\"claude_hook\""));
            assert!(line.contains("\"confidence\":\"exact\""));
            let back: Event = serde_json::from_str(&line).unwrap();
            match back {
                Event::Activity {
                    activity,
                    turn_id,
                    source,
                    confidence,
                    ..
                } => {
                    assert_eq!(turn_id.as_deref(), Some("turn-1"));
                    assert_eq!(source, "claude_hook");
                    assert_eq!(confidence, crate::events::Confidence::Exact);
                    assert_eq!(
                        activity,
                        Activity::AssistantMessage {
                            text: "all done".into(),
                            model: None,
                            effort: None,
                        }
                    );
                }
                other => panic!("expected Activity, got {other:?}"),
            }
        }

        {
            use std::sync::Arc;
            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let log = EventLog::create(home.path().join("quota-prose.events.jsonl")).unwrap();
            let machine = Arc::new(StateMachine::new(Harness::Claude, log.clone()));
            let sink = ActivitySink::with_state_machine(log, Arc::clone(&machine));
            for text in [
                "I've assigned custody of the skeptic campaign to lead m46086. Now shifting focus to the staffing blocker: the Apple account shows quota exceeded despite clearly working.",
                "You've hit your session limit is the notice this test quotes.",
            ] {
                sink.emit_with(
                    Activity::AssistantMessage {
                        text: text.into(),
                        model: None,
                        effort: None,
                    },
                    "claude_transcript",
                    crate::events::Confidence::Exact,
                    Some("turn-prose"),
                );
                machine.handle_chunk(format!("\n{text}\n").as_bytes());
                assert!(!machine.has_provider_limit_candidate_for_test());
                machine.tick();
                assert!(
                    machine.snapshot().provider_limit_wedge.is_none(),
                    "ordinary completed prose: {text}"
                );
            }
            sink.emit_with(
                Activity::AccountQuotaRefusal {
                    message: "You've hit your session limit".into(),
                },
                "claude_transcript",
                crate::events::Confidence::Exact,
                Some("turn-refused"),
            );
            // native transcript decoding emits the error event and its display text.
            sink.emit_with(
                Activity::AssistantMessage {
                    text: "You've hit your session limit".into(),
                    model: None,
                    effort: None,
                },
                "claude_transcript",
                crate::events::Confidence::Exact,
                Some("turn-refused"),
            );
            assert!(
                machine
                    .snapshot()
                    .provider_limit_wedge
                    .as_ref()
                    .is_some_and(|w| w.provider_event)
            );
        }

        {
            use std::sync::Arc;

            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let log = EventLog::create(home.path().join("limit.events.jsonl")).expect("event log");
            let state_machine = Arc::new(StateMachine::new(Harness::Claude, log.clone()));
            let sink = ActivitySink::with_state_machine(log, Arc::clone(&state_machine));
            let reason = "You've hit your monthly spend limit · raise it at claude.ai/settings/usage?from=cc_cli_limit_message";

            sink.emit_with(
                Activity::AssistantMessage {
                    text: reason.into(),
                    model: Some("claude-opus-5".into()),
                    effort: None,
                },
                "claude_transcript",
                crate::events::Confidence::Exact,
                Some("turn-1"),
            );
            // quoted limit text is a sighting, never an on-sight wedge: the model
            // can discuss a limit without being refused itself.
            assert!(
                state_machine.snapshot().provider_limit_wedge.is_none(),
                "assistant text must not wedge on sight"
            );
            // even completed prose stays non-authoritative after silence.
            assert!(!state_machine.has_provider_limit_candidate_for_test());
            state_machine.tick();
            assert!(state_machine.snapshot().provider_limit_wedge.is_none());
            sink.emit_with(
                Activity::AccountQuotaRefusal {
                    message: reason.into(),
                },
                "claude_transcript",
                crate::events::Confidence::Exact,
                Some("turn-1"),
            );
            let wedged = state_machine
                .snapshot()
                .provider_limit_wedge
                .expect("a stalled refusal must wedge");
            assert_eq!(wedged.reason, reason);

            sink.emit_with(
                Activity::ModelUsage {
                    usage: ModelUsage::default(),
                    provider_message_id: Some("bounced".into()),
                },
                "claude_transcript",
                crate::events::Confidence::Exact,
                Some("turn-1"),
            );
            sink.emit_with(
                Activity::UserMessage {
                    text: "try again".into(),
                    session_id: None,
                    message_id: None,
                },
                "claude_hook",
                crate::events::Confidence::Exact,
                Some("turn-2"),
            );

            // a confirmed wedge stays sticky across bounced prompts: only model
            // work proves service resumed.
            assert!(
                state_machine.snapshot().provider_limit_wedge.is_some(),
                "confirmed wedge must survive bounced prompts"
            );

            sink.emit_with(
                Activity::ModelUsage {
                    usage: ModelUsage {
                        input_tokens: 12,
                        cached_input_tokens: 0,
                        output_tokens: 3,
                        reasoning_output_tokens: 0,
                    },
                    provider_message_id: Some("recovered".into()),
                },
                "claude_transcript",
                crate::events::Confidence::Exact,
                Some("turn-3"),
            );
            assert!(state_machine.snapshot().provider_limit_wedge.is_none());
        }
    }
}
