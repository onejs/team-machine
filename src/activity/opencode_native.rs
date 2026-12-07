//! opencode native activity adapter — local plugin JSONL capture.
//!
//! OpenCode exposes first-party plugin hooks for user messages, tool
//! execution, and the global event bus. Team Machine injects a small local
//! plugin at launch time; that plugin appends one JSON row per hook to a
//! per-session capture file. This module is the pure decode half: it maps
//! those JSON rows into normalized [`Activity`] events.

use std::collections::HashMap;

use serde_json::Value as Json;

use super::{Activity, FileChangeKind, FileDiffSummary, ModelUsage, ToolResult, ToolStatus};

use super::args_preview as preview;

#[derive(Debug, Clone)]
struct PendingFileChange {
    path: String,
    diff: String,
    additions: u64,
    deletions: u64,
    change: FileChangeKind,
    tool_call_id: Option<String>,
    session_id: Option<String>,
}

/// Assistant text accumulates per message because OpenCode streams a text
/// part through repeated `message.part.updated` rows and only marks the
/// message complete on a later `message.updated`. Emitting at completion
/// gives one exact `AssistantMessage` per model reply instead of a delta
/// stream.
#[derive(Debug, Default)]
struct AssistantMessageBuffer {
    completed: bool,
    message_emitted: bool,
    usage_emitted: bool,
    model: Option<String>,
    texts: Vec<(String, String)>,
}

impl AssistantMessageBuffer {
    fn set_text(&mut self, part_id: &str, text: String) {
        match self.texts.iter_mut().find(|(id, _)| id == part_id) {
            Some((_, existing)) => *existing = text,
            None => self.texts.push((part_id.to_string(), text)),
        }
    }

    fn final_text(&self) -> String {
        self.texts
            .iter()
            .map(|(_, text)| text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Stateful decoder for OpenCode plugin capture rows.
///
/// The state is intentionally small: OpenCode's `write` tool exposes the
/// unified diff on the permission request, while the successful
/// `tool.execute.after` row exposes the path but not the diff. We cache
/// permission diffs by `(sessionID, callID)` and only emit a
/// `file_change` when the tool completes, so rejected edits are not
/// recorded as applied changes.
pub struct OpenCodeNativeAdapter {
    pending_file_changes: HashMap<String, PendingFileChange>,
    assistant_messages: HashMap<String, AssistantMessageBuffer>,
    session_variant: Option<String>,
}

impl OpenCodeNativeAdapter {
    pub fn new() -> Self {
        Self {
            pending_file_changes: HashMap::new(),
            assistant_messages: HashMap::new(),
            session_variant: None,
        }
    }

    /// Decode one plugin-capture JSON row into zero or more activities.
    pub fn decode_capture(&mut self, value: &Json) -> Vec<Activity> {
        match value.get("kind").and_then(Json::as_str).unwrap_or("") {
            "chat.message" => decode_user_message(value).into_iter().collect(),
            "tool.execute.before" => decode_tool_call(value, ToolStatus::Running)
                .into_iter()
                .collect(),
            "tool.execute.after" => self.decode_tool_after(value),
            "event" => self.decode_event(value),
            _ => Vec::new(),
        }
    }

    fn decode_event(&mut self, value: &Json) -> Vec<Activity> {
        let event = value.get("event").unwrap_or(&Json::Null);
        match event.get("type").and_then(Json::as_str).unwrap_or("") {
            "permission.asked" => {
                self.capture_pending_permission_diff(value, event);
                Vec::new()
            }
            "session.diff" => decode_session_diff(value, event).into_iter().collect(),
            "session.created" | "session.updated" => {
                self.capture_session_variant(event);
                Vec::new()
            }
            "message.updated" => self.decode_message_updated(event),
            "message.part.updated" => self.decode_message_part_updated(event),
            // the session went idle or errored: flush any assistant text
            // whose completion row never arrived. v2 names its execution
            // boundaries; the v1 names still flush for old servers.
            "session.idle"
            | "session.error"
            | "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => self.flush_assistant_messages(),
            _ => Vec::new(),
        }
    }

    fn capture_session_variant(&mut self, event: &Json) {
        if self.session_variant.is_some() {
            return;
        }
        self.session_variant = event
            .pointer("/properties/info/model/variant")
            .and_then(Json::as_str)
            .map(str::to_string);
    }

    fn decode_message_updated(&mut self, event: &Json) -> Vec<Activity> {
        let info = event
            .get("properties")
            .and_then(|properties| properties.get("info"))
            .unwrap_or(&Json::Null);
        let Some(message_id) = info.get("id").and_then(Json::as_str) else {
            return Vec::new();
        };
        if info.get("role").and_then(Json::as_str) != Some("assistant") {
            return Vec::new();
        }
        let completed = info
            .pointer("/time/completed")
            .is_some_and(|time| !time.is_null());
        let model = info
            .get("modelID")
            .and_then(Json::as_str)
            .map(str::to_string);
        let usage = decode_message_usage(info);

        let buffer = self
            .assistant_messages
            .entry(message_id.to_string())
            .or_default();
        if model.is_some() {
            buffer.model = model;
        }
        let mut out = Vec::new();
        if !completed {
            return out;
        }
        buffer.completed = true;
        if !buffer.usage_emitted
            && let Some(usage) = usage
        {
            buffer.usage_emitted = true;
            out.push(Activity::ModelUsage {
                usage,
                provider_message_id: Some(message_id.to_string()),
            });
        }
        out.extend(self.take_assistant_message(message_id));
        out
    }

    fn decode_message_part_updated(&mut self, event: &Json) -> Vec<Activity> {
        let part = event
            .get("properties")
            .and_then(|properties| properties.get("part"))
            .unwrap_or(&Json::Null);
        if part.get("type").and_then(Json::as_str) != Some("text") {
            return Vec::new();
        }
        let (Some(message_id), Some(part_id)) = (
            part.get("messageID").and_then(Json::as_str),
            part.get("id").and_then(Json::as_str),
        ) else {
            return Vec::new();
        };
        // role rows arrive before their parts; a text part for a message we
        // have not seen as assistant is a user or unknown message.
        let Some(buffer) = self.assistant_messages.get_mut(message_id) else {
            return Vec::new();
        };
        buffer.set_text(
            part_id,
            part.get("text")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string(),
        );
        if buffer.completed {
            return self.take_assistant_message(message_id);
        }
        Vec::new()
    }

    fn take_assistant_message(&mut self, message_id: &str) -> Vec<Activity> {
        let Some(buffer) = self.assistant_messages.get_mut(message_id) else {
            return Vec::new();
        };
        if buffer.message_emitted {
            return Vec::new();
        }
        let text = buffer.final_text();
        if text.is_empty() {
            return Vec::new();
        }
        buffer.message_emitted = true;
        vec![Activity::AssistantMessage {
            text,
            model: buffer.model.clone(),
            effort: self.session_variant.clone(),
        }]
    }

    fn flush_assistant_messages(&mut self) -> Vec<Activity> {
        let pending: Vec<String> = self
            .assistant_messages
            .iter()
            .filter(|(_, buffer)| !buffer.message_emitted && !buffer.final_text().is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        pending
            .iter()
            .flat_map(|id| self.take_assistant_message(id))
            .collect()
    }

    fn capture_pending_permission_diff(&mut self, value: &Json, event: &Json) {
        let properties = event.get("properties").unwrap_or(&Json::Null);
        let metadata = properties.get("metadata").unwrap_or(&Json::Null);
        let Some(diff) = metadata.get("diff").and_then(Json::as_str) else {
            return;
        };
        if diff.trim().is_empty() {
            return;
        }

        let worktree = value.get("worktree").and_then(Json::as_str);
        let path = metadata
            .get("filepath")
            .or_else(|| metadata.get("filePath"))
            .and_then(Json::as_str)
            .or_else(|| {
                properties
                    .get("patterns")
                    .and_then(Json::as_array)
                    .and_then(|patterns| patterns.first())
                    .and_then(Json::as_str)
            })
            .unwrap_or("");
        if path.is_empty() {
            return;
        }

        let session_id = properties
            .get("sessionID")
            .and_then(Json::as_str)
            .map(str::to_string);
        let tool_call_id = properties
            .get("tool")
            .and_then(|tool| tool.get("callID"))
            .and_then(Json::as_str)
            .or_else(|| properties.get("callID").and_then(Json::as_str))
            .map(str::to_string);
        let Some(key) = call_key(session_id.as_deref(), tool_call_id.as_deref()) else {
            return;
        };

        let (additions, deletions) = count_unified_diff(diff);
        self.pending_file_changes.insert(
            key,
            PendingFileChange {
                path: normalize_path(path, worktree),
                diff: diff.to_string(),
                additions,
                deletions,
                change: infer_change_from_counts(additions, deletions),
                tool_call_id,
                session_id,
            },
        );
    }

    fn decode_tool_after(&mut self, value: &Json) -> Vec<Activity> {
        let mut out = Vec::new();
        if let Some(tool_call) = decode_tool_call(value, ToolStatus::Done) {
            out.push(tool_call);
        }

        let input = value.get("input").unwrap_or(&Json::Null);
        let session_id = input
            .get("sessionID")
            .and_then(Json::as_str)
            .map(str::to_string);
        let tool_call_id = input
            .get("callID")
            .and_then(Json::as_str)
            .map(str::to_string);
        let key = call_key(session_id.as_deref(), tool_call_id.as_deref());
        let pending = key
            .as_ref()
            .and_then(|key| self.pending_file_changes.remove(key));

        if let Some(change) = decode_file_change_from_tool_after(value, pending) {
            out.push(change);
        }
        out
    }
}

impl Default for OpenCodeNativeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

fn decode_user_message(value: &Json) -> Option<Activity> {
    let parts = value
        .get("parts")
        .or_else(|| value.pointer("/output/parts"))
        .and_then(Json::as_array);
    let text = parts
        .map(|parts| {
            parts
                .iter()
                .filter(|part| part.get("type").and_then(Json::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(Json::as_str))
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|text| !text.trim().is_empty())
        .or_else(|| {
            value
                .pointer("/message/text")
                .or_else(|| value.pointer("/output/message/text"))
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        })?;

    let input = value.get("input").unwrap_or(&Json::Null);
    let message = value
        .get("message")
        .or_else(|| value.pointer("/output/message"))
        .unwrap_or(&Json::Null);
    Some(Activity::UserMessage {
        text,
        session_id: input
            .get("sessionID")
            .or_else(|| message.get("sessionID"))
            .and_then(Json::as_str)
            .map(str::to_string),
        message_id: input
            .get("messageID")
            .or_else(|| message.get("id"))
            .and_then(Json::as_str)
            .map(str::to_string),
    })
}

fn decode_tool_call(value: &Json, status: ToolStatus) -> Option<Activity> {
    let input = value.get("input").unwrap_or(&Json::Null);
    let tool = input
        .get("tool")
        .and_then(Json::as_str)
        .unwrap_or("tool")
        .to_string();
    let args = value
        .get("args")
        .or_else(|| input.get("args"))
        .unwrap_or(&Json::Null);
    Some(Activity::ToolCall {
        call_id: input
            .get("callID")
            .and_then(Json::as_str)
            .map(str::to_string),
        tool: tool.clone(),
        args_preview: tool_args_preview(&tool, args),
        status,
        result: tool_result_for_capture(value, status),
    })
}

fn tool_result_for_capture(value: &Json, status: ToolStatus) -> Option<ToolResult> {
    if !matches!(status, ToolStatus::Done) {
        return None;
    }

    let output = value.get("output").unwrap_or(&Json::Null);
    let exit_code = output
        .get("exitCode")
        .or_else(|| output.get("exit_code"))
        .or_else(|| value.get("exitCode"))
        .and_then(Json::as_i64)
        .and_then(|code| i32::try_from(code).ok());
    let status_text = output
        .get("status")
        .or_else(|| value.get("status"))
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let success = output
        .get("success")
        .or_else(|| value.get("success"))
        .and_then(Json::as_bool);
    let error = output
        .get("error")
        .or_else(|| value.get("error"))
        .filter(|error| !error.is_null());
    let message = error.and_then(error_message);

    if success == Some(false)
        || exit_code.is_some_and(|code| code != 0)
        || matches!(
            status_text.as_str(),
            "failed" | "error" | "errored" | "canceled" | "cancelled"
        )
        || message.is_some()
    {
        return Some(ToolResult::Error { exit_code, message });
    }

    Some(ToolResult::Ok { exit_code })
}

fn error_message(value: &Json) -> Option<String> {
    if let Some(message) = value.as_str() {
        return Some(message.to_string());
    }
    value
        .get("message")
        .and_then(Json::as_str)
        .map(str::to_string)
        .or_else(|| serde_json::to_string(value).ok())
}

fn decode_file_change_from_tool_after(
    value: &Json,
    pending: Option<PendingFileChange>,
) -> Option<Activity> {
    let input = value.get("input").unwrap_or(&Json::Null);
    let output = value.get("output").unwrap_or(&Json::Null);
    let metadata = output.get("metadata").unwrap_or(&Json::Null);
    let filediff = metadata.get("filediff").unwrap_or(&Json::Null);
    let worktree = value.get("worktree").and_then(Json::as_str);

    let path = filediff
        .get("file")
        .or_else(|| metadata.get("filepath"))
        .or_else(|| metadata.get("filePath"))
        .and_then(Json::as_str)
        .map(|path| normalize_path(path, worktree))
        .or_else(|| pending.as_ref().map(|pending| pending.path.clone()))?;

    let diff = metadata
        .get("diff")
        .and_then(Json::as_str)
        .map(str::to_string)
        .or_else(|| pending.as_ref().map(|pending| pending.diff.clone()));
    if diff.as_ref().is_some_and(|diff| diff.trim().is_empty()) {
        return None;
    }

    let additions = filediff
        .get("additions")
        .and_then(Json::as_u64)
        .or_else(|| pending.as_ref().map(|pending| pending.additions));
    let deletions = filediff
        .get("deletions")
        .and_then(Json::as_u64)
        .or_else(|| pending.as_ref().map(|pending| pending.deletions));
    let change = infer_change(filediff).or_else(|| pending.as_ref().map(|pending| pending.change));

    let session_id = input
        .get("sessionID")
        .and_then(Json::as_str)
        .map(str::to_string)
        .or_else(|| {
            pending
                .as_ref()
                .and_then(|pending| pending.session_id.clone())
        });
    let tool_call_id = input
        .get("callID")
        .and_then(Json::as_str)
        .map(str::to_string)
        .or_else(|| {
            pending
                .as_ref()
                .and_then(|pending| pending.tool_call_id.clone())
        });

    Some(Activity::FileChange {
        path,
        change: change.unwrap_or(FileChangeKind::Unknown),
        diff,
        additions,
        deletions,
        tool_call_id,
        session_id,
    })
}

fn decode_session_diff(value: &Json, event: &Json) -> Option<Activity> {
    let properties = event.get("properties").unwrap_or(&Json::Null);
    let session_id = properties
        .get("sessionID")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string();
    if session_id.is_empty() {
        return None;
    }
    let worktree = value.get("worktree").and_then(Json::as_str);
    let files = properties
        .get("diff")
        .and_then(Json::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let path = item.get("file").and_then(Json::as_str)?;
                    Some(FileDiffSummary {
                        path: normalize_path(path, worktree),
                        additions: item.get("additions").and_then(Json::as_u64).unwrap_or(0),
                        deletions: item.get("deletions").and_then(Json::as_u64).unwrap_or(0),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(Activity::SessionDiff { session_id, files })
}

fn tool_args_preview(tool: &str, args: &Json) -> String {
    let candidate = match tool {
        // v2 renamed the shell tool; v1 rows still say bash.
        "bash" | "shell" => args.get("command").and_then(Json::as_str),
        "read" => args
            .get("filePath")
            .or_else(|| args.get("path"))
            .and_then(Json::as_str),
        "write" | "edit" => args
            .get("filePath")
            .or_else(|| args.get("filepath"))
            .and_then(Json::as_str),
        _ => None,
    };
    if let Some(candidate) = candidate {
        return preview(candidate);
    }
    if args.is_null() {
        return String::new();
    }
    preview(&serde_json::to_string(args).unwrap_or_default())
}

fn decode_message_usage(info: &Json) -> Option<ModelUsage> {
    let tokens = info.get("tokens")?;
    let input = tokens.get("input").and_then(Json::as_u64).unwrap_or(0);
    let output = tokens.get("output").and_then(Json::as_u64).unwrap_or(0);
    let reasoning = tokens.get("reasoning").and_then(Json::as_u64).unwrap_or(0);
    let cache_read = tokens
        .pointer("/cache/read")
        .and_then(Json::as_u64)
        .unwrap_or(0);
    if input + output + reasoning + cache_read == 0 {
        return None;
    }
    Some(ModelUsage {
        input_tokens: input + cache_read,
        cached_input_tokens: cache_read,
        output_tokens: output,
        reasoning_output_tokens: reasoning,
    })
}

fn call_key(session_id: Option<&str>, call_id: Option<&str>) -> Option<String> {
    let session_id = session_id?;
    let call_id = call_id?;
    Some(format!("{session_id}:{call_id}"))
}

fn normalize_path(path: &str, worktree: Option<&str>) -> String {
    let Some(worktree) = worktree else {
        return path.to_string();
    };
    let worktree = worktree.trim_end_matches('/');
    let prefix = format!("{worktree}/");
    path.strip_prefix(&prefix).unwrap_or(path).to_string()
}

fn infer_change(filediff: &Json) -> Option<FileChangeKind> {
    if !filediff.is_object() {
        return None;
    }
    let before = filediff.get("before").and_then(Json::as_str);
    let after = filediff.get("after").and_then(Json::as_str);
    match (before, after) {
        (Some(""), Some(after)) if !after.is_empty() => Some(FileChangeKind::Added),
        (Some(before), Some("")) if !before.is_empty() => Some(FileChangeKind::Deleted),
        (Some(_), Some(_)) => Some(FileChangeKind::Modified),
        _ => None,
    }
}

fn infer_change_from_counts(additions: u64, deletions: u64) -> FileChangeKind {
    match (additions > 0, deletions > 0) {
        (true, false) => FileChangeKind::Added,
        (false, true) => FileChangeKind::Deleted,
        (true, true) => FileChangeKind::Modified,
        (false, false) => FileChangeKind::Unknown,
    }
}

fn count_unified_diff(diff: &str) -> (u64, u64) {
    let mut additions = 0;
    let mut deletions = 0;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            additions += 1;
        } else if line.starts_with('-') {
            deletions += 1;
        }
    }
    (additions, deletions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_capture_reports_assistant_text_and_tool_outcomes() {
        {
            let row = serde_json::json!({
                "kind": "tool.execute.after",
                "worktree": "/repo",
                "input": {
                    "tool": "edit",
                    "sessionID": "ses",
                    "callID": "call",
                    "args": {"filePath": "/repo/src/lib.rs"}
                },
                "output": {"metadata": {
                    "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@\n-old\n+new\n",
                    "filediff": {
                        "file": "/repo/src/lib.rs",
                        "before": "old\n",
                        "after": "new\n",
                        "additions": 1,
                        "deletions": 1
                    }
                }}
            });
            let mut adapter = OpenCodeNativeAdapter::new();
            let acts = adapter.decode_capture(&row);
            assert_eq!(acts.len(), 2);
            assert_eq!(
                acts[0],
                Activity::ToolCall {
                    call_id: Some("call".into()),
                    tool: "edit".into(),
                    args_preview: "/repo/src/lib.rs".into(),
                    status: ToolStatus::Done,
                    result: Some(ToolResult::Ok { exit_code: None }),
                }
            );
            assert_eq!(
                acts[1],
                Activity::FileChange {
                    path: "src/lib.rs".into(),
                    change: FileChangeKind::Modified,
                    diff: Some("--- a/src/lib.rs\n+++ b/src/lib.rs\n@@\n-old\n+new\n".into()),
                    additions: Some(1),
                    deletions: Some(1),
                    tool_call_id: Some("call".into()),
                    session_id: Some("ses".into()),
                }
            );
        }

        {
            let asked = serde_json::json!({
                "kind": "event",
                "worktree": "/repo",
                "event": {
                    "type": "permission.asked",
                    "properties": {
                        "sessionID": "ses",
                        "metadata": {
                            "filepath": "/repo/new.txt",
                            "diff": "--- a/new.txt\n+++ b/new.txt\n@@\n+hello\n"
                        },
                        "tool": {"callID": "call"}
                    }
                }
            });
            let after = serde_json::json!({
                "kind": "tool.execute.after",
                "worktree": "/repo",
                "input": {
                    "tool": "write",
                    "sessionID": "ses",
                    "callID": "call",
                    "args": {"filePath": "/repo/new.txt"}
                },
                "output": {"metadata": {"filepath": "/repo/new.txt"}}
            });

            let mut adapter = OpenCodeNativeAdapter::new();
            assert!(adapter.decode_capture(&asked).is_empty());
            let acts = adapter.decode_capture(&after);
            assert_eq!(acts.len(), 2);
            assert_eq!(
                acts[1],
                Activity::FileChange {
                    path: "new.txt".into(),
                    change: FileChangeKind::Added,
                    diff: Some("--- a/new.txt\n+++ b/new.txt\n@@\n+hello\n".into()),
                    additions: Some(1),
                    deletions: Some(0),
                    tool_call_id: Some("call".into()),
                    session_id: Some("ses".into()),
                }
            );
        }

        {
            let mut adapter = OpenCodeNativeAdapter::new();
            // role + in-flight updates: nothing yet
            assert!(
                adapter
                    .decode_capture(&assistant_message_updated("msg-a", false))
                    .is_empty()
            );
            assert!(
                adapter
                    .decode_capture(&text_part("msg-a", "prt-1", ""))
                    .is_empty()
            );
            assert!(
                adapter
                    .decode_capture(&text_part("msg-a", "prt-1", "working"))
                    .is_empty()
            );
            // completion emits the final text and exact usage, once
            let acts = adapter.decode_capture(&assistant_message_updated("msg-a", true));
            assert_eq!(acts.len(), 2);
            assert_eq!(
                acts[0],
                Activity::ModelUsage {
                    usage: ModelUsage {
                        input_tokens: 18212,
                        cached_input_tokens: 18048,
                        output_tokens: 5,
                        reasoning_output_tokens: 1,
                    },
                    provider_message_id: Some("msg-a".into()),
                }
            );
            assert_eq!(
                acts[1],
                Activity::AssistantMessage {
                    text: "working".into(),
                    model: Some("deepseek-v4.1-flash".into()),
                    effort: None,
                }
            );
            assert!(
                adapter
                    .decode_capture(&assistant_message_updated("msg-a", true))
                    .is_empty()
            );
            assert!(
                adapter
                    .decode_capture(&text_part("msg-a", "prt-1", "working"))
                    .is_empty()
            );
        }

        {
            let mut adapter = OpenCodeNativeAdapter::new();
            adapter.decode_capture(&assistant_message_updated("msg-c", false));
            adapter.decode_capture(&text_part("msg-c", "prt-1", "partial answer"));
            let idle = serde_json::json!({
                "kind": "event",
                "event": {"type": "session.idle", "properties": {"sessionID": "ses"}}
            });
            assert_eq!(
                adapter.decode_capture(&idle),
                vec![Activity::AssistantMessage {
                    text: "partial answer".into(),
                    model: Some("deepseek-v4.1-flash".into()),
                    effort: None,
                }]
            );
        }

        {
            let mut adapter = OpenCodeNativeAdapter::new();
            adapter.decode_capture(&serde_json::json!({
            "kind": "event",
            "event": {"type": "session.created", "properties": {"info": {
                "id": "ses",
                "model": {"id": "deepseek-v4.1-flash", "providerID": "opencode-go", "variant": "max"}
            }}}
        }));
            adapter.decode_capture(&assistant_message_updated("msg-d", false));
            adapter.decode_capture(&text_part("msg-d", "prt-1", "hi"));
            let acts = adapter.decode_capture(&assistant_message_updated("msg-d", true));
            assert!(matches!(
                acts.last(),
                Some(Activity::AssistantMessage { effort: Some(effort), .. }) if effort == "max"
            ));
        }
    }

    fn assistant_message_updated(id: &str, completed: bool) -> Json {
        let mut info = serde_json::json!({
            "id": id,
            "role": "assistant",
            "modelID": "deepseek-v4.1-flash",
            "time": {"created": 1},
            "tokens": {"input": 164, "output": 5, "reasoning": 1, "cache": {"read": 18048, "write": 0}}
        });
        if completed {
            info["time"]["completed"] = Json::from(2);
        }
        serde_json::json!({
            "kind": "event",
            "event": {"type": "message.updated", "properties": {"info": info}}
        })
    }

    fn text_part(message_id: &str, part_id: &str, text: &str) -> Json {
        serde_json::json!({
            "kind": "event",
            "event": {
                "type": "message.part.updated",
                "properties": {"part": {
                    "id": part_id,
                    "messageID": message_id,
                    "sessionID": "ses",
                    "type": "text",
                    "text": text
                }}
            }
        })
    }
}
