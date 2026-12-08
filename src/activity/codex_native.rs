//! codex app-server activity decoder, kept for fixture coverage of the historical app-server protocol: current Codex TUI builds no longer expose `--remote`, so the runtime tails Codex session JSONL instead. it maps one JSON-RPC frame to zero or more [`Activity`] events: `item/started`/`item/completed` with a tool item → `tool_call` (`running`/`done`), a completed agent-message item → `assistant_message`, and `item/tool/requestUserInput` (a server request) → `question` with `options[]` mapped 1:1. unrecognized notifications yield nothing.

use serde_json::Value as Json;

use super::{Activity, ToolResult, ToolStatus};

pub struct CodexNativeAdapter;

impl CodexNativeAdapter {
    /// accepts server notifications (`method` + `params`) and server requests (also `id`): the user-input prompt is a request, the item lifecycle notifications.
    pub fn decode_notification(value: &Json) -> Vec<Activity> {
        let method = value.get("method").and_then(Json::as_str).unwrap_or("");
        let params = value.get("params").unwrap_or(&Json::Null);
        match method {
            "item/started" => decode_item(params, ToolStatus::Running)
                .into_iter()
                .collect(),
            "item/completed" => decode_item(params, ToolStatus::Done).into_iter().collect(),
            // `item/tool/requestUserInput` is the real app-server method; `request_user_input` is the name the generated schema's description uses.
            "item/tool/requestUserInput" | "request_user_input" => decode_question(params),
            _ => Vec::new(),
        }
    }
}

fn decode_item(params: &Json, status: ToolStatus) -> Option<Activity> {
    let item = params.get("item").unwrap_or(params);
    let item_type = item
        .get("type")
        .or_else(|| item.get("itemType"))
        .and_then(Json::as_str)
        .unwrap_or("");

    match item_type {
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
