//! Turn- and change-views over a session's `events.jsonl` (M1 closeout).
//!
//! W1a stamped every activity row with a `turn_id` and emitted
//! `Event::TurnStart` / `Event::TurnEnd` boundaries. This module is the
//! read side: it folds the flat event log into the user-visible M1
//! shapes — a list of turns (each grouping its prompt, tool calls, and
//! file changes) and a flat list of file changes.
//!
//! `events.jsonl` is the single source of truth. There is deliberately no
//! second `changes/<session>.changes.jsonl` stream: the file_change rows
//! already live in the event log with full provenance, and a parallel copy
//! would be a second path to keep in sync. Content-addressed patch storage
//! (`changes/patches/`) is a dedup optimization for huge sessions and can
//! be layered on later without changing this read API.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use anyhow::{Context, Result, bail};

use crate::activity::{Activity, FileChangeKind, ToolStatus};
use crate::events::{Confidence, Event, TurnStatus, TurnTrigger};
use crate::session::SessionRecord;

/// One conversation turn with the activity rows that reference it.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Turn {
    /// team-machine-local turn id, or `None` for the synthetic bucket holding
    /// activity that referenced no turn (e.g. pi PTY rows, or rows written
    /// before a `TurnStart`).
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<TurnTrigger>,
    /// `None` while the turn is still open (no `TurnEnd` seen), which the wire
    /// carries as `"running"` so every turn has a status.
    #[serde(default, with = "open_turn_status")]
    #[schema(value_type = String)]
    pub status: Option<TurnStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<u64>,
    /// The harness's reason when the turn failed, from its `TurnEnd`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub activities: Vec<TurnActivity>,
}

mod open_turn_status {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::events::TurnStatus;

    const RUNNING: &str = "running";

    pub fn serialize<S: Serializer>(
        status: &Option<TurnStatus>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match status {
            Some(status) => status.serialize(serializer),
            None => serializer.serialize_str(RUNNING),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<TurnStatus>, D::Error> {
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(None),
            Some(status) if status == RUNNING => Ok(None),
            Some(status) => TurnStatus::deserialize(
                serde::de::value::StringDeserializer::<D::Error>::new(status),
            )
            .map(Some),
        }
    }
}

impl Turn {
    /// True when this turn contains substantive agent activity (a tool call,
    /// an assistant prose message, a file mutation, a question, or non-zero output tokens).
    /// An empty turn, a turn containing only user messages, or a turn ending in a
    /// hard provider limit / quota refusal does not count as completed agent work.
    pub fn has_agent_work(&self) -> bool {
        // A hard provider limit or quota refusal on the turn takes precedence over
        // the presence of usage or other rows.
        let is_refused = self.activities.iter().any(|a| match &a.activity {
            Activity::AccountQuotaRefusal { .. } => true,
            Activity::AssistantMessage { text, .. } => {
                crate::harness_filter::is_hard_provider_limit(text)
            }
            _ => false,
        });
        if is_refused {
            return false;
        }

        self.activities.iter().any(|a| match &a.activity {
            Activity::ToolCall { .. }
            | Activity::FileChange { .. }
            | Activity::SessionDiff { .. }
            | Activity::Question { .. } => true,
            Activity::AssistantMessage { text, .. } => !text.trim().is_empty(),
            Activity::ModelUsage { usage, .. } => usage.output_tokens > 0,
            _ => false,
        })
    }
}

/// whether the session's latest transcript row is the agent speaking: a
/// non-empty assistant message or a question. a tool call, a tool result or a
/// user prompt after it means work is still in flight, however quiet the
/// terminal is. no rows at all proves nothing, so it is not a reply.
pub fn last_activity_is_reply(turns: &[Turn]) -> bool {
    turns
        .iter()
        .flat_map(|turn| turn.activities.iter())
        .filter(|row| !matches!(row.activity, Activity::ModelUsage { .. }))
        .max_by_key(|row| row.ts_ms)
        .is_some_and(|row| match &row.activity {
            Activity::AssistantMessage { text, .. } => !text.trim().is_empty(),
            Activity::Question { .. } => true,
            _ => false,
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalToolCall {
    pub ts_ms: u64,
    pub turn_slot: usize,
    pub seq_in_turn: u64,
    pub call_id: Option<String>,
    pub tool: String,
    pub status: ToolStatus,
}

// tracks running tool invocations using canonical turn-slot and timestamp ordering.
// events are ordered primarily by producer timestamp (ts_ms), secondarily by turn
// slot order (order of first turn appearance), and tertiarily by activity sequence
// within that turn. identified calls pair by call_id so repeated running snapshots
// stay idempotent; anonymous calls fall back to per-tool counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenToolTracker {
    turn_slots: HashMap<String, usize>,
    orphan_slot: Option<usize>,
    turn_activity_counts: Vec<u64>,
    tool_calls: Vec<CanonicalToolCall>,
    open_call_ids: std::collections::HashSet<String>,
    open_counts: HashMap<String, usize>,
    open_tools: usize,
    pub user_seen: crate::events::UserMessageDedup,
}

impl OpenToolTracker {
    pub fn new() -> Self {
        Self::default()
    }

    // drop every call of the harness processes before a session start.
    pub fn start_process(&mut self) {
        self.tool_calls.clear();
        self.open_call_ids.clear();
        self.open_counts.clear();
        self.open_tools = 0;
    }

    pub fn has_open(&self) -> bool {
        !self.open_call_ids.is_empty() || self.open_tools > 0
    }

    pub fn register_turn(&mut self, turn_id: Option<&str>) -> usize {
        let known_slot = match turn_id {
            Some(id) => self.turn_slots.get(id).copied(),
            None => self.orphan_slot,
        };
        if let Some(slot) = known_slot {
            return slot;
        }
        let slot = self.turn_activity_counts.len();
        self.turn_activity_counts.push(0);
        match turn_id {
            Some(id) => {
                self.turn_slots.insert(id.to_owned(), slot);
            }
            None => self.orphan_slot = Some(slot),
        }
        slot
    }

    // append a tool call during batch loading without immediate recompute
    pub fn push_tool_call_uncomputed(
        &mut self,
        ts_ms: u64,
        turn_id: Option<&str>,
        call_id: Option<&str>,
        tool: &str,
        status: ToolStatus,
    ) {
        let slot = self.register_turn(turn_id);
        let seq = self.turn_activity_counts[slot];
        self.turn_activity_counts[slot] += 1;
        self.tool_calls.push(CanonicalToolCall {
            ts_ms,
            turn_slot: slot,
            seq_in_turn: seq,
            call_id: call_id.filter(|id| !id.is_empty()).map(str::to_owned),
            tool: tool.to_string(),
            status,
        });
    }

    // sort and compute open state once after batch ingestion
    pub fn finish_batch(&mut self) {
        self.tool_calls
            .sort_by_key(|c| (c.ts_ms, c.turn_slot, c.seq_in_turn));
        self.recompute();
    }

    // canonical appends advance counts once; older arrivals need an ordered replay.
    pub fn insert_tool_call(
        &mut self,
        ts_ms: u64,
        turn_id: Option<&str>,
        call_id: Option<&str>,
        tool: &str,
        status: ToolStatus,
    ) {
        let slot = self.register_turn(turn_id);
        let seq = self.turn_activity_counts[slot];
        self.turn_activity_counts[slot] += 1;
        let call = CanonicalToolCall {
            ts_ms,
            turn_slot: slot,
            seq_in_turn: seq,
            call_id: call_id.filter(|id| !id.is_empty()).map(str::to_owned),
            tool: tool.to_string(),
            status,
        };
        let idx = self.tool_calls.partition_point(|c| {
            (c.ts_ms, c.turn_slot, c.seq_in_turn) <= (call.ts_ms, call.turn_slot, call.seq_in_turn)
        });
        let is_append = idx == self.tool_calls.len();
        if is_append {
            Self::apply_call(
                &call,
                &mut self.open_call_ids,
                &mut self.open_counts,
                &mut self.open_tools,
            );
        }
        self.tool_calls.insert(idx, call);
        if !is_append {
            self.recompute();
        }
    }

    fn recompute(&mut self) {
        self.open_call_ids.clear();
        self.open_counts.clear();
        self.open_tools = 0;
        for call in &self.tool_calls {
            Self::apply_call(
                call,
                &mut self.open_call_ids,
                &mut self.open_counts,
                &mut self.open_tools,
            );
        }
    }

    fn apply_call(
        call: &CanonicalToolCall,
        open_call_ids: &mut std::collections::HashSet<String>,
        counts: &mut HashMap<String, usize>,
        open_tools: &mut usize,
    ) {
        if let Some(call_id) = call.call_id.as_deref() {
            match call.status {
                ToolStatus::Running => {
                    open_call_ids.insert(call_id.to_owned());
                }
                ToolStatus::Done => {
                    open_call_ids.remove(call_id);
                }
            }
            return;
        }
        let count = if let Some(count) = counts.get_mut(&call.tool) {
            count
        } else {
            counts.entry(call.tool.clone()).or_default()
        };
        let was_open = *count > 0;
        match call.status {
            ToolStatus::Running => *count += 1,
            ToolStatus::Done => *count = count.saturating_sub(1),
        }
        match (was_open, *count > 0) {
            (false, true) => *open_tools += 1,
            (true, false) => *open_tools -= 1,
            _ => {}
        }
    }
}

// a tool call recorded as running with no finish after it. a harness that
// backgrounds a slow command (agy's `WaitMsBeforeAsync`) replies while the
// command still runs, so a reply after it does not settle it.
// native ids pair each edge; anonymous historical edges use identifiable args.
pub fn has_open_tool_call(turns: &[Turn]) -> bool {
    let mut rows: Vec<_> = turns
        .iter()
        .flat_map(|turn| turn.activities.iter())
        .collect();
    rows.sort_by_key(|row| row.ts_ms);
    let mut open: Vec<&Activity> = Vec::new();
    for row in rows {
        if let Activity::ToolCall {
            call_id, status, ..
        } = &row.activity
        {
            let index = crate::activity::tool_call_index(open.iter().copied(), &row.activity);
            match status {
                ToolStatus::Running if call_id.is_none() || index.is_none() => {
                    open.push(&row.activity)
                }
                ToolStatus::Done => {
                    if let Some(index) = index {
                        open.remove(index);
                    }
                }
                _ => {}
            }
        }
    }
    !open.is_empty()
}

/// One activity row inside a turn, with its provenance.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TurnActivity {
    pub ts_ms: u64,
    pub source: String,
    pub confidence: Confidence,
    #[serde(flatten)]
    pub activity: Activity,
}

/// The literal final assistant output from a session turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct FinalOutput {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub kind: String,
    pub text: String,
    pub ts_ms: u64,
}

/// Extract the literal final assistant message or question from a slice of turns.
///
/// Scans turns and their activities in reverse, returning the last assistant message
/// or question prompt without truncation or PTY scraping.
pub fn extract_final_output(session_id: &str, turns: &[Turn]) -> Option<FinalOutput> {
    for turn in turns.iter().rev() {
        for row in turn.activities.iter().rev() {
            match &row.activity {
                Activity::AssistantMessage { text, .. } => {
                    return Some(FinalOutput {
                        session_id: session_id.to_string(),
                        turn_id: turn.turn_id.clone(),
                        kind: "assistant_message".to_string(),
                        text: text.clone(),
                        ts_ms: row.ts_ms,
                    });
                }
                Activity::Question { prompt, .. } => {
                    return Some(FinalOutput {
                        session_id: session_id.to_string(),
                        turn_id: turn.turn_id.clone(),
                        kind: "question".to_string(),
                        text: prompt.clone(),
                        ts_ms: row.ts_ms,
                    });
                }
                _ => {}
            }
        }
    }
    None
}

/// A file mutation attributed to a turn (M2 attributes commits from these).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Change {
    pub ts_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub path: String,
    pub op: crate::activity::FileChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    pub source: String,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSetScope {
    Session,
    WorkingTree,
}

impl FromStr for ChangeSetScope {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "session" => Ok(ChangeSetScope::Session),
            "working_tree" => Ok(ChangeSetScope::WorkingTree),
            other => Err(format!(
                "unknown diff scope `{other}`; expected `session` or `working_tree`"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Binary,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ChangeSet {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub scope: ChangeSetScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub files: Vec<ChangeSetFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ChangeSetFile {
    pub path: String,
    pub status: ChangeStatus,
    pub additions: u64,
    pub deletions: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub patch_too_large: bool,
    pub source_activity_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct CommitDiffResponse {
    pub sha: String,
    pub subject: String,
    pub repo_root: String,
    pub files: Vec<ChangeSetFile>,
}

/// The role of a timeline entry — derived from the `Activity` variant
/// (or a turn marker). This is the chat-row's "who/what" axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimelineRole {
    Assistant,
    User,
    Tool,
    Question,
    File,
    State,
}

/// The shape of a timeline entry — how the client should render it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimelineKind {
    Message,
    ToolCall,
    ActivityGroup,
    Share,
    Notice,
    FileChange,
    Question,
    SessionDiff,
    TurnMarker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TimelineActivityItem {
    pub id: String,
    pub kind: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub ts_ms: u64,
    pub seq: u64,
}

/// One ordered chat row, owned by the daemon. Built by folding
/// `events.jsonl` once in raw line-`seq` order — log order *is* real
/// chronological order because the log is append-only. The client never
/// re-sorts, never synthesizes timestamps, never matches by body text:
/// `seq` is the timeline's primary key and ordering.
///
/// See `plans/chat-overhaul.md` §3.1. `seq` stability is load-bearing —
/// it is the raw 1-based JSONL line index (`events::read_all_indexed`).
/// Any future log compaction/rewrite would break entry identity.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TimelineEntry {
    /// raw JSONL line seq, or the preceding event position for a share or notice.
    pub seq: u64,
    /// stable id: native `message_id` if present, else `evt-{seq:06}`.
    pub id: String,
    /// the event's real `ts_ms` — NEVER synthesized.
    pub ts_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub role: TimelineRole,
    pub kind: TimelineKind,
    /// markdown body for message/question entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<crate::events::ActionActor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    // --- tool/file/question specifics ---
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<crate::activity::ToolResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<FileChangeKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<crate::activity::QuestionOption>>,
    /// for `TurnMarker` entries: the turn trigger or end status as a string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_summary: Option<ActivityGroupSummaryCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_items: Option<Vec<TimelineActivityItem>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ActivityGroupSummaryCounts {
    pub run: usize,
    pub edit: usize,
    pub read: usize,
    pub search: usize,
    pub fetch: usize,
    pub todo: usize,
    #[serde(default)]
    pub wait: usize,
    #[serde(default)]
    pub notice: usize,
    pub other: usize,
    pub failed: usize,
}

/// The atomic ordered timeline snapshot the daemon serves
/// (`GET /api/sessions/{id}/timeline`). `next_seq` = highest folded raw
/// seq; the client passes it to the WS subscribe so live deltas resume
/// exactly where the snapshot ended — no gap, no overlap.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Timeline {
    pub entries: Vec<TimelineEntry>,
    pub next_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aux_cursor: Option<String>,
}

/// Fold `(raw_event_seq, Event)` rows into one ordered chat timeline.
///
/// Ordering is by raw `seq` (= log order = chronological order); no
/// timestamp sort. Only rows with `seq > since_seq` are emitted, so this
/// doubles as the snapshot fold (`since_seq = 0`) and a delta fold.
/// `next_seq` is the max raw line seq seen (via `last_seq` at the call
/// site) so it advances even over rows this build doesn't surface.
pub fn build_timeline(rows: &[(u64, Event)], since_seq: u64) -> Vec<TimelineEntry> {
    let mut user_seen = crate::events::UserMessageDedup::default();
    build_timeline_with_dedup(rows, since_seq, &mut user_seen)
}

pub(crate) fn build_timeline_with_dedup(
    rows: &[(u64, Event)],
    since_seq: u64,
    user_seen: &mut crate::events::UserMessageDedup,
) -> Vec<TimelineEntry> {
    let mut out = Vec::new();
    // delivered mail is echoed by the harness under the mail's id before the
    // daemon records its send, and only that send names who sent it.
    let mut mail_senders = HashMap::new();
    let mut echoes = HashMap::new();
    for (seq, event) in rows {
        match event {
            Event::Send {
                message_id: Some(id),
                actor: Some(actor),
                ..
            } if !event.is_human_send() => {
                mail_senders
                    .entry(id.as_str())
                    .or_insert_with(|| mail_sender(actor));
            }
            Event::Activity {
                activity:
                    Activity::UserMessage {
                        message_id: Some(id),
                        ..
                    },
                ..
            } => {
                echoes.entry(id.as_str()).or_insert((*seq, event));
            }
            _ => {}
        }
    }
    let attributed = |seq: u64, event: &Event| {
        let mut entry = timeline_entry_for(seq, event)?;
        if entry.sender.is_none()
            && let Some(actor) = mail_senders.get(entry.id.as_str())
        {
            entry.sender = Some(actor.clone());
        }
        Some(entry)
    };
    // read-time heal for logs written before the write-time dedup landed
    // (and for any cross-process residue): the same prompt captured by two
    // sources within the window renders once. Skipped (`seq <= since_seq`)
    // rows still feed the window so a delta fold sees the same state a
    // snapshot fold would.
    for (seq, event) in rows {
        let seq = *seq;
        let user_message = match event {
            Event::Send {
                ts_ms,
                text,
                message_id: Some(message_id),
                ..
            } => Some((*ts_ms, text.as_str(), Some(message_id.as_str()))),
            Event::Activity {
                ts_ms,
                activity:
                    Activity::UserMessage {
                        text, message_id, ..
                    },
                ..
            } => Some((*ts_ms, text.as_str(), message_id.as_deref())),
            _ => None,
        };
        if let Some((ts_ms, text, message_id)) = user_message
            && !user_seen.admit_message(ts_ms, text, message_id)
        {
            // an echo an earlier fold already wrote learns its sender here
            if seq > since_seq
                && let Some(id) = message_id
                && mail_senders.contains_key(id)
                && let Some(&(echo_seq, echo)) = echoes.get(id)
                && echo_seq <= since_seq
                && let Some(entry) = attributed(echo_seq, echo)
            {
                out.push(entry);
            }
            continue;
        }
        if seq <= since_seq {
            continue;
        }
        let Some(entry) = attributed(seq, event) else {
            continue;
        };
        out.push(entry);
    }
    out
}

/// Globally-unique primary key for a timeline entry in the Zero `message` table.
///
/// `build_timeline` ids are only *session*-unique: synthetic markers/activities
/// get `evt-{seq:06}`, so two different sessions both produce `evt-000005` and
/// collide on the global `message(id)` PK — an UPSERT then cross-contaminates
/// rows between sessions. Prefix synthetic ids with the session id (the same
/// shape turns already use: `{session}:turn:…`). Native harness message ids
/// (claude `msg_…`, etc.) are already globally unique, so they pass through
/// unchanged — which also keeps optimistic-send id-convergence (Wave 4) trivial:
/// the client mints a globally-unique id and the daemon writes it verbatim.
///
/// The GUI's Zero read path must mirror this convention when it correlates a
/// streaming WS partial with its finished Zero row.
pub fn scoped_message_id(session_id: &str, entry_id: &str) -> String {
    // synthetic ids are exactly `evt-` + the zero-padded seq (`evt-{seq:06}`);
    // match that shape precisely so a native harness id that merely starts with
    // `evt-` is never scoped by accident.
    let is_synthetic = entry_id
        .strip_prefix("evt-")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
    if is_synthetic {
        format!("{session_id}:{entry_id}")
    } else {
        entry_id.to_string()
    }
}

/// Project one event into a timeline entry, or `None` if it has no
/// chat-row representation (e.g. `SessionStart`, raw `State`, unaddressed
/// `Send` / `Command` / `Answer` control actions, `Summary`, `SessionEnd`).
fn timeline_entry_for(seq: u64, event: &Event) -> Option<TimelineEntry> {
    let evt_id = format!("evt-{seq:06}");
    match event {
        Event::Action {
            ts_ms,
            action: crate::events::SessionActionKind::Resume,
            detail,
            ..
        } => {
            let branch = detail
                .as_ref()
                .and_then(|detail| detail["primary_branch"].as_str());
            let text = match branch {
                Some(branch) => format!("Resumed on {branch}"),
                None => "Resumed".into(),
            };
            Some(TimelineEntry {
                kind: TimelineKind::Notice,
                text: Some(text),
                ..empty_entry(seq, *ts_ms)
            })
        }
        Event::TurnStart {
            ts_ms,
            turn_id,
            trigger,
            ..
        } => Some(TimelineEntry {
            id: evt_id,
            turn_id: Some(turn_id.clone()),
            marker: snake_case_str(trigger),
            ..empty_entry(seq, *ts_ms)
        }),
        Event::TurnEnd {
            ts_ms,
            turn_id,
            status,
            ..
        } => Some(TimelineEntry {
            id: evt_id,
            turn_id: Some(turn_id.clone()),
            marker: snake_case_str(status),
            ..empty_entry(seq, *ts_ms)
        }),
        Event::Activity {
            ts_ms,
            turn_id,
            activity,
            ..
        } => timeline_entry_for_activity(seq, *ts_ms, turn_id.clone(), activity),
        // A client-identified send is written at the instant its bytes reach
        // the PTY. Project that durable fact immediately instead of waiting for
        // a harness echo that can be coalesced, renamed, or absent. Feeding this
        // row through UserMessageDedup above also suppresses that later echo.
        Event::Send {
            ts_ms,
            text,
            message_id: Some(message_id),
            actor,
            ..
        } => {
            let human = event.is_human_send();
            let entry = TimelineEntry {
                id: message_id.clone(),
                role: TimelineRole::User,
                kind: TimelineKind::Message,
                text: Some(text.clone()),
                sender: if human {
                    None
                } else {
                    actor.as_ref().map(mail_sender)
                },
                ..empty_entry(seq, *ts_ms)
            };
            Some(if human {
                entry
            } else {
                format_agent_mail(entry)
            })
        }
        _ => None,
    }
}

/// the daemon sends its own notices as the machine's service principal or as
/// the `team-machine` mailbox; either way the chat shows them from the daemon.
fn mail_sender(actor: &crate::events::ActionActor) -> crate::events::ActionActor {
    use crate::authorization::ActorKind;
    use crate::events::ActionActor;
    match actor {
        ActionActor::Principal {
            actor_kind,
            id,
            machine_id,
            ..
        } if *actor_kind == ActorKind::Service
            || (*actor_kind == ActorKind::AgentSession && id == "team-machine") =>
        {
            ActionActor::System {
                component: "daemon".into(),
                machine_id: machine_id.clone(),
            }
        }
        _ => actor.clone(),
    }
}

pub(crate) fn format_agent_mail_text(text: String) -> (String, Option<crate::events::ActionActor>) {
    let entry = format_agent_mail(TimelineEntry {
        text: Some(text),
        ..empty_entry(0, 0)
    });
    (entry.text.unwrap_or_default(), entry.sender)
}

fn format_agent_mail(mut entry: TimelineEntry) -> TimelineEntry {
    use crate::authorization::ActorKind;
    use crate::events::ActionActor;

    let Some(mail) = entry.text.as_deref().and_then(|text| {
        crate::title::agent_mail_envelope(text).or_else(|| crate::title::agent_mail_nudge(text))
    }) else {
        return entry;
    };
    match &mut entry.sender {
        // the daemon relays mail between machines; the envelope names the agent
        None | Some(ActionActor::System { .. }) => {
            entry.sender = Some(ActionActor::Principal {
                actor_kind: ActorKind::AgentSession,
                id: mail.from.into(),
                machine_id: None,
                label: mail.slug.map(str::to_owned),
            });
        }
        Some(ActionActor::Principal {
            actor_kind: ActorKind::AgentSession,
            id,
            label,
            ..
        }) if id == mail.from => {
            if label.is_none() {
                *label = mail.slug.map(str::to_owned);
            }
        }
        _ => return entry,
    }
    entry.text = Some(mail.payload.into());
    entry
}

/// Serialize a `#[serde(rename_all = "snake_case")]` C-like enum to its
/// wire string (e.g. `TurnTrigger::UserPrompt` → `"user_prompt"`).
fn snake_case_str<T: Serialize>(value: &T) -> Option<String> {
    serde_json::to_value(value)
        .ok()?
        .as_str()
        .map(str::to_string)
}

/// A blank entry with only `seq`/`ts_ms` populated, for struct-update spread.
pub(crate) fn empty_entry(seq: u64, ts_ms: u64) -> TimelineEntry {
    TimelineEntry {
        seq,
        id: format!("evt-{seq:06}"),
        ts_ms,
        turn_id: None,
        role: TimelineRole::State,
        kind: TimelineKind::TurnMarker,
        text: None,
        sender: None,
        model: None,
        tool: None,
        args_preview: None,
        status: None,
        result: None,
        path: None,
        change: None,
        additions: None,
        deletions: None,
        tool_call_id: None,
        options: None,
        marker: None,
        activity_count: None,
        activity_summary: None,
        activity_items: None,
    }
}

fn timeline_entry_for_activity(
    seq: u64,
    ts_ms: u64,
    turn_id: Option<String>,
    activity: &Activity,
) -> Option<TimelineEntry> {
    let base = TimelineEntry {
        turn_id,
        ..empty_entry(seq, ts_ms)
    };
    match activity {
        Activity::AssistantMessage { text, model, .. } => Some(TimelineEntry {
            role: TimelineRole::Assistant,
            kind: TimelineKind::Message,
            text: Some(text.clone()),
            model: model.clone(),
            ..base
        }),
        Activity::ModelUsage { .. } => None,
        Activity::UserMessage {
            text, message_id, ..
        } => Some(format_agent_mail(TimelineEntry {
            // a native message_id makes the entry id stable across reloads.
            id: message_id.clone().unwrap_or(base.id.clone()),
            role: TimelineRole::User,
            kind: TimelineKind::Message,
            text: Some(text.clone()),
            ..base
        })),
        Activity::ToolCall {
            call_id,
            tool,
            args_preview,
            status,
            result,
        } => {
            if crate::activity::is_question_tool(tool) {
                if let Some(question) =
                    crate::session::pending_question_from_question_tool_preview(args_preview)
                {
                    return Some(TimelineEntry {
                        role: TimelineRole::Question,
                        kind: TimelineKind::Question,
                        text: Some(question.prompt),
                        options: question.options,
                        ..base
                    });
                }
                return None;
            }
            Some(TimelineEntry {
                role: TimelineRole::Tool,
                kind: TimelineKind::ToolCall,
                tool_call_id: call_id.clone(),
                tool: Some(tool.clone()),
                args_preview: Some(args_preview.clone()),
                status: serde_json::to_value(status)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string)),
                result: result.clone(),
                ..base
            })
        }
        Activity::Question {
            prompt, options, ..
        } => Some(TimelineEntry {
            role: TimelineRole::Question,
            kind: TimelineKind::Question,
            text: Some(prompt.clone()),
            options: options.clone(),
            ..base
        }),
        Activity::FileChange {
            path,
            change,
            additions,
            deletions,
            tool_call_id,
            ..
        } => Some(TimelineEntry {
            role: TimelineRole::File,
            kind: TimelineKind::FileChange,
            path: Some(path.clone()),
            change: Some(*change),
            additions: *additions,
            deletions: *deletions,
            tool_call_id: tool_call_id.clone(),
            ..base
        }),
        Activity::SessionDiff { .. } => Some(TimelineEntry {
            role: TimelineRole::File,
            kind: TimelineKind::SessionDiff,
            ..base
        }),
        // no timeline row: the refusal is routing evidence, and the harness
        // already shows the user its own error banner.
        Activity::AccountQuotaRefusal { .. } => None,
    }
}

/// Fold the event log into ordered turns. Turns appear in the order their
/// `TurnStart` (or first referencing row) was seen; an orphan bucket
/// (`turn_id: None`) collects activity that referenced no turn.
/// Keep only the newest `last` turns. Owners trim before a history crosses
/// the wire: a long session's full list is megabytes, and a reply watcher
/// reads only its tail.
pub fn keep_last(turns: &mut Vec<Turn>, last: Option<usize>) {
    if let Some(last) = last {
        turns.drain(..turns.len().saturating_sub(last));
    }
}

/// Which turns `/api/sessions/{id}/turns` returns. `last` keeps the newest N.
/// `limit` instead selects a window of turns counted from the oldest, starting
/// at `offset`; the index of an earlier turn never moves when the session
/// appends, so a reader can walk pages while the log grows. A window wins over
/// `last`. `user_messages_only` drops every activity except user messages and
/// keeps the (now empty) turns so the window count still reads as turns.
/// `since_ms` retains matching activity after selecting the turn window and
/// drops turns without matching activity.
///
/// Unset fields are omitted when forwarded: the cloud sidecar refuses unknown
/// capability args, so a plain `last` read must not carry the window keys.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct TurnsWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user_messages_only: bool,
}

impl TurnsWindow {
    pub fn apply(&self, turns: &mut Vec<Turn>) {
        match self.limit {
            Some(limit) => {
                let start = self.offset.unwrap_or(0).min(turns.len());
                turns.truncate(start.saturating_add(limit));
                turns.drain(..start);
            }
            None => keep_last(turns, self.last),
        }
        if self.user_messages_only {
            for turn in turns.iter_mut() {
                turn.activities
                    .retain(|a| matches!(a.activity, Activity::UserMessage { .. }));
            }
        }
        if let Some(since_ms) = self.since_ms {
            for turn in turns.iter_mut() {
                turn.activities
                    .retain(|activity| activity.ts_ms >= since_ms);
            }
            turns.retain(|turn| !turn.activities.is_empty());
        }
    }
}

pub fn build_turns(events: &[Event]) -> Vec<Turn> {
    let mut user_seen = crate::events::UserMessageDedup::default();
    build_turns_from_iter(events.iter(), &mut user_seen)
}

fn build_turns_from_iter<'a>(
    events: impl IntoIterator<Item = &'a Event>,
    user_seen: &mut crate::events::UserMessageDedup,
) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    // index into `turns` by turn id; `None` key is the orphan bucket.
    let mut index: HashMap<Option<String>, usize> = HashMap::new();
    // read-time heal: collapse the same prompt captured by two sources
    // within the dedup window (logs written before the write-time dedup).
    // ensure a turn slot exists for `key`, creating an empty one if not.
    fn slot(
        turns: &mut Vec<Turn>,
        index: &mut HashMap<Option<String>, usize>,
        key: Option<String>,
    ) -> usize {
        if let Some(&i) = index.get(&key) {
            return i;
        }
        let i = turns.len();
        turns.push(Turn {
            turn_id: key.clone(),
            native_turn_id: None,
            trigger: None,
            status: None,
            started_ms: None,
            ended_ms: None,
            error: None,
            activities: Vec::new(),
        });
        index.insert(key, i);
        i
    }

    for event in events {
        match event {
            Event::TurnStart {
                ts_ms,
                turn_id,
                native_turn_id,
                trigger,
                ..
            } => {
                let i = slot(&mut turns, &mut index, Some(turn_id.clone()));
                turns[i].native_turn_id = native_turn_id.clone();
                turns[i].trigger = Some(*trigger);
                turns[i].started_ms = Some(*ts_ms);
            }
            Event::TurnEnd {
                ts_ms,
                turn_id,
                status,
                error,
                ..
            } => {
                let i = slot(&mut turns, &mut index, Some(turn_id.clone()));
                turns[i].status = Some(*status);
                turns[i].ended_ms = Some(*ts_ms);
                turns[i].error = error.clone();
            }
            Event::Activity {
                ts_ms,
                turn_id,
                source,
                confidence,
                activity,
            } => {
                if let Activity::UserMessage {
                    text, message_id, ..
                } = activity
                    && !user_seen.admit_message(*ts_ms, text, message_id.as_deref())
                {
                    continue;
                }
                let i = slot(&mut turns, &mut index, turn_id.clone());
                turns[i].activities.push(TurnActivity {
                    ts_ms: *ts_ms,
                    source: source.clone(),
                    confidence: *confidence,
                    activity: activity.clone(),
                });
            }
            _ => {}
        }
    }

    turns
}

/// Collect every per-tool file change in the session, in order. These are
/// the precise mutations M2 attributes commits from — cumulative
/// `SessionDiff` rows are intentionally excluded (they double-count the
/// same edits at lower precision).
pub fn collect_changes(events: &[Event]) -> Vec<Change> {
    let mut out = Vec::new();
    for event in events {
        let Event::Activity {
            ts_ms,
            turn_id,
            source,
            confidence,
            activity:
                Activity::FileChange {
                    path,
                    change,
                    diff,
                    additions,
                    deletions,
                    tool_call_id,
                    session_id,
                },
        } = event
        else {
            continue;
        };
        out.push(Change {
            ts_ms: *ts_ms,
            turn_id: turn_id.clone(),
            path: path.clone(),
            op: *change,
            additions: *additions,
            deletions: *deletions,
            tool_call_id: tool_call_id.clone(),
            session_id: session_id.clone(),
            diff: diff.clone(),
            source: source.clone(),
            confidence: *confidence,
        });
    }
    out
}

/// Build a session-scope `ChangeSet` from `(raw_event_seq, Event)` rows.
///
/// `raw_event_seq` is the 1-based JSONL line number (`events::read_all_indexed`)
/// so each `source_activity_id` (`evt-NNNNNN`) joins back to
/// `/source?kind=activity&from_seq=NNNNNN` and to checkpoint/fork `event_seq`.
pub fn build_session_change_set(
    session_id: &str,
    rows: &[(u64, Event)],
    turn_id: Option<&str>,
) -> ChangeSet {
    let mut files = BTreeMap::new();
    for (seq, event) in rows {
        let Event::Activity {
            ts_ms: _,
            turn_id: event_turn_id,
            source: _,
            confidence,
            activity,
        } = event
        else {
            continue;
        };
        if let Some(filter) = turn_id
            && event_turn_id.as_deref() != Some(filter)
        {
            continue;
        }

        let source_activity_id = format!("evt-{seq:06}");
        match activity {
            Activity::FileChange {
                path,
                change,
                diff,
                additions,
                deletions,
                tool_call_id,
                ..
            } => {
                merge_change_set_file(
                    &mut files,
                    ChangeSetFile {
                        path: path.clone(),
                        status: status_for_file_change(*change),
                        additions: additions.unwrap_or(0),
                        deletions: deletions.unwrap_or(0),
                        patch: diff.clone(),
                        patch_too_large: false,
                        source_activity_ids: vec![source_activity_id],
                        tool_call_id: tool_call_id.clone(),
                        confidence: *confidence,
                    },
                );
            }
            Activity::SessionDiff {
                files: summaries, ..
            } => {
                for summary in summaries {
                    merge_change_set_file(
                        &mut files,
                        ChangeSetFile {
                            path: summary.path.clone(),
                            status: ChangeStatus::Modified,
                            additions: summary.additions,
                            deletions: summary.deletions,
                            patch: None,
                            patch_too_large: false,
                            source_activity_ids: vec![source_activity_id.clone()],
                            tool_call_id: None,
                            confidence: *confidence,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    ChangeSet {
        session_id: session_id.to_string(),
        turn_id: turn_id.map(str::to_string),
        scope: ChangeSetScope::Session,
        base: None,
        head: None,
        files: files.into_values().collect(),
    }
}

pub fn build_working_tree_change_set(
    record: &SessionRecord,
    rows: &[(u64, Event)],
    turn_id: Option<&str>,
) -> Result<ChangeSet> {
    let cwd = Path::new(&record.cwd);
    let repo = crate::git::toplevel(cwd)
        .ok_or_else(|| anyhow::anyhow!("session cwd is not inside a git work tree"))?;
    let mut files = working_tree_files(&repo)?;

    if let Some(turn_id) = turn_id {
        let session_paths = build_session_change_set(&record.id, rows, Some(turn_id))
            .files
            .into_iter()
            .map(|file| (file.path, file.source_activity_ids))
            .collect::<HashMap<_, _>>();
        files.retain_mut(|file| {
            if let Some(source_ids) = session_paths.get(&file.path) {
                file.source_activity_ids = source_ids.clone();
                true
            } else {
                false
            }
        });
    }

    Ok(ChangeSet {
        session_id: record.id.clone(),
        turn_id: turn_id.map(str::to_string),
        scope: ChangeSetScope::WorkingTree,
        base: crate::git::head(&repo),
        head: Some("working_tree".to_string()),
        files,
    })
}

pub fn build_working_tree_change_set_for_path(worktree_id: &str, path: &Path) -> Result<ChangeSet> {
    worktree_change_set(worktree_id, path, true, None)
}

pub(crate) fn worktree_change_set(
    worktree_id: &str,
    path: &Path,
    patches: bool,
    selected_path: Option<&str>,
) -> Result<ChangeSet> {
    let repo = crate::git::toplevel(path)
        .ok_or_else(|| anyhow::anyhow!("worktree path is not inside a git work tree"))?;
    let files = if let Some(selected_path) = selected_path {
        let cached = live_status_snapshot(&repo)?;
        let mut file = cached
            .files
            .iter()
            .find(|file| file.path == selected_path)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("file is not dirty in this worktree"))?;
        let rename_from = cached.rename_sources.get(selected_path).map(String::as_str);
        if patches {
            load_selected_file_patch(&repo, &mut file, None, None, rename_from)?;
        }
        vec![file]
    } else if patches {
        working_tree_files(&repo)?
    } else {
        live_status_files(&repo)?.as_ref().clone()
    };
    Ok(ChangeSet {
        session_id: worktree_id.to_string(),
        turn_id: None,
        scope: ChangeSetScope::WorkingTree,
        base: crate::git::head(&repo),
        head: Some("working_tree".to_string()),
        files,
    })
}

pub(crate) fn worktree_target_change_set(
    worktree_id: &str,
    path: &Path,
    target_branch: Option<&str>,
    patches: bool,
    selected_path: Option<&str>,
    committed_only: bool,
) -> Result<ChangeSet> {
    let repo = crate::git::toplevel(path)
        .ok_or_else(|| anyhow::anyhow!("worktree path is not inside a git work tree"))?;
    let Some(base) = resolve_target_base(&repo, target_branch) else {
        if committed_only {
            bail!("branch comparison needs a commit");
        }
        return worktree_change_set(worktree_id, path, patches, selected_path);
    };
    let head = if committed_only {
        Some(crate::git::head_fresh(&repo).context("checkout has no commit")?)
    } else {
        None
    };
    let files = if let Some(selected_path) = selected_path {
        let cached = live_target_snapshot(&repo, &base, head.as_deref())?;
        let mut file = cached
            .files
            .iter()
            .find(|file| file.path == selected_path)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("file has no changes on this branch"))?;
        let rename_from = cached.rename_sources.get(selected_path).map(String::as_str);
        if patches {
            load_selected_file_patch(&repo, &mut file, Some(&base), head.as_deref(), rename_from)?;
        }
        vec![file]
    } else if patches {
        target_diff_snapshot(&repo, &base, head.as_deref(), true)?
            .files
            .as_ref()
            .clone()
    } else {
        live_target_snapshot(&repo, &base, head.as_deref())?
            .files
            .as_ref()
            .clone()
    };
    Ok(ChangeSet {
        session_id: worktree_id.to_string(),
        turn_id: None,
        scope: ChangeSetScope::WorkingTree,
        base: Some(base),
        head: head.or_else(|| crate::git::head_fresh(&repo)),
        files,
    })
}

fn empty_tree_oid(repo: &Path) -> Result<String> {
    let oid = git(repo, &["hash-object", "-t", "tree", "/dev/null"])?;
    Ok(oid.trim().to_string())
}

fn load_selected_file_patch(
    repo: &Path,
    file: &mut ChangeSetFile,
    target_base: Option<&str>,
    target_head: Option<&str>,
    rename_from: Option<&str>,
) -> Result<()> {
    if file.status == ChangeStatus::Binary {
        file.patch = None;
        return Ok(());
    }
    if file.status == ChangeStatus::Untracked {
        let (patch, additions, binary) = untracked_file_patch(repo, &file.path)?;
        if binary {
            file.status = ChangeStatus::Binary;
            file.additions = 0;
            file.patch = None;
        } else {
            file.additions = additions;
            file.patch = patch;
            file.patch_too_large = file.patch.is_none()
                && std::fs::symlink_metadata(repo.join(&file.path))
                    .is_ok_and(|meta| meta.is_file() && meta.len() > MAX_UNTRACKED_PATCH_BYTES);
        }
        file.bound_patch();
        return Ok(());
    }
    if file.additions.saturating_add(file.deletions) > MAX_INLINE_PATCH_LINES as u64 {
        file.patch_too_large = true;
        return Ok(());
    }
    let literal_new = format!(":(literal){}", file.path);
    let literal_old = rename_from.map(|old| format!(":(literal){old}"));
    let base = match target_base {
        Some(base) => base.to_string(),
        None if crate::git::head(repo).is_some() => "HEAD".to_string(),
        // compare working tree against empty tree in unborn repos so unstaged edits
        // after `git add` are included instead of only the cached index version.
        None => empty_tree_oid(repo)?,
    };
    let mut args = vec!["diff", "-M", &base];
    args.extend(target_head);
    args.push("--");
    if let Some(old) = literal_old.as_deref() {
        args.push(old);
    }
    args.push(&literal_new);
    let patch = git(repo, &args)?;
    if is_binary_diff_output(&patch) {
        file.status = ChangeStatus::Binary;
        file.additions = 0;
        file.deletions = 0;
        file.patch = None;
    } else {
        file.patch = (!patch.trim().is_empty()).then_some(patch);
        file.bound_patch();
    }
    Ok(())
}

const MAX_INLINE_PATCH_LINES: usize = 4_096;

impl ChangeSetFile {
    pub(crate) fn bound_patch(&mut self) {
        if self.patch.as_ref().is_some_and(|patch| {
            patch.len() > 512 * 1024 || patch.lines().nth(MAX_INLINE_PATCH_LINES).is_some()
        }) {
            self.patch = None;
            self.patch_too_large = true;
        }
    }
}

fn is_binary_diff_output(patch: &str) -> bool {
    !patch.lines().any(|line| line.starts_with("@@ "))
        && patch.lines().any(|line| {
            line.starts_with("GIT binary patch")
                || (line.starts_with("Binary files ") && line.ends_with(" differ"))
        })
}

fn resolve_target_base(repo: &Path, target_branch: Option<&str>) -> Option<String> {
    let mut candidates = Vec::new();
    let mut push_candidate = |candidate: String| {
        if !candidate.is_empty() && !candidates.iter().any(|existing| existing == &candidate) {
            candidates.push(candidate);
        }
    };
    if let Some(target) = target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        let is_oid = target.len() >= 7 && target.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_oid && !target.starts_with("origin/") && !target.starts_with("refs/") {
            push_candidate(format!("origin/{target}"));
        }
        push_candidate(target.to_string());
    }
    // honor the branch's configured upstream when it tracks a different base branch (e.g. develop).
    let current_branch = git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Ok(upstream) = git(
        repo,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    ) {
        let upstream = upstream.trim();
        let upstream_short = upstream
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or(upstream);
        if !upstream.is_empty() && current_branch.as_deref() != Some(upstream_short) {
            push_candidate(upstream.to_string());
        }
    }
    // honor remote default branch (e.g. origin/trunk) via origin/HEAD before main/master fallbacks.
    if let Ok(origin_head) = git(
        repo,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ) {
        let origin_head = origin_head.trim();
        if !origin_head.is_empty() {
            push_candidate(origin_head.to_string());
            if let Some(short) = origin_head.strip_prefix("origin/") {
                push_candidate(short.to_string());
            }
        }
    }
    for fallback in ["origin/main", "main", "origin/master", "master"] {
        push_candidate(fallback.to_string());
    }
    for candidate in candidates {
        if git(repo, &["rev-parse", "--verify", "--quiet", &candidate]).is_ok()
            && let Ok(base) = git(repo, &["merge-base", &candidate, "HEAD"])
        {
            let trimmed = base.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    crate::git::head_fresh(repo)
}

#[derive(Debug, Clone)]
struct CachedDiffSnapshot {
    files: Arc<Vec<ChangeSetFile>>,
    rename_sources: HashMap<String, String>,
}

fn target_diff_snapshot(
    repo: &Path,
    base: &str,
    head: Option<&str>,
    patches: bool,
) -> Result<CachedDiffSnapshot> {
    let mut files = BTreeMap::new();
    let mut rename_sources = HashMap::new();

    let mut args = vec!["diff", "-M", "--name-status", "-z"];
    args.push(base);
    args.extend(head);
    args.push("--");
    let statuses = git(repo, &args)?;
    for (path, status, rename_from) in parse_name_status_with_renames(&statuses) {
        if let Some(old_path) = rename_from {
            rename_sources.insert(path.clone(), old_path);
        }
        merge_change_set_file(
            &mut files,
            ChangeSetFile {
                path,
                status,
                additions: 0,
                deletions: 0,
                patch: None,
                patch_too_large: false,
                source_activity_ids: Vec::new(),
                tool_call_id: None,
                confidence: Confidence::High,
            },
        );
    }

    args[2] = "--numstat";
    let numstat = git(repo, &args)?;
    for stat in parse_numstat(&numstat) {
        let patch = if patches && !stat.binary {
            let literal_new = format!(":(literal){}", stat.path);
            let literal_old = rename_sources
                .get(&stat.path)
                .map(|old| format!(":(literal){old}"));
            let mut args = vec!["diff", "-M", base];
            args.extend(head);
            args.push("--");
            if let Some(old) = literal_old.as_deref() {
                args.push(old);
            }
            args.push(&literal_new);
            git(repo, &args)
                .ok()
                .filter(|patch| !patch.trim().is_empty() && !is_binary_diff_output(patch))
        } else {
            None
        };
        merge_change_set_file(
            &mut files,
            ChangeSetFile {
                path: stat.path,
                status: if stat.binary {
                    ChangeStatus::Binary
                } else {
                    ChangeStatus::Modified
                },
                additions: stat.additions.unwrap_or(0),
                deletions: stat.deletions.unwrap_or(0),
                patch,
                patch_too_large: false,
                source_activity_ids: Vec::new(),
                tool_call_id: None,
                confidence: Confidence::High,
            },
        );
    }

    if head.is_some() {
        return Ok(CachedDiffSnapshot {
            files: Arc::new(files.into_values().collect()),
            rename_sources,
        });
    }
    let porcelain = git(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    for (path, status, _) in parse_status_with_renames(&porcelain) {
        if status != ChangeStatus::Untracked {
            continue;
        }
        merge_change_set_file(
            &mut files,
            ChangeSetFile {
                path,
                status: ChangeStatus::Untracked,
                additions: 0,
                deletions: 0,
                patch: None,
                patch_too_large: false,
                source_activity_ids: Vec::new(),
                tool_call_id: None,
                confidence: Confidence::High,
            },
        );
    }

    Ok(CachedDiffSnapshot {
        files: Arc::new(sort_and_count_untracked(repo, files)),
        rename_sources,
    })
}

pub fn build_commit_diff(repo: &Path, rev: &str) -> Result<CommitDiffResponse> {
    let repo_root = crate::git::toplevel(repo).context("commit diff requires a Git checkout")?;
    build_commit_diff_from(&repo_root, rev, |args| git(&repo_root, args))
}

pub(crate) fn build_commit_diff_from(
    repo_root: &Path,
    rev: &str,
    git: impl Fn(&[&str]) -> Result<String>,
) -> Result<CommitDiffResponse> {
    let output = git(&[
        "show",
        "--format=tformat:%H%x00%s",
        "--diff-merges=first-parent",
        "--root",
        "--raw",
        "--numstat",
        "-z",
        "--binary",
        "-M",
        "--no-color",
        "--no-notes",
        "--no-show-signature",
        "--no-ext-diff",
        "--no-relative",
        "--submodule=short",
        "--end-of-options",
        &format!("{rev}^{{commit}}"),
        "--",
    ])?;
    let (sha, rest) = output.split_once('\0').context("missing commit SHA")?;
    let (subject, diff) = rest.split_once('\0').context("missing commit subject")?;
    let files = if diff.is_empty() {
        Vec::new()
    } else {
        parse_commit_diff_files(diff)?
    };

    Ok(CommitDiffResponse {
        sha: sha.into(),
        subject: subject.into(),
        repo_root: repo_root.to_string_lossy().into_owned(),
        files,
    })
}

fn parse_commit_diff_files(diff: &str) -> Result<Vec<ChangeSetFile>> {
    // git emits raw records, numstat records and patch sections in the same order.
    let (records, patch) = diff
        .trim_start_matches('\n')
        .split_once("\0\0")
        .context("missing commit patch")?;
    let mut records = records.split('\0').peekable();
    let mut paths = Vec::new();
    while let Some(record) = records.next_if(|record| record.starts_with(':')) {
        let status = record
            .split_ascii_whitespace()
            .last()
            .and_then(|status| status.as_bytes().first().copied())
            .context("missing commit file status")?;
        let mut path = records.next().context("missing commit file path")?;
        if matches!(status, b'R' | b'C') {
            path = records.next().context("missing commit destination path")?;
        }
        paths.push((status, path));
    }

    anyhow::ensure!(
        patch.starts_with("diff --git "),
        "missing commit diff header"
    );
    let mut patch_ends = patch
        .match_indices("\ndiff --git ")
        .map(|(index, _)| index + 1)
        .chain(std::iter::once(patch.len()));
    let mut patch_start = 0;
    let mut files = Vec::with_capacity(paths.len());
    for (status, path) in paths {
        let stat = records.next().context("missing commit line counts")?;
        let mut parts = stat.splitn(3, '\t');
        let adds = parts.next().context("missing added line count")?;
        let dels = parts.next().context("missing deleted line count")?;
        let mut stat_path = parts.next().context("missing commit line count path")?;
        if stat_path.is_empty() {
            records.next().context("missing commit source path")?;
            stat_path = records.next().context("missing commit destination path")?;
        }
        anyhow::ensure!(stat_path == path, "commit file records disagree");

        // a type change is rendered as a deletion followed by an addition.
        let patch_end = patch_ends
            .nth(usize::from(status == b'T'))
            .context("missing patch for commit file")?;
        let file_patch = patch[patch_start..patch_end].trim_end_matches('\n');
        patch_start = patch_end;
        let binary = adds == "-" && dels == "-";
        files.push(ChangeSetFile {
            path: path.into(),
            status: match status {
                _ if binary => ChangeStatus::Binary,
                b'A' | b'C' => ChangeStatus::Added,
                b'D' => ChangeStatus::Deleted,
                b'R' => ChangeStatus::Renamed,
                _ => ChangeStatus::Modified,
            },
            additions: if binary { 0 } else { adds.parse()? },
            deletions: if binary { 0 } else { dels.parse()? },
            patch: Some(file_patch.into()),
            patch_too_large: false,
            source_activity_ids: Vec::new(),
            tool_call_id: None,
            confidence: Confidence::High,
        });
    }
    anyhow::ensure!(
        records.next().is_none() && patch_ends.next().is_none(),
        "extra records in commit diff"
    );
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn status_for_file_change(change: FileChangeKind) -> ChangeStatus {
    match change {
        FileChangeKind::Added => ChangeStatus::Added,
        FileChangeKind::Modified => ChangeStatus::Modified,
        FileChangeKind::Deleted => ChangeStatus::Deleted,
        FileChangeKind::Unknown => ChangeStatus::Modified,
    }
}

fn merge_change_set_file(files: &mut BTreeMap<String, ChangeSetFile>, incoming: ChangeSetFile) {
    let Some(existing) = files.get_mut(&incoming.path) else {
        files.insert(incoming.path.clone(), incoming);
        return;
    };

    existing.status = merge_status(existing.status, incoming.status);
    existing.additions = existing.additions.saturating_add(incoming.additions);
    existing.deletions = existing.deletions.saturating_add(incoming.deletions);
    existing.confidence = merge_confidence(existing.confidence, incoming.confidence);
    for source_id in incoming.source_activity_ids {
        if !existing.source_activity_ids.contains(&source_id) {
            existing.source_activity_ids.push(source_id);
        }
    }

    match (&existing.tool_call_id, incoming.tool_call_id) {
        (None, incoming) => existing.tool_call_id = incoming,
        (Some(current), Some(incoming)) if current != &incoming => existing.tool_call_id = None,
        _ => {}
    }

    match (&mut existing.patch, incoming.patch) {
        (None, incoming) => existing.patch = incoming,
        (Some(existing_patch), Some(incoming_patch)) if existing_patch != &incoming_patch => {
            existing_patch.push('\n');
            existing_patch.push_str(&incoming_patch);
        }
        _ => {}
    }
}

fn merge_status(current: ChangeStatus, incoming: ChangeStatus) -> ChangeStatus {
    match (current, incoming) {
        (ChangeStatus::Binary, _) | (_, ChangeStatus::Binary) => ChangeStatus::Binary,
        (_, ChangeStatus::Deleted) | (ChangeStatus::Deleted, ChangeStatus::Modified) => {
            ChangeStatus::Deleted
        }
        (_, ChangeStatus::Renamed) | (ChangeStatus::Renamed, ChangeStatus::Modified) => {
            ChangeStatus::Renamed
        }
        (ChangeStatus::Untracked, _) | (_, ChangeStatus::Untracked) => ChangeStatus::Untracked,
        (ChangeStatus::Added, _) | (_, ChangeStatus::Added) => ChangeStatus::Added,
        _ => ChangeStatus::Modified,
    }
}

fn merge_confidence(current: Confidence, incoming: Confidence) -> Confidence {
    if confidence_rank(incoming) < confidence_rank(current) {
        incoming
    } else {
        current
    }
}

fn confidence_rank(confidence: Confidence) -> u8 {
    match confidence {
        Confidence::BestEffort => 0,
        Confidence::High => 1,
        Confidence::Exact => 2,
    }
}

/// How long a checkout's live status list is reused before it is recomputed.
/// The session-git activity read has its own 10s stale-while-revalidate layer;
/// this one exists so several sessions working in the SAME checkout share one
/// `git status` instead of running one each.
const LIVE_STATUS_TTL: Duration = Duration::from_secs(10);

type LiveDiffSlot = Arc<Mutex<Option<(Instant, Arc<CachedDiffSnapshot>)>>>;

fn live_status_slots() -> &'static Mutex<HashMap<PathBuf, LiveDiffSlot>> {
    static SLOTS: OnceLock<Mutex<HashMap<PathBuf, LiveDiffSlot>>> = OnceLock::new();
    SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn live_target_slots() -> &'static Mutex<HashMap<(PathBuf, String), LiveDiffSlot>> {
    static SLOTS: OnceLock<Mutex<HashMap<(PathBuf, String), LiveDiffSlot>>> = OnceLock::new();
    SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Above this many cached checkouts, expired and unlocked entries are dropped
/// so a daemon that has seen many transient worktrees does not grow forever.
const LIVE_STATUS_SLOTS_MAX: usize = 64;

fn prune_live_diff_slots<K>(slots: &mut HashMap<K, LiveDiffSlot>) {
    if slots.len() <= LIVE_STATUS_SLOTS_MAX {
        return;
    }
    slots.retain(|_, slot| match slot.try_lock() {
        Ok(cached) => cached
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < LIVE_STATUS_TTL),
        // a slot another request is computing under stays put
        Err(_) => true,
    });
}

fn live_status_snapshot(repo: &Path) -> Result<Arc<CachedDiffSnapshot>> {
    let slot = {
        let mut slots = live_status_slots()
            .lock()
            .expect("live status slots poisoned");
        prune_live_diff_slots(&mut slots);
        Arc::clone(slots.entry(repo.to_path_buf()).or_default())
    };
    let mut cached = slot.lock().expect("live status slot poisoned");
    if let Some((at, snapshot)) = cached.as_ref()
        && at.elapsed() < LIVE_STATUS_TTL
    {
        return Ok(Arc::clone(snapshot));
    }
    let snapshot = Arc::new(status_snapshot(repo, false)?);
    *cached = Some((Instant::now(), Arc::clone(&snapshot)));
    Ok(snapshot)
}

fn live_target_snapshot(
    repo: &Path,
    base: &str,
    head: Option<&str>,
) -> Result<Arc<CachedDiffSnapshot>> {
    let slot = {
        let mut slots = live_target_slots()
            .lock()
            .expect("live target slots poisoned");
        prune_live_diff_slots(&mut slots);
        Arc::clone(
            slots
                .entry((
                    repo.to_path_buf(),
                    format!("{base}:{}", head.unwrap_or_default()),
                ))
                .or_default(),
        )
    };
    let mut cached = slot.lock().expect("live target slot poisoned");
    if let Some((at, snapshot)) = cached.as_ref()
        && at.elapsed() < LIVE_STATUS_TTL
    {
        return Ok(Arc::clone(snapshot));
    }
    let snapshot = Arc::new(target_diff_snapshot(repo, base, head, false)?);
    *cached = Some((Instant::now(), Arc::clone(&snapshot)));
    Ok(snapshot)
}

/// Live `git status` file list, keyed by checkout path (not by session) so N
/// sessions in one checkout run ONE status between them. The per-checkout lock
/// is held across the compute, so a concurrent burst on a cold checkout still
/// runs a single `git status`; the rest wait and reuse it. One status call plus
/// one numstat call per repo — with `patches` false (the session-git activity
/// endpoint) no per-file `git diff` runs, so a dirty checkout with many files
/// costs two git calls instead of one per file. Untracked files are listed
/// individually (`--untracked-files=all`): a caller counting "changed files"
/// must not see a brand-new directory collapse to one entry.
pub(crate) fn live_status_files(repo: &Path) -> Result<Arc<Vec<ChangeSetFile>>> {
    Ok(Arc::clone(&live_status_snapshot(repo)?.files))
}

const SCOPED_STATUS_PATH_LIMIT: usize = 64;

/// pathspec-scoped live status for shared checkouts: avoids a multi-second
/// full-repo `git status --untracked-files=all` scan when only a session's
/// touched paths can qualify.
pub(crate) fn live_status_files_for_paths(
    repo: &Path,
    paths: &BTreeSet<String>,
) -> Result<Vec<ChangeSetFile>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let cached_slot = {
        let slots = live_status_slots()
            .lock()
            .expect("live status slots poisoned");
        slots.get(repo).cloned()
    };
    if let Some(slot) = cached_slot
        && let Ok(guard) = slot.try_lock()
        && let Some((at, snapshot)) = guard.as_ref()
        && at.elapsed() < LIVE_STATUS_TTL
    {
        return Ok(snapshot
            .files
            .iter()
            .filter(|file| paths.contains(&file.path))
            .cloned()
            .collect());
    }
    if paths.len() > SCOPED_STATUS_PATH_LIMIT {
        return Ok(live_status_files(repo)?
            .iter()
            .filter(|file| paths.contains(&file.path))
            .cloned()
            .collect());
    }
    status_files_for_paths(repo, paths)
}

fn status_files_for_paths(repo: &Path, paths: &BTreeSet<String>) -> Result<Vec<ChangeSetFile>> {
    let pathspecs: Vec<String> = paths
        .iter()
        .map(|path| format!(":(literal){path}"))
        .collect();
    let mut status_args = vec![
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--",
    ];
    status_args.extend(pathspecs.iter().map(String::as_str));
    let status = git(repo, &status_args)?;
    let mut files = BTreeMap::new();
    for (path, file_status, _rename_from) in parse_status_with_renames(&status) {
        merge_change_set_file(
            &mut files,
            ChangeSetFile {
                path,
                status: file_status,
                additions: 0,
                deletions: 0,
                patch: None,
                patch_too_large: false,
                source_activity_ids: Vec::new(),
                tool_call_id: None,
                confidence: Confidence::High,
            },
        );
    }
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let has_tracked_change = files
        .values()
        .any(|file| file.status != ChangeStatus::Untracked);
    if has_tracked_change {
        let diff_base = if crate::git::head(repo).is_some() {
            Some("HEAD".to_string())
        } else {
            empty_tree_oid(repo).ok()
        };
        if let Some(base) = diff_base.as_deref() {
            let mut diff_args = vec!["diff", "-M", "--numstat", "-z", base, "--"];
            diff_args.extend(pathspecs.iter().map(String::as_str));
            let numstat = git(repo, &diff_args)?;
            for stat in parse_numstat(&numstat) {
                merge_change_set_file(
                    &mut files,
                    ChangeSetFile {
                        path: stat.path,
                        status: if stat.binary {
                            ChangeStatus::Binary
                        } else {
                            ChangeStatus::Modified
                        },
                        additions: stat.additions.unwrap_or(0),
                        deletions: stat.deletions.unwrap_or(0),
                        patch: None,
                        patch_too_large: false,
                        source_activity_ids: Vec::new(),
                        tool_call_id: None,
                        confidence: Confidence::High,
                    },
                );
            }
        }
    }
    Ok(sort_and_count_untracked(repo, files))
}

/// Drop every cached checkout status. Tests mutate a checkout and re-read
/// inside the TTL; production never needs this (the cache is the point).
#[cfg(test)]
pub(crate) fn clear_live_status_cache() {
    live_status_slots()
        .lock()
        .expect("live status slots poisoned")
        .clear();
    live_target_slots()
        .lock()
        .expect("live target slots poisoned")
        .clear();
}

pub(crate) fn invalidate_worktree_diffs(repo: &Path) {
    live_status_slots()
        .lock()
        .expect("live status slots poisoned")
        .remove(repo);
    live_target_slots()
        .lock()
        .expect("live target slots poisoned")
        .retain(|(path, _), _| path != repo);
}

fn working_tree_files(repo: &Path) -> Result<Vec<ChangeSetFile>> {
    Ok(status_snapshot(repo, true)?.files.as_ref().clone())
}

fn status_snapshot(repo: &Path, patches: bool) -> Result<CachedDiffSnapshot> {
    let status = git(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut files = BTreeMap::new();
    let mut rename_sources = HashMap::new();
    for (path, status, rename_from) in parse_status_with_renames(&status) {
        if let Some(old_path) = rename_from {
            rename_sources.insert(path.clone(), old_path);
        }
        merge_change_set_file(
            &mut files,
            ChangeSetFile {
                path,
                status,
                additions: 0,
                deletions: 0,
                patch: None,
                patch_too_large: false,
                source_activity_ids: Vec::new(),
                tool_call_id: None,
                confidence: Confidence::High,
            },
        );
    }

    let diff_base = if crate::git::head(repo).is_some() {
        Some("HEAD".to_string())
    } else if files
        .values()
        .any(|file| file.status != ChangeStatus::Untracked)
    {
        empty_tree_oid(repo).ok()
    } else {
        None
    };

    if let Some(base) = diff_base.as_deref() {
        let numstat = git(repo, &["diff", "-M", "--numstat", "-z", base, "--"])?;
        for stat in parse_numstat(&numstat) {
            let patch = if patches && !stat.binary {
                let literal_new = format!(":(literal){}", stat.path);
                let literal_old = rename_sources
                    .get(&stat.path)
                    .map(|old| format!(":(literal){old}"));
                let mut args = vec!["diff", "-M", base, "--"];
                if let Some(old) = literal_old.as_deref() {
                    args.push(old);
                }
                args.push(&literal_new);
                git(repo, &args)
                    .ok()
                    .filter(|patch| !patch.trim().is_empty() && !is_binary_diff_output(patch))
            } else {
                None
            };
            merge_change_set_file(
                &mut files,
                ChangeSetFile {
                    path: stat.path,
                    status: if stat.binary {
                        ChangeStatus::Binary
                    } else {
                        ChangeStatus::Modified
                    },
                    additions: stat.additions.unwrap_or(0),
                    deletions: stat.deletions.unwrap_or(0),
                    patch,
                    patch_too_large: false,
                    source_activity_ids: Vec::new(),
                    tool_call_id: None,
                    confidence: Confidence::High,
                },
            );
        }
    }

    if files.is_empty() {
        ensure_git_repo(repo)?;
    }

    Ok(CachedDiffSnapshot {
        files: Arc::new(sort_and_count_untracked(repo, files)),
        rename_sources,
    })
}

const MAX_UNTRACKED_LINE_COUNT_FILES: usize = 32;
const MAX_UNTRACKED_LINE_COUNT_FILE_BYTES: u64 = 512 * 1024;
const MAX_UNTRACKED_LINE_COUNT_TOTAL_BYTES: u64 = 2 * 1024 * 1024;
const MAX_UNTRACKED_PATCH_BYTES: u64 = 2 * 1024 * 1024;

// order by newest modification time first, then bound untracked line-count reads
// so giant dirty checkouts stay fast even on shared attribution cache paths.
fn sort_and_count_untracked(
    repo: &Path,
    files: BTreeMap<String, ChangeSetFile>,
) -> Vec<ChangeSetFile> {
    let mut ranked: Vec<_> = files
        .into_values()
        .map(|file| {
            let meta = std::fs::symlink_metadata(repo.join(&file.path)).ok();
            let modified = meta.as_ref().and_then(|m| m.modified().ok());
            let len = meta
                .as_ref()
                .filter(|m| m.file_type().is_file())
                .map(|m| m.len());
            (file, modified, len)
        })
        .collect();
    ranked.sort_by(|(a, a_time, _), (b, b_time, _)| {
        b_time.cmp(a_time).then_with(|| a.path.cmp(&b.path))
    });

    let mut counted = 0usize;
    let mut total_bytes = 0u64;
    for (file, _, len) in &mut ranked {
        if file.status != ChangeStatus::Untracked {
            continue;
        }
        if counted >= MAX_UNTRACKED_LINE_COUNT_FILES {
            break;
        }
        let Some(size) = *len else {
            continue;
        };
        if size == 0
            || size > MAX_UNTRACKED_LINE_COUNT_FILE_BYTES
            || total_bytes.saturating_add(size) > MAX_UNTRACKED_LINE_COUNT_TOTAL_BYTES
        {
            continue;
        }
        counted += 1;
        total_bytes = total_bytes.saturating_add(size);
        file.additions = count_untracked_lines(repo, &file.path);
    }

    ranked.into_iter().map(|(file, _, _)| file).collect()
}

fn count_untracked_lines(repo: &Path, rel_path: &str) -> u64 {
    let Ok(bytes) = std::fs::read(repo.join(rel_path)) else {
        return 0;
    };
    if bytes.is_empty() || bytes.iter().take(8192).any(|&b| b == 0) {
        return 0;
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    (newlines + usize::from(!bytes.ends_with(b"\n"))) as u64
}

fn is_file_binary(path: &Path) -> bool {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut probe = Vec::with_capacity(8192);
    if file.take(8192).read_to_end(&mut probe).is_err() {
        return false;
    }
    probe.contains(&0)
}

fn untracked_file_patch(repo: &Path, rel_path: &str) -> Result<(Option<String>, u64, bool)> {
    let full = repo.join(rel_path);
    let Ok(meta) = std::fs::symlink_metadata(&full) else {
        return Ok((None, 0, false));
    };
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Ok((None, 0, false));
    }
    if is_file_binary(&full) {
        return Ok((None, 0, true));
    }
    if meta.len() > MAX_UNTRACKED_PATCH_BYTES {
        return Ok((None, 0, false));
    }
    let out = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo)
        .args([
            "--no-optional-locks",
            "diff",
            "--no-index",
            "--",
            "/dev/null",
            rel_path,
        ])
        .output()?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        bail!(
            "git diff failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let patch = String::from_utf8_lossy(&out.stdout).into_owned();
    if is_binary_diff_output(&patch) {
        return Ok((None, 0, true));
    }
    let mut in_hunk = false;
    let additions = patch
        .lines()
        .filter(|line| {
            if line.starts_with("@@") {
                in_hunk = true;
            }
            in_hunk && line.starts_with('+')
        })
        .count() as u64;
    Ok((
        (!patch.trim().is_empty()).then_some(patch),
        additions,
        false,
    ))
}

fn ensure_git_repo(repo: &Path) -> Result<()> {
    let _ = git(repo, &["rev-parse", "--show-toplevel"])?;
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    // t-mv9nldpn-1yqd0: reads through here (changeset `status`/`diff`
    // included) must never take index.lock: a plain status rewrites
    // the index, failing a concurrent rebase's picks. the flag
    // precedes the subcommand; the env covers git children.
    let out = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo)
        .arg("--no-optional-locks")
        .args(args)
        .output()
        .with_context(|| format!("failed to spawn git {args:?}"))?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string())
}

#[derive(Debug, PartialEq, Eq)]
struct NumstatFile {
    path: String,
    additions: Option<u64>,
    deletions: Option<u64>,
    binary: bool,
}

fn parse_numstat(raw: &str) -> Vec<NumstatFile> {
    let mut out = Vec::new();
    let mut fields = raw.split_terminator('\0');
    while let Some(line) = fields.next() {
        let mut cols = line.splitn(3, '\t');
        let Some(adds) = cols.next() else { continue };
        let Some(dels) = cols.next() else { continue };
        let Some(path) = cols.next() else { continue };
        let path = if path.is_empty() {
            let Some(new) = fields.nth(1) else { break };
            new
        } else {
            path
        };
        out.push(NumstatFile {
            path: path.to_owned(),
            additions: adds.parse().ok(),
            deletions: dels.parse().ok(),
            binary: adds == "-" || dels == "-",
        });
    }
    out
}

fn parse_status_with_renames(raw: &str) -> Vec<(String, ChangeStatus, Option<String>)> {
    crate::git::porcelain_status_rows(raw)
        .map(|(code, path, source)| {
            let status = if code == "??" {
                ChangeStatus::Untracked
            } else if code.contains('R') {
                ChangeStatus::Renamed
            } else if code.contains('D') {
                ChangeStatus::Deleted
            } else if code.contains(['A', 'C']) {
                ChangeStatus::Added
            } else {
                ChangeStatus::Modified
            };
            (path.to_owned(), status, source.map(str::to_owned))
        })
        .collect()
}

fn parse_name_status_with_renames(raw: &str) -> Vec<(String, ChangeStatus, Option<String>)> {
    let mut out = Vec::new();
    let mut fields = raw.split_terminator('\0');
    while let Some(code) = fields.next() {
        let Some(first) = fields.next() else { break };
        let status = match code.as_bytes().first() {
            Some(b'R') => ChangeStatus::Renamed,
            Some(b'D') => ChangeStatus::Deleted,
            Some(b'A' | b'C') => ChangeStatus::Added,
            _ => ChangeStatus::Modified,
        };
        let path = if code.starts_with(['R', 'C']) {
            let Some(new) = fields.next() else { break };
            new
        } else {
            first
        };
        out.push((
            path.to_owned(),
            status,
            (status == ChangeStatus::Renamed).then(|| first.to_owned()),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::FileChangeKind;

    fn turn_start(turn_id: &str, ts: u64) -> Event {
        Event::TurnStart {
            ts_ms: ts,
            turn_id: turn_id.into(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
            source: "claude_hook".into(),
        }
    }

    fn turn_end(turn_id: &str, ts: u64) -> Event {
        Event::TurnEnd {
            ts_ms: ts,
            turn_id: turn_id.into(),
            status: TurnStatus::Completed,
            source: "claude_hook".into(),
            error: None,
        }
    }

    fn tool_activity(turn_id: Option<&str>, ts: u64) -> Event {
        Event::Activity {
            ts_ms: ts,
            turn_id: turn_id.map(str::to_string),
            source: "claude_hook".into(),
            confidence: Confidence::Exact,
            activity: Activity::ToolCall {
                call_id: None,
                tool: "Bash".into(),
                args_preview: "ls".into(),
                status: ToolStatus::Running,
                result: None,
            },
        }
    }

    fn file_change(turn_id: Option<&str>, path: &str, ts: u64) -> Event {
        Event::Activity {
            ts_ms: ts,
            turn_id: turn_id.map(str::to_string),
            source: "claude_tool".into(),
            confidence: Confidence::Exact,
            activity: Activity::FileChange {
                path: path.into(),
                change: FileChangeKind::Modified,
                diff: Some(format!("diff --git a/{path} b/{path}\n@@\n-old\n+new\n")),
                additions: Some(1),
                deletions: Some(1),
                tool_call_id: Some("call-1".into()),
                session_id: Some("ses".into()),
            },
        }
    }

    /// Pair events with their 1-based position, mirroring the raw JSONL line
    /// seq `events::read_all_indexed` yields for an unbroken event log.
    fn indexed(events: Vec<Event>) -> Vec<(u64, Event)> {
        events
            .into_iter()
            .enumerate()
            .map(|(i, e)| (i as u64 + 1, e))
            .collect()
    }

    fn assistant_msg(turn_id: Option<&str>, text: &str, ts: u64) -> Event {
        Event::Activity {
            ts_ms: ts,
            turn_id: turn_id.map(str::to_string),
            source: "claude_transcript".into(),
            confidence: Confidence::Exact,
            activity: Activity::AssistantMessage {
                text: text.into(),
                model: Some("claude".into()),
                effort: None,
            },
        }
    }

    fn user_msg(turn_id: Option<&str>, text: &str, message_id: Option<&str>, ts: u64) -> Event {
        Event::Activity {
            ts_ms: ts,
            turn_id: turn_id.map(str::to_string),
            source: "claude_hook".into(),
            confidence: Confidence::Exact,
            activity: Activity::UserMessage {
                text: text.into(),
                session_id: None,
                message_id: message_id.map(str::to_string),
            },
        }
    }

    #[test]
    fn timeline_preserves_event_order_and_client_send_authority() {
        // Phase 0 gate (`plans/chat-overhaul.md` §3.4): fold a fixture event
        // log and assert entries are in `seq` order with real `ts_ms`, stable
        // ids, and the snapshot covers every chat-shaped row.
        {
            let events = vec![
                turn_start("turn-1", 100),                                      // line 1
                user_msg(Some("turn-1"), "do the thing", Some("msg-abc"), 101), // line 2
                assistant_msg(Some("turn-1"), "on it", 102),                    // line 3
                tool_activity(Some("turn-1"), 103),                             // line 4
                file_change(Some("turn-1"), "src/lib.rs", 104),                 // line 5
                turn_end("turn-1", 105),                                        // line 6
            ];
            let rows = indexed(events);
            let entries = build_timeline(&rows, 0);

            // every chat-shaped row is present, in raw seq order.
            let seqs: Vec<u64> = entries.iter().map(|e| e.seq).collect();
            assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6]);
            // strictly increasing seq == ordered, no reorder.
            assert!(seqs.windows(2).all(|w| w[0] < w[1]));

            // real ts_ms, never synthesized.
            assert_eq!(
                entries.iter().map(|e| e.ts_ms).collect::<Vec<_>>(),
                vec![100, 101, 102, 103, 104, 105]
            );

            // turn markers.
            assert_eq!(entries[0].kind, TimelineKind::TurnMarker);
            assert_eq!(entries[0].marker.as_deref(), Some("user_prompt"));
            assert_eq!(entries[5].kind, TimelineKind::TurnMarker);
            assert_eq!(entries[5].marker.as_deref(), Some("completed"));

            // user message: native message_id becomes the stable id.
            assert_eq!(entries[1].role, TimelineRole::User);
            assert_eq!(entries[1].id, "msg-abc");
            assert_eq!(entries[1].text.as_deref(), Some("do the thing"));

            // assistant message keeps evt-{seq} id + model.
            assert_eq!(entries[2].role, TimelineRole::Assistant);
            assert_eq!(entries[2].id, "evt-000003");
            assert_eq!(entries[2].model.as_deref(), Some("claude"));

            // tool + file rows carry their specifics.
            assert_eq!(entries[3].kind, TimelineKind::ToolCall);
            assert_eq!(entries[3].tool.as_deref(), Some("Bash"));
            assert_eq!(entries[3].status.as_deref(), Some("running"));
            assert_eq!(entries[4].kind, TimelineKind::FileChange);
            assert_eq!(entries[4].path.as_deref(), Some("src/lib.rs"));
            assert_eq!(entries[4].change, Some(FileChangeKind::Modified));
        }

        {
            let rows = indexed(vec![
                Event::Send {
                    ts_ms: 100,
                    text: "first prompt".into(),
                    enter: true,
                    attachment_ids: Vec::new(),
                    message_id: Some("local:session:100:1".into()),
                    actor: None,
                },
                Event::Send {
                    ts_ms: 101,
                    text: "second prompt".into(),
                    enter: true,
                    attachment_ids: Vec::new(),
                    message_id: Some("local:session:101:2".into()),
                    actor: None,
                },
                // exact harness echo with a different native id.
                user_msg(None, "first prompt", Some("native-message-1"), 102),
                // a TUI may coalesce both sends into one native prompt. The
                // injection expectation assigns it the latest local id.
                user_msg(
                    None,
                    "first prompt\nsecond prompt",
                    Some("local:session:101:2"),
                    103,
                ),
                // wrapper and CLI control sends without a client row remain
                // control-plane events rather than chat messages.
                Event::Send {
                    ts_ms: 104,
                    text: "unaddressed control send".into(),
                    enter: true,
                    attachment_ids: Vec::new(),
                    message_id: None,
                    actor: None,
                },
            ]);

            let entries = build_timeline(&rows, 0);
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].id, "local:session:100:1");
            assert_eq!(entries[0].text.as_deref(), Some("first prompt"));
            assert_eq!(entries[1].id, "local:session:101:2");
            assert_eq!(entries[1].text.as_deref(), Some("second prompt"));
        }
    }

    #[test]
    fn commit_diff_keeps_each_patch_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str]| git(repo, args).unwrap();
        run(&["init", "-q"]);
        crate::test_env::isolate_git_hooks(repo);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a-type"), "regular\n").unwrap();
        std::fs::write(repo.join("old"), "rename me\n".repeat(20)).unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "seed"]);

        let renamed = "new\tname\n.txt";
        std::fs::remove_file(repo.join("a-type")).unwrap();
        std::os::unix::fs::symlink(renamed, repo.join("a-type")).unwrap();
        std::fs::rename(repo.join("old"), repo.join(renamed)).unwrap();
        std::fs::write(
            repo.join(renamed),
            format!("{}inserted\n", "rename me\n".repeat(20)),
        )
        .unwrap();
        std::fs::write(repo.join("binary"), b"\0\x01\x02").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "mixed changes"]);

        let diff = build_commit_diff(repo, "HEAD").unwrap();
        assert_eq!(diff.subject, "mixed changes");
        assert_eq!(diff.files.len(), 3);
        for (file, path, status, pathspecs) in [
            (
                &diff.files[0],
                "a-type",
                ChangeStatus::Modified,
                vec!["a-type"],
            ),
            (
                &diff.files[1],
                "binary",
                ChangeStatus::Binary,
                vec!["binary"],
            ),
            (
                &diff.files[2],
                renamed,
                ChangeStatus::Renamed,
                vec!["old", renamed],
            ),
        ] {
            assert_eq!((file.path.as_str(), file.status), (path, status));
            let mut args = vec!["show", "--format=", "--binary", "-M", "HEAD", "--"];
            args.extend(pathspecs);
            assert_eq!(file.patch, Some(run(&args)));
        }
        assert_eq!((diff.files[2].additions, diff.files[2].deletions), (1, 0));
    }

    #[test]
    fn working_tree_change_set_reads_git_status_and_patch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-q"]);
        crate::test_env::isolate_git_hooks(repo);
        run(&["config", "user.email", "t@t.test"]);
        run(&["config", "user.name", "T"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("tracked.txt"), "old\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "seed"]);
        std::fs::write(repo.join("tracked.txt"), "old\nnew\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "draft\n").unwrap();
        for (path, seconds) in [("tracked.txt", 200), ("scratch.txt", 100)] {
            std::fs::File::options()
                .write(true)
                .open(repo.join(path))
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds)),
                )
                .unwrap();
        }

        let record = SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            id: "ab-test".into(),
            machine_id: None,
            project_id: None,
            worktree_id: None,
            wrapper_pid: None,
            pid: std::process::id(),
            command: vec!["shell".into()],
            cwd: repo.display().to_string(),
            scope: "scope".into(),
            harness: crate::harness::Harness::Shell,
            kind: crate::session::SessionKind::Worker,
            headless: false,
            wrapper_protocol_version: Some(crate::session::WRAPPER_PROTOCOL_CURRENT),
            build_sha_short: Some("test-build".to_string()),
            build_dirty: false,
            agent: None,
            permissions: Some("global:test".to_string()),
            permission_override: None,
            authorization_token_hash: None,
            runner: None,
            runner_mode: None,
            runner_options: std::collections::BTreeMap::new(),
            runner_schema: None,
            agent_commands: Vec::new(),
            config_revision: None,
            launch_receipt: None,
            config_context: None,
            lifecycle_managed: false,
            roster_hidden: Some(false),
            team_run_id: None,
            parent_id: None,
            spawner_id: None,
            has_launched_worker: false,
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: crate::state::State::Running,
            input_ready_at_ms: None,
            awaiting_answer: false,
            pending_question: None,
            provider_limit_wedge: None,
            awaiting_since_ms: None,
            latest_summary: None,
            activity_status: None,
            last_action: None,
            last_action_ts_ms: None,
            last_agent_message_ts_ms: None,
            title: None,
            slug: None,
            slug_pinned: false,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: None,
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 1,
            last_state_change_ms: 1,
            socket_path: repo.join("sock"),
            pty_log_path: repo.join("pty.log"),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: repo.join("events.jsonl"),
            summary_path: repo.join("summary.md"),
            exited_at_ms: None,
            terminal_detached_at_ms: None,
            exit_code: None,
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: Default::default(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_notice_muted: false,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        };

        let set = build_working_tree_change_set(&record, &[], None).expect("change set");
        assert_eq!(
            set.files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["tracked.txt", "scratch.txt"]
        );
        assert_eq!(set.base.as_deref(), crate::git::head(repo).as_deref());
        assert_eq!(set.head.as_deref(), Some("working_tree"));
        let tracked = set
            .files
            .iter()
            .find(|file| file.path == "tracked.txt")
            .expect("tracked file");
        assert_eq!(tracked.status, ChangeStatus::Modified);
        assert_eq!(tracked.additions, 1);
        assert!(tracked.patch.as_deref().unwrap_or("").contains("+new"));
        let scratch = set
            .files
            .iter()
            .find(|file| file.path == "scratch.txt")
            .expect("untracked file");
        assert_eq!(scratch.status, ChangeStatus::Untracked);
        assert_eq!(scratch.additions, 1);
        assert!(scratch.patch.is_none());

        let metadata = worktree_change_set("test", repo, false, None).unwrap();
        assert_eq!(metadata.files.len(), 2);
        assert!(metadata.files.iter().all(|file| file.patch.is_none()));
        let metadata_scratch = metadata
            .files
            .iter()
            .find(|file| file.path == "scratch.txt")
            .expect("untracked metadata");
        assert_eq!(metadata_scratch.additions, 1);
        let tracked = worktree_change_set("test", repo, true, Some("tracked.txt")).unwrap();
        assert_eq!(tracked.files.len(), 1);
        assert!(tracked.files[0].patch.as_deref().unwrap().contains("+new"));
        let scratch = worktree_change_set("test", repo, true, Some("scratch.txt")).unwrap();
        assert_eq!(scratch.files.len(), 1);
        assert_eq!(scratch.files[0].additions, 1);
        assert!(
            scratch.files[0]
                .patch
                .as_deref()
                .unwrap()
                .contains("+draft")
        );
        assert!(worktree_change_set("test", repo, true, Some("../scratch.txt")).is_err());

        // untracked binary files are marked binary with no synthetic/base85 text patch.
        std::fs::write(repo.join("bin.dat"), b"\x7fELF\x00\x01\x02\x03").unwrap();
        clear_live_status_cache();
        let bin = worktree_change_set("test", repo, true, Some("bin.dat")).unwrap();
        assert_eq!(bin.files.len(), 1);
        assert_eq!(bin.files[0].status, ChangeStatus::Binary);
        assert!(bin.files[0].patch.is_none());

        // unborn repo: staged file later edited in working tree includes both edits.
        let unborn_dir = tempfile::tempdir().expect("unborn tempdir");
        let unborn_repo = unborn_dir.path();
        let run_unborn = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(unborn_repo)
                .args(args)
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run_unborn(&["init", "-q"]);
        crate::test_env::isolate_git_hooks(unborn_repo);
        std::fs::write(unborn_repo.join("draft.txt"), "staged\n").unwrap();
        run_unborn(&["add", "draft.txt"]);
        std::fs::write(unborn_repo.join("draft.txt"), "staged\nworking\n").unwrap();
        let unborn = worktree_change_set("test", unborn_repo, true, Some("draft.txt")).unwrap();
        assert_eq!(unborn.files.len(), 1);
        assert_eq!(unborn.files[0].additions, 2);
        let unborn_patch = unborn.files[0].patch.as_deref().unwrap_or("");
        assert!(unborn_patch.contains("+staged"));
        assert!(unborn_patch.contains("+working"));

        // branch diff against target includes committed branch edits alongside working-tree edits.
        let branch_dir = tempfile::tempdir().expect("branch tempdir");
        let branch_repo = branch_dir.path();
        let run_branch = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(branch_repo)
                .args(args)
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run_branch(&["init", "-q"]);
        crate::test_env::isolate_git_hooks(branch_repo);
        run_branch(&["config", "user.email", "t@t.test"]);
        run_branch(&["config", "user.name", "T"]);
        run_branch(&["config", "commit.gpgsign", "false"]);
        run_branch(&["checkout", "-q", "-B", "trunk"]);
        std::fs::write(branch_repo.join("tracked.txt"), "old\n").unwrap();
        std::fs::write(branch_repo.join("rename_old.txt"), "alpha\nbeta\ngamma\n").unwrap();
        run_branch(&["add", "."]);
        run_branch(&["commit", "-q", "-m", "seed"]);
        // wire refs/remotes/origin/HEAD -> origin/trunk so None target_branch resolves non-main defaults.
        run_branch(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        run_branch(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ]);
        run_branch(&["checkout", "-q", "-b", "feature/branch-diff"]);
        run_branch(&["mv", "rename_old.txt", "rename_new.txt"]);
        std::fs::write(branch_repo.join("branch.txt"), "one\ntwo\n").unwrap();
        run_branch(&["add", "branch.txt"]);
        run_branch(&["commit", "-q", "-m", "branch commit"]);
        std::fs::write(branch_repo.join("tracked.txt"), "old\nnew\n").unwrap();
        std::fs::write(branch_repo.join("scratch.txt"), "draft\n").unwrap();

        let target_meta =
            worktree_target_change_set("test", branch_repo, None, false, None, false).unwrap();
        assert!(
            target_meta
                .files
                .iter()
                .any(|file| file.path == "branch.txt" && file.additions == 2)
        );
        assert!(target_meta.files.iter().any(|file| {
            file.path == "rename_new.txt"
                && file.status == ChangeStatus::Renamed
                && file.additions == 0
                && file.deletions == 0
        }));
        assert!(
            target_meta
                .files
                .iter()
                .any(|file| file.path == "tracked.txt")
        );
        assert!(
            target_meta
                .files
                .iter()
                .any(|file| file.path == "scratch.txt")
        );
        assert!(target_meta.files.iter().all(|file| file.patch.is_none()));
        let committed =
            worktree_target_change_set("test", branch_repo, None, false, None, true).unwrap();
        assert_eq!(
            committed
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["branch.txt", "rename_new.txt"]
        );
        std::fs::write(branch_repo.join("branch.txt"), "one\ntwo\nworking-only\n").unwrap();

        let rename_patch = worktree_target_change_set(
            "test",
            branch_repo,
            None,
            true,
            Some("rename_new.txt"),
            false,
        )
        .unwrap();
        assert_eq!(rename_patch.files.len(), 1);
        let rename_text = rename_patch.files[0].patch.as_deref().unwrap_or("");
        assert!(rename_text.contains("rename from rename_old.txt"));
        assert!(rename_text.contains("rename to rename_new.txt"));
        assert!(!rename_text.contains("+alpha"));

        let branch_patch =
            worktree_target_change_set("test", branch_repo, None, true, Some("branch.txt"), true)
                .unwrap();
        assert_eq!(branch_patch.files.len(), 1);
        assert!(
            branch_patch.files[0]
                .patch
                .as_deref()
                .unwrap_or("")
                .contains("+two")
        );
        assert!(
            !branch_patch.files[0]
                .patch
                .as_ref()
                .unwrap()
                .contains("working-only")
        );
    }
}
