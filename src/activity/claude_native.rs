//! claude native activity adapter — the hook bridge + session-transcript
//! JSONL tail (`plans/r3-api-spike.md`: claude → native API, the
//! "moshi-hook" mechanism).
//!
//! Two surfaces, used together:
//!
//! 1. **hooks** give exact realtime *triggers*. Team Machine registers a tiny
//!    `tm harness-hook` shim for `PreToolUse`, `PostToolUse`,
//!    `Notification`, `Stop`, `UserPromptSubmit`. each shim invocation
//!    forwards its stdin JSON payload to the daemon. every payload carries
//!    `transcript_path`. `PreToolUse` plus `PostToolUse` /
//!    `PostToolUseFailure` give exact tool open / close edges without
//!    racing the transcript tail.
//! 2. **the transcript JSONL** (`transcript_path`) gives exact *content* —
//!    `assistant` records hold a `content` array of typed blocks
//!    (`text`, `tool_use`, `thinking`). The transcript is authoritative
//!    for assistant prose and structured `AskUserQuestion` prompts, but
//!    regular tool boundaries are emitted from hooks only.
//!
//! This module is the pure decode half. [`ClaudeHookPayload`] models a
//! forwarded hook payload; [`ClaudeNativeAdapter::decode_transcript_rows`]
//! maps appended transcript JSONL rows to [`Activity`]. The live
//! transport (the `_harness-hook` shim, the settings merge, the file
//! tail) is in `claude_transport.rs`; decode lives here so it is
//! fixture-testable without a live claude process.

use serde::Deserialize;
use serde_json::Value as Json;

use super::{Activity, FileChangeKind, ModelUsage, ToolResult, ToolStatus};

/// claude tools that mutate a file. A successful `PostToolUse` for one of
/// these yields a `file_change` row in addition to the `tool_call`, so the
/// timeline and M2 attribution see the path that was edited.
const FILE_EDIT_TOOLS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// Classify a successful file edit by the tool's own contract: Edit /
/// MultiEdit / NotebookEdit fail on a missing file, so success always means
/// the file existed and was modified. Write is create-or-overwrite and stays
/// `Unknown` without a before snapshot.
fn file_change_kind_for_tool(tool: &str) -> FileChangeKind {
    match tool {
        "Edit" | "MultiEdit" | "NotebookEdit" => FileChangeKind::Modified,
        _ => FileChangeKind::Unknown,
    }
}

/// A claude hook payload, as forwarded to the daemon by the `tm
/// harness-hook` shim. Only the fields Team Machine needs are modeled; the
/// rest of the payload is ignored.
#[derive(Debug, Clone, Deserialize)]
pub struct ClaudeHookPayload {
    /// native identity present on both tool hook edges.
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// `PreToolUse` | `PostToolUse` | `PostToolUseFailure` | `Stop` |
    /// `Notification` | …
    pub hook_event_name: String,
    /// Absolute path to the session transcript JSONL. Present on every
    /// hook payload — the daemon reads its newly-appended rows.
    #[serde(default)]
    pub transcript_path: Option<String>,
    /// Present on `PreToolUse` / `PostToolUse`.
    #[serde(default)]
    pub tool_name: Option<String>,
    /// Present on `PreToolUse` / `PostToolUse`; used to give the close
    /// event the same argument preview as the open event when possible.
    #[serde(default)]
    pub tool_input: Option<Json>,
    /// Present on `UserPromptSubmit` — the exact text the user submitted.
    /// Captured as an [`Activity::UserMessage`] so attribution can answer
    /// "why does this exist?" with the prompt that drove the turn.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Claude Code's own session UUID. Present on every hook payload; we
    /// map it onto the Team Machine session so `list`/`status` can show the
    /// claude↔Team Machine id correspondence.
    #[serde(default)]
    pub session_id: Option<String>,
    /// The working directory of the tool call, as Claude Code reports it.
    /// Feeds policy rules with a `cwd` filter (e.g. the primary-checkout
    /// branch guard).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Present on `Stop`: true when the stop was already continued by a
    /// previous Stop-hook decision. A second block would loop forever, so
    /// the bridge must never block while this is set.
    #[serde(default)]
    pub stop_hook_active: bool,
    /// the final response can reach the Stop hook before its transcript row.
    #[serde(default)]
    pub last_assistant_message: Option<String>,
    /// Present when the hook fired inside a subagent or an internal side
    /// agent (Claude Code's drafted-feedback flow among them) rather than
    /// the session's main agent.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Present on `StopFailure`: the API error that ended the turn.
    #[serde(default)]
    pub error: Option<Json>,
    #[serde(default)]
    pub error_details: Option<Json>,
}

/// Pure decoder for the claude native surfaces.
pub struct ClaudeNativeAdapter;

impl ClaudeNativeAdapter {
    /// Parse a forwarded hook payload. Returns the payload typed; the
    /// caller uses `hook_event_name` to decide whether to re-read the
    /// transcript and `transcript_path` to find it.
    pub fn parse_hook(raw: &[u8]) -> Option<ClaudeHookPayload> {
        serde_json::from_slice(raw).ok()
    }

    /// True if a hook event is one whose firing should trigger a
    /// transcript re-read. (`PostToolUse` lands a `tool_result`; `Stop`
    /// lands the final assistant turn; `UserPromptSubmit` opens a turn.)
    pub fn hook_triggers_reread(event: &str) -> bool {
        matches!(
            event,
            "PreToolUse"
                | "PostToolUse"
                | "PostToolUseFailure"
                | "Stop"
                | "StopFailure"
                | "UserPromptSubmit"
                | "Notification"
        )
    }

    /// Decode activity that is present directly in the hook payload
    /// rather than the transcript. Tool calls are hook-derived on both
    /// edges, including failed calls; mixing hook close events with
    /// transcript open events races under live tailing and can invert
    /// order.
    pub fn decode_hook_activity(payload: &ClaudeHookPayload) -> Vec<Activity> {
        let (status, result) = match payload.hook_event_name.as_str() {
            "PreToolUse" => (ToolStatus::Running, None),
            "PostToolUse" => (ToolStatus::Done, Some(ToolResult::Ok { exit_code: None })),
            "PostToolUseFailure" => (
                ToolStatus::Done,
                Some(ToolResult::Error {
                    exit_code: None,
                    message: payload
                        .error
                        .as_ref()
                        .and_then(Json::as_str)
                        .map(str::to_owned),
                }),
            ),
            _ => return Vec::new(),
        };
        let Some(tool) = payload.tool_name.as_deref() else {
            return Vec::new();
        };
        let input = payload.tool_input.as_ref().unwrap_or(&Json::Null);
        if super::is_question_tool(tool) {
            let mut out = Vec::new();
            // only the main agent's question can be answered by the user or
            // `tm session answer`; a side agent's never sets awaiting_answer.
            if payload.hook_event_name == "PreToolUse" && payload.agent_id.is_none() {
                decode_ask_user_question(input, &mut out);
            }
            return out;
        }

        let mut out = vec![Activity::ToolCall {
            call_id: payload.tool_use_id.clone(),
            tool: tool.to_string(),
            args_preview: super::args_preview(&tool_input_preview(input)),
            status,
            result,
        }];

        // A successful edit of a file produces a `file_change` row carrying
        // the path — the structured evidence the timeline and M2 attribute
        // from. Only on `PostToolUse` (the edit actually applied): a
        // `PreToolUse` hasn't run yet, a `PostToolUseFailure` did not
        // change the file. Without before/after snapshots the op is
        // best-effort (`High`, not `Exact`) and the diff is absent — but the
        // tool's own contract classifies most ops: Edit/MultiEdit/NotebookEdit
        // refuse to run on a missing file, so a successful one always
        // `Modified`. Only `Write` (create-or-overwrite) stays `unknown`.
        if payload.hook_event_name == "PostToolUse"
            && FILE_EDIT_TOOLS.contains(&tool)
            && let Some(path) = edited_path(input)
        {
            out.push(Activity::FileChange {
                path,
                change: file_change_kind_for_tool(tool),
                diff: None,
                additions: None,
                deletions: None,
                tool_call_id: payload.tool_use_id.clone(),
                session_id: None,
            });
        }
        out
    }

    /// Decode newly-appended transcript JSONL rows into activity. Each
    /// `line` is one JSONL record. Unknown record types are skipped.
    pub fn decode_transcript_rows<'a, I>(lines: I) -> Vec<Activity>
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut out = Vec::new();
        for line in lines {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Json>(line) else {
                continue;
            };
            decode_transcript_record(&value, &mut out);
        }
        out
    }
}

/// Decode one transcript JSONL record. `assistant` records carry a
/// `message.content` array of typed blocks; `user` records carry a human
/// message (string content, or text blocks); `attachment` records of
/// `attachment.type == "queued_command"` carry a queued/coalesced human
/// message that never fired a `UserPromptSubmit` hook.
fn decode_transcript_record(record: &Json, out: &mut Vec<Activity>) {
    // rows written by a subagent or side agent are not this session's own
    // agent speaking; a question there must never await the user's answer.
    if record
        .get("isSidechain")
        .and_then(Json::as_bool)
        .unwrap_or(false)
        || record.get("agentId").is_some_and(|v| !v.is_null())
    {
        return;
    }
    let record_type = record.get("type").and_then(Json::as_str).unwrap_or("");
    match record_type {
        "assistant" => decode_assistant_record(record, out),
        "user" => decode_user_record(record, out),
        "attachment" => decode_attachment_record(record, out),
        _ => {}
    }
}

/// A provider refusal of THIS session's own turn, for quota specifically.
///
/// Two conditions, both required, and the pair is the whole point:
///
/// 1. `isApiErrorMessage` on an **assistant** record. Claude Code sets it when
///    the API refused the request it just made, so the record is a statement
///    the session made about its own turn. An agent that cats a log or quotes a
///    limit banner produces a `user` or tool-result record, which never reaches
///    this function — that false positive is exactly what a matcher over
///    terminal text cannot exclude.
/// 2. A quota phrase. The flag alone only means "API error", and transient
///    failures carry it too: `API Error: Connection lost mid-response`,
///    `529 Overloaded`, `ENOTFOUND`. Pausing an account for a dropped
///    connection would be worse than the routing gap this closes.
///
/// Auth failures (`401 OAuth access token has been revoked`) also carry the
/// flag and are deliberately NOT decoded here — `claude_auth_status` measures
/// signed-out accounts directly, and this path is scoped to quota.
fn decode_account_quota_refusal(record: &Json, message: Option<&Json>, out: &mut Vec<Activity>) {
    if !record
        .get("isApiErrorMessage")
        .and_then(Json::as_bool)
        .unwrap_or(false)
    {
        return;
    }
    let text = message
        .and_then(|message| message.get("content"))
        .map(|content| match content {
            Json::String(text) => text.clone(),
            Json::Array(blocks) => blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Json::as_str))
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        })
        .unwrap_or_default();
    if crate::harness_filter::is_usage_limit_banner(text.trim()) {
        out.push(Activity::AccountQuotaRefusal {
            message: text.trim().to_string(),
        });
    }
}

/// Decode an `assistant` record's `message.content[]` typed blocks.
fn decode_assistant_record(record: &Json, out: &mut Vec<Activity>) {
    let message = record.get("message");
    decode_account_quota_refusal(record, message, out);
    let usage = message.and_then(|message| message.get("usage"));
    let model = message
        .and_then(|row| row.get("model"))
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty() && !model.starts_with('<'))
        .filter(|_| {
            usage
                .and_then(|usage| usage.get("output_tokens"))
                .and_then(Json::as_u64)
                .is_some_and(|tokens| tokens > 0)
                || message
                    .and_then(|message| message.get("id"))
                    .and_then(Json::as_str)
                    .is_some_and(|id| id.starts_with("msg_"))
        });
    let content = message
        .and_then(|m| m.get("content"))
        .and_then(Json::as_array);
    let Some(content) = content else {
        return;
    };
    for block in content {
        decode_content_block(block, model, out);
    }
    if let Some(usage) = usage
        && let (Some(input_tokens), Some(output_tokens)) = (
            usage.get("input_tokens").and_then(Json::as_u64),
            usage.get("output_tokens").and_then(Json::as_u64),
        )
    {
        let cache_creation_input_tokens = usage
            .get("cache_creation_input_tokens")
            .and_then(Json::as_u64)
            .unwrap_or(0);
        let cached_input_tokens = usage
            .get("cache_read_input_tokens")
            .and_then(Json::as_u64)
            .unwrap_or(0);
        out.push(Activity::ModelUsage {
            usage: ModelUsage {
                input_tokens: input_tokens
                    .saturating_add(cache_creation_input_tokens)
                    .saturating_add(cached_input_tokens),
                cached_input_tokens,
                output_tokens,
                reasoning_output_tokens: usage
                    .pointer("/output_tokens_details/thinking_tokens")
                    .and_then(Json::as_u64)
                    .unwrap_or(0),
            },
            provider_message_id: message
                .and_then(|message| message.get("id"))
                .and_then(Json::as_str)
                .map(str::to_string),
        });
    }
}

/// Decode a `user` record into an [`Activity::UserMessage`] — but only a
/// genuine human message. Skips `isMeta` rows, tool-result rows
/// (`toolUseResult` present, or a `tool_result` content block), and any
/// content that begins with a system/command wrapper (`is_system_wrapper`).
///
/// The record `uuid` rides onto `message_id` so the message has a stable
/// id and a transcript-derived copy can be deduped against the
/// hook-derived copy of the same logical prompt (the bridge keys dedup on
/// trimmed text, since the hook payload carries no uuid).
fn decode_user_record(record: &Json, out: &mut Vec<Activity>) {
    // tool results are not human prose; they arrive on `user` records but
    // carry a `toolUseResult` sibling or a `tool_result` content block.
    if record.get("toolUseResult").is_some() {
        return;
    }
    if record.get("isMeta").and_then(Json::as_bool) == Some(true) {
        // claude's wrap-up turn companion signals a live usage limit before the
        // turn ends with a hard API error; "release" clears that note on a new prompt.
        if record.get("usageLimitNote").and_then(Json::as_str) == Some("wrap_up") {
            let message = user_message_text(record.get("message"))
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "Usage limit reached; wrapping up".to_string());
            out.push(Activity::AccountQuotaRefusal { message });
        }
        return;
    }
    let Some(text) = user_message_text(record.get("message")) else {
        return;
    };
    if text.is_empty() || is_system_wrapper(&text) {
        return;
    }
    let message_id = record
        .get("uuid")
        .and_then(Json::as_str)
        .map(str::to_string);
    let session_id = record
        .get("sessionId")
        .and_then(Json::as_str)
        .map(str::to_string);
    out.push(Activity::UserMessage {
        text,
        session_id,
        message_id,
    });
}

/// Pull the human-readable text out of a `user` record's `message`. The
/// `content` is either a plain string or an array of typed blocks; a
/// `tool_result` block means this is not a human message. Text blocks are
/// joined so a multi-block prose message is captured whole.
fn user_message_text(message: Option<&Json>) -> Option<String> {
    let content = message.and_then(|m| m.get("content"))?;
    if let Some(s) = content.as_str() {
        return Some(s.trim().to_string());
    }
    let blocks = content.as_array()?;
    // any tool_result block ⇒ this is a tool result, not human prose.
    if blocks
        .iter()
        .any(|b| b.get("type").and_then(Json::as_str) == Some("tool_result"))
    {
        return None;
    }
    let joined = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Json::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Json::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    Some(joined.trim().to_string())
}

/// Decode an `attachment` record. The only attachment Team Machine surfaces is
/// a `queued_command` carrying a human `prompt` that was typed while the
/// agent was busy — Claude enqueues/coalesces these and never fires a
/// `UserPromptSubmit` hook for them, so the transcript is their only
/// source. `commandMode == "task-notification"` (and other non-`prompt`
/// modes) carry machine-generated wrappers, filtered by `is_system_wrapper`.
fn decode_attachment_record(record: &Json, out: &mut Vec<Activity>) {
    let attachment = record.get("attachment");
    if attachment
        .and_then(|a| a.get("type"))
        .and_then(Json::as_str)
        != Some("queued_command")
    {
        return;
    }
    let text = attachment
        .and_then(|a| a.get("prompt"))
        .and_then(Json::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() || is_system_wrapper(&text) {
        return;
    }
    let session_id = record
        .get("sessionId")
        .and_then(Json::as_str)
        .map(str::to_string);
    out.push(Activity::UserMessage {
        text,
        session_id,
        message_id: record
            .get("uuid")
            .and_then(Json::as_str)
            .map(str::to_string),
    });
}

/// System/command wrappers that ride on `user` / `queued_command` records
/// but are not human prose — slash-command expansions, local-command
/// echoes, task-notification payloads, system reminders, and the
/// interrupt sentinel. A message whose text starts with one of these is
/// machinery, not something the user typed.
fn is_system_wrapper(text: &str) -> bool {
    const WRAPPERS: &[&str] = &[
        "<command-",
        "<local-command-",
        "<local-command-caveat>",
        "<task-notification",
        "<system-reminder",
        "[Request interrupted",
    ];
    WRAPPERS.iter().any(|w| text.starts_with(w))
}

/// Decode one `assistant.message.content[]` block. `model` is the
/// transcript record's reported model id, attached to prose blocks.
fn decode_content_block(block: &Json, model: Option<&str>, out: &mut Vec<Activity>) {
    let block_type = block.get("type").and_then(Json::as_str).unwrap_or("");
    match block_type {
        // a prose block
        "text" => {
            let text = block
                .get("text")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if !text.is_empty() {
                out.push(Activity::AssistantMessage {
                    text,
                    model: model.map(str::to_string),
                    effort: None,
                });
            }
        }
        // `AskUserQuestion` is the structured-question tool — surface it
        // as a `question`. Regular tool boundaries come from hooks only
        // so live hook/transcript timing cannot reorder open/close rows.
        "tool_use" => {
            let name = block
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or("tool")
                .to_string();
            let input = block.get("input").unwrap_or(&Json::Null);
            if name == "AskUserQuestion" {
                decode_ask_user_question(input, out);
            }
        }
        // `thinking` blocks are not activity — skipped.
        _ => {}
    }
}

/// Decode an `AskUserQuestion` tool_input → one `question` per question.
/// claude's shape: `tool_input.questions[] = { question, header,
/// options[] }` where each option is `{ label, description }`.
fn decode_ask_user_question(input: &Json, out: &mut Vec<Activity>) {
    let questions = input
        .get("questions")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    for q in &questions {
        let prompt = q
            .get("question")
            .or_else(|| q.get("header"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if prompt.is_empty() {
            continue;
        }
        out.push(Activity::Question {
            approval: false,
            prompt,
            options: super::question_options_from_json(q.get("options")),
        });
    }
}

/// The path a file-edit tool targeted. `Edit` / `MultiEdit` / `Write` use
/// `file_path`; `NotebookEdit` uses `notebook_path`.
fn edited_path(input: &Json) -> Option<String> {
    input
        .get("file_path")
        .or_else(|| input.get("notebook_path"))
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Build a short args preview from a tool_use `input` object. Prefers the
/// well-known fields claude tools use (`command`, `file_path`, `pattern`,
/// `path`); falls back to compact JSON.
fn tool_input_preview(input: &Json) -> String {
    for key in ["command", "file_path", "pattern", "path", "url", "query"] {
        if let Some(v) = input.get(key).and_then(Json::as_str) {
            return v.to_string();
        }
    }
    serde_json::to_string(input).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::QuestionOption;

    #[test]
    fn claude_hook_decodes_edits_and_questions() {
        {
            let raw = br#"{
            "hook_event_name": "PostToolUse",
            "transcript_path": "/home/u/.claude/projects/x/abc.jsonl",
            "tool_name": "Edit",
            "tool_use_id": "edit-1",
            "tool_input": { "file_path": "/repo/src/lib.rs" }
        }"#;
            let p = ClaudeNativeAdapter::parse_hook(raw).expect("parse");
            let acts = ClaudeNativeAdapter::decode_hook_activity(&p);
            assert_eq!(acts.len(), 2, "expected tool_call + file_change: {acts:?}");
            assert!(matches!(acts[0], Activity::ToolCall { .. }));
            assert_eq!(
                acts[1],
                Activity::FileChange {
                    path: "/repo/src/lib.rs".into(),
                    // Edit refuses a missing file, so a successful one is a
                    // certain modification (Write would stay Unknown).
                    change: FileChangeKind::Modified,
                    diff: None,
                    additions: None,
                    deletions: None,
                    tool_call_id: Some("edit-1".into()),
                    session_id: None,
                }
            );
        }

        {
            let payload = ClaudeHookPayload {
                tool_use_id: None,
                hook_event_name: "PreToolUse".into(),
                transcript_path: None,
                tool_name: Some("AskUserQuestion".into()),
                tool_input: Some(serde_json::json!({
                    "questions": [{
                        "header": "Deploy target",
                        "question": "Where should I deploy?",
                        "options": [
                            {"label": "staging", "description": "safe validation"},
                            {"label": "production"}
                        ]
                    }]
                })),
                prompt: None,
                session_id: Some("claude-session".into()),
                cwd: None,
                stop_hook_active: false,
                last_assistant_message: None,
                agent_id: None,
                error: None,
                error_details: None,
            };

            let acts = ClaudeNativeAdapter::decode_hook_activity(&payload);
            assert_eq!(
                acts,
                vec![Activity::Question {
                    approval: false,
                    prompt: "Where should I deploy?".into(),
                    options: Some(vec![
                        QuestionOption::new("staging", Some("safe validation".into())),
                        QuestionOption::new("production", None),
                    ]),
                }]
            );
        }
    }

    #[test]
    fn claude_transcript_decodes_usage_and_classifies_refusals() {
        // The three cases that decide whether this feature is safe. Contents are
        // verbatim from real transcripts under
        // `~/.ccs/instances/*/projects/*/*.jsonl` on 2026-08-19.
        {
            let refusal = |line: &str| {
                ClaudeNativeAdapter::decode_transcript_rows([line])
                    .into_iter()
                    .find_map(|activity| match activity {
                        Activity::AccountQuotaRefusal { message } => Some(message),
                        _ => None,
                    })
            };

            // POSITIVE: our own turn was refused for quota.
            assert_eq!(
            refusal(
                r#"{"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant","content":[{"type":"text","text":"You've hit your weekly limit · resets Aug 24 at 5am (Pacific/Honolulu)"}]}}"#
            )
            .as_deref(),
            Some("You've hit your weekly limit · resets Aug 24 at 5am (Pacific/Honolulu)")
        );
            // and the per-model wording, which names the model rather than "usage".
            assert!(
            refusal(
                r#"{"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant","content":[{"type":"text","text":"You've reached your Fable 5 limit. Run /usage-credits to continue or switch models with /model."}]}}"#
            )
            .is_some()
        );

            // NEGATIVE CONTROL 1: same flag, transient failure. Pausing an account
            // because a connection dropped would be worse than the gap this closes.
            for transient in [
                "API Error: Connection lost mid-response. The response above may be incomplete.",
                "API Error: 529 Overloaded. This is a server-side issue, usually temporary.",
                "API Error: Unable to connect to API (ENOTFOUND)",
                "Failed to authenticate. API Error: 401 OAuth access token has been revoked.",
            ] {
                let line = format!(
                    r#"{{"type":"assistant","isApiErrorMessage":true,"message":{{"role":"assistant","content":[{{"type":"text","text":{}}}]}}}}"#,
                    serde_json::to_string(transient).expect("json string")
                );
                assert_eq!(refusal(&line), None, "must not pause on: {transient}");
            }

            // NEGATIVE CONTROL 2: the exact limit text, but in records the session
            // did not author — an agent reading a log or a tool printing it. This
            // is the false positive a matcher over terminal text cannot exclude,
            // and it is the whole reason the flag is required.
            let quoted = "You've hit your weekly limit · resets Aug 24 at 5am (Pacific/Honolulu)";
            for line in [
                format!(
                    r#"{{"type":"user","message":{{"role":"user","content":{}}}}}"#,
                    serde_json::to_string(quoted).expect("json string")
                ),
                format!(
                    r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","content":{}}}]}}}}"#,
                    serde_json::to_string(quoted).expect("json string")
                ),
                // an assistant record WITHOUT the flag: the model merely discussing
                // the banner, e.g. while investigating this very bug.
                format!(
                    r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":{}}}]}}}}"#,
                    serde_json::to_string(quoted).expect("json string")
                ),
            ] {
                assert_eq!(
                    refusal(&line),
                    None,
                    "must not pause on quoted text: {line}"
                );
            }

            // Claude Code wrap_up turn companion signals a live usage limit mid-turn;
            // release on a later prompt is ignored cleanly.
            let wrap_up = r#"{"type":"user","isMeta":true,"turnCompanion":true,"usageLimitNote":"wrap_up","message":{"role":"user","content":"[Usage limit reached; a short grace allowance remains, then this turn is cut off without warning.]"}}"#;
            let decoded = ClaudeNativeAdapter::decode_transcript_rows([wrap_up]);
            assert_eq!(
            decoded,
            vec![Activity::AccountQuotaRefusal {
                message: "[Usage limit reached; a short grace allowance remains, then this turn is cut off without warning.]".into(),
            }]
        );
            let release = r#"{"type":"user","isMeta":true,"turnCompanion":true,"usageLimitNote":"release","message":{"role":"user","content":"[Earlier usage-limit notes no longer apply.]"}}"#;
            assert!(ClaudeNativeAdapter::decode_transcript_rows([release]).is_empty());
        }

        {
            let row = r#"{"type":"assistant","message":{"id":"msg-usage-1","model":"configured-backend-1","usage":{
            "input_tokens":100,
            "cache_creation_input_tokens":20,
            "cache_read_input_tokens":30,
            "output_tokens":40,
            "output_tokens_details":{"thinking_tokens":7}
        },"content":[{"type":"text","text":"Done."}]}}"#;
            let acts = ClaudeNativeAdapter::decode_transcript_rows([row]);
            assert_eq!(
                acts,
                vec![
                    Activity::AssistantMessage {
                        text: "Done.".into(),
                        model: Some("configured-backend-1".into()),
                        effort: None,
                    },
                    Activity::ModelUsage {
                        usage: ModelUsage {
                            input_tokens: 150,
                            cached_input_tokens: 30,
                            output_tokens: 40,
                            reasoning_output_tokens: 7,
                        },
                        provider_message_id: Some("msg-usage-1".into()),
                    },
                ]
            );
        }
    }

    // --- P0: genuine human user messages from the transcript ---------------

    // --- P0: queued/coalesced human messages from attachments --------------
}
