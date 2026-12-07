//! codex app-server activity adapter — the JSON-RPC notification decoder
//! kept for fixture coverage of the historical app-server protocol.
//!
//! Current Codex TUI builds no longer expose the old `--remote` path, so
//! the runtime transport tails Codex session JSONL instead. This decoder
//! still maps one app-server frame value to zero-or-more [`Activity`]
//! events for recorded fixtures and for any future app-server client.
//!
//! ## notification → activity mapping
//!
//! codex's per-item lifecycle is always `item/started` → item deltas →
//! `item/completed`. The mapping (notification `method` → activity):
//!
//! - `item/started`   with a tool item → `tool_call` (`running`)
//! - `item/completed` with a tool item → `tool_call` (`done`)
//! - `item/completed` with an agent-message item → `assistant_message`
//! - `item/tool/requestUserInput` (a `ToolRequestUserInput` server
//!   request) → `question`, with structured `{label, description?}`
//!   `options[]` mapped 1:1.
//!
//! best-effort: an unrecognized notification yields no activity.

use serde_json::Value as Json;

use super::{Activity, ToolResult, ToolStatus};

/// Pure decoder for codex app-server notifications. Holds no transport —
/// `serve.rs` / `pty.rs` own the JSON-RPC client and feed frames here.
pub struct CodexNativeAdapter;

impl CodexNativeAdapter {
    /// Decode one JSON-RPC message into activity events. Both server
    /// *notifications* (`method` + `params`, no `id`) and server
    /// *requests* (`method` + `params` + `id`) are accepted — codex's
    /// item lifecycle arrives as notifications, but the user-input prompt
    /// is a server *request* (`item/tool/requestUserInput`). Unknown
    /// methods produce an empty vec.
    pub fn decode_notification(value: &Json) -> Vec<Activity> {
        let method = value.get("method").and_then(Json::as_str).unwrap_or("");
        let params = value.get("params").unwrap_or(&Json::Null);
        match method {
            "item/started" => decode_item(params, ToolStatus::Running)
                .into_iter()
                .collect(),
            "item/completed" => decode_item(params, ToolStatus::Done).into_iter().collect(),
            // the structured user-input prompt. `item/tool/requestUserInput`
            // is the real app-server method (a server *request*);
            // `request_user_input` is the name the generated schema's
            // description uses — accept both.
            "item/tool/requestUserInput" | "request_user_input" => decode_question(params),
            _ => Vec::new(),
        }
    }
}

/// Decode an `item/started` | `item/completed` notification. The `item`
/// is a typed `ThreadItem`: a tool variant → `tool_call`; an
/// agent-message variant (only meaningful on completion) →
/// `assistant_message`.
fn decode_item(params: &Json, status: ToolStatus) -> Option<Activity> {
    let item = params.get("item").unwrap_or(params);
    let item_type = item
        .get("type")
        .or_else(|| item.get("itemType"))
        .and_then(Json::as_str)
        .unwrap_or("");

    match item_type {
        // command execution: { command, cwd, exitCode, status, ... }
        "commandExecution" | "command_execution" => {
            let cmd = item
                .get("command")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string();
            Some(Activity::ToolCall {
                call_id: item.get("id").and_then(Json::as_str).map(str::to_string),
                tool: "bash".to_string(),
                args_preview: preview(&cmd),
                status,
                result: tool_result_for_item(item, status),
            })
        }
        // file change: { changes, status }
        "fileChange" | "file_change" => {
            let target = item
                .get("changes")
                .and_then(Json::as_array)
                .and_then(|c| c.first())
                .and_then(|c| c.get("path"))
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string();
            Some(Activity::ToolCall {
                call_id: item.get("id").and_then(Json::as_str).map(str::to_string),
                tool: "edit".to_string(),
                args_preview: preview(&target),
                status,
                result: tool_result_for_item(item, status),
            })
        }
        // MCP tool call: { server, tool, arguments, status, result }
        "mcpToolCall" | "mcp_tool_call" | "toolCall" | "tool_call" | "dynamicToolCall"
        | "dynamic_tool_call" => {
            let tool = item
                .get("tool")
                .and_then(Json::as_str)
                .unwrap_or("tool")
                .to_string();
            let args = item
                .get("server")
                .and_then(Json::as_str)
                .map(|server| {
                    let arguments = item.get("arguments").map(compact_json).unwrap_or_default();
                    if arguments.is_empty() {
                        format!("server={server}")
                    } else {
                        format!("server={server} {arguments}")
                    }
                })
                .or_else(|| item.get("arguments").map(compact_json))
                .unwrap_or_default();
            Some(Activity::ToolCall {
                call_id: item.get("id").and_then(Json::as_str).map(str::to_string),
                tool,
                args_preview: preview(&args),
                status,
                result: tool_result_for_item(item, status),
            })
        }
        // an assistant prose item — only emit on completion (a `started`
        // agent-message is an empty shell; deltas fill it in).
        "agentMessage" | "agent_message" => {
            if !matches!(status, ToolStatus::Done) {
                return None;
            }
            let text = item
                .get("text")
                .or_else(|| item.get("content"))
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                return None;
            }
            Some(Activity::AssistantMessage {
                text,
                model: None,
                effort: None,
            })
        }
        _ => None,
    }
}

fn tool_result_for_item(item: &Json, status: ToolStatus) -> Option<ToolResult> {
    if !matches!(status, ToolStatus::Done) {
        return None;
    }

    let exit_code = item
        .get("exitCode")
        .or_else(|| item.get("exit_code"))
        .and_then(Json::as_i64)
        .and_then(|code| i32::try_from(code).ok());
    let status_text = item
        .get("status")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let message = item
        .get("error")
        .or_else(|| item.get("message"))
        .and_then(Json::as_str)
        .map(str::to_string);

    if exit_code.is_some_and(|code| code != 0)
        || matches!(
            status_text.as_str(),
            "failed" | "error" | "errored" | "canceled" | "cancelled"
        )
        || message.is_some()
    {
        return Some(ToolResult::Error { exit_code, message });
    }

    if exit_code == Some(0)
        || matches!(
            status_text.as_str(),
            "done" | "completed" | "complete" | "success" | "succeeded"
        )
    {
        return Some(ToolResult::Ok { exit_code });
    }

    None
}

/// Decode an `item/tool/requestUserInput` params object → one `question`
/// per `ToolRequestUserInputQuestion { header, question, options[] }`.
fn decode_question(params: &Json) -> Vec<Activity> {
    let questions = params
        .get("questions")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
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
    out
}

fn compact_json(value: &Json) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

use super::args_preview as preview;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::QuestionOption;

    #[test]
    fn codex_notifications_decode_tools_and_questions() {
        {
            let notif = serde_json::json!({
                "method": "item/completed",
                "params": { "item": {
                    "type": "commandExecution",
                    "id": "command-one",
                    "command": "node test.js",
                    "exitCode": 0
                }}
            });
            let acts = CodexNativeAdapter::decode_notification(&notif);
            assert_eq!(
                acts[0],
                Activity::ToolCall {
                    call_id: Some("command-one".into()),
                    tool: "bash".into(),
                    args_preview: "node test.js".into(),
                    status: ToolStatus::Done,
                    result: Some(ToolResult::Ok { exit_code: Some(0) }),
                }
            );
        }

        {
            // the live app-server delivers the prompt as a server *request*
            // named `item/tool/requestUserInput` carrying an `id` — the
            // transport feeds it to the decoder the same as a notification.
            let req = serde_json::json!({
                "id": 7,
                "method": "item/tool/requestUserInput",
                "params": {
                    "itemId": "i-1", "threadId": "t-1", "turnId": "u-1",
                    "questions": [{
                        "id": "q1",
                        "header": "pick",
                        "question": "ship it?",
                        "options": [
                            { "label": "yes", "description": "ship" },
                            { "label": "no",  "description": "hold" }
                        ]
                    }]
                }
            });
            let acts = CodexNativeAdapter::decode_notification(&req);
            assert_eq!(
                acts,
                vec![Activity::Question {
                    approval: false,
                    prompt: "ship it?".into(),
                    options: Some(vec![
                        QuestionOption::new("yes", Some("ship".into())),
                        QuestionOption::new("no", Some("hold".into())),
                    ]),
                }]
            );
        }
    }
}
