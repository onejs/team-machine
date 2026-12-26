//! claude native activity adapter: the hook bridge plus the session-transcript JSONL tail.
//! hooks (`tm harness-hook` shim on `PreToolUse`, `PostToolUse`, `Notification`, `Stop`, `UserPromptSubmit`) give exact realtime tool open/close edges; the transcript (`transcript_path`) is authoritative for assistant prose and structured `AskUserQuestion` prompts.
//! this is the pure decode half, fixture-testable without a live claude; the live transport is in `claude_transport.rs`.

use serde::Deserialize;
use serde_json::Value as Json;

use super::{Activity, FileChangeKind, ModelUsage, ToolResult, ToolStatus};

/// claude tools that mutate a file; a successful `PostToolUse` for one also yields a `file_change` row.
const FILE_EDIT_TOOLS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// Edit/MultiEdit/NotebookEdit fail on a missing file, so success means the file was modified; Write is create-or-overwrite and stays `Unknown` without a before snapshot.
fn file_change_kind_for_tool(tool: &str) -> FileChangeKind {
    match tool {
        "Edit" | "MultiEdit" | "NotebookEdit" => FileChangeKind::Modified,
        _ => FileChangeKind::Unknown,
    }
}

/// a claude hook payload as forwarded by the `tm harness-hook` shim; only the fields Team Machine needs are modeled.
#[derive(Debug, Clone, Deserialize)]
pub struct ClaudeHookPayload {
    #[serde(default)]
    pub tool_use_id: Option<String>,
    pub hook_event_name: String,
    /// absolute path to the session transcript JSONL, present on every hook payload.
    #[serde(default)]
    pub transcript_path: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    /// used to give the close event the same argument preview as the open event.
    #[serde(default)]
    pub tool_input: Option<Json>,
    /// present on `UserPromptSubmit`: the exact text submitted, captured as an [`Activity::UserMessage`] for attribution.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Claude Code's own session UUID, mapped onto the Team Machine session.
    #[serde(default)]
    pub session_id: Option<String>,
    /// the tool call's working directory, feeding policy rules with a `cwd` filter.
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// present on `Stop` when it was already continued by a previous Stop-hook decision; the bridge must never block while this is set, or it loops forever.
    #[serde(default)]
    pub stop_hook_active: bool,
    /// the final response can reach the Stop hook before its transcript row.
    #[serde(default)]
    pub last_assistant_message: Option<String>,
    /// present when the hook fired inside a subagent or internal side agent rather than the main agent.
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub error: Option<Json>,
    #[serde(default)]
    pub tool_response: Option<Json>,
    #[serde(default)]
    pub error_details: Option<Json>,
}

pub struct ClaudeNativeAdapter;

impl ClaudeNativeAdapter {
    pub fn parse_hook(raw: &[u8]) -> Option<ClaudeHookPayload> {
        serde_json::from_slice(raw).ok()
    }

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

    /// tool calls are hook-derived on both edges, failures included: mixing hook close events with transcript open events races under live tailing and can invert order.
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
            // only the main agent's question can be answered by the user; a side agent's never sets awaiting_answer.
            if payload.hook_event_name == "PreToolUse" && payload.agent_id.is_none() {
                decode_ask_user_question(input, &mut out);
            }
            return out;
        }

        // the plan is what the person reads and approves, so it is a message, not a tool row.
        if tool == "ExitPlanMode" {
            return input
                .get("plan")
                .and_then(Json::as_str)
                .filter(|plan| payload.hook_event_name == "PreToolUse" && !plan.trim().is_empty())
                .map(|plan| Activity::AssistantMessage {
                    text: plan.trim().to_string(),
                    model: None,
                    effort: None,
                })
                .into_iter()
                .collect();
        }

        let mut out = vec![Activity::ToolCall {
            call_id: payload.tool_use_id.clone(),
            tool: tool.to_string(),
            args_preview: super::args_preview(&tool_input_preview(input)),
            status,
            result,
        }];

        // a successful edit yields a `file_change` row only on `PostToolUse` (applied); without snapshots the op is best-effort (`High`, no diff), but Edit/MultiEdit/NotebookEdit refuse a missing file so success is `Modified`, and only `Write` stays `unknown`.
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

    /// what the finished call printed. a failed call reports its output as the error.
    pub(super) fn hook_output(payload: &ClaudeHookPayload) -> Option<(&str, String)> {
        let tool = payload.tool_name.as_deref()?;
        // the app opens files and edits itself.
        if tool == "Read" || FILE_EDIT_TOOLS.contains(&tool) || super::is_question_tool(tool) {
            return None;
        }
        let printed = match payload.hook_event_name.as_str() {
            "PostToolUse" => payload.tool_response.as_ref()?,
            "PostToolUseFailure" => payload.error.as_ref()?,
            _ => return None,
        };
        let text = match (printed["stdout"].as_str(), printed["stderr"].as_str()) {
            (Some(out), Some(err)) if !out.is_empty() && !err.is_empty() => {
                format!("{}\n{err}", out.trim_end())
            }
            (Some(out), Some(err)) => format!("{out}{err}"),
            _ => super::tool_output::plain_text(printed)?,
        };
        Some((payload.tool_use_id.as_deref()?, text))
    }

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

/// `queued_command` attachments carry a queued human message that never fired a `UserPromptSubmit` hook.
fn decode_transcript_record(record: &Json, out: &mut Vec<Activity>) {
    // rows from a subagent or side agent are not this session's own agent; a question there must never await the user.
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

/// what the person or another agent sent, when this transcript row is a message.
pub(crate) fn user_message(record: &Json) -> Option<String> {
    let mut out = Vec::new();
    decode_transcript_record(record, &mut out);
    out.into_iter().find_map(|activity| match activity {
        Activity::UserMessage { text, .. } => Some(text),
        _ => None,
    })
}

/// a provider quota refusal of this session's own turn. both are required: `isApiErrorMessage` on an assistant record (an agent that cats a log or quotes a banner yields user/tool-result records, which a terminal-text matcher cannot exclude), and a quota phrase (the flag alone also covers transient failures like a dropped connection or `529 Overloaded`, which must not pause an account).
/// auth failures also carry the flag but are not decoded here: `claude_auth_status` measures signed-out accounts.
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

/// only a genuine human message: skips `isMeta` rows, tool-result rows and system/command wrappers (`is_system_wrapper`). the record `uuid` rides onto `message_id` so the transcript copy dedupes against the hook copy (the bridge dedups on trimmed text, as the hook has no uuid).
fn decode_user_record(record: &Json, out: &mut Vec<Activity>) {
    if record.get("toolUseResult").is_some() {
        return;
    }
    if record.get("isMeta").and_then(Json::as_bool) == Some(true) {
        // claude's wrap-up companion signals a live usage limit before the hard API error; "release" clears it on a new prompt.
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

/// `content` is a plain string or typed blocks; a `tool_result` block means not human; text blocks are joined.
fn user_message_text(message: Option<&Json>) -> Option<String> {
    let content = message.and_then(|m| m.get("content"))?;
    if let Some(s) = content.as_str() {
        return Some(s.trim().to_string());
    }
    let blocks = content.as_array()?;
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

/// claude checks a `/goal` after each turn. a `sentinel` record only sets or drops the goal, and a dropped one also reads as met.
fn decode_goal_check(record: &Json, attachment: &Json, out: &mut Vec<Activity>) {
    if attachment["sentinel"] == true {
        return;
    }
    out.push(Activity::ToolCall {
        call_id: record["uuid"].as_str().map(str::to_string),
        tool: super::GOAL_TOOL.to_string(),
        args_preview: super::args_preview(
            &serde_json::json!({
                "checks": attachment["iterations"],
                "met": attachment["met"] == true,
                "reason": attachment["reason"].as_str().unwrap_or_default().chars().take(1_500).collect::<String>(),
            })
            .to_string(),
        ),
        status: ToolStatus::Done,
        result: Some(ToolResult::Ok { exit_code: None }),
    });
}

/// surfaced attachments are a goal check and a `queued_command` with a human `prompt` typed while the agent was busy; the transcript is their only source. other command modes (`task-notification`) are machine wrappers filtered by `is_system_wrapper`.
fn decode_attachment_record(record: &Json, out: &mut Vec<Activity>) {
    let attachment = record.get("attachment");
    if let Some(goal) = attachment.filter(|attachment| attachment["type"] == "goal_status") {
        decode_goal_check(record, goal, out);
        return;
    }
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

/// wrappers on `user`/`queued_command` records that are not human prose: slash-command expansions, local-command echoes, task notifications, system reminders, the interrupt sentinel.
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

fn decode_content_block(block: &Json, model: Option<&str>, out: &mut Vec<Activity>) {
    let block_type = block.get("type").and_then(Json::as_str).unwrap_or("");
    match block_type {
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
        // `AskUserQuestion` surfaces as a `question`; regular tool boundaries come from hooks only so live timing cannot reorder open/close rows.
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
        _ => {}
    }
}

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

fn edited_path(input: &Json) -> Option<String> {
    input
        .get("file_path")
        .or_else(|| input.get("notebook_path"))
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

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
                permission_mode: None,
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
                tool_response: None,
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
        // verbatim from real transcripts of 2026-08-19.
        {
            let refusal = |line: &str| {
                ClaudeNativeAdapter::decode_transcript_rows([line])
                    .into_iter()
                    .find_map(|activity| match activity {
                        Activity::AccountQuotaRefusal { message } => Some(message),
                        _ => None,
                    })
            };

            assert_eq!(
            refusal(
                r#"{"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant","content":[{"type":"text","text":"You've hit your weekly limit · resets Aug 24 at 5am (Pacific/Honolulu)"}]}}"#
            )
            .as_deref(),
            Some("You've hit your weekly limit · resets Aug 24 at 5am (Pacific/Honolulu)")
        );
            assert!(
            refusal(
                r#"{"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant","content":[{"type":"text","text":"You've reached your Fable 5 limit. Run /usage-credits to continue or switch models with /model."}]}}"#
            )
            .is_some()
        );

            // negative control: same flag, transient failure; pausing an account for a dropped connection would be worse than the gap.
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

            // negative control: the limit text in records the session did not author (a log, a tool printout), which is why the flag is required.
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
                // an assistant record without the flag: the model discussing the banner.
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
}
