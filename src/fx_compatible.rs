//! Generic OpenAI Responses and Anthropic Messages adapters for embedded fx.
//!
//! fx still builds a Responses body. The host either posts that body to a
//! Responses endpoint or translates it to Anthropic Messages. No vendor names
//! belong here; the provider yaml supplies the URL, key, and model.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

const DEFAULT_ANTHROPIC_MAX_TOKENS: u64 = 32_768;
const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompatibleWire {
    Responses,
    Messages,
}

impl CompatibleWire {
    pub(crate) fn anthropic_version() -> &'static str {
        ANTHROPIC_VERSION
    }
}

/// Join an API root with the wire path without doubling a suffix the user
/// already included. `https://api.example.com/v1` plus Responses becomes
/// `.../v1/responses`. A root with no `/v1` plus Messages becomes
/// `.../v1/messages`.
pub(crate) fn join_endpoint(base: &str, wire: CompatibleWire) -> String {
    let base = base.trim().trim_end_matches('/');
    match wire {
        CompatibleWire::Responses => {
            if base.ends_with("/responses") {
                base.to_string()
            } else {
                format!("{base}/responses")
            }
        }
        CompatibleWire::Messages => {
            if base.ends_with("/messages") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            }
        }
    }
}

pub(crate) fn responses_to_anthropic(body: &[u8]) -> Result<Vec<u8>> {
    let request: Value = serde_json::from_slice(body).context("parse Responses body")?;
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .context("Responses body has no model")?;
    let mut out = json!({
        "model": model,
        "max_tokens": request
            .get("max_output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS),
        "stream": true,
    });
    if let Some(instructions) = request.get("instructions").and_then(Value::as_str)
        && !instructions.is_empty()
    {
        out["system"] = json!(instructions);
    }
    out["messages"] = Value::Array(anthropic_messages(request.get("input"))?);
    if let Some(tools) = anthropic_tools(request.get("tools")) {
        out["tools"] = tools;
    }
    if let Some(choice) = anthropic_tool_choice(request.get("tool_choice")) {
        out["tool_choice"] = choice;
    }
    if let Some(thinking) = anthropic_thinking(request.get("reasoning")) {
        out["thinking"] = thinking;
    }
    serde_json::to_vec(&out).context("serialize Anthropic body")
}

fn anthropic_messages(input: Option<&Value>) -> Result<Vec<Value>> {
    let Some(Value::Array(items)) = input else {
        return Ok(Vec::new());
    };
    let mut messages = Vec::new();
    let mut pending_role: Option<&str> = None;
    let mut pending_content: Vec<Value> = Vec::new();

    let flush = |messages: &mut Vec<Value>, role: &mut Option<&str>, content: &mut Vec<Value>| {
        if let Some(current) = role.take()
            && !content.is_empty()
        {
            messages.push(json!({
                "role": current,
                "content": std::mem::take(content),
            }));
        }
    };

    for item in items {
        if item.get("role").and_then(Value::as_str) == Some("user")
            || item.get("type").and_then(Value::as_str) == Some("function_call_output")
        {
            if pending_role != Some("user") {
                flush(&mut messages, &mut pending_role, &mut pending_content);
                pending_role = Some("user");
            }
            pending_content.extend(user_content_parts(item)?);
            continue;
        }
        if pending_role != Some("assistant") {
            flush(&mut messages, &mut pending_role, &mut pending_content);
            pending_role = Some("assistant");
        }
        pending_content.extend(assistant_content_parts(item)?);
    }
    flush(&mut messages, &mut pending_role, &mut pending_content);
    if messages
        .first()
        .and_then(|message| message.get("role").and_then(Value::as_str))
        != Some("user")
        && !messages.is_empty()
    {
        messages.insert(
            0,
            json!({"role": "user", "content": [{"type": "text", "text": "."}]}),
        );
    }
    Ok(messages)
}

fn user_content_parts(item: &Value) -> Result<Vec<Value>> {
    if item.get("type").and_then(Value::as_str) == Some("function_call_output") {
        let tool_use_id = item
            .get("call_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let content = match item.get("output") {
            Some(Value::String(text)) => json!(text),
            Some(other) => other.clone(),
            None => json!(""),
        };
        return Ok(vec![json!({
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "content": content,
        })]);
    }
    let mut parts = Vec::new();
    match item.get("content") {
        Some(Value::String(text)) if !text.is_empty() => {
            parts.push(json!({"type": "text", "text": text}));
        }
        Some(Value::Array(entries)) => {
            for entry in entries {
                match entry.get("type").and_then(Value::as_str) {
                    Some("input_text") | Some("text") | Some("output_text") => {
                        if let Some(text) = entry.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            parts.push(json!({"type": "text", "text": text}));
                        }
                    }
                    Some("input_image") => {
                        if let Some(url) = entry.get("image_url").and_then(Value::as_str) {
                            parts.push(image_part(url));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    if parts.is_empty() {
        parts.push(json!({"type": "text", "text": ""}));
    }
    Ok(parts)
}

fn assistant_content_parts(item: &Value) -> Result<Vec<Value>> {
    match item.get("type").and_then(Value::as_str) {
        Some("function_call") => {
            let id = item
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
            let input = match item.get("arguments") {
                Some(Value::String(raw)) => serde_json::from_str(raw).unwrap_or_else(|_| json!({})),
                Some(other) => other.clone(),
                None => json!({}),
            };
            Ok(vec![json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input,
            })])
        }
        Some("reasoning") => Ok(Vec::new()),
        _ => {
            let mut parts = Vec::new();
            match item.get("content") {
                Some(Value::String(text)) if !text.is_empty() => {
                    parts.push(json!({"type": "text", "text": text}));
                }
                Some(Value::Array(entries)) => {
                    for entry in entries {
                        if let Some(text) = entry.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            parts.push(json!({"type": "text", "text": text}));
                        }
                    }
                }
                _ => {}
            }
            Ok(parts)
        }
    }
}

fn image_part(url: &str) -> Value {
    if let Some(rest) = url.strip_prefix("data:") {
        let (media_type, data) = rest.split_once(";base64,").unwrap_or(("image/png", rest));
        json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": media_type,
                "data": data,
            }
        })
    } else {
        json!({
            "type": "image",
            "source": { "type": "url", "url": url }
        })
    }
}

fn anthropic_tools(tools: Option<&Value>) -> Option<Value> {
    let Value::Array(tools) = tools? else {
        return None;
    };
    let converted: Vec<Value> = tools
        .iter()
        .filter_map(|tool| {
            let name = tool.get("name").and_then(Value::as_str)?;
            let mut out = json!({
                "name": name,
                "input_schema": tool.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"})),
            });
            if let Some(description) = tool.get("description").and_then(Value::as_str) {
                out["description"] = json!(description);
            }
            Some(out)
        })
        .collect();
    if converted.is_empty() {
        None
    } else {
        Some(Value::Array(converted))
    }
}

fn anthropic_tool_choice(choice: Option<&Value>) -> Option<Value> {
    match choice.and_then(Value::as_str) {
        Some("none") => Some(json!({"type": "none"})),
        Some("required") => Some(json!({"type": "any"})),
        Some("auto") => Some(json!({"type": "auto"})),
        _ => None,
    }
}

fn anthropic_thinking(reasoning: Option<&Value>) -> Option<Value> {
    let effort = reasoning?.get("effort").and_then(Value::as_str)?;
    let budget = match effort {
        "low" | "minimal" => 2_048,
        "medium" => 8_192,
        "high" => 16_384,
        _ => 24_576,
    };
    Some(json!({"type": "enabled", "budget_tokens": budget}))
}

/// Incremental Anthropic SSE → Responses SSE translator.
pub(crate) struct AnthropicToResponses {
    pending: Vec<u8>,
    message_id: String,
    tools: Vec<TrackedTool>,
    input_tokens: u64,
    output_tokens: u64,
}

struct TrackedTool {
    block_index: i64,
    call_id: String,
    name: String,
    arguments: String,
}

impl AnthropicToResponses {
    pub(crate) fn new() -> Self {
        Self {
            pending: Vec::new(),
            message_id: String::new(),
            tools: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(event) = self.take_event()? {
            out.extend_from_slice(&event);
        }
        Ok(out)
    }

    pub(crate) fn finish(&mut self) -> Result<Vec<u8>> {
        if self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let rest = std::mem::take(&mut self.pending);
        self.encode_event(&rest)
    }

    fn take_event(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(split) = find_event_split(&self.pending) else {
            return Ok(None);
        };
        let raw: Vec<u8> = self.pending.drain(..split.end).collect();
        if raw.iter().all(|byte| matches!(byte, b'\n' | b'\r' | b' ')) {
            return Ok(Some(Vec::new()));
        }
        self.encode_event(&raw).map(Some)
    }

    fn encode_event(&mut self, raw: &[u8]) -> Result<Vec<u8>> {
        let text = String::from_utf8_lossy(raw);
        let mut data = String::new();
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if let Some(payload) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(payload.trim_start());
            }
        }
        if data.is_empty() || data == "[DONE]" {
            return Ok(Vec::new());
        }
        let value: Value = serde_json::from_str(&data)
            .with_context(|| format!("parse Anthropic SSE data: {}", truncate_for_error(&data)))?;
        Ok(self.translate_value(&value))
    }

    fn translate_value(&mut self, value: &Value) -> Vec<u8> {
        match value.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(id) = value.pointer("/message/id").and_then(Value::as_str) {
                    self.message_id = id.to_string();
                }
                if let Some(tokens) = value
                    .pointer("/message/usage/input_tokens")
                    .and_then(Value::as_u64)
                {
                    self.input_tokens = tokens;
                }
                Vec::new()
            }
            Some("content_block_start") => self.start_block(value),
            Some("content_block_delta") => self.delta_block(value),
            Some("content_block_stop") => self.stop_block(value),
            Some("message_delta") => {
                if let Some(tokens) = value
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_u64)
                {
                    self.output_tokens = tokens;
                }
                Vec::new()
            }
            Some("message_stop") => self.completed(),
            Some("error") => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Anthropic-compatible provider error");
                sse_data(&json!({
                    "type": "response.failed",
                    "response": {
                        "id": self.message_id,
                        "status": "failed",
                        "error": { "message": message },
                    }
                }))
            }
            _ => Vec::new(),
        }
    }

    fn start_block(&mut self, value: &Value) -> Vec<u8> {
        let block = value.get("content_block").unwrap_or(&Value::Null);
        match block.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
                let block_index = value.get("index").and_then(Value::as_i64).unwrap_or(0);
                let call_id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.tools.push(TrackedTool {
                    block_index,
                    call_id: call_id.clone(),
                    name: name.clone(),
                    arguments: String::new(),
                });
                sse_data(&json!({
                    "type": "response.output_item.added",
                    "output_index": block_index,
                    "item": {
                        "type": "function_call",
                        "call_id": call_id,
                        "name": name,
                        "arguments": ""
                    }
                }))
            }
            _ => Vec::new(),
        }
    }

    fn delta_block(&mut self, value: &Value) -> Vec<u8> {
        let block_index = value.get("index").and_then(Value::as_i64).unwrap_or(0);
        let delta = value.get("delta").unwrap_or(&Value::Null);
        match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => {
                let text = delta
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.is_empty() {
                    Vec::new()
                } else {
                    sse_data(&json!({
                        "type": "response.output_text.delta",
                        "output_index": block_index,
                        "delta": text
                    }))
                }
            }
            Some("thinking_delta") | Some("reasoning_delta") => {
                let text = delta
                    .get("thinking")
                    .or_else(|| delta.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.is_empty() {
                    Vec::new()
                } else {
                    sse_data(&json!({
                        "type": "response.reasoning_text.delta",
                        "output_index": block_index,
                        "delta": text
                    }))
                }
            }
            Some("input_json_delta") => {
                let partial = delta
                    .get("partial_json")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(tool) = self
                    .tools
                    .iter_mut()
                    .find(|tool| tool.block_index == block_index)
                {
                    tool.arguments.push_str(partial);
                    sse_data(&json!({
                        "type": "response.function_call_arguments.delta",
                        "output_index": block_index,
                        "delta": partial
                    }))
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn stop_block(&mut self, value: &Value) -> Vec<u8> {
        let block_index = value.get("index").and_then(Value::as_i64).unwrap_or(0);
        let Some(tool) = self
            .tools
            .iter()
            .find(|tool| tool.block_index == block_index)
        else {
            return Vec::new();
        };
        let mut out = sse_data(&json!({
            "type": "response.function_call_arguments.done",
            "output_index": block_index,
            "arguments": tool.arguments
        }));
        out.extend_from_slice(&sse_data(&json!({
            "type": "response.output_item.done",
            "output_index": block_index,
            "item": {
                "type": "function_call",
                "call_id": tool.call_id,
                "name": tool.name,
                "arguments": tool.arguments
            }
        })));
        out
    }

    fn completed(&self) -> Vec<u8> {
        sse_data(&json!({
            "type": "response.completed",
            "response": {
                "id": self.message_id,
                "status": "completed",
                "usage": {
                    "input_tokens": self.input_tokens,
                    "output_tokens": self.output_tokens
                }
            }
        }))
    }
}

fn sse_data(value: &Value) -> Vec<u8> {
    let mut out = Vec::from("data: ");
    if let Ok(bytes) = serde_json::to_vec(value) {
        out.extend_from_slice(&bytes);
    }
    out.extend_from_slice(b"\n\n");
    out
}

fn find_event_split(buffer: &[u8]) -> Option<std::ops::Range<usize>> {
    for (index, window) in buffer.windows(4).enumerate() {
        if window == b"\r\n\r\n" {
            return Some(0..index + 4);
        }
    }
    for (index, window) in buffer.windows(2).enumerate() {
        if window == b"\n\n" {
            return Some(0..index + 2);
        }
    }
    None
}

fn truncate_for_error(value: &str) -> String {
    const LIMIT: usize = 180;
    if value.len() <= LIMIT {
        value.to_string()
    } else {
        format!("{}…", &value[..LIMIT])
    }
}

pub(crate) fn compatible_api_key(required_environment: &[String], adapter: &str) -> Result<String> {
    let name = required_environment.first().with_context(|| {
        format!("{adapter} provider requires required_environment with the API key variable")
    })?;
    if name.trim().is_empty() {
        bail!("{adapter} provider API key environment name is empty");
    }
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .with_context(|| format!("{adapter} route requires {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_and_anthropic_transport_preserve_tools_and_streams() {
        {
            let body = serde_json::to_vec(&json!({
                "model": "any-model",
                "instructions": "be brief",
                "tool_choice": "auto",
                "tools": [{
                    "type": "function",
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
                }],
                "input": [
                    {"role": "user", "content": [{"type": "input_text", "text": "open it"}]},
                    {
                        "type": "function_call",
                        "call_id": "call_1",
                        "name": "read_file",
                        "arguments": "{\"path\":\"a.txt\"}"
                    },
                    {"type": "function_call_output", "call_id": "call_1", "output": "hello"}
                ]
            }))
            .unwrap();
            let translated: Value =
                serde_json::from_slice(&responses_to_anthropic(&body).unwrap()).unwrap();
            assert_eq!(translated["model"], "any-model");
            assert_eq!(translated["system"], "be brief");
            assert_eq!(translated["stream"], true);
            assert_eq!(translated["tools"][0]["name"], "read_file");
            assert_eq!(translated["tools"][0]["input_schema"]["type"], "object");
            assert_eq!(translated["messages"][0]["role"], "user");
            assert_eq!(translated["messages"][1]["role"], "assistant");
            assert_eq!(translated["messages"][1]["content"][0]["type"], "tool_use");
            assert_eq!(
                translated["messages"][1]["content"][0]["input"]["path"],
                "a.txt"
            );
            assert_eq!(
                translated["messages"][2]["content"][0]["type"],
                "tool_result"
            );
            assert_eq!(
                translated["messages"][2]["content"][0]["tool_use_id"],
                "call_1"
            );
            assert!(translated.get("include").is_none());
            assert!(translated.get("store").is_none());
        }

        {
            let mut translator = AnthropicToResponses::new();
            let stream = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":9,\"output_tokens\":1}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
                "event: content_block_stop\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}}\n\n",
                "event: content_block_stop\n",
                "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            );
            let out = String::from_utf8(translator.push(stream.as_bytes()).unwrap()).unwrap();
            assert!(out.contains("\"type\":\"response.output_text.delta\""));
            assert!(out.contains("\"delta\":\"Hi\""));
            assert!(out.contains("\"type\":\"response.output_item.added\""));
            assert!(out.contains("\"name\":\"read_file\""));
            assert!(out.contains("\"type\":\"response.function_call_arguments.delta\""));
            assert!(out.contains("\"type\":\"response.completed\""));
            assert!(out.contains("\"id\":\"msg_1\""));
            assert!(out.contains("\"input_tokens\":9"));
            assert!(out.contains("\"output_tokens\":4"));
        }
    }
}
