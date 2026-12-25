//! antigravity CLI conversation decoder: maps one step of the sqlite conversation db interactive `agy` writes (`~/.gemini/antigravity-cli/conversations/<id>.db`) onto turn and activity events. print mode is a different runtime and unused.

use std::collections::{HashMap, HashSet};

use serde_json::Value as Json;

use super::{
    Activity, FileChangeKind, ModelUsage, ToolResult, ToolStatus, TurnTracker, args_preview,
};
use crate::events::{TurnStatus, TurnTrigger};

pub(crate) const AGY_SESSION_LOG_SOURCE: &str = "agy_session_log";

pub(crate) const STEP_USER: i64 = 14;
pub(crate) const STEP_MODEL: i64 = 15;
const STEP_ERROR: i64 = 17;
pub(crate) const STEP_TOOL: i64 = 132;
pub(crate) const STEP_TASK: i64 = 101;
pub(crate) const MODEL_STREAMING: i64 = 8;
// terminal rows that are not a clean finish: cancelled by the user or cli, or failed with the reason in `error_details`.
const STATUS_CANCELLED: i64 = 6;
pub(super) const STATUS_ERROR: i64 = 7;

// the cli rewrites streaming model and running tool rows in place; only these statuses let the durable cursor pass a row.
const SETTLED_STATUSES: [i64; 4] = [3, 5, 6, 7];

pub(crate) fn step_is_settled(status: i64) -> bool {
    SETTLED_STATUSES.contains(&status)
}

#[derive(Debug, PartialEq)]
pub(crate) enum AgyEmit {
    TurnStart {
        turn_id: String,
        native_turn_id: Option<String>,
        trigger: TurnTrigger,
    },
    TurnEnd {
        turn_id: String,
        status: TurnStatus,
        error: Option<String>,
    },
    Activity {
        activity: Activity,
        turn_id: Option<String>,
    },
}

impl AgyEmit {
    pub(crate) fn send_to(self, sink: &super::ActivitySink) {
        match self {
            AgyEmit::TurnStart {
                turn_id,
                native_turn_id,
                trigger,
            } => sink.emit_turn_start(
                &turn_id,
                native_turn_id.as_deref(),
                trigger,
                AGY_SESSION_LOG_SOURCE,
            ),
            AgyEmit::TurnEnd {
                turn_id,
                error: Some(error),
                ..
            } => sink.emit_turn_failed(&turn_id, &error, AGY_SESSION_LOG_SOURCE),
            AgyEmit::TurnEnd {
                turn_id, status, ..
            } => sink.emit_turn_end(&turn_id, status, AGY_SESSION_LOG_SOURCE),
            AgyEmit::Activity { activity, turn_id } => sink.emit_with(
                activity,
                AGY_SESSION_LOG_SOURCE,
                crate::events::Confidence::Exact,
                turn_id.as_deref(),
            ),
        }
    }
}

#[derive(Clone)]
struct OpenTool {
    args_preview: String,
    turn_id: String,
}

pub(crate) struct AgyNativeState {
    native_session_id: Option<String>,
    model: Option<String>,
    tracker: TurnTracker,
    tools: HashMap<String, OpenTool>,
    last_status: HashMap<i64, i64>,
    closed_calls: HashSet<String>,
}

impl AgyNativeState {
    pub(crate) fn new(session_id: &str) -> Self {
        Self {
            native_session_id: None,
            model: None,
            tracker: TurnTracker::new(session_id),
            tools: HashMap::new(),
            last_status: HashMap::new(),
            closed_calls: HashSet::new(),
        }
    }

    pub(crate) fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model;
        self
    }

    pub(crate) fn native_session_id(&self) -> Option<&str> {
        self.native_session_id.as_deref()
    }

    pub(super) fn set_native_session_id(&mut self, id: String) {
        self.native_session_id = Some(id);
        self.last_status.clear();
        self.tools.clear();
        self.closed_calls.clear();
    }

    /// lets the tailer skip a payload it already handled while the cursor is parked on an earlier in-flight step.
    pub(crate) fn seen_status(&self, idx: i64) -> Option<i64> {
        self.last_status.get(&idx).copied()
    }

    pub(super) fn draft_turn_id(&self) -> String {
        self.tracker
            .current()
            .unwrap_or_else(|| self.tracker.next_turn_id())
    }

    pub(crate) fn close_open_turn(&mut self) -> Option<AgyEmit> {
        self.tracker.close().map(|turn_id| AgyEmit::TurnEnd {
            turn_id,
            status: TurnStatus::Unknown,
            error: None,
        })
    }

    fn ensure_turn(&mut self, out: &mut Vec<AgyEmit>) -> String {
        if let Some(turn_id) = self.tracker.current() {
            return turn_id;
        }
        let (turn_id, _) = self.tracker.open(None);
        out.push(AgyEmit::TurnStart {
            turn_id: turn_id.clone(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
        });
        turn_id
    }
}

pub(crate) struct AgyStep {
    pub idx: i64,
    pub step_type: i64,
    pub status: i64,
    pub payload: Vec<u8>,
    pub metadata: Vec<u8>,
    pub error_details: Vec<u8>,
}

pub(crate) fn process_step(state: &mut AgyNativeState, step: &AgyStep) -> Vec<AgyEmit> {
    if state.seen_status(step.idx) == Some(step.status) {
        return Vec::new();
    }
    state.last_status.insert(step.idx, step.status);
    match step.step_type {
        STEP_USER => process_user(state, &step.payload),
        STEP_MODEL => process_model(state, step),
        STEP_ERROR if step_is_settled(step.status) => {
            if let Some(error) = find_proto_field(&step.payload, 24)
                .and_then(|payload| find_proto_field(payload, 3))
                .and_then(error_message)
                && let Some(turn_id) = state.tracker.close()
            {
                return vec![AgyEmit::TurnEnd {
                    turn_id,
                    status: TurnStatus::Errored,
                    error: Some(error),
                }];
            }
            Vec::new()
        }
        STEP_TOOL => process_tool(state, step),
        STEP_TASK => process_task(state, &step.payload),
        _ => Vec::new(),
    }
}

fn process_user(state: &mut AgyNativeState, payload: &[u8]) -> Vec<AgyEmit> {
    let Some(text) = extract_user_text(payload) else {
        return Vec::new();
    };
    if is_injected_user_text(&text) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let (turn_id, previous) = state.tracker.open(None);
    if let Some(turn_id) = previous {
        out.push(AgyEmit::TurnEnd {
            turn_id,
            status: TurnStatus::Unknown,
            error: None,
        });
    }
    out.push(AgyEmit::TurnStart {
        turn_id: turn_id.clone(),
        native_turn_id: None,
        trigger: TurnTrigger::UserPrompt,
    });
    out.push(AgyEmit::Activity {
        activity: Activity::UserMessage {
            text,
            session_id: state.native_session_id.clone(),
            message_id: None,
        },
        turn_id: Some(turn_id),
    });
    out
}

fn process_model(state: &mut AgyNativeState, step: &AgyStep) -> Vec<AgyEmit> {
    if !step_is_settled(step.status) {
        return Vec::new();
    }
    let text = extract_assistant_text(&step.payload);
    let model_usage = extract_model_usage(&step.metadata);
    // model payload field 7 holds tool calls, including calls made alongside text.
    let calls_tools = find_proto_field(&step.payload, 20)
        .is_some_and(|model| find_proto_field(model, 7).is_some());
    let end = match step.status {
        STATUS_CANCELLED => Some((TurnStatus::Interrupted, None)),
        STATUS_ERROR => Some((
            TurnStatus::Errored,
            Some(error_message(&step.error_details).unwrap_or_else(|| "model step failed".into())),
        )),
        _ if step.payload.is_empty() && model_usage.is_none() => Some((
            TurnStatus::Errored,
            Some("model step finished without a response".into()),
        )),
        _ if text.is_some() && !calls_tools => Some((TurnStatus::Completed, None)),
        _ => None,
    };
    if text.is_none() && model_usage.is_none() && end.is_none() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let turn_id = state.ensure_turn(&mut out);
    if let Some(text) = text {
        out.push(AgyEmit::Activity {
            activity: Activity::AssistantMessage {
                text: text.to_owned(),
                model: state.model.clone(),
                effort: None,
            },
            turn_id: Some(turn_id.clone()),
        });
    }
    if let Some((usage, provider_message_id)) = model_usage {
        out.push(AgyEmit::Activity {
            activity: Activity::ModelUsage {
                usage,
                provider_message_id,
            },
            turn_id: Some(turn_id),
        });
    }
    // a timer or command from an earlier step can stay open after the final reply.
    if let Some((status, error)) = end
        && let Some(turn_id) = state.tracker.close()
    {
        out.push(AgyEmit::TurnEnd {
            turn_id,
            status,
            error,
        });
    }
    out
}

fn process_tool(state: &mut AgyNativeState, step: &AgyStep) -> Vec<AgyEmit> {
    let strings = proto_utf8_strings(&step.payload);
    let Some((call_id, tool, raw_input)) = extract_tool(&strings) else {
        return Vec::new();
    };
    let done = step_is_settled(step.status);
    if done {
        if state.closed_calls.contains(&call_id) {
            return Vec::new();
        }
    } else if state.tools.contains_key(&call_id) || state.closed_calls.contains(&call_id) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let pending = if done {
        state.tools.remove(&call_id)
    } else {
        None
    };
    let turn_id = pending
        .map(|open| open.turn_id)
        .unwrap_or_else(|| state.ensure_turn(&mut out));
    let preview = args_preview(&raw_input);
    let result = match step.status {
        STATUS_ERROR => ToolResult::Error {
            exit_code: None,
            message: Some(
                error_message(&step.error_details).unwrap_or_else(|| "tool failed".into()),
            ),
        },
        STATUS_CANCELLED => ToolResult::Error {
            exit_code: None,
            message: Some("cancelled".into()),
        },
        _ => ToolResult::Ok { exit_code: None },
    };
    if !done {
        state.tools.insert(
            call_id.clone(),
            OpenTool {
                args_preview: preview.clone(),
                turn_id: turn_id.clone(),
            },
        );
    }
    out.push(AgyEmit::Activity {
        activity: Activity::ToolCall {
            call_id: Some(call_id.clone()),
            tool: tool.clone(),
            args_preview: preview,
            status: if done {
                ToolStatus::Done
            } else {
                ToolStatus::Running
            },
            result: done.then_some(result.clone()),
        },
        turn_id: Some(turn_id.clone()),
    });
    if done {
        if matches!(result, ToolResult::Ok { .. })
            && let Some(mut change) = file_change_for_tool(&tool, &raw_input)
        {
            if let Activity::FileChange {
                session_id,
                tool_call_id,
                ..
            } = &mut change
            {
                *session_id = state.native_session_id.clone();
                *tool_call_id = Some(call_id.clone());
            }
            out.push(AgyEmit::Activity {
                activity: change,
                turn_id: Some(turn_id),
            });
        }
        state.closed_calls.insert(call_id);
    }
    out
}

/// pairs the call that started each helper with the message the helper sent back.
pub(crate) fn helper_reports(payloads: &[Vec<u8>]) -> Vec<(String, String)> {
    let mut calls = std::collections::HashMap::new();
    let mut reports = Vec::new();
    for payload in payloads {
        let strings = proto_utf8_strings(payload);
        if let Some(message) = strings.iter().find(|text| text.starts_with("[Message] "))
            && let Some((sender, text)) = message
                .split_once("sender=")
                .and_then(|(_, rest)| rest.split_once(' '))
                .and_then(|(sender, rest)| Some((sender, rest.split_once("content=")?.1)))
        {
            if let Some(call_id) = calls.get(sender) {
                reports.push((String::clone(call_id), text.to_string()));
            }
        } else if let Some(helper) = strings.iter().find_map(|text| {
            let (_, id) = text.split_once("\"conversationId\":")?;
            id.split('"').nth(1).map(str::to_string)
        }) && let Some((call_id, ..)) = extract_tool(&strings)
        {
            calls.insert(helper, call_id);
        }
    }
    reports
}

fn process_task(state: &mut AgyNativeState, payload: &[u8]) -> Vec<AgyEmit> {
    let strings = proto_utf8_strings(payload);
    let Some((call_id, tool, _)) = extract_tool(&strings) else {
        return Vec::new();
    };
    let Some(open) = state.tools.remove(&call_id) else {
        return Vec::new();
    };
    state.closed_calls.insert(call_id.clone());
    vec![AgyEmit::Activity {
        activity: Activity::ToolCall {
            call_id: Some(call_id),
            tool,
            args_preview: open.args_preview,
            status: ToolStatus::Done,
            result: Some(ToolResult::Ok { exit_code: None }),
        },
        turn_id: Some(open.turn_id),
    }]
}

// error_details field 2 is the human message; field 3 repeats it on tool errors.
fn error_message(error_details: &[u8]) -> Option<String> {
    find_proto_string(error_details, 2).map(str::to_string)
}

fn file_change_for_tool(tool: &str, raw_input: &str) -> Option<Activity> {
    let kind = match tool {
        "replace_file_content" | "write_to_file" | "write_file" => FileChangeKind::Modified,
        "delete_file" => FileChangeKind::Deleted,
        _ => return None,
    };
    let path = json_path(raw_input)?;
    Some(Activity::FileChange {
        path,
        change: kind,
        diff: None,
        additions: None,
        deletions: None,
        tool_call_id: None,
        session_id: None,
    })
}

fn json_path(raw_input: &str) -> Option<String> {
    let value = serde_json::from_str::<Json>(raw_input).ok()?;
    for key in ["AbsolutePath", "TargetFile", "Path", "FilePath"] {
        if let Some(path) = value.get(key).and_then(Json::as_str) {
            let path = path.trim();
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    None
}

fn extract_tool(strings: &[String]) -> Option<(String, String, String)> {
    let call_index = strings.iter().position(|s| s.starts_with("call_"))?;
    let call_id = strings[call_index].clone();
    let tool = strings
        .get(call_index + 1)
        .filter(|name| is_tool_name(name))?
        .clone();
    let raw_input = strings
        .iter()
        .skip(call_index + 2)
        .find(|s| s.starts_with('{'))
        .cloned()
        .unwrap_or_default();
    Some((call_id, tool, raw_input))
}

fn is_tool_name(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    value.len() < 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn extract_user_text(payload: &[u8]) -> Option<String> {
    if let Some(f19) = find_proto_field(payload, 19)
        && let Some(text) = find_proto_string(f19, 2)
    {
        return Some(text.to_string());
    }
    let strings = proto_utf8_strings(payload);
    extract_user_text_fallback(&strings)
}

fn extract_user_text_fallback(strings: &[String]) -> Option<String> {
    strings
        .iter()
        .filter(|text| {
            let trimmed = text.trim();
            trimmed.chars().count() >= 8
                && !trimmed.starts_with("call_")
                && !trimmed.contains("command(*)")
                && !is_uuidish(trimmed)
        })
        .max_by_key(|text| text.len())
        .map(|text| text.trim().to_string())
}

pub(super) fn extract_assistant_text(payload: &[u8]) -> Option<&str> {
    let f20 = find_proto_field(payload, 20)?;
    find_proto_string(f20, 1).or_else(|| find_proto_string(f20, 8))
}

// cortex step metadata field 9 is ModelUsageStats. agy stores fresh,
// cache-write and cache-read input separately; our input total includes all three.
fn extract_model_usage(metadata: &[u8]) -> Option<(ModelUsage, Option<String>)> {
    let stats = find_proto_field(metadata, 9)?;
    let mut usage = ModelUsage::default();
    let mut i = 0;
    while i < stats.len() {
        let (key, n) = read_varint(stats, i)?;
        i += n;
        match key & 7 {
            0 => {
                let (value, n) = read_varint(stats, i)?;
                i += n;
                match key >> 3 {
                    2 | 4 => usage.input_tokens = usage.input_tokens.saturating_add(value),
                    3 => usage.output_tokens = value,
                    5 => {
                        usage.cached_input_tokens = value;
                        usage.input_tokens = usage.input_tokens.saturating_add(value);
                    }
                    9 => usage.reasoning_output_tokens = value,
                    _ => {}
                }
            }
            1 => i = i.checked_add(8)?,
            5 => i = i.checked_add(4)?,
            2 => {
                let (len, n) = read_varint(stats, i)?;
                i = i.checked_add(n)?.checked_add(usize::try_from(len).ok()?)?;
            }
            _ => return None,
        }
        if i > stats.len() {
            return None;
        }
    }
    Some((usage, find_proto_string(stats, 7).map(str::to_string)))
}

fn find_proto_field(buf: &[u8], target_field: u64) -> Option<&[u8]> {
    let mut i = 0;
    while i < buf.len() {
        let (key, n) = read_varint(buf, i)?;
        i += n;
        let field_num = key >> 3;
        let wire = key & 7;
        match wire {
            0 => {
                let (_, n) = read_varint(buf, i)?;
                i += n;
            }
            1 => i = i.saturating_add(8),
            5 => i = i.saturating_add(4),
            2 => {
                let (len, n) = read_varint(buf, i)?;
                i += n;
                let end = i.saturating_add(len as usize);
                if end > buf.len() {
                    return None;
                }
                let chunk = &buf[i..end];
                i = end;
                if field_num == target_field {
                    return Some(chunk);
                }
            }
            _ => return None,
        }
    }
    None
}

fn find_proto_string(buf: &[u8], target_field: u64) -> Option<&str> {
    let chunk = find_proto_field(buf, target_field)?;
    std::str::from_utf8(chunk)
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_uuidish(value: &str) -> bool {
    let value = value.trim_start_matches(['b', '$', '"']);
    value.len() == 36
        && value.chars().filter(|ch| *ch == '-').count() == 4
        && value.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-')
}

fn is_injected_user_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("<system-reminder>")
}

pub(crate) fn proto_utf8_strings(buf: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    walk_proto(buf, &mut out);
    out
}

fn walk_proto(buf: &[u8], out: &mut Vec<String>) {
    let mut i = 0;
    while i < buf.len() {
        let Some((key, n)) = read_varint(buf, i) else {
            break;
        };
        i += n;
        let wire = key & 7;
        match wire {
            0 => {
                let Some((_, n)) = read_varint(buf, i) else {
                    break;
                };
                i += n;
            }
            1 => i = i.saturating_add(8),
            5 => i = i.saturating_add(4),
            2 => {
                let Some((len, n)) = read_varint(buf, i) else {
                    break;
                };
                i += n;
                let end = i.saturating_add(len as usize);
                if end > buf.len() {
                    break;
                }
                let chunk = &buf[i..end];
                i = end;
                if let Ok(text) = std::str::from_utf8(chunk)
                    && !text.is_empty()
                    && text
                        .chars()
                        .all(|ch| ch == '\n' || ch == '\r' || ch == '\t' || !ch.is_control())
                {
                    out.push(text.to_string());
                } else {
                    walk_proto(chunk, out);
                }
            }
            _ => break,
        }
    }
}

fn read_varint(buf: &[u8], start: usize) -> Option<(u64, usize)> {
    let mut value = 0_u64;
    let mut shift = 0;
    for (offset, byte) in buf[start..].iter().copied().enumerate() {
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some((value, offset + 1));
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(buf: &mut Vec<u8>, mut value: u64) {
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    fn put_bytes(buf: &mut Vec<u8>, field: u64, bytes: &[u8]) {
        encode_varint(buf, (field << 3) | 2);
        encode_varint(buf, bytes.len() as u64);
        buf.extend_from_slice(bytes);
    }

    fn put_str(buf: &mut Vec<u8>, field: u64, value: &str) {
        put_bytes(buf, field, value.as_bytes());
    }

    const TOOL_RUNNING: i64 = 2;
    fn step(idx: i64, step_type: i64, status: i64, payload: Vec<u8>) -> AgyStep {
        AgyStep {
            idx,
            step_type,
            status,
            payload,
            metadata: Vec::new(),
            error_details: Vec::new(),
        }
    }

    #[test]
    fn agy_steps_report_model_turns_and_tool_outcomes() {
        {
            let mut payload = Vec::new();
            put_str(&mut payload, 1, "call_9");
            put_str(&mut payload, 2, "replace_file_content");
            put_str(
                &mut payload,
                3,
                r#"{"AbsolutePath":"/tmp/a.tsx","Instruction":"fix it"}"#,
            );
            let mut state = AgyNativeState::new("p1");
            let running = process_step(
                &mut state,
                &step(2, STEP_TOOL, TOOL_RUNNING, payload.clone()),
            );
            let done = process_step(&mut state, &step(2, STEP_TOOL, 3, payload));
            let running_tools: Vec<_> = running
                .iter()
                .filter_map(|emit| match emit {
                    AgyEmit::Activity {
                        activity: Activity::ToolCall { tool, status, .. },
                        ..
                    } => Some((tool.as_str(), *status)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                running_tools,
                [("replace_file_content", ToolStatus::Running)]
            );
            let done_kinds: Vec<_> = done
                .iter()
                .filter_map(|emit| match emit {
                    AgyEmit::Activity { activity, .. } => Some(activity.kind_str()),
                    _ => None,
                })
                .collect();
            assert!(done_kinds.contains(&"tool_call"));
            assert!(done_kinds.contains(&"file_change"));
        }

        // a live tail sees the model step first at status 8 with no reply, then rewritten at status 3 once complete; reading the first sighting as finished dropped the reply.
        {
            let mut streaming = Vec::new();
            put_bytes(&mut streaming, 20, &{
                let mut f20 = Vec::new();
                put_str(&mut f20, 6, "bot-dee8e27c-d655-4629-930c-3b33126e9890");
                f20
            });
            let mut settled = Vec::new();
            put_bytes(&mut settled, 20, &{
                let mut f20 = Vec::new();
                put_str(&mut f20, 1, "The quick brown fox jumps over the lazy dog.");
                f20
            });

            let mut state = AgyNativeState::new("p1");
            assert!(
                process_step(
                    &mut state,
                    &step(13, STEP_MODEL, MODEL_STREAMING, streaming)
                )
                .is_empty(),
                "a streaming model step carries no reply yet"
            );
            let texts: Vec<_> = process_step(&mut state, &step(13, STEP_MODEL, 3, settled))
                .into_iter()
                .filter_map(|emit| match emit {
                    AgyEmit::Activity {
                        activity: Activity::AssistantMessage { text, .. },
                        ..
                    } => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(texts, ["The quick brown fox jumps over the lazy dog."]);
        }

        {
            let mut state =
                AgyNativeState::new("p1").with_model(Some("gemini-3.8-flash-high".to_string()));

            let mut f19_0 = Vec::new();
            put_str(&mut f19_0, 2, "Do not message the coordinator");
            let mut p0 = Vec::new();
            put_bytes(&mut p0, 19, &f19_0);
            let emits0 = process_step(&mut state, &step(0, STEP_USER, 3, p0));
            assert!(emits0.iter().any(
                |e| matches!(e, AgyEmit::TurnStart { turn_id, .. } if turn_id == "turn-p1-1")
            ));
            assert!(emits0.iter().any(|e| matches!(e, AgyEmit::Activity { activity: Activity::UserMessage { text, .. }, turn_id: Some(t) } if text == "Do not message the coordinator" && t == "turn-p1-1")));

            let mut f20_1 = Vec::new();
            put_str(&mut f20_1, 1, "READY_FOR_MOBILE_QA");
            let mut p1 = Vec::new();
            put_bytes(&mut p1, 20, &f20_1);
            let emits1 = process_step(&mut state, &step(1, STEP_MODEL, 3, p1));
            assert!(emits1.iter().any(|e| matches!(e, AgyEmit::Activity { activity: Activity::AssistantMessage { text, .. }, turn_id: Some(t) } if text == "READY_FOR_MOBILE_QA" && t == "turn-p1-1")));
            assert!(
                emits1.iter().any(
                    |e| matches!(e, AgyEmit::TurnEnd { turn_id, .. } if turn_id == "turn-p1-1")
                )
            );

            let mut f19_2 = Vec::new();
            put_str(&mut f19_2, 2, "TMQA-p37796-1542");
            let mut p2 = Vec::new();
            put_bytes(&mut p2, 19, &f19_2);
            put_str(&mut p2, 42, "/Users/alex/.gemini/antigravity-cli/skills");
            let emits2 = process_step(&mut state, &step(2, STEP_USER, 3, p2));
            assert!(!emits2.iter().any(|e| matches!(e, AgyEmit::TurnEnd { .. })));
            assert!(emits2.iter().any(
                |e| matches!(e, AgyEmit::TurnStart { turn_id, .. } if turn_id == "turn-p1-2")
            ));
            assert!(emits2.iter().any(|e| matches!(e, AgyEmit::Activity { activity: Activity::UserMessage { text, .. }, turn_id: Some(t) } if text == "TMQA-p37796-1542" && t == "turn-p1-2")));

            let mut f20_3 = Vec::new();
            put_str(&mut f20_3, 1, "ACK TMQA-p37796-1542");
            let mut p3 = Vec::new();
            put_bytes(&mut p3, 20, &f20_3);
            let emits3 = process_step(&mut state, &step(3, STEP_MODEL, 3, p3));
            assert!(emits3.iter().any(|e| matches!(e, AgyEmit::Activity { activity: Activity::AssistantMessage { text, .. }, turn_id: Some(t) } if text == "ACK TMQA-p37796-1542" && t == "turn-p1-2")));
        }

        // shapes read from real Antigravity conversations: a tool row at status 7 carries its message in `error_details`, a model row at 7 stops on the output token limit, a status 6 model row with no reply is a cancelled turn; thinking-only or tool-calling model rows stay silent.
        {
            let errored = |step_type, idx, message: &str, payload: Vec<u8>| {
                let mut details = Vec::new();
                put_str(&mut details, 2, message);
                AgyStep {
                    error_details: details,
                    ..step(idx, step_type, STATUS_ERROR, payload)
                }
            };
            let mut call = Vec::new();
            put_str(&mut call, 1, "call_7");
            put_str(&mut call, 2, "replace_file_content");
            put_str(&mut call, 3, r#"{"AbsolutePath":"/tmp/missing.tsx"}"#);
            let mut state = AgyNativeState::new("p1");
            let emits = process_step(
                &mut state,
                &errored(STEP_TOOL, 1, "file does not exist", call),
            );
            let results: Vec<_> = emits
                .iter()
                .filter_map(|emit| match emit {
                    AgyEmit::Activity {
                        activity: Activity::ToolCall { result, .. },
                        ..
                    } => result.clone(),
                    AgyEmit::Activity {
                        activity: Activity::FileChange { .. },
                        ..
                    } => {
                        panic!("a failed tool must not report a file change")
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                results,
                [ToolResult::Error {
                    exit_code: None,
                    message: Some("file does not exist".into())
                }]
            );

            let mut thinking = Vec::new();
            put_bytes(&mut thinking, 20, &{
                let mut f20 = Vec::new();
                put_str(&mut f20, 15, "thinking");
                f20
            });
            assert!(process_step(&mut state, &step(2, STEP_MODEL, 5, thinking.clone())).is_empty());

            let ended = process_step(
                &mut state,
                &errored(
                    STEP_MODEL,
                    3,
                    "response exceeded the output token limit",
                    thinking.clone(),
                ),
            );
            assert!(matches!(
                ended.as_slice(),
                [AgyEmit::TurnEnd { status: TurnStatus::Errored, error: Some(error), .. }]
                    if error == "response exceeded the output token limit"
            ));

            let mut state = AgyNativeState::new("p2");
            let mut prompt = Vec::new();
            put_bytes(&mut prompt, 19, &{
                let mut f19 = Vec::new();
                put_str(&mut f19, 2, "do the thing");
                f19
            });
            process_step(&mut state, &step(0, STEP_USER, 3, prompt));
            let mut partial = vec![];
            let mut block = vec![];
            put_str(&mut block, 1, "partial reply");
            put_bytes(&mut partial, 20, &block);
            let ended = process_step(&mut state, &step(1, STEP_MODEL, 6, partial));
            assert!(matches!(
                ended.last(),
                Some(AgyEmit::TurnEnd {
                    status: TurnStatus::Interrupted,
                    error: None,
                    ..
                })
            ));
        }
    }

    #[test]
    fn provider_error_step_closes_the_open_turn() {
        let mut state = AgyNativeState::new("agy");
        let mut prompt = Vec::new();
        put_str(&mut prompt, 2, "read the source");
        let mut input = Vec::new();
        put_bytes(&mut input, 19, &prompt);
        process_step(&mut state, &step(0, STEP_USER, 3, input));

        let message = "NOT_FOUND (code 404): Requested entity was not found.";
        let mut details = Vec::new();
        put_str(&mut details, 2, message);
        let mut error = Vec::new();
        put_bytes(&mut error, 3, &details);
        let mut payload = Vec::new();
        put_bytes(&mut payload, 24, &error);
        let provider_step = step(118, STEP_ERROR, 3, payload);

        assert_eq!(
            process_step(&mut state, &provider_step),
            [AgyEmit::TurnEnd {
                turn_id: "turn-agy-1".into(),
                status: TurnStatus::Errored,
                error: Some(message.into()),
            }]
        );
        assert!(process_step(&mut state, &provider_step).is_empty());
        assert!(state.close_open_turn().is_none());
    }

    #[test]
    fn final_share_delivers_with_an_open_timer_or_background_command() {
        let (_env, _home) = crate::test_env::EnvGuard::isolated_home();
        for (tool, args, task_result) in [
            ("schedule", r#"{"delay":"55m"}"#, true),
            ("run_command", r#"{"WaitMsBeforeAsync":1}"#, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("events.jsonl");
            let sink = super::super::ActivitySink::new(
                crate::events::EventLog::create(path.clone()).unwrap(),
            );
            let mut state = AgyNativeState::new("share-test");
            let mut call = Vec::new();
            put_str(&mut call, 1, "call_async");
            put_str(&mut call, 2, tool);
            put_str(&mut call, 3, args);
            let mut preamble = Vec::new();
            put_str(&mut preamble, 1, "Starting the background work.");
            put_bytes(&mut preamble, 7, &call);
            let mut calling_model = Vec::new();
            put_bytes(&mut calling_model, 20, &preamble);
            let mut final_model = Vec::new();
            let mut reply = Vec::new();
            put_str(&mut reply, 1, "The requested work is ready.");
            put_bytes(&mut final_model, 20, &reply);
            let call_step = step(2, STEP_TOOL, TOOL_RUNNING, call.clone());
            for step in [step(1, STEP_MODEL, 3, calling_model), call_step] {
                for emit in process_step(&mut state, &step) {
                    assert!(!matches!(emit, AgyEmit::TurnEnd { .. }));
                    emit.send_to(&sink);
                }
            }
            let turn_id = state.tracker.current().unwrap();
            let requested =
                crate::inbox::tests::request_final_share_in(dir.path(), "share-test", &turn_id);
            let timeline = || {
                crate::turns::build_timeline(&crate::events::read_all_indexed(&path).unwrap(), 0)
            };
            assert!(requested(&timeline()).is_empty(), "{tool} preamble");
            for emit in process_step(&mut state, &step(3, STEP_MODEL, 3, final_model)) {
                emit.send_to(&sink);
            }
            assert!(state.tracker.current().is_none());
            assert!(state.tools.contains_key("call_async"));
            let items = requested(&timeline());
            assert_eq!(items.len(), 1, "{tool} final reply");
            assert_eq!(items[0].body, "The requested work is ready.");

            let completed = if task_result {
                step(4, STEP_TASK, 3, call)
            } else {
                step(2, STEP_TOOL, 3, call)
            };
            assert!(matches!(
                process_step(&mut state, &completed).as_slice(),
                [AgyEmit::Activity {
                    activity: Activity::ToolCall { status: ToolStatus::Done, .. },
                    turn_id: Some(result_turn),
                }] if result_turn == &turn_id
            ));
        }
    }
}
