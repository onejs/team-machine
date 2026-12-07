//! Owner-local rich transcript reads and deterministic conversation export.
//!
//! Zero carries only compact [`crate::projection::TranscriptPartInsertRow`]
//! references. This module resolves those references against the durable event
//! log on demand, redacts the result, and keeps every response bounded.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::fmt;
use std::io::{BufRead, Read};

use crate::events::Event;
use crate::session::SessionRecord;

pub const DETAIL_MAX_EVENTS: u64 = 512;
pub const DETAIL_DEFAULT_MAX_BYTES: usize = 512 * 1024;
pub const DETAIL_MIN_BYTES: usize = 1024;
pub const DETAIL_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const EXPORT_MAX_BYTES: usize = crate::fleet::MAX_FETCH_BODY_BYTES;

#[derive(Debug)]
pub struct ExportTooLarge {
    actual_bytes: usize,
}

impl fmt::Display for ExportTooLarge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "conversation export is {} bytes, over the {} byte limit",
            self.actual_bytes, EXPORT_MAX_BYTES
        )
    }
}

impl std::error::Error for ExportTooLarge {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
pub struct TranscriptDetailResponse {
    pub schema: u16,
    pub session_id: String,
    pub source_first_seq: u64,
    pub source_last_seq: u64,
    /// the last event this read covered: resume a forward read at
    /// `through_seq + 1`. it stops short of `source_last_seq` when the log ends
    /// sooner or items were dropped to fit `max_bytes`.
    #[serde(default)]
    pub through_seq: u64,
    pub availability: DetailAvailability,
    pub truncated: bool,
    pub dropped_items: usize,
    pub items: Vec<ConversationItem>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DetailAvailability {
    Available,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
pub struct ConversationItem {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
    pub detail_availability: ItemDetailAvailability,
    pub payload: Json,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ItemDetailAvailability {
    Available,
    Partial,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConversationExport {
    pub schema: u16,
    pub session: ExportSession,
    pub provenance: ExportProvenance,
    pub attachments: Vec<ExportAttachment>,
    pub items: Vec<ConversationItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportSession {
    pub id: String,
    pub machine_id: Option<String>,
    pub harness: String,
    pub title: Option<String>,
    pub started_at_ms: u64,
    pub exited_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportProvenance {
    pub authority: String,
    pub ordering: String,
    pub source_sha256: String,
    pub source_lines: u64,
    pub recognized_events: usize,
    pub redacted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportAttachment {
    pub share_id: String,
    pub title: String,
    pub mime_type: Option<String>,
    pub size: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Json,
}

impl ExportFormat {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "markdown" | "md" => Ok(Self::Markdown),
            "json" => Ok(Self::Json),
            _ => bail!("unknown export format `{value}`; expected `markdown` or `json`"),
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown; charset=utf-8",
            Self::Json => "application/json; charset=utf-8",
        }
    }
}

pub fn detail_for_range(
    record: &SessionRecord,
    source_first_seq: u64,
    source_last_seq: u64,
    max_bytes: usize,
) -> Result<TranscriptDetailResponse> {
    if source_first_seq == 0 || source_last_seq < source_first_seq {
        bail!("transcript detail range is invalid");
    }
    if source_last_seq - source_first_seq + 1 > DETAIL_MAX_EVENTS {
        bail!("transcript detail range exceeds {DETAIL_MAX_EVENTS} events");
    }
    let events_path = owner_event_path(record)?;
    let max_bytes = max_bytes.clamp(DETAIL_MIN_BYTES, DETAIL_MAX_BYTES);
    let (indexed, observed_last_seq, omitted_events) =
        read_event_range(events_path, source_first_seq, source_last_seq)?;
    let candidates = indexed.iter().filter_map(event_item).collect::<Vec<_>>();
    let expected = candidates.len();
    let mut items = Vec::new();
    let mut used_bytes = 512usize;
    let mut through_seq = observed_last_seq.max(source_first_seq - 1);
    for item in candidates {
        let item_bytes = serde_json::to_vec(&item)?.len().saturating_add(1);
        if used_bytes.saturating_add(item_bytes) > max_bytes {
            through_seq = item.seq.saturating_sub(1);
            break;
        }
        used_bytes = used_bytes.saturating_add(item_bytes);
        items.push(item);
    }
    let dropped_items = expected
        .saturating_sub(items.len())
        .saturating_add(omitted_events);
    let availability = if expected == 0 && omitted_events == 0 {
        DetailAvailability::Unavailable
    } else if dropped_items > 0
        || observed_last_seq < source_last_seq
        || items
            .iter()
            .any(|item| item.detail_availability == ItemDetailAvailability::Partial)
    {
        DetailAvailability::Partial
    } else {
        DetailAvailability::Available
    };
    let mut response = TranscriptDetailResponse {
        schema: 1,
        session_id: record.id.clone(),
        source_first_seq,
        source_last_seq,
        through_seq,
        availability,
        truncated: dropped_items > 0,
        dropped_items,
        items,
    };
    while serde_json::to_vec(&response)?.len() > max_bytes
        && let Some(item) = response.items.pop()
    {
        response.through_seq = item.seq.saturating_sub(1);
        response.dropped_items = response.dropped_items.saturating_add(1);
        response.truncated = true;
        response.availability = DetailAvailability::Partial;
    }
    Ok(response)
}

/// The events a detail range resolved to, the highest sequence actually seen in
/// the file, and how many events in the range were dropped for being unreadable
/// or oversized.
type EventRange = (Vec<(u64, Event)>, u64, usize);

fn read_event_range(path: &std::path::Path, first: u64, last: u64) -> Result<EventRange> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), 0, 0));
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let mut reader = std::io::BufReader::new(file);
    let mut events = Vec::new();
    let mut observed_last_seq = 0;
    let mut omitted_events = 0;
    let mut seq: u64 = 0;
    while let Some((line, oversized)) = read_bounded_line(&mut reader, DETAIL_MAX_BYTES)? {
        seq = seq.saturating_add(1);
        observed_last_seq = seq;
        if seq > last {
            break;
        }
        if seq < first {
            continue;
        }
        if oversized {
            omitted_events += 1;
            continue;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Event>(&line) {
            Ok(event) => events.push((seq, event)),
            Err(_) => {
                let value: Json = serde_json::from_slice(&line).context("malformed event JSON")?;
                if value.get("kind").and_then(Json::as_str).is_none() {
                    bail!("malformed event is missing kind");
                }
            }
        }
    }
    Ok((events, observed_last_seq.min(last), omitted_events))
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((!line.is_empty() || oversized).then_some((line, oversized)));
        }
        let consumed = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        if !oversized {
            let keep = consumed.min(max_bytes.saturating_add(1).saturating_sub(line.len()));
            line.extend_from_slice(&available[..keep]);
            oversized = line.len() > max_bytes;
        }
        let complete = available[consumed - 1] == b'\n';
        reader.consume(consumed);
        if complete {
            return Ok(Some((line, oversized)));
        }
    }
}

pub fn export(record: &SessionRecord, format: ExportFormat) -> Result<Vec<u8>> {
    let events_path = owner_event_path(record)?;
    let mut source = Vec::new();
    match std::fs::File::open(events_path) {
        Ok(file) => {
            file.take(EXPORT_MAX_BYTES as u64 + 1)
                .read_to_end(&mut source)
                .with_context(|| format!("read {}", events_path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("read {}", events_path.display())),
    }
    if source.len() > EXPORT_MAX_BYTES {
        return Err(ExportTooLarge {
            actual_bytes: source.len(),
        }
        .into());
    }
    let (indexed, source_lines) = parse_event_snapshot(&source)?;
    let items = indexed.iter().filter_map(event_item).collect::<Vec<_>>();
    let mut attachments = crate::share::list_explicit_for_session(&record.id)
        .into_iter()
        .filter(|share| matches!(share.kind, crate::share::ShareKind::File))
        .map(|share| ExportAttachment {
            share_id: share.share_id,
            title: share.title,
            mime_type: share.mime_type,
            size: share.subtitle,
            created_at_ms: share.created_at_ms,
        })
        .collect::<Vec<_>>();
    attachments.sort_by(|left, right| {
        left.created_at_ms
            .cmp(&right.created_at_ms)
            .then(left.share_id.cmp(&right.share_id))
    });
    let export = ConversationExport {
        schema: 1,
        session: ExportSession {
            id: record.id.clone(),
            machine_id: record.machine_id.clone(),
            harness: record.harness.as_str().to_string(),
            title: record.title.clone(),
            started_at_ms: record.started_at_ms,
            exited_at_ms: record.exited_at_ms,
        },
        provenance: ExportProvenance {
            authority: "owner events.jsonl".to_string(),
            ordering: "raw event line sequence".to_string(),
            source_sha256: crate::federation::sha256_hex(&source),
            source_lines,
            recognized_events: indexed.len(),
            redacted: true,
        },
        attachments,
        items,
    };
    let bytes = match format {
        ExportFormat::Json => serde_json::to_vec_pretty(&export)?,
        ExportFormat::Markdown => render_markdown(&export).into_bytes(),
    };
    if bytes.len() > EXPORT_MAX_BYTES {
        return Err(ExportTooLarge {
            actual_bytes: bytes.len(),
        }
        .into());
    }
    Ok(bytes)
}

fn owner_event_path(record: &SessionRecord) -> Result<&std::path::Path> {
    let expected = crate::paths::events_path(&record.scope, &record.id)?;
    if record.events_path != expected {
        bail!("session event source is outside its owner-scoped path");
    }
    let metadata = match std::fs::symlink_metadata(&record.events_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(&record.events_path);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("stat {}", record.events_path.display()));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("session event source is not a regular owner file");
    }
    Ok(&record.events_path)
}

fn parse_event_snapshot(source: &[u8]) -> Result<(Vec<(u64, Event)>, u64)> {
    let text = String::from_utf8_lossy(source);
    let mut events = Vec::new();
    let mut lines = 0;
    for (index, line) in text.lines().enumerate() {
        lines = index as u64 + 1;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Event>(line) {
            Ok(event) => events.push((index as u64 + 1, event)),
            Err(_) => {
                let value: Json = serde_json::from_str(line).context("malformed event JSON")?;
                if value.get("kind").and_then(Json::as_str).is_none() {
                    bail!("malformed event is missing kind");
                }
            }
        }
    }
    Ok((events, lines))
}

fn event_item((seq, event): &(u64, Event)) -> Option<ConversationItem> {
    let (kind, turn_id, source, confidence, detail_availability, payload) = match event {
        Event::Activity {
            turn_id,
            source,
            confidence,
            activity,
            ..
        } => {
            let detail_availability = match activity {
                crate::activity::Activity::ToolCall { .. }
                | crate::activity::Activity::SessionDiff { .. } => ItemDetailAvailability::Partial,
                crate::activity::Activity::FileChange { diff, .. } if diff.is_none() => {
                    ItemDetailAvailability::Partial
                }
                _ => ItemDetailAvailability::Available,
            };
            (
                format!("activity.{}", activity.kind_str()),
                turn_id.clone(),
                Some(source.clone()),
                Some(format!("{confidence:?}").to_ascii_lowercase()),
                detail_availability,
                serde_json::to_value(activity).ok()?,
            )
        }
        Event::Send {
            text,
            enter,
            message_id,
            ..
        } => (
            "send".to_string(),
            None,
            Some("team_machine".to_string()),
            Some("high".to_string()),
            ItemDetailAvailability::Available,
            serde_json::json!({ "text": text, "enter": enter, "message_id": message_id }),
        ),
        Event::Command { text, enter, .. } => (
            "command".to_string(),
            None,
            Some("team_machine".to_string()),
            Some("high".to_string()),
            ItemDetailAvailability::Available,
            serde_json::json!({ "text": text, "enter": enter }),
        ),
        Event::Answer { text, enter, .. } => (
            "answer".to_string(),
            None,
            Some("team_machine".to_string()),
            Some("high".to_string()),
            ItemDetailAvailability::Available,
            serde_json::json!({ "text": text, "enter": enter }),
        ),
        Event::TurnStart {
            turn_id,
            native_turn_id,
            trigger,
            source,
            ..
        } => (
            "turn_start".to_string(),
            Some(turn_id.clone()),
            Some(source.clone()),
            None,
            ItemDetailAvailability::Available,
            serde_json::json!({ "native_turn_id": native_turn_id, "trigger": trigger }),
        ),
        Event::TurnEnd {
            turn_id,
            status,
            source,
            ..
        } => (
            "turn_end".to_string(),
            Some(turn_id.clone()),
            Some(source.clone()),
            None,
            ItemDetailAvailability::Available,
            serde_json::json!({ "status": status }),
        ),
        Event::Action {
            action,
            actor,
            cause,
            detail,
            ..
        } => (
            "action".to_string(),
            None,
            Some("team_machine".to_string()),
            Some("high".to_string()),
            ItemDetailAvailability::Available,
            serde_json::json!({
                "action": action,
                "actor": actor,
                "cause": cause,
                "detail": detail,
            }),
        ),
        _ => return None,
    };
    let mut payload = payload;
    crate::redaction::redact_json_value(&mut payload);
    Some(ConversationItem {
        seq: *seq,
        ts_ms: event.ts_ms(),
        kind,
        turn_id,
        source,
        confidence,
        detail_availability,
        payload,
    })
}

fn render_markdown(export: &ConversationExport) -> String {
    let mut out = String::new();
    out.push_str("# Conversation export\n\n");
    out.push_str(&format!("- Session: `{}`\n", export.session.id));
    out.push_str(&format!("- Harness: `{}`\n", export.session.harness));
    if let Some(machine_id) = export.session.machine_id.as_deref() {
        out.push_str(&format!("- Owner machine: `{machine_id}`\n"));
    }
    out.push_str(&format!(
        "- Source: {} (`{}`)\n- Ordering: {}\n- Redacted: yes\n",
        export.provenance.authority, export.provenance.source_sha256, export.provenance.ordering
    ));
    if !export.attachments.is_empty() {
        out.push_str("\n## Attachments\n\n");
        for attachment in &export.attachments {
            out.push_str(&format!(
                "- `{}`: {}",
                attachment.share_id, attachment.title
            ));
            if let Some(mime) = attachment.mime_type.as_deref() {
                out.push_str(&format!(" ({mime})"));
            }
            out.push('\n');
        }
    }
    out.push_str("\n## Conversation\n");
    for item in &export.items {
        out.push_str(&format!("\n### {} · seq {}\n\n", item.kind, item.seq));
        if item.detail_availability == ItemDetailAvailability::Partial {
            out.push_str("_Detail availability: partial at the durable source._\n\n");
        }
        match item.payload.get("text").and_then(Json::as_str) {
            Some(text) => {
                out.push_str(text);
                out.push('\n');
            }
            None => {
                out.push_str("```json\n");
                out.push_str(&serde_json::to_string_pretty(&item.payload).unwrap_or_default());
                out.push_str("\n```\n");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{Activity, FileChangeKind};
    use crate::events::Confidence;

    fn activity(seq: u64, activity: Activity) -> (u64, Event) {
        (
            seq,
            Event::Activity {
                ts_ms: seq * 10,
                turn_id: Some("turn-1".into()),
                source: "native".into(),
                confidence: Confidence::High,
                activity,
            },
        )
    }

    #[test]
    fn conversation_parser_preserves_event_order_and_redacts_content() {
        {
            let item = event_item(&activity(
                7,
                Activity::FileChange {
                    path: "src/main.rs".into(),
                    change: FileChangeKind::Modified,
                    diff: Some("@@\n-token=abc123def456ghi789\n+safe\n".into()),
                    additions: Some(1),
                    deletions: Some(1),
                    tool_call_id: Some("call-1".into()),
                    session_id: None,
                },
            ))
            .unwrap();
            let diff = item.payload["diff"].as_str().unwrap();
            assert!(diff.contains("[REDACTED:generic-secret-assignment]"));
            assert!(diff.contains("+safe"));
            assert_eq!(item.seq, 7);
        }

        {
            let source = concat!(
                "{\"kind\":\"send\",\"ts_ms\":1,\"text\":\"hi\",\"enter\":true,\"message_id\":null}\n",
                "\n",
                "{\"kind\":\"future_part\",\"ts_ms\":2}\n",
                "{\"kind\":\"answer\",\"ts_ms\":3,\"text\":\"yes\",\"enter\":true}\n"
            );
            let (events, lines) = parse_event_snapshot(source.as_bytes()).unwrap();
            assert_eq!(lines, 4);
            assert_eq!(
                events.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
                vec![1, 4]
            );
        }
    }
}
