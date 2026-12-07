//! Grok Build session-log decoder.
//!
//! Interactive Grok writes ACP `session/update` rows to
//! `~/.grok/sessions/<cwd>/<id>/updates.jsonl`. This module maps one JSONL
//! row onto Team Machine turn and activity events. The live ACP client in
//! `embedded_session.rs` stays the authority for configured `tm run grok`
//! sessions; this decoder is the TUI wrapper's native source.

use std::collections::HashMap;

use serde_json::Value as Json;

use super::{
    Activity, FileChangeKind, ModelUsage, ToolResult, ToolStatus, TurnTracker, args_preview,
};
use crate::events::{TurnStatus, TurnTrigger};

pub(crate) const GROK_SESSION_LOG_SOURCE: &str = "grok_session_log";

#[derive(Debug, PartialEq)]
pub(crate) enum GrokEmit {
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
        activity: Activity,
        turn_id: Option<String>,
    },
}

impl GrokEmit {
    pub(crate) fn send_to(self, sink: &super::ActivitySink) {
        match self {
            GrokEmit::TurnStart {
                turn_id,
                native_turn_id,
                trigger,
            } => sink.emit_turn_start(
                &turn_id,
                native_turn_id.as_deref(),
                trigger,
                GROK_SESSION_LOG_SOURCE,
            ),
            GrokEmit::TurnEnd { turn_id, status } => {
                sink.emit_turn_end(&turn_id, status, GROK_SESSION_LOG_SOURCE)
            }
            GrokEmit::Activity { activity, turn_id } => sink.emit_with(
                activity,
                GROK_SESSION_LOG_SOURCE,
                crate::events::Confidence::Exact,
                turn_id.as_deref(),
            ),
        }
    }
}

#[derive(Clone)]
struct GrokToolCall {
    title: String,
    raw_input: String,
}

pub(crate) struct GrokNativeState {
    native_session_id: Option<String>,
    model: Option<String>,
    tracker: TurnTracker,
    tool_calls: HashMap<String, GrokToolCall>,
    pending_user: String,
    pending_assistant: String,
    pending_prompt_id: Option<String>,
}

impl GrokNativeState {
    pub(crate) fn new(session_id: &str) -> Self {
        Self {
            native_session_id: None,
            model: None,
            tracker: TurnTracker::new(session_id),
            tool_calls: HashMap::new(),
            pending_user: String::new(),
            pending_assistant: String::new(),
            pending_prompt_id: None,
        }
    }

    pub(crate) fn native_session_id(&self) -> Option<&str> {
        self.native_session_id.as_deref()
    }

    pub(crate) fn close_open_turn(&mut self) -> Option<GrokEmit> {
        self.flush_pending_into(&mut Vec::new());
        self.tracker.close().map(|turn_id| GrokEmit::TurnEnd {
            turn_id,
            status: TurnStatus::Unknown,
        })
    }

    fn flush_pending_into(&mut self, out: &mut Vec<GrokEmit>) {
        self.flush_user_into(out);
        self.flush_assistant_into(out);
    }

    fn flush_user_into(&mut self, out: &mut Vec<GrokEmit>) {
        let text = std::mem::take(&mut self.pending_user);
        let prompt_id = self.pending_prompt_id.take();
        let trimmed = text.trim();
        if trimmed.is_empty() || is_injected_user_text(trimmed) {
            return;
        }
        let (turn_id, previous) = self.tracker.open(prompt_id.as_deref());
        if let Some(turn_id) = previous {
            out.push(GrokEmit::TurnEnd {
                turn_id,
                status: TurnStatus::Unknown,
            });
        }
        out.push(GrokEmit::TurnStart {
            turn_id: turn_id.clone(),
            native_turn_id: prompt_id.clone(),
            trigger: TurnTrigger::UserPrompt,
        });
        out.push(GrokEmit::Activity {
            activity: Activity::UserMessage {
                text: trimmed.to_string(),
                session_id: self.native_session_id.clone(),
                message_id: prompt_id,
            },
            turn_id: Some(turn_id),
        });
    }

    fn flush_assistant_into(&mut self, out: &mut Vec<GrokEmit>) {
        let text = std::mem::take(&mut self.pending_assistant);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let turn_id = self.ensure_turn(out);
        out.push(GrokEmit::Activity {
            activity: Activity::AssistantMessage {
                text: trimmed.to_string(),
                model: self.model.clone(),
                effort: None,
            },
            turn_id: Some(turn_id),
        });
    }

    fn ensure_turn(&mut self, out: &mut Vec<GrokEmit>) -> String {
        if let Some(turn_id) = self.tracker.current() {
            return turn_id;
        }
        let (turn_id, _) = self.tracker.open(self.pending_prompt_id.as_deref());
        out.push(GrokEmit::TurnStart {
            turn_id: turn_id.clone(),
            native_turn_id: self.pending_prompt_id.clone(),
            trigger: TurnTrigger::UserPrompt,
        });
        turn_id
    }
}

/// The provider-limit failure the Grok TUI writes into `updates.jsonl`, e.g.
/// a `retry_state` row with `type: failed` and `message: "API error (status
/// 402 Payment Required): Grok Build usage balance exhausted"`. Structured
/// like the muse `reason` record, so the transport records it against the
/// launch account the same way; the message match stays the shared hard-limit
/// narrow shape, never transcript text.
pub(crate) fn quota_refusal_message(row: &Json) -> Option<&str> {
    let method = row.get("method").and_then(Json::as_str)?;
    if method != "session/update" && method != "_x.ai/session/update" {
        return None;
    }
    let update = row.pointer("/params/update")?;
    if update.get("type").and_then(Json::as_str) != Some("failed") {
        return None;
    }
    let message = update.get("message").and_then(Json::as_str)?;
    crate::harness_filter::is_hard_provider_limit(message).then_some(message)
}

pub(crate) fn process_row(state: &mut GrokNativeState, value: &Json) -> Vec<GrokEmit> {
    let method = value.get("method").and_then(Json::as_str).unwrap_or("");
    if method != "session/update" && method != "_x.ai/session/update" {
        return Vec::new();
    }
    if let Some(session_id) = value
        .pointer("/params/sessionId")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        state.native_session_id = Some(session_id.to_string());
    }
    let Some(update) = value.pointer("/params/update") else {
        return Vec::new();
    };
    if let Some(model) = update
        .pointer("/_meta/modelId")
        .or_else(|| value.pointer("/params/_meta/modelId"))
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        state.model = Some(model.to_string());
    }
    let kind = update
        .get("sessionUpdate")
        .and_then(Json::as_str)
        .unwrap_or("");
    let mut out = Vec::new();
    match kind {
        "user_message_chunk" => {
            state.flush_assistant_into(&mut out);
            if let Some(delta) = content_text(update) {
                state.pending_user.push_str(&delta);
            }
            if let Some(prompt_id) = prompt_id(update, value) {
                state.pending_prompt_id = Some(prompt_id);
            }
        }
        "agent_message_chunk" => {
            state.flush_user_into(&mut out);
            if let Some(delta) = content_text(update) {
                state.pending_assistant.push_str(&delta);
            }
        }
        "tool_call" | "tool_call_update" => {
            state.flush_pending_into(&mut out);
            emit_tool_update(state, update, &mut out);
        }
        "turn_completed" => {
            state.flush_pending_into(&mut out);
            let turn_id = state.tracker.current_or_last();
            if let Some(usage) = usage_from_turn(update) {
                out.push(GrokEmit::Activity {
                    activity: Activity::ModelUsage {
                        usage,
                        provider_message_id: update
                            .get("prompt_id")
                            .and_then(Json::as_str)
                            .map(str::to_string),
                    },
                    turn_id: turn_id.clone(),
                });
            }
            if let Some(turn_id) = state.tracker.close() {
                let status = match update.get("stop_reason").and_then(Json::as_str) {
                    Some("cancelled") | Some("canceled") | Some("interrupted") => {
                        TurnStatus::Interrupted
                    }
                    Some("error") | Some("failed") => TurnStatus::Errored,
                    _ => TurnStatus::Completed,
                };
                out.push(GrokEmit::TurnEnd { turn_id, status });
            }
        }
        "agent_thought_chunk"
        | "hook_execution"
        | "session_recap"
        | "task_backgrounded"
        | "task_completed" => {
            state.flush_user_into(&mut out);
        }
        _ => {}
    }
    out
}

fn emit_tool_update(state: &mut GrokNativeState, update: &Json, out: &mut Vec<GrokEmit>) {
    let id = update
        .get("toolCallId")
        .and_then(Json::as_str)
        .unwrap_or_default();
    let announced = state.tool_calls.get(id).cloned();
    let title = update
        .pointer("/_meta/x.ai/tool/name")
        .or_else(|| update.get("title"))
        .or_else(|| update.get("kind"))
        .and_then(Json::as_str)
        .map(str::to_string)
        .or_else(|| announced.as_ref().map(|call| call.title.clone()))
        .unwrap_or_else(|| "tool".to_string());
    let raw_input = update
        .get("rawInput")
        .map(json_preview)
        .or_else(|| announced.map(|call| call.raw_input))
        .unwrap_or_default();
    if !id.is_empty() {
        state.tool_calls.insert(
            id.to_string(),
            GrokToolCall {
                title: title.clone(),
                raw_input: raw_input.clone(),
            },
        );
    }
    let status = update.get("status").and_then(Json::as_str);
    let done = status.is_some_and(|status| matches!(status, "completed" | "failed" | "cancelled"));
    let failed = status == Some("failed");
    let turn_id = state.ensure_turn(out);
    out.push(GrokEmit::Activity {
        activity: Activity::ToolCall {
            call_id: (!id.is_empty()).then(|| id.to_string()),
            tool: title,
            args_preview: args_preview(&raw_input),
            status: if done {
                ToolStatus::Done
            } else {
                ToolStatus::Running
            },
            result: done.then_some(if failed {
                ToolResult::Error {
                    exit_code: None,
                    message: None,
                }
            } else {
                ToolResult::Ok { exit_code: None }
            }),
        },
        turn_id: Some(turn_id.clone()),
    });
    if !done {
        return;
    }
    let kind = update.get("kind").and_then(Json::as_str).unwrap_or("");
    let file_change = file_change_kind(kind);
    let locations = update
        .get("locations")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|location| location.get("path").and_then(Json::as_str));
    for path in locations {
        out.push(GrokEmit::Activity {
            activity: Activity::FileChange {
                path: path.to_string(),
                change: file_change,
                diff: None,
                additions: None,
                deletions: None,
                tool_call_id: (!id.is_empty()).then(|| id.to_string()),
                session_id: state.native_session_id.clone(),
            },
            turn_id: Some(turn_id.clone()),
        });
    }
    if let Some(content) = update.get("content").and_then(Json::as_array) {
        for item in content {
            if item.get("type").and_then(Json::as_str) != Some("diff") {
                continue;
            }
            let Some(path) = item.get("path").and_then(Json::as_str) else {
                continue;
            };
            out.push(GrokEmit::Activity {
                activity: Activity::FileChange {
                    path: path.to_string(),
                    change: FileChangeKind::Modified,
                    diff: item.get("diff").and_then(Json::as_str).map(str::to_string),
                    additions: None,
                    deletions: None,
                    tool_call_id: (!id.is_empty()).then(|| id.to_string()),
                    session_id: state.native_session_id.clone(),
                },
                turn_id: Some(turn_id.clone()),
            });
        }
    }
}

fn file_change_kind(kind: &str) -> FileChangeKind {
    match kind {
        "write" | "create" => FileChangeKind::Added,
        "delete" => FileChangeKind::Deleted,
        _ => FileChangeKind::Modified,
    }
}

fn content_text(update: &Json) -> Option<String> {
    update
        .pointer("/content/text")
        .and_then(Json::as_str)
        .map(str::to_string)
}

fn prompt_id(update: &Json, value: &Json) -> Option<String> {
    update
        .pointer("/_meta/promptId")
        .or_else(|| value.pointer("/params/_meta/promptId"))
        .or_else(|| update.pointer("/_meta/eventId"))
        .and_then(Json::as_str)
        .map(str::to_string)
}

fn json_preview(value: &Json) -> String {
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

fn usage_from_turn(update: &Json) -> Option<ModelUsage> {
    let usage = update.get("usage")?;
    Some(ModelUsage {
        input_tokens: json_u64(usage, "inputTokens"),
        cached_input_tokens: json_u64(usage, "cachedReadTokens"),
        output_tokens: json_u64(usage, "outputTokens"),
        reasoning_output_tokens: json_u64(usage, "reasoningTokens"),
    })
}

fn json_u64(value: &Json, key: &str) -> u64 {
    value
        .get(key)
        .and_then(Json::as_u64)
        .or_else(|| {
            value
                .get(key)
                .and_then(Json::as_i64)
                .map(|n| n.max(0) as u64)
        })
        .unwrap_or(0)
}

fn is_injected_user_text(text: &str) -> bool {
    text.trim_start().starts_with("<system-reminder>")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(kind: &str, body: Json) -> Json {
        let mut update = serde_json::json!({ "sessionUpdate": kind });
        if let Some(object) = body.as_object() {
            for (key, value) in object {
                update[key] = value.clone();
            }
        }
        serde_json::json!({
            "method": "session/update",
            "params": {
                "sessionId": "grok-native-1",
                "update": update
            }
        })
    }

    #[test]
    fn grok_native_rows_report_session_binding_edits_and_provider_refusals() {
        // The exact failed row a spent Grok Build balance writes: `retry_state`
        // with `type: failed` and the 402 message. Only this narrow shape
        // refuses the account; anything else failed-shaped stays a turn event.
        {
            let row = serde_json::json!({
                "timestamp": 1788411984,
                "method": "_x.ai/session/update",
                "params": {
                    "sessionId": "grok-native-1",
                    "update": {
                        "sessionUpdate": "retry_state",
                        "type": "failed",
                        "error_type": "api",
                        "message": "API error (status 402 Payment Required): Grok Build usage balance exhausted"
                    },
                    "_meta": { "eventId": "grok-native-1-3" }
                }
            });
            assert_eq!(
                quota_refusal_message(&row),
                Some("API error (status 402 Payment Required): Grok Build usage balance exhausted")
            );
        }

        {
            let mut state = GrokNativeState::new("r1");
            let row = update(
                "user_message_chunk",
                serde_json::json!({
                    "content": { "type": "text", "text": "fix the grok runner" },
                    "_meta": { "promptId": "p1", "modelId": "grok-4.7" }
                }),
            );
            assert!(process_row(&mut state, &row).is_empty());
            let tool = update(
                "tool_call",
                serde_json::json!({
                    "toolCallId": "call-1",
                    "title": "read_file",
                    "rawInput": { "target_file": "src/foo.rs" }
                }),
            );
            let events = process_row(&mut state, &tool);
            assert_eq!(state.native_session_id(), Some("grok-native-1"));
            assert_eq!(
                events[0],
                GrokEmit::TurnStart {
                    turn_id: "turn-r1-1".into(),
                    native_turn_id: Some("p1".into()),
                    trigger: TurnTrigger::UserPrompt,
                }
            );
            assert_eq!(
                events[1],
                GrokEmit::Activity {
                    activity: Activity::UserMessage {
                        text: "fix the grok runner".into(),
                        session_id: Some("grok-native-1".into()),
                        message_id: Some("p1".into()),
                    },
                    turn_id: Some("turn-r1-1".into()),
                }
            );
            assert!(matches!(
                events[2],
                GrokEmit::Activity {
                    activity: Activity::ToolCall { ref tool, status: ToolStatus::Running, .. },
                    ..
                } if tool == "read_file"
            ));
        }

        {
            let mut state = GrokNativeState::new("r1");
            let _ = process_row(
                &mut state,
                &update(
                    "user_message_chunk",
                    serde_json::json!({
                        "content": { "type": "text", "text": "edit the yaml" }
                    }),
                ),
            );
            let _ = process_row(
                &mut state,
                &update(
                    "tool_call",
                    serde_json::json!({
                        "toolCallId": "call-edit",
                        "title": "search_replace"
                    }),
                ),
            );
            let completed = process_row(
                &mut state,
                &update(
                    "tool_call_update",
                    serde_json::json!({
                        "toolCallId": "call-edit",
                        "kind": "edit",
                        "status": "completed",
                        "locations": [{ "path": "/tmp/grok.yaml" }]
                    }),
                ),
            );
            assert!(completed.iter().any(|event| matches!(
                event,
                GrokEmit::Activity {
                    activity: Activity::FileChange { path, change: FileChangeKind::Modified, .. },
                    ..
                } if path == "/tmp/grok.yaml"
            )));
            let ended = process_row(
                &mut state,
                &serde_json::json!({
                    "method": "_x.ai/session/update",
                    "params": {
                        "sessionId": "grok-native-1",
                        "update": {
                            "sessionUpdate": "turn_completed",
                            "stop_reason": "end_turn",
                            "prompt_id": "p1",
                            "usage": {
                                "inputTokens": 10,
                                "outputTokens": 4,
                                "cachedReadTokens": 2,
                                "reasoningTokens": 3
                            }
                        }
                    }
                }),
            );
            assert!(ended.iter().any(|event| matches!(
                event,
                GrokEmit::TurnEnd {
                    status: TurnStatus::Completed,
                    ..
                }
            )));
            assert!(ended.iter().any(|event| matches!(
                event,
                GrokEmit::Activity {
                    activity: Activity::ModelUsage {
                        usage: ModelUsage {
                            input_tokens: 10,
                            output_tokens: 4,
                            cached_input_tokens: 2,
                            reasoning_output_tokens: 3
                        },
                        ..
                    },
                    ..
                }
            )));
        }
    }
}
