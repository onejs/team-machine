use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value as Json;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::ansi;
use crate::cli::TailRequest;
use crate::session;

#[derive(Deserialize)]
pub(crate) struct TranscriptResponse {
    #[serde(default)]
    pub(crate) retained_start_offset: u64,
    #[serde(default)]
    pub(crate) history_truncated: bool,
    pub(crate) lines: Vec<String>,
    #[serde(default)]
    pub(crate) raw: Option<crate::transcript::CommandOutput>,
    #[serde(default)]
    pub(crate) tail: Option<crate::transcript::TailProvenance>,
}

/// Raw PTY lines can be kilobytes of redraw, so the initial tail is bounded by
/// bytes as well as lines. `--bytes 0` and `--full` lift the bound.
pub const DEFAULT_TAIL_BYTES: usize = 16 * 1024;

/// Keep the newest `max_bytes` of `text` (0 keeps all), cutting on a char
/// boundary, and say on stderr how to see the rest.
fn bound_tail(text: String, max_bytes: usize, lines: usize) -> String {
    if max_bytes == 0 || text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    crate::tm_eprintln!(
        "tail: showing the newest {} of {} bytes from the last {lines} lines; --bytes N for more (0 for all), -n for fewer lines, --no-ansi to shrink, --full for everything",
        text.len() - start,
        text.len()
    );
    text[start..].to_string()
}

pub fn run(request: TailRequest) -> Result<i32> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    let record = match session::load_record(&id) {
        Ok(record) => record,
        Err(local_err) => {
            return crate::commands::federated::session_lookup_context(
                run_remote(&request, &id),
                &id,
                Some(&local_err),
            );
        }
    };
    if request.machine.is_some() {
        let local_view = serde_json::to_value(&record)?;
        crate::commands::federated::ensure_machine(&local_view, request.machine.as_deref())?;
    }
    let log_path = &record.pty_log_path;

    if !log_path.exists() {
        wait_for_file(log_path)?;
    }
    let initial_range = crate::transcript::read_suffix(
        log_path,
        if request.lines == 0 {
            0
        } else {
            crate::transcript::COMMAND_OUTPUT_MAX_BYTES
        },
    )?;
    warn_truncated_history(initial_range.retained_start);
    if request.lines > 0 && initial_range.start > initial_range.retained_start {
        warn_byte_limit(initial_range.start, initial_range.end);
    }
    let length = if request.follow && session::is_record_live(&record) {
        crate::transcript::complete_utf8_prefix(&initial_range.bytes)
    } else {
        initial_range.bytes.len()
    };
    let initial_text = last_lines(&initial_range.bytes[..length], request.lines);

    let display = if request.strip_ansi {
        ansi::strip(&initial_text)
    } else {
        initial_text
    };
    let display = bound_tail(display, request.max_bytes, request.lines);
    let mut stdout = io::stdout().lock();
    stdout.write_all(display.as_bytes())?;
    stdout.flush()?;

    if !request.follow {
        return Ok(0);
    }

    let mut offset = initial_range.start + length as u64;
    loop {
        let layout = crate::transcript::layout(log_path)?;
        let (retained_start, head) = layout.bounds();
        if offset < retained_start || head < offset {
            warn_truncated_history(retained_start);
            offset = retained_start;
        }
        let live = session::is_record_live(&record);
        if head > offset {
            let range = layout.read_range(
                log_path,
                offset,
                offset.saturating_add(crate::transcript::COMMAND_OUTPUT_MAX_BYTES),
            )?;
            if range.truncated {
                warn_truncated_history(retained_start);
            }
            let length = if range.end < head || live {
                crate::transcript::complete_utf8_prefix(&range.bytes)
            } else {
                range.bytes.len()
            };
            let chunk = String::from_utf8_lossy(&range.bytes[..length]);
            let rendered = if request.strip_ansi {
                ansi::strip(&chunk)
            } else {
                chunk.into_owned()
            };
            stdout.write_all(rendered.as_bytes())?;
            stdout.flush()?;
            offset = range.start + length as u64;
            if length > 0 && offset < head {
                continue;
            }
        }
        if !live && head == offset {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Ok(0)
}

pub(crate) fn last_lines(bytes: &[u8], n: usize) -> String {
    if n == 0 {
        return String::new();
    }
    let end = bytes
        .len()
        .saturating_sub(usize::from(bytes.last() == Some(&b'\n')));
    let mut remaining = n;
    for index in (0..end).rev() {
        if bytes[index] == b'\n' {
            remaining -= 1;
            if remaining == 0 {
                return String::from_utf8_lossy(&bytes[index + 1..]).into_owned();
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn warn_byte_limit(start: u64, end: u64) {
    crate::tm_eprintln!(
        "WARNING: tail byte limit omitted retained PTY history before logical offset {start}; read {start}..{end}"
    );
}

fn warn_truncated_history(retained_start: u64) {
    if retained_start > 0 {
        crate::tm_eprintln!(
            "WARNING: PTY history before logical offset {retained_start} was rotated; tail reset to the retained boundary"
        );
    }
}

fn wait_for_file(path: &Path) -> Result<()> {
    let started = Instant::now();
    while !path.exists() {
        if started.elapsed() > Duration::from_secs(5) {
            anyhow::bail!("transcript {} did not appear", path.display());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn run_remote(request: &TailRequest, id: &str) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load_for_session(id)?;
    let view = crate::commands::federated::get_session_view_with_client(
        &client,
        id,
        request.machine.as_deref(),
    )?;
    let id = view
        .get("id")
        .and_then(Json::as_str)
        .context("remote session view is missing its canonical id")?;
    if request.follow {
        let path = crate::commands::federated::session_path(id, "capability/terminal");
        let capability: crate::fleet::CapabilityOpenResponse = client.get_json(&path)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return runtime.block_on(follow_remote_bridge(
            capability.terminal_session_id()?,
            &capability.bridge.url,
            request.lines,
            request.max_bytes,
            request.strip_ansi,
        ));
    }
    let path =
        crate::commands::federated::session_path(id, &format!("transcript?tail={}", request.lines));
    let transcript: TranscriptResponse = client.get_json(&path)?;
    if transcript.history_truncated {
        warn_truncated_history(transcript.retained_start_offset);
    }
    let provenance = transcript
        .tail
        .context("owner did not return bounded tail provenance")?;
    if provenance.byte_limited {
        warn_byte_limit(provenance.start, provenance.end);
    }
    let mut text = transcript.lines.join("\n");
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let text = if request.strip_ansi {
        ansi::strip(&text)
    } else {
        text
    };
    let text = bound_tail(text, request.max_bytes, request.lines);
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()?;

    Ok(0)
}

async fn follow_remote_bridge(
    session_id: &str,
    bridge_url: &str,
    lines: usize,
    max_bytes: usize,
    strip_ansi: bool,
) -> Result<i32> {
    let (mut socket, _) = connect_async(bridge_url).await?;
    socket
        .send(Message::Text(
            serde_json::json!({
                "op": "term.attach",
                "session": session_id,
                "viewport": { "cols": 132, "rows": 40 },
                "authoritative": true,
            })
            .to_string()
            .into(),
        ))
        .await?;
    let mut ready = false;
    let mut stdout = io::stdout().lock();
    while let Some(message) = socket.next().await {
        let message = message?;
        let Message::Text(text) = message else {
            if let Message::Ping(bytes) = message {
                socket.send(Message::Pong(bytes)).await?;
            }
            continue;
        };
        let frame: Json = serde_json::from_str(&text)?;
        match frame.get("type").and_then(Json::as_str) {
            Some("term.state" | "term.snapshot") => {
                let Some(screen_b64) = frame.get("screen_b64").and_then(Json::as_str) else {
                    continue;
                };
                let screen = base64::engine::general_purpose::STANDARD.decode(screen_b64)?;
                let start = screen
                    .len()
                    .saturating_sub(crate::transcript::COMMAND_OUTPUT_MAX_BYTES as usize);
                let trim = if start > 0 {
                    screen[start..]
                        .iter()
                        .take_while(|&&byte| byte & 0xc0 == 0x80)
                        .count()
                } else {
                    0
                };
                let text = last_lines(&screen[start + trim..], lines);
                let text = if strip_ansi { ansi::strip(&text) } else { text };
                let text = bound_tail(text, max_bytes, lines);
                stdout.write_all(text.as_bytes())?;
                stdout.flush()?;
            }
            Some("term.ready") => ready = true,
            Some("term.output") if ready => {
                let Some(bytes_b64) = frame.get("bytes_b64").and_then(Json::as_str) else {
                    continue;
                };
                let bytes = base64::engine::general_purpose::STANDARD.decode(bytes_b64)?;
                let text = if strip_ansi {
                    ansi::strip(&String::from_utf8_lossy(&bytes))
                } else {
                    String::from_utf8_lossy(&bytes).into_owned()
                };
                stdout.write_all(text.as_bytes())?;
                stdout.flush()?;
            }
            Some("term.stream.end") => anyhow::bail!(
                "{}",
                frame
                    .get("message")
                    .and_then(Json::as_str)
                    .unwrap_or("remote terminal stream ended")
            ),
            Some("notice") if frame.get("level").and_then(Json::as_str) == Some("error") => {
                anyhow::bail!(
                    "{}",
                    frame
                        .get("message")
                        .and_then(Json::as_str)
                        .unwrap_or("remote terminal follow failed")
                );
            }
            _ => {}
        }
    }
    Ok(0)
}

pub(crate) fn write_transcript_lines(
    stdout: &mut impl Write,
    lines: &[String],
    strip_ansi: bool,
) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let mut text = lines.join("\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let rendered = if strip_ansi { ansi::strip(&text) } else { text };
    stdout.write_all(rendered.as_bytes())?;
    Ok(())
}
