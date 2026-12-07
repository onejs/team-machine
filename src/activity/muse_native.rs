//! Muse Code session-log decoder.
//!
//! Interactive muse writes framed records to
//! `~/.local/share/muse/sessions/YYYY/MM/DD/<uuid>/session.jsonl`: each
//! line is either a transaction frame carrying `children[].record_json`
//! payloads or a bare record. The transport unwraps frames; this module
//! maps one inner record onto Team Machine turn and activity events.
//!
//! The records that carry conversation content:
//!
//! - `run.started` — the submitted user prompt (`event.prompt`). One per
//!   user turn, so it opens the turn.
//! - `inbox_item_drained` — a user message delivered into an active turn.
//! - `assistant_message_committed` — a finished assistant prose block.
//! - `assistant_tool_calls_committed` — tool calls with `name` + JSON
//!   `args`.
//! - `tool_result_batch_committed` — per-call results keyed by
//!   `tool_call_id`. A failure prefixes the result text with `tool failed:`;
//!   anything else is the tool's success output.
//! - `model_completed` — per-invocation token usage plus the model id.
//! - `run.terminal` — the turn's close edge.
//! - `metadata` — the session's `model_id` and `workspace_root`.

use std::collections::HashMap;

use serde_json::Value as Json;

use super::{
    Activity, FileChangeKind, ModelUsage, ToolResult, ToolStatus, TurnTracker, args_preview,
};
use crate::events::{TurnStatus, TurnTrigger};

pub(crate) const MUSE_SESSION_LOG_SOURCE: &str = "muse_session_log";

/// muse tools that mutate a file. A successful result for one of these
/// yields a `file_change` row in addition to the `tool_call`, so `tm show
/// changes` sees muse edits.
const FILE_EDIT_TOOLS: &[&str] = &["edit_file", "write_file"];

#[derive(Debug, PartialEq)]
pub(crate) enum MuseEmit {
    TurnStart {
        turn_id: String,
        native_turn_id: Option<String>,
        trigger: TurnTrigger,
    },
    TurnEnd {
        turn_id: String,
        status: TurnStatus,
        /// Muse's `reason` on a failed run (`model stream idle timeout ...`).
        error: Option<String>,
    },
    Activity {
        activity: Activity,
        turn_id: Option<String>,
    },
}

impl MuseEmit {
    pub(crate) fn send_to(self, sink: &super::ActivitySink) {
        match self {
            MuseEmit::TurnStart {
                turn_id,
                native_turn_id,
                trigger,
            } => sink.emit_turn_start(
                &turn_id,
                native_turn_id.as_deref(),
                trigger,
                MUSE_SESSION_LOG_SOURCE,
            ),
            MuseEmit::TurnEnd {
                turn_id,
                status: TurnStatus::Errored,
                error: Some(error),
            } => sink.emit_turn_failed(&turn_id, &error, MUSE_SESSION_LOG_SOURCE),
            MuseEmit::TurnEnd {
                turn_id, status, ..
            } => sink.emit_turn_end(&turn_id, status, MUSE_SESSION_LOG_SOURCE),
            MuseEmit::Activity { activity, turn_id } => sink.emit_with(
                activity,
                MUSE_SESSION_LOG_SOURCE,
                crate::events::Confidence::Exact,
                turn_id.as_deref(),
            ),
        }
    }
}

pub(crate) struct MuseNativeState {
    native_session_id: Option<String>,
    model: Option<String>,
    tracker: TurnTracker,
    tool_names: HashMap<String, String>,
    /// Edited path per open file-edit call, parsed from the call's JSON
    /// args. Consumed when the call's result batch arrives.
    tool_paths: HashMap<String, String>,
}

impl MuseNativeState {
    pub(crate) fn new(session_id: &str) -> Self {
        Self {
            native_session_id: None,
            model: None,
            tracker: TurnTracker::new(session_id),
            tool_names: HashMap::new(),
            tool_paths: HashMap::new(),
        }
    }

    pub(crate) fn native_session_id(&self) -> Option<&str> {
        self.native_session_id.as_deref()
    }

    pub(crate) fn close_open_turn(&mut self) -> Option<MuseEmit> {
        self.tracker.close().map(|turn_id| MuseEmit::TurnEnd {
            turn_id,
            status: TurnStatus::Unknown,
            error: None,
        })
    }

    fn ensure_turn(&mut self, out: &mut Vec<MuseEmit>, native: Option<&str>) -> String {
        if let Some(turn_id) = self.tracker.current() {
            return turn_id;
        }
        let (turn_id, _) = self.tracker.open(native);
        out.push(MuseEmit::TurnStart {
            turn_id: turn_id.clone(),
            native_turn_id: native.map(str::to_string),
            trigger: TurnTrigger::UserPrompt,
        });
        turn_id
    }
}

/// The subscription quota refusal the Meta API writes into a session record's
/// `reason`, e.g. `API error 429 [...] Subscription quota exhausted. Your usage
/// window resets at 2026-09-21T00:00:00Z. (rate_limit_error)`. The muse usage
/// probe spends a subscription turn, so it never runs on the health timer and
/// this banner is the freshest capacity fact between explicit refreshes; the
/// transport records it against the launch account so routing skips the
/// account until the reset it names.
pub(crate) fn quota_refusal_reason(record: &Json) -> Option<&str> {
    fn find(value: &Json) -> Option<&str> {
        match value {
            Json::Object(map) => {
                if let Some(Json::String(reason)) = map.get("reason")
                    && is_subscription_quota_reason(reason)
                {
                    return Some(reason);
                }
                map.values().find_map(find)
            }
            Json::Array(items) => items.iter().find_map(find),
            _ => None,
        }
    }
    find(record)
}

fn is_subscription_quota_reason(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("subscription quota")
        || lower.contains("quota exhausted")
        || (lower.contains("usage window resets") && lower.contains("rate_limit"))
}

/// Map one unwrapped `session.jsonl` record onto emits. Non-`runtime.session`
/// payloads (permission declarations, intake receipts, retained facts) carry
/// no conversation content and are ignored.
pub(crate) fn process_record(state: &mut MuseNativeState, record: &Json) -> Vec<MuseEmit> {
    if record.get("payload_type").and_then(Json::as_str) != Some("runtime.session") {
        return Vec::new();
    }
    if let Some(session_id) = record
        .pointer("/stream/id")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        state.native_session_id = Some(session_id.to_string());
    }
    let payload = match record.get("payload") {
        Some(payload) => payload,
        None => return Vec::new(),
    };
    match payload.get("kind").and_then(Json::as_str).unwrap_or("") {
        "metadata" => {
            if let Some(model) = payload
                .pointer("/record/model_id")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                state.model = Some(model.to_string());
            }
            Vec::new()
        }
        "run" => process_run_event(state, payload),
        _ => Vec::new(),
    }
}

fn process_run_event(state: &mut MuseNativeState, payload: &Json) -> Vec<MuseEmit> {
    let event = match payload.get("event") {
        Some(event) => event,
        None => return Vec::new(),
    };
    let run_id = payload
        .get("run_id")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let mut out = Vec::new();
    match event.get("kind").and_then(Json::as_str).unwrap_or("") {
        "started" => {
            let prompt = event
                .get("prompt")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim();
            if prompt.is_empty() || is_injected_text(prompt) {
                return Vec::new();
            }
            let (turn_id, previous) = state.tracker.open(run_id.as_deref());
            if let Some(turn_id) = previous {
                out.push(MuseEmit::TurnEnd {
                    turn_id,
                    status: TurnStatus::Unknown,
                    error: None,
                });
            }
            out.push(MuseEmit::TurnStart {
                turn_id: turn_id.clone(),
                native_turn_id: run_id,
                trigger: TurnTrigger::UserPrompt,
            });
            out.push(MuseEmit::Activity {
                activity: Activity::UserMessage {
                    text: prompt.to_string(),
                    session_id: state.native_session_id.clone(),
                    message_id: None,
                },
                turn_id: Some(turn_id),
            });
        }
        "inbox_item_drained" => {
            let Some(delivery) = event.get("delivery_snapshot") else {
                return out;
            };
            if delivery.pointer("/source/source").and_then(Json::as_str) != Some("user_steer") {
                return out;
            }
            let Some(prompt) = delivery
                .pointer("/payload/prompt")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|prompt| !prompt.is_empty() && !is_injected_text(prompt))
            else {
                return out;
            };
            let turn_id = state.ensure_turn(&mut out, run_id.as_deref());
            out.push(MuseEmit::Activity {
                activity: Activity::UserMessage {
                    text: prompt.to_string(),
                    session_id: state.native_session_id.clone(),
                    message_id: None,
                },
                turn_id: Some(turn_id),
            });
        }
        "assistant_message_committed" => {
            let text = event
                .get("text")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim();
            if text.is_empty() {
                return Vec::new();
            }
            let turn_id = state.ensure_turn(&mut out, run_id.as_deref());
            out.push(MuseEmit::Activity {
                activity: Activity::AssistantMessage {
                    text: text.to_string(),
                    model: state.model.clone(),
                    effort: None,
                },
                turn_id: Some(turn_id),
            });
        }
        "assistant_tool_calls_committed" => {
            let calls = event
                .get("tool_calls")
                .and_then(Json::as_array)
                .cloned()
                .unwrap_or_default();
            if calls.is_empty() {
                return Vec::new();
            }
            let turn_id = state.ensure_turn(&mut out, run_id.as_deref());
            for call in &calls {
                let name = call
                    .get("name")
                    .and_then(Json::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or("tool");
                let args = call.get("args").and_then(Json::as_str).unwrap_or("");
                if let Some(call_id) = call.get("call_id").and_then(Json::as_str) {
                    state
                        .tool_names
                        .insert(call_id.to_string(), name.to_string());
                    if FILE_EDIT_TOOLS.contains(&name)
                        && let Some(path) = edit_path(args)
                    {
                        state.tool_paths.insert(call_id.to_string(), path);
                    }
                }
                out.push(MuseEmit::Activity {
                    activity: Activity::ToolCall {
                        call_id: call
                            .get("call_id")
                            .and_then(Json::as_str)
                            .map(str::to_string),
                        tool: name.to_string(),
                        args_preview: args_preview(args),
                        status: ToolStatus::Running,
                        result: None,
                    },
                    turn_id: Some(turn_id.clone()),
                });
            }
        }
        "tool_result_batch_committed" => {
            let results = event
                .get("results")
                .and_then(Json::as_array)
                .cloned()
                .unwrap_or_default();
            if results.is_empty() {
                return Vec::new();
            }
            let turn_id = state.ensure_turn(&mut out, run_id.as_deref());
            for result in &results {
                let call_id = result.get("tool_call_id").and_then(Json::as_str);
                let tool = call_id
                    .and_then(|id| state.tool_names.get(id))
                    .cloned()
                    .unwrap_or_else(|| "tool".to_string());
                out.push(MuseEmit::Activity {
                    activity: Activity::ToolCall {
                        call_id: call_id.map(str::to_string),
                        tool: tool.clone(),
                        args_preview: String::new(),
                        status: ToolStatus::Done,
                        result: Some(ToolResult::Ok { exit_code: None }),
                    },
                    turn_id: Some(turn_id.clone()),
                });
                let text = result.get("text").and_then(Json::as_str).unwrap_or("");
                if FILE_EDIT_TOOLS.contains(&tool.as_str())
                    && !is_tool_failure(text)
                    && let Some(call_id) = call_id
                    && let Some(path) = state.tool_paths.get(call_id).cloned()
                {
                    let (diff, additions, deletions) = edit_diff(&tool, text);
                    out.push(MuseEmit::Activity {
                        activity: Activity::FileChange {
                            path,
                            change: file_change_kind_for_tool(&tool),
                            diff,
                            additions,
                            deletions,
                            tool_call_id: Some(call_id.to_string()),
                            session_id: state.native_session_id.clone(),
                        },
                        turn_id: Some(turn_id.clone()),
                    });
                }
            }
        }
        "model_completed" => {
            let usage = event.get("usage");
            let (input, output, cached, reasoning) = (
                usage
                    .and_then(|usage| usage.get("input_tokens"))
                    .and_then(Json::as_u64)
                    .unwrap_or(0),
                usage
                    .and_then(|usage| usage.get("output_tokens"))
                    .and_then(Json::as_u64)
                    .unwrap_or(0),
                usage
                    .and_then(|usage| {
                        usage
                            .get("cached_tokens")
                            .or_else(|| usage.get("cache_read_tokens"))
                    })
                    .and_then(Json::as_u64)
                    .unwrap_or(0),
                usage
                    .and_then(|usage| usage.get("reasoning_tokens"))
                    .and_then(Json::as_u64)
                    .unwrap_or(0),
            );
            if let Some(model) = event
                .get("model")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                state.model = Some(model.to_string());
            }
            if input == 0 && output == 0 {
                return Vec::new();
            }
            let turn_id = state.tracker.current_or_last();
            out.push(MuseEmit::Activity {
                activity: Activity::ModelUsage {
                    usage: ModelUsage {
                        input_tokens: input,
                        cached_input_tokens: cached,
                        output_tokens: output,
                        reasoning_output_tokens: reasoning,
                    },
                    provider_message_id: None,
                },
                turn_id,
            });
        }
        "terminal" => {
            if let Some(turn_id) = state.tracker.close() {
                let status = match event.get("terminal").and_then(Json::as_str) {
                    Some("completed") => TurnStatus::Completed,
                    Some("cancelled") | Some("cancelled_by_user") | Some("interrupted") => {
                        TurnStatus::Interrupted
                    }
                    Some("failed") | Some("error") => TurnStatus::Errored,
                    _ => TurnStatus::Unknown,
                };
                let error = (status == TurnStatus::Errored)
                    .then(|| event.get("reason").and_then(Json::as_str))
                    .flatten()
                    .map(str::to_string);
                if let Some(message) = error
                    .as_ref()
                    .filter(|reason| is_subscription_quota_reason(reason))
                {
                    out.push(MuseEmit::Activity {
                        activity: Activity::AccountQuotaRefusal {
                            message: message.clone(),
                        },
                        turn_id: Some(turn_id.clone()),
                    });
                }
                out.push(MuseEmit::TurnEnd {
                    turn_id,
                    status,
                    error,
                });
            }
        }
        _ => {}
    }
    out
}

/// Team Machine's own injected control text is already recorded as a `send`
/// event by the wrapper — recording it again as the harness's user message
/// would double-count it in the conversation feed.
fn is_injected_text(text: &str) -> bool {
    text.trim_start().starts_with("<system-reminder>")
}

/// muse reports a failed tool call by prefixing the result text with `tool
/// failed:` (e.g. `tool failed: no exact match found`); anything else is
/// the tool's success output.
fn is_tool_failure(text: &str) -> bool {
    text.trim_start().starts_with("tool failed:")
}

/// The edited path from a file-edit call's JSON args. Both tools carry it
/// under `path`: `edit_file` is `{find, path, replace}`, `write_file` is
/// `{content, path}`.
fn edit_path(args: &str) -> Option<String> {
    serde_json::from_str::<Json>(args)
        .ok()?
        .get("path")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_string)
}

/// Classify a successful file edit by the tool's own contract: `edit_file`
/// fails on a missing file or a missing match, so success always means the
/// file existed and was modified. `write_file` is create-or-overwrite and
/// stays `Unknown` without a before snapshot.
fn file_change_kind_for_tool(tool: &str) -> FileChangeKind {
    match tool {
        "edit_file" => FileChangeKind::Modified,
        _ => FileChangeKind::Unknown,
    }
}

/// Split a successful `edit_file` result into its unified diff and line
/// counts. The result text is `edited` plus `changed lines:`, then a diff
/// headed by `--- original` / `+++ updated` / `@@`. `write_file` results
/// carry no diff, only `wrote N bytes to <path>`.
fn edit_diff(tool: &str, text: &str) -> (Option<String>, Option<u64>, Option<u64>) {
    if tool != "edit_file" {
        return (None, None, None);
    }
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines.iter().position(|line| *line == "--- original") else {
        return (None, None, None);
    };
    let diff_lines = &lines[start..];
    let (mut additions, mut deletions) = (0u64, 0u64);
    for line in diff_lines {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        } else if line.starts_with('+') {
            additions += 1;
        } else if line.starts_with('-') {
            deletions += 1;
        }
    }
    (
        Some(diff_lines.join("\n")),
        Some(additions),
        Some(deletions),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(payload: Json) -> Json {
        json!({
            "schema_version": 1,
            "id": "rec-1",
            "stream": {"kind": "session", "id": "01a0a891-946c-71e2-8809-766c2c6c0265"},
            "sequence": 1,
            "record_type": "event",
            "payload_type": "runtime.session",
            "payload": payload,
        })
    }

    #[test]
    fn muse_records_decode_responses_and_failed_turns() {
        {
            let mut state = MuseNativeState::new("ab-test");
            let _ = process_record(
                &mut state,
                &record(json!({
                    "kind": "run",
                    "run_id": "run-1",
                    "event": {"kind": "started", "prompt": "hi"},
                })),
            );
            let emits = process_record(
                &mut state,
                &record(json!({
                    "kind": "run",
                    "run_id": "run-1",
                    "event": {
                        "kind": "assistant_tool_calls_committed",
                        "tool_calls": [{"id": "fc-1", "call_id": "call-1", "name": "bash", "args": "{\"command\":\"ls\"}"}],
                    },
                })),
            );
            assert!(matches!(
                &emits[0],
                MuseEmit::Activity {
                    activity: Activity::ToolCall { tool, status: ToolStatus::Running, .. },
                    ..
                } if tool == "bash"
            ));
            let emits = process_record(
                &mut state,
                &record(json!({
                    "kind": "run",
                    "run_id": "run-1",
                    "event": {
                        "kind": "tool_result_batch_committed",
                        "results": [{"tool_call_index": 0, "tool_call_id": "call-1", "text": "ok"}],
                    },
                })),
            );
            assert!(matches!(
                &emits[0],
                MuseEmit::Activity {
                    activity: Activity::ToolCall { tool, status: ToolStatus::Done, .. },
                    ..
                } if tool == "bash"
            ));
            let emits = process_record(
                &mut state,
                &record(json!({
                    "kind": "run",
                    "run_id": "run-1",
                    "event": {
                        "kind": "assistant_message_committed",
                        "text": "done",
                    },
                })),
            );
            assert!(matches!(
                &emits[0],
                MuseEmit::Activity {
                    activity: Activity::AssistantMessage { text, .. },
                    ..
                } if text == "done"
            ));
            let emits = process_record(
                &mut state,
                &record(json!({
                    "kind": "run",
                    "run_id": "run-1",
                    "event": {
                        "kind": "model_completed",
                        "model": "muse-spark-1.3-contributor",
                        "usage": {"input_tokens": 100, "output_tokens": 20, "cached_tokens": 50, "reasoning_tokens": 5},
                    },
                })),
            );
            assert!(matches!(
                &emits[0],
                MuseEmit::Activity {
                    activity: Activity::ModelUsage { usage, .. },
                    ..
                } if usage.input_tokens == 100 && usage.cached_input_tokens == 50 && usage.reasoning_output_tokens == 5
            ));
            assert_eq!(state.model.as_deref(), Some("muse-spark-1.3-contributor"));
            let emits = process_record(
                &mut state,
                &record(json!({
                    "kind": "run",
                    "run_id": "run-1",
                    "event": {"kind": "terminal", "terminal": "completed"},
                })),
            );
            assert!(matches!(
                &emits[0],
                MuseEmit::TurnEnd {
                    status: TurnStatus::Completed,
                    ..
                }
            ));
        }

        // The exact shape a spent subscription writes into the session log. The
        // reason sits under `payload.event`, but the walk is shape-tolerant so a
        // record wrapped one level differently still matches.
        {
            let mut state = MuseNativeState::new("ab-test");
            open_run(&mut state);
            let banner = record(json!({
                "kind": "run",
                "run_id": "run-1",
                "event": {
                    "kind": "terminal",
                    "terminal": "failed",
                    "reason": "API error 429 [request_id=ca0e5d5c]: Subscription quota exhausted. \
                               Your usage window resets at 2026-09-21T00:00:00Z. (rate_limit_error)",
                },
            }));
            let reason = quota_refusal_reason(&banner).expect("subscription quota banner");
            let emits = process_record(&mut state, &banner);
            assert!(matches!(
                emits.as_slice(),
                [
                    MuseEmit::Activity {
                        activity: Activity::AccountQuotaRefusal { message },
                        turn_id: Some(activity_turn),
                    },
                    MuseEmit::TurnEnd {
                        turn_id,
                        status: TurnStatus::Errored,
                        error: Some(error),
                    },
                ] if message == reason && error == reason && activity_turn == turn_id
            ));
            assert!(quota_refusal_reason(&json!({
            "payload": {"record": {"outcome": {"child_terminal": {
                "reason": "model failed: Subscription quota exhausted. Your usage window resets at 2026-09-21T00:00:00Z."
            }}}}
        }))
        .is_some());
        }
    }

    fn commit_call(state: &mut MuseNativeState, name: &str, call_id: &str, args: &str) {
        let _ = process_record(
            state,
            &record(json!({
                "kind": "run",
                "run_id": "run-1",
                "event": {
                    "kind": "assistant_tool_calls_committed",
                    "tool_calls": [{
                        "id": format!("fc-{call_id}"),
                        "call_id": call_id,
                        "name": name,
                        "args": args,
                    }],
                },
            })),
        );
    }

    fn commit_result(state: &mut MuseNativeState, call_id: &str, text: &str) -> Vec<MuseEmit> {
        process_record(
            state,
            &record(json!({
                "kind": "run",
                "run_id": "run-1",
                "event": {
                    "kind": "tool_result_batch_committed",
                    "results": [{
                        "tool_call_index": 0,
                        "tool_call_id": call_id,
                        "text": text,
                    }],
                },
            })),
        )
    }

    fn open_run(state: &mut MuseNativeState) {
        let _ = process_record(
            state,
            &record(json!({
                "kind": "run",
                "run_id": "run-1",
                "event": {"kind": "started", "prompt": "hi"},
            })),
        );
    }

    #[test]
    fn successful_edit_emits_a_file_change_with_diff() {
        // call shape from cam 01a10ea0, result text from a real `edited`
        // result, 2026-10-05.
        let mut state = MuseNativeState::new("ab-test");
        open_run(&mut state);
        commit_call(
            &mut state,
            "edit_file",
            "call-1",
            r#"{"find":"old","path":"/tmp/probe-archive-race.sh","replace":"new"}"#,
        );
        let emits = commit_result(
            &mut state,
            "call-1",
            "edited\nchanged lines: lines 1-2\n--- original\n+++ updated\n@@\n-old\n+new\n",
        );
        assert_eq!(emits.len(), 2);
        assert!(matches!(
            &emits[0],
            MuseEmit::Activity {
                activity: Activity::ToolCall {
                    tool,
                    status: ToolStatus::Done,
                    ..
                },
                ..
            } if tool == "edit_file"
        ));
        match &emits[1] {
            MuseEmit::Activity {
                activity:
                    Activity::FileChange {
                        path,
                        change,
                        diff,
                        additions,
                        deletions,
                        tool_call_id,
                        session_id,
                    },
                ..
            } => {
                assert_eq!(path, "/tmp/probe-archive-race.sh");
                assert_eq!(*change, FileChangeKind::Modified);
                assert_eq!(
                    diff.as_deref(),
                    Some("--- original\n+++ updated\n@@\n-old\n+new")
                );
                assert_eq!(*additions, Some(1));
                assert_eq!(*deletions, Some(1));
                assert_eq!(tool_call_id.as_deref(), Some("call-1"));
                assert_eq!(
                    session_id.as_deref(),
                    Some("01a0a891-946c-71e2-8809-766c2c6c0265")
                );
            }
            other => panic!("expected FileChange, got {other:?}"),
        }
    }
}
