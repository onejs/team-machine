//! helpers a harness starts inside its own process. each is one `Agent` call in the main agent's chat, open until the helper reports back, with its answer kept as the call's output.

use super::{Activity, ActivitySink, ToolResult, ToolStatus, args_preview};
use crate::events::Confidence;
use serde_json::{Value, json};

pub(crate) const TOOL: &str = "Agent";

#[derive(Clone)]
pub(super) struct Helper {
    call_id: String,
    args: String,
    source: String,
    // the call closes under the turn that opened it, which may have ended first.
    turn_id: Option<String>,
}

impl ActivitySink {
    /// `id` is whatever the harness names the helper by when it reports back.
    pub(crate) fn helper_started(
        &self,
        id: &str,
        name: &str,
        prompt: &str,
        source: &str,
        turn_id: Option<&str>,
    ) {
        let helper = Helper {
            call_id: id.to_string(),
            args: args_preview(&json!({"description": name, "prompt": prompt}).to_string()),
            source: source.to_string(),
            turn_id: turn_id.map(str::to_string),
        };
        if self.track_helper(id, helper.clone()) {
            self.emit_helper(&helper, ToolStatus::Running, None);
        }
    }

    fn track_helper(&self, id: &str, helper: Helper) -> bool {
        if id.is_empty() {
            return false;
        }
        let mut helpers = self.helpers.lock().expect("helpers poisoned");
        let new = !helpers.contains_key(id);
        helpers.entry(id.to_string()).or_insert(Some(helper));
        new
    }

    /// a claude call already on record that launched a helper to run behind it.
    pub(super) fn helper_launched(
        &self,
        id: &str,
        call_id: &str,
        args: &str,
        source: &str,
        turn_id: Option<&str>,
    ) {
        self.track_helper(
            id,
            Helper {
                call_id: call_id.to_string(),
                args: args_preview(args),
                source: source.to_string(),
                turn_id: turn_id.map(str::to_string),
            },
        );
    }

    pub(crate) fn helper_finished(&self, id: &str, failed: bool, answer: Option<&str>) {
        let helper = match self.helpers.lock().expect("helpers poisoned").get_mut(id) {
            Some(helper) => helper.take(),
            None => None,
        };
        let Some(helper) = helper else {
            return;
        };
        if let Some(answer) = answer.filter(|answer| !answer.trim().is_empty()) {
            self.tool_output(&helper.call_id, answer, false);
        }
        let result = if failed {
            ToolResult::Error {
                exit_code: None,
                message: None,
            }
        } else {
            ToolResult::Ok { exit_code: None }
        };
        self.emit_helper(&helper, ToolStatus::Done, Some(result));
    }

    /// true for a helper this session started, finished or not.
    pub(crate) fn is_helper(&self, id: &str) -> bool {
        self.helpers
            .lock()
            .expect("helpers poisoned")
            .contains_key(id)
    }

    pub(crate) fn has_running_helpers(&self) -> bool {
        self.helpers
            .lock()
            .expect("helpers poisoned")
            .values()
            .any(Option::is_some)
    }

    fn emit_helper(&self, helper: &Helper, status: ToolStatus, result: Option<ToolResult>) {
        self.emit_with(
            Activity::ToolCall {
                call_id: Some(helper.call_id.clone()),
                tool: TOOL.to_string(),
                args_preview: helper.args.clone(),
                status,
                result,
            },
            &helper.source,
            Confidence::Exact,
            helper.turn_id.as_deref(),
        );
    }

    /// codex names a helper by its thread, and restates every one it knows of on each call about them.
    pub(super) fn codex_helpers(&self, item: &Value, source: &str, turn_id: Option<&str>) {
        let start = |id: &str, name: &str, prompt: &str| {
            self.helper_started(id, name, prompt, source, turn_id);
        };
        match item["type"].as_str() {
            Some("collabAgentToolCall") => {
                let prompt = item["prompt"].as_str().unwrap_or_default();
                if item["tool"] == "spawnAgent" {
                    for id in item["receiverThreadIds"].as_array().into_iter().flatten() {
                        let name = prompt.lines().next().unwrap_or_default();
                        start(id.as_str().unwrap_or_default(), name, prompt);
                    }
                }
                for (id, state) in item["agentsStates"].as_object().into_iter().flatten() {
                    match state["status"].as_str() {
                        Some("completed") => {
                            self.helper_finished(id, false, state["message"].as_str());
                        }
                        Some("interrupted" | "errored" | "shutdown" | "notFound") => {
                            self.helper_finished(id, true, state["message"].as_str());
                        }
                        _ => {}
                    }
                }
            }
            Some("subAgentActivity") => {
                let id = item["agentThreadId"].as_str().unwrap_or_default();
                match item["kind"].as_str() {
                    Some("started") => {
                        let path = item["agentPath"].as_str().unwrap_or_default();
                        start(id, path.rsplit('/').next().unwrap_or(path), "");
                    }
                    Some("completed") => self.helper_finished(id, false, None),
                    Some("interrupted") => self.helper_finished(id, true, None),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
