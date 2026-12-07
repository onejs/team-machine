use std::io::{self, Write};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chunks::{self, ChunkLog, SummaryChunk, SummaryPreview};
use crate::cli::SummaryRequest;
use crate::external_codex::{self, ExternalCodexSession};
use crate::session;
use crate::timeutil;

#[derive(Serialize)]
struct SummaryResponse {
    session: session::SessionRecord,
    since_seq: u64,
    next_seq: u64,
    chunks: Vec<SummaryChunk>,
    live: bool,
    consumer: Option<String>,
    advanced: bool,
}

#[derive(Deserialize)]
struct RemoteSummaryResponse {
    session: Value,
    since_seq: u64,
    next_seq: u64,
    chunks: Vec<SummaryChunk>,
    live: bool,
    #[serde(default)]
    summary_disabled_reason: Option<String>,
}

#[derive(Serialize)]
struct ExternalSummaryResponse {
    session: ExternalCodexSession,
    since_seq: u64,
    next_seq: u64,
    chunks: Vec<SummaryChunk>,
    live: bool,
    consumer: Option<String>,
    advanced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct FleetSummaryItem {
    pub machine_id: String,
    pub machine_label: String,
    pub session_id: String,
    pub scope: String,
    pub harness: String,
    pub model: String,
    pub state: String,
    pub live: bool,
    pub summary: SummaryPreview,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct FleetSummaryError {
    pub machine_id: String,
    pub label: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct FleetSummaryResponse {
    pub complete: bool,
    pub queried_machines: Vec<String>,
    pub errors: Vec<FleetSummaryError>,
    pub summaries: Vec<FleetSummaryItem>,
}

pub(crate) fn finalize_fleet_items(items: &mut Vec<FleetSummaryItem>, limit: usize) {
    items.sort_by(|a, b| {
        b.summary
            .ts_ms
            .cmp(&a.summary.ts_ms)
            .then(a.machine_id.cmp(&b.machine_id))
            .then(a.session_id.cmp(&b.session_id))
    });
    items.truncate(limit);
}

#[derive(Debug, Clone, Serialize)]
struct FleetSummaryRequest {
    since_ms: Option<u64>,
    limit: usize,
}

pub fn run(request: SummaryRequest) -> Result<i32> {
    if request.all_machines {
        return run_fleet(request);
    }
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());

    // An explicit machine target is authoritative. Never inspect the
    // requester's local records or native Codex store for a session owned by a
    // peer: external_codex::find lists and JSON-parses every local Codex
    // transcript, which turned a sub-second federated summary into 10s+ of
    // requester CPU and I/O on coordinators with large histories.
    if request.machine.is_some() {
        return run_remote(request, &id);
    }

    let mut record = match session::load_record(&id) {
        Ok(record) => record,
        Err(err) => {
            // an explicit native Codex id has a direct filename lookup. use it
            // before the daemon: the old order spent tens of seconds asking a
            // peer authority for a local archive id, then scanned the archive.
            if id.starts_with("cx-")
                && let Some(external) = external_codex::find(&id)?
            {
                return run_external(request, external);
            }
            // The daemon is also the authority for peer-owned ids when no
            // machine was specified. Ask it before falling back to the local
            // native Codex archive, so a successful peer lookup performs zero
            // local transcript discovery.
            return crate::commands::federated::remote_or_local_archive(
                run_remote(request.clone(), &id),
                |remote_err| {
                    if let Some(external) = external_codex::find(&id)? {
                        return run_external(request, external);
                    }
                    Err(crate::commands::federated::session_lookup_error(
                        remote_err,
                        &id,
                        Some(&err),
                    )
                    .context(format!("session `{id}` is not in the native Codex archive")))
                },
            );
        }
    };
    session::enrich_pending_question_from_events(&mut record);
    session::enrich_latest_summary(&mut record);
    session::enrich_pty_retention(&mut record);
    let since_ms = since_cutoff_ms(&request)?;
    let since_seq = match request.consumer.as_deref() {
        Some(consumer) => crate::cursors::get(&record.scope, consumer, &record.id)?,
        None => request.since_seq.unwrap_or(0),
    };
    let chunks_path = chunks::chunks_path(&record.scope, &record.id)?;
    let log = ChunkLog::open(chunks_path)?;
    let raw_chunks = if since_ms.is_some() || since_seq == 0 {
        log.read_all()?
    } else {
        log.read_since_event_seq(since_seq)?
    };
    let next_seq = next_cursor(&record, &raw_chunks, since_seq)?;
    let chunks = raw_chunks
        .into_iter()
        .filter(|chunk| !is_noop(chunk))
        .filter(|chunk| in_since_window(chunk.ts_ms, since_ms))
        .collect::<Vec<_>>();
    let advanced = request.advance && request.consumer.is_some();

    if request.json {
        let response = SummaryResponse {
            live: session::is_record_live(&record),
            session: record.clone(),
            since_seq,
            next_seq,
            chunks,
            consumer: request.consumer.clone(),
            advanced,
        };
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &response)?;
        writeln!(stdout)?;
        stdout.flush()?;
        advance_cursor_if_requested(&request, &record, next_seq)?;
        return Ok(0);
    }

    let mut stdout = io::stdout().lock();
    if let Some(marker) = record.pty_history_reaped.as_ref() {
        writeln!(stdout, "{}\n", crate::retention::marker_notice(marker))?;
    }
    if chunks.is_empty() {
        if let Some(since) = request.since.as_deref() {
            writeln!(
                stdout,
                "(no summary chunks in the last {since} for {})",
                record.id
            )?;
        } else if since_seq > 0 {
            writeln!(
                stdout,
                "(no new summary chunks after cursor {since_seq} — caller is caught up)"
            )?;
        } else {
            writeln!(stdout, "{}", diagnose_empty_summary(&record))?;
        }
        stdout.flush()?;
        advance_cursor_if_requested(&request, &record, next_seq)?;
        return Ok(0);
    }

    write!(stdout, "{}", render_summary_markdown(&record.id, &chunks))?;
    stdout.flush()?;
    advance_cursor_if_requested(&request, &record, next_seq)?;
    Ok(0)
}

fn run_fleet(request: SummaryRequest) -> Result<i32> {
    let since_ms = since_cutoff_ms(&request)?;
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let response: FleetSummaryResponse = client.post_json(
        "/api/summaries",
        &FleetSummaryRequest {
            since_ms,
            limit: request.limit,
        },
    )?;

    if request.json {
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Ok(0);
    }
    for error in &response.errors {
        eprintln!(
            "[SUMMARIES:INCOMPLETE] {} ({}) — {}",
            error.label, error.machine_id, error.error
        );
    }
    if response.summaries.is_empty() {
        println!("no fleet summaries");
        return Ok(0);
    }
    let mut stdout = io::stdout().lock();
    for item in response.summaries {
        let delta = item.summary.delta_title.trim();
        let heading = if delta.is_empty() {
            item.summary.headline.trim()
        } else {
            delta
        };
        writeln!(
            stdout,
            "# {} · {} · {} · {} · {}",
            item.machine_label, item.session_id, item.harness, item.model, item.state
        )?;
        if !heading.is_empty() {
            writeln!(stdout, "{}", heading)?;
        }
        let body = item.summary.body.trim();
        if !body.is_empty() {
            writeln!(stdout, "{}", body)?;
        }
        writeln!(stdout)?;
    }
    stdout.flush()?;
    Ok(0)
}

fn run_remote(request: SummaryRequest, id: &str) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load_for_session(id)?;
    // only consumer cursors need the owner scope before reading chunks. plain
    // and explicit-sequence summaries already receive the owner record in
    // context, so they must not depend on a separate SessionView admission.
    let session_view = request
        .consumer
        .as_ref()
        .map(|_| {
            crate::commands::federated::get_session_view_with_client(
                &client,
                id,
                request.machine.as_deref(),
            )
        })
        .transpose()?;
    let scope = session_view
        .as_ref()
        .and_then(|view| view.get("scope"))
        .and_then(Value::as_str)
        .unwrap_or("remote");
    let since_ms = since_cutoff_ms(&request)?;
    let since_seq = match request.consumer.as_deref() {
        Some(consumer) => crate::cursors::get(scope, consumer, id)?,
        None => request.since_seq.unwrap_or(0),
    };
    let path = crate::commands::federated::session_path(
        id,
        &format!("context?tail_lines=0&since_seq={since_seq}"),
    );
    let mut remote: RemoteSummaryResponse = client
        .get_json(&path)
        .context("fetch remote summary chunks")?;
    crate::commands::federated::ensure_machine(&remote.session, request.machine.as_deref())?;
    let returned_id = remote
        .session
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .context("remote summary returned no session id")?;
    // the coordinator role resolves to its concrete owner in the context response.
    if crate::session_id::is_canonical(id) {
        anyhow::ensure!(
            returned_id == id,
            "remote summary belongs to session {returned_id}, not {id}"
        );
    }

    remote
        .chunks
        .retain(|chunk| !is_noop(chunk) && in_since_window(chunk.ts_ms, since_ms));
    let advanced = request.advance && request.consumer.is_some();

    if request.json {
        let response = serde_json::json!({
            "session": remote.session,
            "since_seq": remote.since_seq,
            "next_seq": remote.next_seq,
            "chunks": remote.chunks,
            "live": remote.live,
            "consumer": request.consumer,
            "advanced": advanced,
        });
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &response)?;
        writeln!(stdout)?;
        stdout.flush()?;
        if advanced && let Some(consumer) = request.consumer.as_deref() {
            crate::cursors::set(scope, consumer, id, remote.next_seq)?;
        }
        return Ok(0);
    }

    let mut stdout = io::stdout().lock();
    if let Some(marker) = remote
        .session
        .get("pty_history_reaped")
        .cloned()
        .map(serde_json::from_value::<crate::retention::PtyReapedMarker>)
        .transpose()?
    {
        writeln!(stdout, "{}\n", crate::retention::marker_notice(&marker))?;
    }
    if remote.chunks.is_empty() {
        if let Some(since) = request.since.as_deref() {
            writeln!(stdout, "(no summary chunks in the last {since} for {id})")?;
        } else if since_seq > 0 {
            writeln!(
                stdout,
                "(no new summary chunks after cursor {since_seq} — caller is caught up)"
            )?;
        } else if let Some(reason) = &remote.summary_disabled_reason {
            writeln!(stdout, "{}", summaries_disabled(id, reason))?;
        } else {
            writeln!(stdout, "(no summary chunks yet for {id})")?;
        }
    } else {
        write!(stdout, "{}", render_summary_markdown(id, &remote.chunks))?;
    }
    stdout.flush()?;
    if advanced && let Some(consumer) = request.consumer.as_deref() {
        crate::cursors::set(scope, consumer, id, remote.next_seq)?;
    }
    Ok(0)
}

fn run_external(request: SummaryRequest, external: ExternalCodexSession) -> Result<i32> {
    let since_ms = since_cutoff_ms(&request)?;
    let since_seq = match request.consumer.as_deref() {
        Some(consumer) => crate::cursors::get(&external.scope, consumer, &external.id)?,
        None => request.since_seq.unwrap_or(0),
    };
    let mut entries: Vec<_> = external
        .entries
        .iter()
        .filter(|entry| entry.seq > since_seq)
        .filter(|entry| in_since_window(entry.ts_ms, since_ms))
        .cloned()
        .collect();
    if request.consumer.is_some() || request.since_seq.is_some() {
        entries.truncate(request.limit);
    } else {
        let remove = entries.len().saturating_sub(request.limit);
        entries.drain(..remove);
    }
    let chunks = entries.iter().map(external_entry_chunk).collect::<Vec<_>>();
    let next_seq = entries
        .iter()
        .map(|entry| entry.seq)
        .max()
        .unwrap_or(since_seq);
    let advanced = request.advance && request.consumer.is_some();

    if request.json {
        let mut session = external.clone();
        session.entries.clear();
        let response = ExternalSummaryResponse {
            session,
            since_seq,
            next_seq,
            chunks,
            live: false,
            consumer: request.consumer.clone(),
            advanced,
        };
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &response)?;
        writeln!(stdout)?;
        stdout.flush()?;
        advance_external_cursor_if_requested(&request, &external, next_seq)?;
        return Ok(0);
    }

    let empty = if let Some(since) = request.since.as_deref() {
        let empty = format!("(no native Codex activity in the last {since})");
        empty
    } else {
        "(no activity after that cursor)".to_string()
    };
    let mut stdout = io::stdout().lock();
    external_codex::write_entries(&mut stdout, &external, &entries, &empty)?;
    stdout.flush()?;
    advance_external_cursor_if_requested(&request, &external, next_seq)?;
    Ok(0)
}

fn since_cutoff_ms(request: &SummaryRequest) -> Result<Option<u64>> {
    request
        .since
        .as_deref()
        .map(|since| timeutil::parse_since_cutoff_ms(since, session::now_ms()))
        .transpose()
}

fn in_since_window(ts_ms: u64, since_ms: Option<u64>) -> bool {
    since_ms.is_none_or(|cutoff| ts_ms >= cutoff)
}

fn external_entry_chunk(entry: &external_codex::ExternalCodexEntry) -> SummaryChunk {
    SummaryChunk {
        seq: entry.seq,
        ts_ms: entry.ts_ms,
        since_pty_offset: 0,
        until_pty_offset: 0,
        since_event_seq: entry.seq,
        until_event_seq: entry.seq,
        body: entry.text.clone(),
        segments: Vec::new(),
        source: "codex_native".to_string(),
        current_state: Vec::new(),
        new_activity: Vec::new(),
        slug: crate::title::session_slug_from_title(&entry.text).unwrap_or_default(),
        delta_title: entry.text.clone(),
        repeat_count: 0,
        headline: entry.kind.clone(),
        notes: None,
        suggested_replies: Vec::new(),
        status: String::new(),
        status_confidence: 0.0,
        tags: Vec::new(),
        waiting_on: String::new(),
    }
}

fn advance_external_cursor_if_requested(
    request: &SummaryRequest,
    external: &ExternalCodexSession,
    next_seq: u64,
) -> Result<()> {
    if request.advance
        && let Some(consumer) = request.consumer.as_deref()
    {
        crate::cursors::set(&external.scope, consumer, &external.id, next_seq)?;
    }
    Ok(())
}

fn advance_cursor_if_requested(
    request: &SummaryRequest,
    record: &session::SessionRecord,
    next_seq: u64,
) -> Result<()> {
    if request.advance
        && let Some(consumer) = request.consumer.as_deref()
    {
        crate::cursors::set(&record.scope, consumer, &record.id, next_seq)?;
    }
    Ok(())
}

fn next_cursor(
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
        return Ok(crate::events::last_seq(&record.events_path)?.max(covered));
    }
    Ok(covered)
}

fn render_summary_markdown(session_id: &str, chunks: &[SummaryChunk]) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n", summary_title(session_id, chunks)));

    for chunk in chunks {
        let body = chunk.render_markdown();
        let body = body.trim();
        let delta = normalize_summary_line(chunk.delta_title.trim());
        let headline = chunk.headline.trim();
        if body.is_empty() {
            if !delta.is_empty() && !delta.eq_ignore_ascii_case(headline) {
                out.push('\n');
                out.push_str(&delta);
                out.push('\n');
            }
            continue;
        }
        out.push('\n');
        if !delta.is_empty() && !delta.eq_ignore_ascii_case(headline) {
            out.push_str(&delta);
            if let Some((continuation, rest)) = split_leading_prose_line(body) {
                out.push(' ');
                out.push_str(&continuation);
                if !rest.is_empty() {
                    out.push_str("\n\n");
                    out.push_str(&rest);
                }
                out.push('\n');
                continue;
            } else {
                out.push_str("\n\n");
            }
        }
        out.push_str(body);
        out.push('\n');
    }
    out
}

fn normalize_summary_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_leading_prose_line(body: &str) -> Option<(String, String)> {
    let mut lines = body.lines();
    let first = normalize_summary_line(lines.next()?.trim());
    if first.is_empty() || !is_plain_prose_line(&first) {
        return None;
    }
    let rest = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    Some((first, rest))
}

fn is_plain_prose_line(line: &str) -> bool {
    !line.starts_with("- ")
        && !line.starts_with("* ")
        && !line.starts_with("#")
        && !line.chars().next().is_some_and(|ch| ch.is_ascii_digit())
}

fn summary_title(session_id: &str, chunks: &[SummaryChunk]) -> String {
    chunks
        .iter()
        .rev()
        .map(|chunk| chunk.headline.trim())
        .find(|headline| !headline.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Team Machine summary - {session_id}"))
}

/// When there are no summary chunks, say why instead of a bare "(no summary
/// chunks)", and point at the turns that are always readable.
fn diagnose_empty_summary(record: &session::SessionRecord) -> String {
    let id = &record.id;
    if record.sidecars_off {
        return summaries_disabled(id, "sidecars are off for this agent");
    }
    format!(
        "(no summary for {id} — summaries come from a sidecar script; read what it did with tm show turns {id} --last 3)"
    )
}

fn summaries_disabled(id: &str, reason: &str) -> String {
    format!(
        "(summaries are disabled for {id} — {reason}; read what it did with tm show turns {id} --last 3)"
    )
}

fn is_noop(chunk: &SummaryChunk) -> bool {
    let headline = chunk.headline.trim();
    if headline.is_empty() || headline.eq_ignore_ascii_case("(no notable activity)") {
        return chunk
            .current_state
            .iter()
            .all(|line| line.trim().is_empty())
            && chunk.new_activity.iter().all(|line| line.trim().is_empty())
            && chunk
                .notes
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && chunk.body.trim().is_empty();
    }
    false
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    fn fleet_error(code: crate::fleet::FleetErrorCode, message: &str) -> anyhow::Error {
        anyhow::Error::new(crate::fleet::FleetError::new(code, message))
    }

    #[test]
    fn archive_summary_fallback_requires_a_confirmed_miss() {
        {
            let local_archive_touched = Cell::new(false);
            let error = crate::commands::federated::remote_or_local_archive(
                Err::<i32, _>(fleet_error(
                    crate::fleet::FleetErrorCode::EnqueuedUnacknowledged,
                    "enqueued-unacknowledged cloud command 01M49J47CYFHP3SJWB877ZW4AJ",
                )),
                |_| {
                    local_archive_touched.set(true);
                    Ok(9)
                },
            )
            .expect_err("a queued peer command must surface, not fall back");

            assert!(!local_archive_touched.get());
            assert!(
                format!("{error:#}").contains("01M49J47CYFHP3SJWB877ZW4AJ"),
                "command id was buried: {error:#}"
            );
            assert!(
                !format!("{error:#}").contains("was not found"),
                "queued command was relabeled missing-session: {error:#}"
            );
        }

        {
            let local_archive_touched = Cell::new(false);
            let result = crate::commands::federated::remote_or_local_archive(
                Err::<i32, _>(fleet_error(
                    crate::fleet::FleetErrorCode::UnknownTarget,
                    "session not found: r62735",
                )),
                |_| {
                    local_archive_touched.set(true);
                    Ok(9)
                },
            )
            .expect("a confirmed miss must still reach the local archive");

            assert_eq!(result, 9);
            assert!(local_archive_touched.get());
        }
    }
}
