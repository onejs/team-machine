//! `tm show output <session>`: structured retrieval of the literal final agent output.
//!
//! Provides an exact, read-only extraction of the last assistant message or question
//! without PTY scraping, ANSI escape sequence contamination, or 120-character truncation.

use std::io::{self, Write};

use anyhow::Result;

use crate::cli::OutputRequest;
use crate::events::read_all;
use crate::session;
use crate::turns::{build_turns, extract_final_output};

pub fn run(request: OutputRequest) -> Result<i32> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    let (record_id, turns) = match session::load_record(&id) {
        Ok(record) => {
            if request.machine.is_some() {
                let local_view = serde_json::to_value(&record)?;
                crate::commands::federated::ensure_machine(
                    &local_view,
                    request.machine.as_deref(),
                )?;
            }
            let events = read_all(&record.events_path)?;
            (record.id, build_turns(&events))
        }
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
            let path = crate::commands::federated::session_path(&id, "output");
            let final_output: Option<crate::turns::FinalOutput> = client.get_json(&path)?;
            return finish_output(final_output, request.json);
        }
    };

    finish_output(extract_final_output(&record_id, &turns), request.json)
}

fn finish_output(final_output: Option<crate::turns::FinalOutput>, json: bool) -> Result<i32> {
    if json {
        let rendered = serde_json::to_string_pretty(&final_output)?;
        println!("{rendered}");
        return Ok(0);
    }

    if let Some(output) = final_output {
        let mut out = io::stdout().lock();
        write!(out, "{}", output.text)?;
        if !output.text.ends_with('\n') {
            writeln!(out)?;
        }
        out.flush()?;
    }
    Ok(0)
}
