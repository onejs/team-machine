use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chunks::{self, ChunkLog, SummaryChunk};
use crate::cli::ContextRequest;
use crate::events;
use crate::session;

#[derive(Serialize, Deserialize)]
struct ContextResponse {
    session: Value,
    since_seq: u64,
    chunks: Vec<SummaryChunk>,
    next_seq: u64,
    tail_text: String,
    live: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    consumer: Option<String>,
    advanced: bool,
}

pub fn run(request: ContextRequest) -> Result<i32> {
    if request.advance && request.consumer.is_none() {
        bail!("`--advance` requires `--consumer`");
    }
    if request.consumer.is_some() && request.since_seq.is_some() {
        bail!("`--consumer` and `--since-seq` are mutually exclusive");
    }

    let response = build_response(&request)?;
    if request.json {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        print_text(&response);
    }
    Ok(0)
}

fn build_response(request: &ContextRequest) -> Result<ContextResponse> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    let mut record = match session::load_record(&id) {
        Ok(record) => record,
        Err(local_err) => {
            return crate::commands::federated::session_lookup_context(
                build_remote_response(request, &id),
                &id,
                Some(&local_err),
            );
        }
    };
    if request.machine.is_some() {
        let local_view = serde_json::to_value(&record)?;
        crate::commands::federated::ensure_machine(&local_view, request.machine.as_deref())?;
    }
    let live = session::is_record_live(&record);
    session::enrich_pending_question_from_events(&mut record);
    session::enrich_latest_summary(&mut record);
    session::enrich_derived_from_events(&mut record);
    session::enrich_pty_retention(&mut record);

    let since_seq = match request.consumer.as_deref() {
        Some(consumer) => crate::cursors::get(&record.scope, consumer, &record.id)?,
        None => request.since_seq.unwrap_or(0),
    };
    let chunks_path = chunks::chunks_path(&record.scope, &record.id)?;
    let log = ChunkLog::open(chunks_path)?;
    let chunks = log.read_since_event_seq(since_seq)?;
    let next_seq = condensed_next_seq(&record, &chunks, since_seq)?;
    let advanced = request.advance && request.consumer.is_some();
    if advanced && let Some(consumer) = request.consumer.as_deref() {
        crate::cursors::set(&record.scope, consumer, &record.id, next_seq)?;
    }

    let tail_text = match crate::transcript::read_retained(&record.pty_log_path) {
        Ok(range) => {
            let bytes = range.bytes;
            let denoised = chunks::clean_transcript(&bytes, record.harness);
            let start = denoised.len().saturating_sub(request.tail_lines);
            denoised[start..].join("\n")
        }
        Err(_) => String::new(),
    };

    let mut session_json = serde_json::to_value(&record)?;
    if let Value::Object(ref mut map) = session_json {
        map.insert("live".to_string(), Value::Bool(live));
        map.insert("local".to_string(), Value::Bool(true));
    }

    Ok(ContextResponse {
        session: session_json,
        since_seq,
        chunks,
        next_seq,
        tail_text,
        live,
        consumer: request.consumer.clone(),
        advanced,
    })
}

fn build_remote_response(request: &ContextRequest, id: &str) -> Result<ContextResponse> {
    if request.consumer.is_some() {
        anyhow::bail!(
            "remote context does not support consumer cursors; read with --since-seq instead"
        );
    }
    let mut query = format!("tail_lines={}", request.tail_lines);
    if let Some(seq) = request.since_seq {
        query.push_str(&format!("&since_seq={seq}"));
    }
    let path = crate::commands::federated::session_path(id, &format!("context?{query}"));
    let response: ContextResponse = crate::commands::federated::DaemonClient::load_for_session(id)?
        .get_json(&path)
        .context("fetch remote context")?;
    crate::commands::federated::ensure_machine(&response.session, request.machine.as_deref())?;
    Ok(response)
}

fn condensed_next_seq(
    record: &session::SessionRecord,
    chunks: &[SummaryChunk],
    since_seq: u64,
) -> Result<u64> {
    let covered = chunks
        .iter()
        .map(|chunk| chunk.until_event_seq)
        .max()
        .unwrap_or(since_seq)
        .max(since_seq);
    if covered == 0
        && chunks
            .iter()
            .any(|chunk| chunk.since_event_seq == 0 && chunk.until_event_seq == 0)
    {
        return Ok(events::last_seq(&record.events_path)?.max(covered));
    }
    Ok(covered)
}

fn print_text(response: &ContextResponse) {
    let id = response
        .session
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    println!("# Team Machine context: {id}");
    if let Some(marker) = response
        .session
        .get("pty_history_reaped")
        .cloned()
        .and_then(|value| serde_json::from_value::<crate::retention::PtyReapedMarker>(value).ok())
    {
        println!("\n{}", crate::retention::marker_notice(&marker));
    }
    if response.chunks.is_empty() {
        println!("\n(no summary chunks)");
    } else {
        for chunk in &response.chunks {
            let headline = chunk.headline.trim();
            if headline.is_empty() {
                println!("\n## chunk #{:04}", chunk.seq);
            } else {
                println!("\n## chunk #{:04}: {headline}", chunk.seq);
            }
            let rendered = chunk.render_markdown();
            if !rendered.trim().is_empty() {
                println!("\n{}", rendered.trim_end());
            }
        }
    }
    if !response.tail_text.trim().is_empty() {
        println!("\n## recent transcript\n{}", response.tail_text.trim_end());
    }
}
