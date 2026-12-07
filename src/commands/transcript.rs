use std::io::{self, Write};

use anyhow::{Context, Result};

use crate::ansi;
use crate::cli::TranscriptRequest;
use crate::session;

pub fn run(request: TranscriptRequest) -> Result<i32> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    let record = match session::load_record(&id) {
        Ok(record) => record,
        Err(local_err) => {
            let client = crate::commands::federated::DaemonClient::load_for_session(&id)?;
            crate::commands::federated::session_lookup_context(
                crate::commands::federated::get_session_view_with_client(
                    &client,
                    &id,
                    request.machine.as_deref(),
                ),
                &id,
                Some(&local_err),
            )?;
            let path = crate::commands::federated::session_path(&id, "transcript?since=0");
            let response: serde_json::Value = client.get_json(&path)?;
            if response
                .get("history_truncated")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                let retained = response
                    .get("retained_start_offset")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                crate::tm_eprintln!(
                    "WARNING: PTY history before logical offset {retained} was rotated; transcript is partial"
                );
            }
            let lines = response
                .get("lines")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut stdout = io::stdout().lock();
            crate::commands::tail::write_transcript_lines(&mut stdout, &lines, request.strip_ansi)?;
            stdout.flush()?;
            return Ok(0);
        }
    };
    if request.machine.is_some() {
        let local_view = serde_json::to_value(&record)?;
        crate::commands::federated::ensure_machine(&local_view, request.machine.as_deref())?;
    }
    let range = crate::transcript::read_retained(&record.pty_log_path)
        .with_context(|| format!("read {}", record.pty_log_path.display()))?;
    if range.retained_start > 0 {
        crate::tm_eprintln!(
            "WARNING: PTY history before logical offset {} was rotated; transcript is partial",
            range.retained_start
        );
    }
    let bytes = range.bytes;
    let text = String::from_utf8_lossy(&bytes);
    let rendered = if request.strip_ansi {
        ansi::strip(&text)
    } else {
        text.into_owned()
    };
    let mut stdout = io::stdout().lock();
    stdout.write_all(rendered.as_bytes())?;
    if !rendered.ends_with('\n') {
        stdout.write_all(b"\n")?;
    }
    stdout.flush()?;
    Ok(0)
}
