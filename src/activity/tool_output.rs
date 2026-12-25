//! what a tool call printed. it can be huge, so it lives in one bounded file per call beside the event log and is read by id when someone opens the call.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HEAD_BYTES: usize = 8 * 1024;
const TAIL_BYTES: usize = 56 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ToolOutput {
    pub text: String,
    /// bytes left out between the start and the end of a long output.
    pub omitted_bytes: usize,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ToolOutputRead {
    pub output: ToolOutput,
    /// names this content, for the next read to wait on.
    pub version: String,
}

pub(crate) fn directory(events_path: &Path) -> PathBuf {
    let name = events_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let session = name.strip_suffix(".events.jsonl").unwrap_or(&name);
    events_path.with_file_name(format!("{session}.outputs"))
}

fn file(events_path: &Path, call_id: &str) -> PathBuf {
    let name = crate::federation::sha256_hex(call_id.as_bytes());
    directory(events_path).join(format!("{name}.json"))
}

pub(crate) fn write(events_path: &Path, call_id: &str, text: &str, running: bool) -> Result<()> {
    let (window, cut) = bounded(text, HEAD_BYTES * 8, TAIL_BYTES * 8);
    // redact before the final cut, so the cut never splits a secret past recognition.
    let clean = crate::redaction::redact(&crate::ansi::strip(&window).replace("\r\n", "\n"));
    let (text, trimmed) = bounded(clean.trim_end(), HEAD_BYTES, TAIL_BYTES);
    let path = file(events_path, call_id);
    std::fs::create_dir_all(path.parent().context("tool output has no directory")?)?;
    crate::paths::atomic_write_private(
        &path,
        &serde_json::to_vec(&ToolOutput {
            text,
            omitted_bytes: cut + trimmed,
            running,
        })?,
    )
}

/// the readable text of a tool result, in any of the shapes harnesses use for one.
pub(crate) fn plain_text(value: &serde_json::Value) -> Option<String> {
    use serde_json::Value;
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let parts: Vec<String> = parts.iter().filter_map(plain_text).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Object(fields) => ["text", "content", "output", "result"]
            .iter()
            .find_map(|key| fields.get(*key).and_then(plain_text)),
        _ => None,
    }
}

fn bounded(text: &str, head: usize, tail: usize) -> (String, usize) {
    if text.len() <= head + tail {
        return (text.to_owned(), 0);
    }
    let start = text.floor_char_boundary(head);
    let start = text[..start].rfind('\n').unwrap_or(start);
    let end = text.ceil_char_boundary(text.len() - tail);
    let end = text[end..].find('\n').map_or(end, |line| end + line);
    (
        format!("{}\n…{}", &text[..start], &text[end..]),
        end - start,
    )
}

/// reads a call's output, holding the read while `seen` still names what is there (`none` for a call yet to print), up to `wait`.
pub(crate) fn read(
    events_path: &Path,
    call_id: &str,
    seen: Option<&str>,
    wait: Duration,
) -> Result<Option<ToolOutputRead>> {
    let path = file(events_path, call_id);
    let deadline = Instant::now() + wait;
    loop {
        let read = match std::fs::read(&path) {
            Ok(bytes) => Some(ToolOutputRead {
                version: crate::federation::sha256_hex(&bytes)[..16].to_owned(),
                output: serde_json::from_slice(&bytes)?,
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        let current = read.as_ref().map_or("none", |read| read.version.as_str());
        if seen != Some(current) || Instant::now() >= deadline {
            return Ok(read);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_output_keeps_both_ends_and_no_secrets() {
        let home = tempfile::tempdir().unwrap();
        let events = home.path().join("s1.events.jsonl");
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        let text = format!("first\n{}{secret}\nlast\n", "filler line\n".repeat(100_000));
        write(&events, "call", &text, true).unwrap();
        let read = read(&events, "call", None, Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(read.output.running);
        assert!(read.output.text.starts_with("first\n"));
        assert!(read.output.text.ends_with("\nlast"));
        assert!(!read.output.text.contains(&secret));
        assert!(read.output.text.len() < HEAD_BYTES + TAIL_BYTES + 64);
        assert!(read.output.omitted_bytes > 1_000_000);
    }
}
