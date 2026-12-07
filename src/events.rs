use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::activity::Activity;
use crate::harness::Harness;
use crate::state::State;

/// Confidence that an activity row is exact ground-truth.
///
/// Per `plans/learning-checkpoints.md` design rule #4 ("confidence is
/// explicit"): native-hook / session-log / plugin sources are `Exact`;
/// the PTY parser is `BestEffort`; structured-but-derived facts (e.g.,
/// inferred from a transcript) are `High`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Exact,
    High,
    #[default]
    BestEffort,
}

fn default_source() -> String {
    "unknown".to_string()
}

// wrapper correlation identities are not optimistic app-client identities.
pub(crate) const INJECTION_MESSAGE_ID_PREFIX: &str = "tm:injection:";

/// What opened a new conversation turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnTrigger {
    UserPrompt,
    UserAnswer,
    #[serde(rename = "team_machine_send")]
    TeamMachineSend,
    Resume,
    Unknown,
}

/// How a conversation turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    Completed,
    Interrupted,
    Errored,
    Unknown,
}

/// whether the append-only event-log tail after `offset` contains the native
/// user message for `expected`. queued Claude prompts can be acknowledged long
/// after injection, so this keeps the ticker's repeated check proportional to
/// new rows instead of rereading a long-lived session's full event history.
pub(crate) fn user_message_seen_after_offset(
    path: &std::path::Path,
    harness: Harness,
    expected: &str,
    offset: u64,
) -> bool {
    user_message_timestamp_after_offset(path, harness, expected, offset).is_some()
}

pub(crate) fn user_message_timestamp_after_offset(
    path: &Path,
    harness: Harness,
    expected: &str,
    offset: u64,
) -> Option<u64> {
    let expected = if harness == Harness::Claude {
        expected.trim()
    } else {
        expected
    };
    if expected.is_empty() {
        return None;
    }
    let expected = ExpectedPrompt::new(harness, expected);
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    std::io::BufReader::new(file).lines().find_map(|line| {
        let event: Event = serde_json::from_str(&line.ok()?).ok()?;
        event_matches_user_message(&event, &expected).then(|| event.ts_ms())
    })
}

enum FastEvent<'a> {
    TurnStart {
        turn_id: std::borrow::Cow<'a, str>,
    },
    TurnEnd {
        turn_id: std::borrow::Cow<'a, str>,
    },
    Activity {
        ts_ms: u64,
        turn_id: Option<std::borrow::Cow<'a, str>>,
        activity: FastActivity<'a>,
    },
    SessionStart,
    Other,
}

enum FastActivity<'a> {
    ToolCall {
        call_id: Option<std::borrow::Cow<'a, str>>,
        tool: std::borrow::Cow<'a, str>,
        status: crate::activity::ToolStatus,
    },
    UserMessage {
        text: std::borrow::Cow<'a, str>,
        message_id: Option<std::borrow::Cow<'a, str>>,
    },
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FastEventKind {
    TurnStart,
    TurnEnd,
    Activity,
    SessionStart,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FastActivityKind {
    ToolCall,
    UserMessage,
    #[serde(other)]
    Other,
}

// borrow scalar fields and discard unused payloads instead of buffering two
// flattened enum maps. validate required fields only for their event kind.
#[derive(Clone, Copy, Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum FastEventField {
    Kind,
    TsMs,
    TurnId,
    #[serde(rename = "type")]
    ActivityType,
    CallId,
    Tool,
    Status,
    Text,
    MessageId,
    #[serde(other)]
    Other,
}

enum FastEventValue<'a> {
    Text(std::borrow::Cow<'a, str>),
    Number(u64),
    Null,
    UnitEnumMap(std::borrow::Cow<'a, str>),
    Other,
}

impl<'de> Deserialize<'de> for FastEventValue<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ValueVisitor;
        impl<'de> serde::de::Visitor<'de> for ValueVisitor {
            type Value = FastEventValue<'de>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an event field")
            }
            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                value: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(FastEventValue::Text(std::borrow::Cow::Borrowed(value)))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(FastEventValue::Text(std::borrow::Cow::Owned(
                    value.to_owned(),
                )))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(FastEventValue::Number(value))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(u64::try_from(value).map_or(FastEventValue::Other, FastEventValue::Number))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FastEventValue::Other)
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FastEventValue::Other)
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(FastEventValue::Null)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(FastEventValue::Other)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let Some(FastEventValue::Text(name)) = map.next_key::<FastEventValue>()? else {
                    return Ok(FastEventValue::Other);
                };
                let is_unit = map.next_value::<Option<serde::de::IgnoredAny>>()?.is_none();
                let mut extra = false;
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {
                    extra = true;
                }
                Ok(if is_unit && !extra {
                    FastEventValue::UnitEnumMap(name)
                } else {
                    FastEventValue::Other
                })
            }
        }
        deserializer.deserialize_any(ValueVisitor)
    }
}

struct FastEventFields<'a> {
    values: [Option<FastEventValue<'a>>; FastEventField::Other as usize],
    duplicates: u16,
}

impl<'de> Deserialize<'de> for FastEventFields<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldsVisitor;
        impl<'de> serde::de::Visitor<'de> for FieldsVisitor {
            type Value = FastEventFields<'de>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an event object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut fields = FastEventFields {
                    values: Default::default(),
                    duplicates: 0,
                };
                while let Some(field) = map.next_key::<FastEventField>()? {
                    if matches!(field, FastEventField::Other) {
                        map.next_value::<serde::de::IgnoredAny>()?;
                        continue;
                    }
                    let index = field as usize;
                    if fields.values[index].is_some() {
                        fields.duplicates |= 1 << index;
                    }
                    fields.values[index] = Some(map.next_value()?);
                }
                Ok(fields)
            }
        }
        deserializer.deserialize_map(FieldsVisitor)
    }
}

impl<'a> FastEventFields<'a> {
    fn enum_value<T: serde::de::DeserializeOwned>(&self, field: FastEventField) -> Option<T> {
        use serde::de::value::{BorrowedStrDeserializer, Error, U32Deserializer};
        if self.duplicates & (1 << field as usize) != 0 {
            return None;
        }
        match self.values[field as usize].as_ref()? {
            FastEventValue::Text(value) => {
                T::deserialize(BorrowedStrDeserializer::<Error>::new(value)).ok()
            }
            FastEventValue::Number(value) if matches!(field, FastEventField::ActivityType) => {
                T::deserialize(U32Deserializer::<Error>::new(
                    (*value).min(u32::MAX as u64) as u32
                ))
                .ok()
            }
            FastEventValue::UnitEnumMap(value) if matches!(field, FastEventField::Status) => {
                T::deserialize(BorrowedStrDeserializer::<Error>::new(value)).ok()
            }
            _ => None,
        }
    }
    fn text(&self, field: FastEventField) -> Option<&str> {
        if self.duplicates & (1 << field as usize) != 0 {
            return None;
        }
        match self.values[field as usize].as_ref()? {
            FastEventValue::Text(value) => Some(value),
            _ => None,
        }
    }
    fn take_text(&mut self, field: FastEventField) -> Option<std::borrow::Cow<'a, str>> {
        self.text(field)?;
        match self.values[field as usize].take()? {
            FastEventValue::Text(value) => Some(value),
            _ => None,
        }
    }
    fn take_optional_text(
        &mut self,
        field: FastEventField,
    ) -> Option<Option<std::borrow::Cow<'a, str>>> {
        if self.duplicates & (1 << field as usize) != 0 {
            return None;
        }
        match self.values[field as usize].take() {
            None | Some(FastEventValue::Null) => Some(None),
            Some(FastEventValue::Text(value)) => Some(Some(value)),
            _ => None,
        }
    }
    fn number(&self, field: FastEventField) -> Option<u64> {
        if self.duplicates & (1 << field as usize) != 0 {
            return None;
        }
        match self.values[field as usize].as_ref()? {
            FastEventValue::Number(value) => Some(*value),
            _ => None,
        }
    }
}

impl<'a> FastEvent<'a> {
    fn from_json(line: &'a str) -> Option<Self> {
        use FastEventField::*;
        let mut fields: FastEventFields<'_> = serde_json::from_str(line).ok()?;
        Some(match fields.enum_value::<FastEventKind>(Kind)? {
            FastEventKind::TurnStart => Self::TurnStart {
                turn_id: fields.take_text(TurnId)?,
            },
            FastEventKind::TurnEnd => Self::TurnEnd {
                turn_id: fields.take_text(TurnId)?,
            },
            FastEventKind::Activity => {
                let ts_ms = fields.number(TsMs)?;
                let turn_id = fields.take_optional_text(TurnId)?;
                let activity = match fields.enum_value::<FastActivityKind>(ActivityType)? {
                    FastActivityKind::ToolCall => {
                        let status = fields.enum_value(Status)?;
                        FastActivity::ToolCall {
                            call_id: fields.take_optional_text(CallId)?,
                            tool: fields.take_text(Tool)?,
                            status,
                        }
                    }
                    FastActivityKind::UserMessage => FastActivity::UserMessage {
                        text: fields.take_text(Text)?,
                        message_id: fields.take_optional_text(MessageId)?,
                    },
                    FastActivityKind::Other => FastActivity::Other,
                };
                Self::Activity {
                    ts_ms,
                    turn_id,
                    activity,
                }
            }
            FastEventKind::SessionStart => Self::SessionStart,
            FastEventKind::Other => Self::Other,
        })
    }
}

// update tracker with tool call activities appended after offset, and return
// the new byte offset reached. only complete newline-terminated rows are consumed;
// if the log has not grown past offset, returns offset after a stat check with zero
// file opens, seeks, or byte reads.
pub(crate) fn update_open_tools_after_offset(
    path: &std::path::Path,
    tracker: &mut crate::turns::OpenToolTracker,
    offset: u64,
) -> u64 {
    let Ok(metadata) = std::fs::metadata(path) else {
        return offset;
    };
    if metadata.len() <= offset {
        return offset;
    }
    let Ok(mut file) = File::open(path) else {
        return offset;
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return offset;
    }
    let is_batch = offset == 0;
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    let mut current_offset = offset;
    let mut new_calls = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(bytes_read) => {
                if line.ends_with('\n') {
                    current_offset += bytes_read as u64;
                    if (line.contains("\"turn_start\"")
                        || line.contains("\"turn_end\"")
                        || line.contains("\"activity\"")
                        || line.contains("\"session_start\""))
                        && let Some(event) = FastEvent::from_json(&line)
                    {
                        match event {
                            // a new harness process cannot still be running the
                            // tools of the one before it; a call its exit cut
                            // off would otherwise read as open forever and
                            // queue every send to the resumed session unsubmitted.
                            FastEvent::SessionStart => tracker.start_process(),
                            FastEvent::TurnStart { turn_id } | FastEvent::TurnEnd { turn_id } => {
                                tracker.register_turn(Some(&turn_id));
                            }
                            FastEvent::Activity {
                                ts_ms,
                                turn_id,
                                activity,
                            } => {
                                if let FastActivity::UserMessage { text, message_id } = &activity
                                    && !tracker.user_seen.admit_message(
                                        ts_ms,
                                        text,
                                        message_id.as_deref(),
                                    )
                                {
                                    continue;
                                }
                                tracker.register_turn(turn_id.as_deref());
                                if let FastActivity::ToolCall {
                                    call_id,
                                    tool,
                                    status,
                                } = activity
                                {
                                    if is_batch {
                                        tracker.push_tool_call_uncomputed(
                                            ts_ms,
                                            turn_id.as_deref(),
                                            call_id.as_deref(),
                                            &tool,
                                            status,
                                        );
                                    } else {
                                        tracker.insert_tool_call(
                                            ts_ms,
                                            turn_id.as_deref(),
                                            call_id.as_deref(),
                                            &tool,
                                            status,
                                        );
                                    }
                                    new_calls = true;
                                }
                            }
                            FastEvent::Other => {}
                        }
                    }
                } else {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if is_batch && new_calls {
        tracker.finish_batch();
    }
    current_offset
}

// snapshot of open tool calls and the log offset at which it was evaluated.
#[derive(Debug, Clone, Default)]
pub(crate) struct OpenToolSnapshot {
    pub(crate) tracker: crate::turns::OpenToolTracker,
    pub(crate) offset: u64,
}

impl OpenToolSnapshot {
    pub(crate) fn from_path(path: &std::path::Path) -> Self {
        let mut tracker = crate::turns::OpenToolTracker::new();
        let offset = update_open_tools_after_offset(path, &mut tracker, 0);
        Self { tracker, offset }
    }

    pub(crate) fn has_open(&self) -> bool {
        self.tracker.has_open()
    }

    pub(crate) fn update_from_path(&mut self, path: &std::path::Path) {
        self.offset = update_open_tools_after_offset(path, &mut self.tracker, self.offset);
    }
}

/// whether a session has had any turn: a turn start or a user message.
pub(crate) fn any_turn_seen(path: &std::path::Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return false,
            Ok(_) => {
                if matches!(
                    FastEvent::from_json(&line),
                    Some(FastEvent::TurnStart { .. })
                        | Some(FastEvent::Activity {
                            activity: FastActivity::UserMessage { .. },
                            ..
                        })
                ) {
                    return true;
                }
            }
        }
    }
}

/// whether a matching user message, turn start, or exact harness work was
/// observed after `since_ms`. a turn can start before the submission clock
/// is sampled, so later native work also proves that startup succeeded.
pub(crate) fn turn_progress_or_user_message_seen_since(
    path: &std::path::Path,
    harness: Harness,
    expected: &str,
    since_ms: u64,
) -> bool {
    let expected = expected.trim();
    if expected.is_empty() {
        return false;
    }
    let expected = ExpectedPrompt::new(harness, expected);
    read_all(path).is_ok_and(|events| {
        events.iter().any(|event| {
            if event.ts_ms() < since_ms {
                return false;
            }
            if event_matches_user_message(event, &expected) {
                return true;
            }
            match event {
                Event::TurnStart { .. } => true,
                Event::Activity {
                    confidence: Confidence::Exact,
                    activity,
                    ..
                } => match activity {
                    Activity::ToolCall { .. } | Activity::AssistantMessage { .. } => true,
                    Activity::ModelUsage { usage, .. } => usage.total_tokens() > 0,
                    _ => false,
                },
                _ => false,
            }
        })
    })
}

/// A submitted prompt, prepared once for repeated comparison against native
/// user-message rows.
struct ExpectedPrompt<'a> {
    harness: Harness,
    text: &'a str,
    /// Claude's comparison key, see [`user_message_match_text`].
    claude_key: Option<String>,
}

impl<'a> ExpectedPrompt<'a> {
    fn new(harness: Harness, text: &'a str) -> Self {
        let text = text.trim();
        Self {
            harness,
            text,
            claude_key: (harness == Harness::Claude).then(|| user_message_match_text(text)),
        }
    }
}

fn event_matches_user_message(event: &Event, expected: &ExpectedPrompt<'_>) -> bool {
    let Event::Activity {
        activity: Activity::UserMessage { text, .. },
        ..
    } = event
    else {
        return false;
    };
    let text = text.trim();
    if text == expected.text || text.starts_with(expected.text) {
        return true;
    }
    if expected.harness != Harness::Claude {
        return false;
    }
    // claude can prepend text that was already parked in its composer, so its
    // record may end with the injected prompt rather than equal it.
    let observed = user_message_match_text(text);
    expected
        .claude_key
        .as_deref()
        .is_some_and(|key| !key.is_empty() && observed.ends_with(key))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionActor {
    /// Mapped from authorization::Actor (LocalCli, HumanDevice, AgentSession, Service)
    Principal {
        actor_kind: crate::authorization::ActorKind,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Team Machine internal automation / daemon
    System {
        component: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine_id: Option<String>,
    },
    /// External OS process / kernel
    External {
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<String>,
    },
}

impl ActionActor {
    pub fn agent_session(session_id: impl Into<String>) -> Self {
        Self::agent_sender(session_id, None)
    }

    /// the session that sent a message, with its slug so a chat can name it
    /// after the session has left the live roster
    pub fn agent_sender(session_id: impl Into<String>, slug: Option<String>) -> Self {
        Self::Principal {
            actor_kind: crate::authorization::ActorKind::AgentSession,
            id: session_id.into(),
            machine_id: crate::machine::this_machine_id(),
            label: slug,
        }
    }

    pub fn system(component: impl Into<String>) -> Self {
        Self::System {
            component: component.into(),
            machine_id: crate::machine::this_machine_id(),
        }
    }

    pub fn external(source: impl Into<String>, signal: Option<String>) -> Self {
        Self::External {
            source: source.into(),
            signal,
        }
    }

    pub fn is_human(&self) -> bool {
        match self {
            Self::Principal { actor_kind, .. } => matches!(
                actor_kind,
                crate::authorization::ActorKind::LocalCli
                    | crate::authorization::ActorKind::HumanDevice
            ),
            Self::System { .. } | Self::External { .. } => false,
        }
    }

    /// whether a person stands behind this actor: a human surface, or the
    /// `daemon-client@<machine>` service the app and a terminal outside any
    /// session reach the daemon api as. agents carry their session actor,
    /// peer daemons their machine service actor, and daemon machinery a
    /// system actor.
    pub fn speaks_for_a_person(&self) -> bool {
        match self {
            Self::Principal { actor_kind, id, .. } => match actor_kind {
                crate::authorization::ActorKind::AgentSession => false,
                crate::authorization::ActorKind::Service => id.starts_with("daemon-client@"),
                crate::authorization::ActorKind::LocalCli
                | crate::authorization::ActorKind::HumanDevice => true,
            },
            Self::System { .. } | Self::External { .. } => false,
        }
    }

    pub fn display_id(&self) -> String {
        match self {
            Self::Principal { actor_kind, id, .. } => match actor_kind {
                crate::authorization::ActorKind::AgentSession => format!("session:{id}"),
                crate::authorization::ActorKind::LocalCli => format!("cli:{id}"),
                crate::authorization::ActorKind::HumanDevice => format!("device:{id}"),
                crate::authorization::ActorKind::Service => format!("service:{id}"),
            },
            Self::System { component, .. } => format!("system:{component}"),
            Self::External { source, signal } => {
                if let Some(sig) = signal {
                    format!("external:{source} signal({sig})")
                } else {
                    format!("external:{source}")
                }
            }
        }
    }

    pub fn current_or_local() -> Self {
        let now = now_ms();
        if let Ok(actor) = crate::authorization::local_actor(now) {
            return Self::from(actor);
        }
        if let Ok(session) = std::env::var("TM_SESSION")
            && !session.trim().is_empty()
        {
            return Self::Principal {
                actor_kind: crate::authorization::ActorKind::AgentSession,
                id: session,
                machine_id: crate::machine::this_machine_id(),
                label: None,
            };
        }
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| "local_user".to_string());
        Self::Principal {
            actor_kind: crate::authorization::ActorKind::LocalCli,
            id: user,
            machine_id: crate::machine::this_machine_id(),
            label: None,
        }
    }
}

impl std::fmt::Display for ActionActor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_id())
    }
}

impl From<crate::authorization::Actor> for ActionActor {
    fn from(actor: crate::authorization::Actor) -> Self {
        Self::Principal {
            actor_kind: actor.launch_kind(),
            id: actor.id,
            machine_id: actor.machine_id,
            label: None,
        }
    }
}

impl From<&crate::authorization::Actor> for ActionActor {
    fn from(actor: &crate::authorization::Actor) -> Self {
        Self::Principal {
            actor_kind: actor.launch_kind(),
            id: actor.id.clone(),
            machine_id: actor.machine_id.clone(),
            label: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionActionKind {
    Stop,
    Send,
    Answer,
    Command,
    Spawn,
    Resume,
    Respawn,
    #[serde(alias = "reparent")]
    Move,
    Detach,
    Wake,
    WakeRefused,
    Interrupt,
    Pause,
    Unpause,
    UnattributedEnd,
    Finish,
}

impl std::fmt::Display for SessionActionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stop => write!(f, "stop"),
            Self::Send => write!(f, "send"),
            Self::Answer => write!(f, "answer"),
            Self::Command => write!(f, "command"),
            Self::Spawn => write!(f, "spawn"),
            Self::Resume => write!(f, "resume"),
            Self::Respawn => write!(f, "respawn"),
            Self::Move => write!(f, "move"),
            Self::Detach => write!(f, "detach"),
            Self::Wake => write!(f, "wake"),
            Self::WakeRefused => write!(f, "wake_refused"),
            Self::Interrupt => write!(f, "interrupt"),
            Self::Pause => write!(f, "pause"),
            Self::Unpause => write!(f, "unpause"),
            Self::UnattributedEnd => write!(f, "unattributed_end"),
            Self::Finish => write!(f, "finish"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionCause {
    /// Direct command targeting this session
    Direct {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Cascaded termination from an ancestor session
    Cascade {
        ancestor_id: String,
        root_actor: ActionActor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Inactivity grace expired
    IdleTimeout { idle_duration_ms: u64 },
    /// Interactive terminal window closed and grace period expired
    TerminalClosed { grace_ms: u64 },
    /// Daemon orphan reaper cleaned up an unmanaged/dead wrapper
    OrphanReaper,
    /// OS signal delivered from outside tm
    ExternalSignal { signal: String },
    /// Natural process exit
    ProcessExit { exit_code: i32 },
    /// The session is gone and nothing recorded how. This is the stable
    /// origin of last resort: it says the origin is unknown instead of
    /// guessing daemon restart versus external signal.
    Unknown,
}

impl ActionCause {
    /// Stable entry-path labels recorded as the reason of a direct stop or
    /// interrupt when the caller has no richer diagnosis. A receipt always
    /// names where the request entered; it never invents a why.
    pub const ORIGIN_CLI_STOP: &'static str = "cli stop";
    pub const ORIGIN_API_STOP: &'static str = "daemon api stop";
    pub const ORIGIN_FEDERATED_STOP: &'static str = "federated stop";
    pub const ORIGIN_INTERNAL_STOP: &'static str = "internal stop";
    pub const ORIGIN_CLI_INTERRUPT: &'static str = "cli interrupt";
    pub const ORIGIN_API_INTERRUPT: &'static str = "daemon api interrupt";
    pub const ORIGIN_FEDERATED_INTERRUPT: &'static str = "federated interrupt";
    pub const ORIGIN_INTERNAL_INTERRUPT: &'static str = "internal interrupt";

    /// A direct stop/interrupt receipt carrying only its stable entry origin.
    pub fn direct_origin(origin: &'static str) -> Self {
        Self::Direct {
            reason: Some(origin.to_string()),
        }
    }

    /// The one canonical rendering of a receipt's reason. Every surface that
    /// explains why a session ended or was interrupted goes through here so
    /// audits read the same words everywhere.
    pub fn receipt_reason(&self) -> String {
        match self {
            Self::Direct { reason: Some(r) } => r.clone(),
            Self::Direct { reason: None } => "direct request".to_string(),
            Self::Cascade {
                ancestor_id,
                root_actor,
                reason,
            } => {
                if let Some(r) = reason {
                    format!("cascade from {ancestor_id} by {root_actor} ({r})")
                } else {
                    format!("cascade from {ancestor_id} by {root_actor}")
                }
            }
            Self::IdleTimeout { idle_duration_ms } => {
                format!("idle timeout ({}ms)", idle_duration_ms)
            }
            Self::TerminalClosed { grace_ms } => {
                format!("terminal closed (grace {}ms)", grace_ms)
            }
            Self::OrphanReaper => "orphan reaper".to_string(),
            Self::ExternalSignal { signal } => format!("external signal {signal}"),
            Self::ProcessExit { exit_code } => format!("process exit {exit_code}"),
            Self::Unknown => "origin unknown".to_string(),
        }
    }
}

impl std::fmt::Display for ActionCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.receipt_reason())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TerminationAttribution {
    pub ts_ms: u64,
    pub action: SessionActionKind,
    pub actor: ActionActor,
    pub cause: ActionCause,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

impl TerminationAttribution {
    pub fn summary(&self) -> String {
        let action = match self.action {
            SessionActionKind::Stop => "stopped".to_string(),
            SessionActionKind::UnattributedEnd => "ended".to_string(),
            SessionActionKind::WakeRefused => "wake refused".to_string(),
            SessionActionKind::Pause => "paused".to_string(),
            SessionActionKind::Unpause => "resumed".to_string(),
            _ => self.action.to_string(),
        };
        let machine = match &self.actor {
            ActionActor::Principal { machine_id, .. } | ActionActor::System { machine_id, .. } => {
                machine_id.as_deref()
            }
            ActionActor::External { .. } => None,
        };
        // a person's stop from the app reaches the daemon as its client service; name the person so
        // agents reading the receipt know it was deliberate.
        let actor = if self.is_person_stop() {
            "a person (deliberate stop)".to_string()
        } else {
            self.actor.to_string()
        };
        format!(
            "{} by {}{}: {}",
            action,
            actor,
            machine.map(|id| format!(" on {id}")).unwrap_or_default(),
            self.cause.receipt_reason()
        )
    }

    /// whether a person ended the session by stopping it directly. a stop
    /// that cascaded from an ancestor, or one the daemon made internally
    /// (respawn retiring the original, a session move), is not theirs.
    pub fn is_person_stop(&self) -> bool {
        self.action == SessionActionKind::Stop
            && matches!(&self.cause, ActionCause::Direct { reason }
                if reason.as_deref() != Some(ActionCause::ORIGIN_INTERNAL_STOP))
            && self.actor.speaks_for_a_person()
    }

    /// Honest receipt of last resort: the session is gone and its log holds
    /// no receipt and no exit event. Names the observation (gone, origin
    /// unknown) without guessing daemon restart versus external signal.
    pub fn unknown_origin(ts_ms: u64) -> Self {
        Self {
            ts_ms,
            action: SessionActionKind::UnattributedEnd,
            actor: ActionActor::External {
                source: "unknown".to_string(),
                signal: None,
            },
            cause: ActionCause::Unknown,
            detail: None,
        }
    }
}

/// Every stop/interrupt receipt a session carries: how it ended (when it
/// did) plus its most recent interrupt (which leaves the session live).
/// read through the bounded compact history by [`read_receipts`].
#[derive(Debug, Default)]
pub struct SessionReceipts {
    pub termination: Option<TerminationAttribution>,
    pub last_interrupt: Option<TerminationAttribution>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CauseHistory {
    pub recent: Vec<TerminationAttribution>,
    pub termination: Option<TerminationAttribution>,
    pub last_interrupt: Option<TerminationAttribution>,
    #[serde(default)]
    pub last_stop: Option<TerminationAttribution>,
}

impl CauseHistory {
    pub fn display_cause(&self) -> Option<&TerminationAttribution> {
        self.termination.as_ref().or_else(|| {
            self.recent
                .iter()
                .rev()
                .take_while(|receipt| receipt.action != SessionActionKind::Spawn)
                .find(|receipt| receipt.action != SessionActionKind::Wake)
        })
    }
}

impl CauseHistory {
    /// the receipts a chat prints in its timeline, oldest first and bounded:
    /// sends, answers and wake bookkeeping are the chat itself or noise.
    pub fn timeline(&self) -> Vec<&TerminationAttribution> {
        const TIMELINE_MAX: usize = 12;
        let mut receipts: Vec<&TerminationAttribution> = Vec::new();
        for receipt in self.recent.iter().chain(self.termination.as_ref()) {
            let shown = !matches!(
                receipt.action,
                SessionActionKind::Send
                    | SessionActionKind::Answer
                    | SessionActionKind::Command
                    | SessionActionKind::Wake
                    | SessionActionKind::Resume
            );
            let seen = receipts
                .iter()
                .any(|prior| prior.ts_ms == receipt.ts_ms && prior.action == receipt.action);
            if shown && !seen {
                receipts.push(receipt);
            }
        }
        receipts.sort_by_key(|receipt| receipt.ts_ms);
        receipts.split_off(receipts.len().saturating_sub(TIMELINE_MAX))
    }
}

pub(crate) fn cause_history_path(events_path: &Path) -> PathBuf {
    events_path.with_extension("causes.json")
}

pub fn read_cause_history(events_path: &Path) -> Result<Option<CauseHistory>> {
    // record_cause only renames or removes the file.
    static MEMO: crate::session::StampedMemo<
        Option<crate::session::FileVersion>,
        Option<CauseHistory>,
    > = crate::session::StampedMemo::new();
    let path = cause_history_path(events_path);
    MEMO.get_or_read(&path, crate::session::file_version(&path)?, || {
        read_cause_history_file(&path)
    })
}

fn read_cause_history_file(path: &Path) -> Result<Option<CauseHistory>> {
    match File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
            Ok(Some(serde_json::from_slice(&bytes)?))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub(crate) fn record_cause(events_path: &Path, receipt: TerminationAttribution) -> Result<()> {
    if matches!(
        receipt.action,
        SessionActionKind::Send | SessionActionKind::Answer
    ) {
        return Ok(());
    }
    // bound strings at this small diagnostic boundary; never copy command or tool payloads.
    fn bound(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => {
                let end = text
                    .char_indices()
                    .nth(192)
                    .map(|(i, _)| i)
                    .unwrap_or(text.len());
                text.truncate(end);
            }
            serde_json::Value::Object(fields) => fields.values_mut().for_each(bound),
            _ => {}
        }
    }
    let compact = |receipt: &TerminationAttribution| -> Result<TerminationAttribution> {
        let mut value = serde_json::to_value(receipt)?;
        value
            .as_object_mut()
            .expect("receipt object")
            .remove("detail");
        bound(&mut value);
        Ok(serde_json::from_value(value)?)
    };
    let receipt = compact(&receipt)?;
    let path = cause_history_path(events_path);
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let mut history = match read_cause_history_file(&path)? {
        Some(history) => history,
        None => {
            let mut receipts = if receipt.action == SessionActionKind::Spawn {
                SessionReceipts::default()
            } else {
                read_receipts(events_path)?
            };
            for prior in [&mut receipts.termination, &mut receipts.last_interrupt]
                .into_iter()
                .flatten()
            {
                *prior = compact(prior)?;
            }
            CauseHistory {
                recent: Vec::new(),
                last_stop: receipts
                    .termination
                    .as_ref()
                    .filter(|r| r.action == SessionActionKind::Stop)
                    .cloned(),
                termination: receipts.termination,
                last_interrupt: receipts.last_interrupt,
            }
        }
    };
    if matches!(receipt.action, SessionActionKind::Spawn) {
        history.termination = None;
        history.last_interrupt = None;
        history.last_stop = None;
    }
    if receipt.action == SessionActionKind::Stop {
        history.last_stop = Some(receipt.clone());
    }
    match receipt.action {
        SessionActionKind::Stop | SessionActionKind::UnattributedEnd
            if history.termination.is_none() =>
        {
            history.termination = Some(receipt.clone())
        }
        SessionActionKind::Interrupt => history.last_interrupt = Some(receipt.clone()),
        _ => {}
    }
    history.recent.push(receipt);
    if history.recent.len() > 16 {
        history.recent.remove(0);
    }
    let mut bytes = serde_json::to_vec(&history)?;
    while bytes.len() > 16 * 1024 && history.recent.len() > 1 {
        history.recent.remove(0);
        bytes = serde_json::to_vec(&history)?;
    }
    anyhow::ensure!(
        bytes.len() <= 16 * 1024,
        "session cause record exceeded its byte budget"
    );
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, path)?;
    Ok(())
}

fn attribution_of(
    ts_ms: u64,
    action: SessionActionKind,
    actor: &ActionActor,
    cause: &ActionCause,
    detail: &Option<serde_json::Value>,
) -> TerminationAttribution {
    TerminationAttribution {
        ts_ms,
        action,
        actor: actor.clone(),
        cause: cause.clone(),
        detail: detail.clone(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeActionRow {
    pub ts_ms: u64,
    pub session_id: String,
    pub action: SessionActionKind,
    pub actor: ActionActor,
    pub cause: ActionCause,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    SessionStart {
        ts_ms: u64,
        id: String,
        pid: u32,
        command: Vec<String>,
        cwd: String,
        // the earliest logs predate the scope field
        #[serde(default)]
        scope: String,
        harness: String,
    },
    State {
        ts_ms: u64,
        state: State,
        awaiting_answer: bool,
        question: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_question: Option<crate::session::PendingQuestion>,
    },
    /// Semantic activity decoded above the raw PTY stream (`remote.md` §5).
    /// Rides in the same `events.jsonl` as the state machine; the
    /// `activity` body is `type`-tagged (`tool_call` / `assistant_message`
    /// / `question`) so a consumer distinguishes them by prefix.
    ///
    /// `turn_id` / `source` / `confidence` are W1a row-level provenance
    /// fields (`plans/learning-checkpoints.md` §"schema additions").
    /// Legacy rows missing them default to `None` / `"unknown"` /
    /// `BestEffort` so consumers always see populated fields.
    Activity {
        ts_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        #[serde(default = "default_source")]
        source: String,
        #[serde(default)]
        confidence: Confidence,
        #[serde(flatten)]
        activity: Activity,
    },
    /// A new conversation turn opens. `turn_id` is team-machine-local; the
    /// `native_turn_id` (when available) is the harness's own identifier
    /// (codex `turnId`, opencode session counter, etc.).
    TurnStart {
        ts_ms: u64,
        turn_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_turn_id: Option<String>,
        trigger: TurnTrigger,
        #[serde(default = "default_source")]
        source: String,
    },
    /// A conversation turn closes.
    TurnEnd {
        ts_ms: u64,
        turn_id: String,
        status: TurnStatus,
        #[serde(default = "default_source")]
        source: String,
        /// The harness's own reason when the turn failed (`model stream idle
        /// timeout after 180000ms`), so a parent learns why, not only that.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Send {
        ts_ms: u64,
        text: String,
        enter: bool,
        /// The sender's optimistic-row identity, or a wrapper-minted injection
        /// identity when the sender supplied none. Written when bytes reached the PTY, so
        /// this row is the durable proof that *that* client message was
        /// delivered — see [`crate::control::record_injection`].
        #[serde(default)]
        message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<ActionActor>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachment_ids: Vec<String>,
    },
    /// The authoritative result for a client-identified send that did not
    /// reach the PTY immediately. Successful delivery is already represented
    /// by [`Event::Send`]; held and rejected outcomes need their own durable row
    /// so a reconnect can replay the result instead of losing an ephemeral
    /// broadcast.
    SendOutcome {
        ts_ms: u64,
        message_id: String,
        delivery: crate::delivery::SendDelivery,
    },
    Command {
        ts_ms: u64,
        text: String,
        enter: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<ActionActor>,
    },
    Answer {
        ts_ms: u64,
        text: String,
        enter: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<ActionActor>,
    },
    Summary {
        ts_ms: u64,
        path: String,
    },
    /// The interactive terminal that launched this worker went away. The
    /// wrapper and child remain reachable through Team Machine for the configured
    /// terminal-close grace period instead of being mistaken for an ordinary
    /// live/idle terminal session.
    TerminalDetached {
        ts_ms: u64,
        source: String,
    },
    /// A terminal lens attached while the close grace was active, taking
    /// ownership of the still-running session and cancelling its expiry.
    TerminalReattached {
        ts_ms: u64,
    },
    SessionEnd {
        ts_ms: u64,
        exit_code: i32,
    },
    /// Direct, cascade, or lifecycle action taken on this session.
    Action {
        ts_ms: u64,
        action: SessionActionKind,
        actor: ActionActor,
        cause: ActionCause,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<serde_json::Value>,
    },
}

impl Event {
    pub fn ts_ms(&self) -> u64 {
        match self {
            Event::SessionStart { ts_ms, .. }
            | Event::State { ts_ms, .. }
            | Event::Activity { ts_ms, .. }
            | Event::TurnStart { ts_ms, .. }
            | Event::TurnEnd { ts_ms, .. }
            | Event::Send { ts_ms, .. }
            | Event::SendOutcome { ts_ms, .. }
            | Event::Command { ts_ms, .. }
            | Event::Answer { ts_ms, .. }
            | Event::Summary { ts_ms, .. }
            | Event::TerminalDetached { ts_ms, .. }
            | Event::TerminalReattached { ts_ms }
            | Event::SessionEnd { ts_ms, .. }
            | Event::Action { ts_ms, .. } => *ts_ms,
        }
    }

    /// a message a person typed into the app (phone or desktop) or at a
    /// terminal and sent to this session. the app mints a `local:` client
    /// message id for every chat send and relays it as its daemon's
    /// `daemon-client@<machine>` service actor, and the CLI mints `local:cli:`
    /// the same way. that service actor is minted for every loopback caller
    /// holding the daemon token, so daemon automation shares it: a `tm wait`
    /// completion wake carries a daemon-minted `wait-wake:` id under it.
    /// agent mail carries an agent actor and mail relayed from a peer daemon
    /// carries that peer's machine service actor.
    pub fn is_human_send(&self) -> bool {
        match self {
            Event::Send {
                message_id: Some(id),
                actor: Some(actor),
                ..
            } => {
                if id.starts_with(INJECTION_MESSAGE_ID_PREFIX) || !actor.speaks_for_a_person() {
                    return false;
                }
                // on the shared daemon-client actor only a client-minted
                // `local:` id proves a person typed it. directly-human actors
                // (local CLI, paired device) need no such proof.
                actor.is_human() || id.starts_with("local:")
            }
            _ => false,
        }
    }

    /// whether a delivered send counts as new input for the finish grace: a
    /// person or operator typed it (app chat, terminal, paired device), or
    /// the row predates actor recording and reads as theirs. agent mail and
    /// daemon automation carry their own actor and must not cancel an
    /// explicit finish's close: the parent was notified at the mark, the
    /// finished worker has nothing left to read, and the session stays
    /// resumable (t-mv07kllo-tcq0, t-mv04ljjj-13xv0).
    pub fn counts_as_finish_grace_input(&self) -> bool {
        match self {
            Event::Send { actor, .. } => actor
                .as_ref()
                .is_none_or(|actor| actor.is_human() || self.is_human_send()),
            _ => false,
        }
    }

    /// True when this row proves the session actually did something: a turn
    /// opened or closed, someone directed a prompt at it, a summary landed, or
    /// the harness reported substantive activity.
    ///
    /// Everything else is the wrapper's own bookkeeping. Session start/end,
    /// state transitions, actions, and terminal attach/detach happen to every session
    /// that ever launched, and a question or a quota refusal is the harness
    /// declining to start rather than work it did. A session whose whole log is
    /// those rows produced nothing.
    pub fn records_work(&self) -> bool {
        match self {
            Event::TurnStart { .. }
            | Event::TurnEnd { .. }
            | Event::Send { .. }
            | Event::SendOutcome { .. }
            | Event::Command { .. }
            | Event::Answer { .. }
            | Event::Summary { .. } => true,
            Event::Activity { activity, .. } => match activity {
                Activity::ToolCall { .. }
                | Activity::AssistantMessage { .. }
                | Activity::ModelUsage { .. }
                | Activity::UserMessage { .. }
                | Activity::FileChange { .. }
                | Activity::SessionDiff { .. } => true,
                Activity::Question { .. } | Activity::AccountQuotaRefusal { .. } => false,
            },
            Event::SessionStart { .. }
            | Event::State { .. }
            | Event::TerminalDetached { .. }
            | Event::TerminalReattached { .. }
            | Event::SessionEnd { .. }
            | Event::Action { .. } => false,
        }
    }
}

/// Sliding-window dedup for `user_message` activity rows.
///
/// The same logical prompt is observed by several capture sources — an
/// Team Machine injection (`send`/`command`/`answer`), the claude
/// `UserPromptSubmit` hook, the claude transcript tail, codex's session
/// log, the PTY parser — and each would otherwise land its own
/// `user_message` row, rendering the prompt 2-3× in every consumer
/// (timeline, turns, summaries). keyed on trimmed text: a sighting within
/// [`UserMessageDedup::WINDOW_MS`] of the previous one is suppressed, and
/// every sighting (kept or suppressed) refreshes the clock so a trailing
/// transcript burst minutes later still collapses. A genuinely re-typed
/// identical prompt without a client identity inside the window is also
/// suppressed. client-identified messages stay distinct while still seeding
/// the text window that collapses their later hook/transcript copies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserMessageDedup {
    last_seen: HashMap<String, u64>,
}

impl UserMessageDedup {
    pub const WINDOW_MS: u64 = 10 * 60 * 1000;

    pub(crate) fn retained_bytes(&self) -> usize {
        self.last_seen.capacity() * std::mem::size_of::<(String, u64)>()
            + self.last_seen.keys().map(String::capacity).sum::<usize>()
    }

    /// Returns true when this sighting should be kept, false when it is a
    /// duplicate of one seen inside the window. Refreshes the window on
    /// every call.
    pub fn admit(&mut self, ts_ms: u64, text: &str) -> bool {
        let key = text.trim();
        if key.is_empty() {
            return true;
        }
        let prev = self.last_seen.insert(key.to_string(), ts_ms);
        match prev {
            Some(last) => ts_ms.saturating_sub(last) >= Self::WINDOW_MS,
            None => true,
        }
    }

    /// preserve distinct client-identified sends while still teaching the text
    /// window to suppress a later capture-source copy of either prompt.
    pub fn admit_message(&mut self, ts_ms: u64, text: &str, message_id: Option<&str>) -> bool {
        let Some(message_id) = message_id.filter(|id| id.starts_with("local:")) else {
            return self.admit(ts_ms, text);
        };
        let identity_key = format!("\0client:{message_id}");
        let previous_identity = self.last_seen.insert(identity_key, ts_ms);
        let _ = self.admit(ts_ms, text);
        match previous_identity {
            Some(last) => ts_ms.saturating_sub(last) >= Self::WINDOW_MS,
            None => true,
        }
    }

    /// collapse capture-source copies inside one native turn while allowing a
    /// later turn to submit the same text immediately.
    fn admit_observation(&mut self, ts_ms: u64, text: &str, turn_id: Option<&str>) -> bool {
        let Some(turn_id) = turn_id.filter(|turn_id| !turn_id.is_empty()) else {
            return self.admit(ts_ms, text);
        };
        let text = text.trim();
        if text.is_empty() {
            return true;
        }
        let turn_key = format!("\0turn:{turn_id}\0{text}");
        let previous = self.last_seen.insert(turn_key, ts_ms);
        let _ = self.admit(ts_ms, text);
        match previous {
            Some(last) => ts_ms.saturating_sub(last) >= Self::WINDOW_MS,
            None => true,
        }
    }
}

#[derive(Clone)]
pub struct EventLog {
    path: PathBuf,
    file: Arc<Mutex<std::fs::File>>,
    _history_lock: Option<Arc<File>>,
    /// Machine that owns this log. Stamped onto every row as a sibling
    /// `machine_id` key so a remote consumer can attribute the event.
    machine_id: Option<String>,
    /// Write-time backstop against the same prompt landing twice from two
    /// capture sources (see [`UserMessageDedup`]). Shared across clones so
    /// every writer in the session process funnels through one window.
    user_seen: Arc<Mutex<UserMessageDedup>>,
    /// client identities waiting for a harness-native user-message sighting.
    /// a send reaches this queue immediately before native delivery, then the
    /// hook/session-log observation consumes it and becomes the durable row.
    pending_user_messages: Arc<Mutex<VecDeque<ExpectedUserMessage>>>,
    /// whether this wrapper actually installed a native activity transport.
    /// Harness kind alone is insufficient because custom non-agent commands can
    /// deliberately run under a Claude/Codex profile without installing one.
    native_user_message_capture: Arc<AtomicBool>,
    /// Stable identities of control-delivered messages. The wrapper checks
    /// this bounded in-memory index before touching the PTY, while the compact
    /// append-only file makes the index survive a wrapper restart.
    delivery_receipts: Arc<Mutex<DeliveryReceipts>>,
}

/// Outcome of [`EventLog::claim_delivery`].
pub enum DeliveryClaim {
    /// This route owns the identity until the guard drops.
    Claimed(DeliveryGuard),
    /// A receipt already exists: the identity reached the harness.
    Delivered,
    /// Another route claimed the identity and has not receipted it yet.
    InFlight,
}

/// Holds an identity's in-flight claim; dropping it releases the claim. A
/// receipt recorded while the guard is alive makes the release a no-op.
pub struct DeliveryGuard {
    tracked: Option<(Arc<Mutex<DeliveryReceipts>>, String)>,
}

impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        if let Some((receipts, hash)) = self.tracked.take()
            && let Ok(mut receipts) = receipts.lock()
        {
            receipts.in_flight.remove(&hash);
        }
    }
}

#[derive(Clone)]
struct ExpectedUserMessage {
    message_id: String,
    observed_text: String,
    text: String,
    match_text: String,
    actor: Option<ActionActor>,
    created_at_ms: u64,
}

const MAX_EXPECTED_USER_MESSAGES: usize = 600;
// agy takes a prompt sent mid-turn only when that turn ends, which can be hours.
const EXPECTED_USER_MESSAGE_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// The comparison key for a submitted prompt and Claude's record of it.
///
/// Claude does not record the bytes it was given. A pasted path to an existing
/// image file becomes an attachment: the path text disappears and an
/// `[Image #N]` placeholder is prepended. The pasted text is also reflowed, so
/// blank lines, indentation and line wraps come back changed. Both sides drop
/// image paths, placeholders and all whitespace before comparing. Without this a
/// mail body that mentions `/tmp/still.png` on its own line never matches its
/// own delivery, and the nudge re-pastes it forever. Claude also records a
/// paste inside `<pasted_content id="…">` tags, one pair per chunk when it splits
/// a long burst, so the tags are dropped too.
fn user_message_match_text(text: &str) -> String {
    static PASTED_CONTENT_TAG: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"</?pasted_content(?:\s+id="[^"]*")?>"#).expect("pasted content tag regex")
    });
    static STAGED_IMAGE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"(?i)(\[image\s+\d+\])\s+\S+\.(?:avif|bmp|gif|heic|heif|jpe?g|png|tiff?|webp)(?:[?#]\S*)?",
        )
        .expect("staged image regex")
    });
    static IMAGE_PATH: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)[^\s`'"()\[\]<>]+\.(?:avif|bmp|gif|heic|heif|jpe?g|png|tiff?|webp)\b"#)
            .expect("image path regex")
    });
    static CLAUDE_IMAGE_PLACEHOLDER: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)\[image\s+#\d+\]").expect("claude image placeholder regex")
    });

    let without_tags = PASTED_CONTENT_TAG.replace_all(text, "");
    let without_staged = STAGED_IMAGE.replace_all(&without_tags, "$1");
    let without_paths = IMAGE_PATH.replace_all(&without_staged, "");
    let without_placeholders = CLAUDE_IMAGE_PLACEHOLDER.replace_all(&without_paths, "");
    without_placeholders
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

/// Durable "already delivered this exact message" index, keyed by the sender's
/// `client_message_id`.
///
/// This replaces re-parsing the whole event log per send. That old check
/// (`events::read_all` on every `safe_send`) grew with session length: a
/// long-lived session's log reaches multiple megabytes, and every retryable
/// send paid a full read-and-parse of it just to answer one membership
/// question. Here the answer is a `HashSet` hit, and the only file work is a
/// 65-byte append on an actual delivery.
struct DeliveryReceipts {
    hashes: HashSet<String>,
    /// identities some route has claimed and is writing (or has written and
    /// is awaiting the harness's acknowledgement for) but has not yet
    /// receipted. A second route sees this instead of writing the same
    /// identity again. Memory only: a wrapper restart ends every claim.
    in_flight: HashSet<String>,
    file: File,
}

fn delivery_receipt_hashes(existing: &str) -> HashSet<String> {
    // a `-<hash>` line withdraws a receipt (see `revoke_delivery`); lines
    // replay in order so a later receipt of the same identity stands.
    let mut hashes: HashSet<String> = HashSet::new();
    for line in existing.lines() {
        let (withdrawn, hash) = match line.strip_prefix('-') {
            Some(hash) => (true, hash),
            None => (false, line),
        };
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        if withdrawn {
            hashes.remove(hash);
        } else {
            hashes.insert(hash.to_string());
        }
    }

    hashes
}

pub(crate) fn recorded_delivery_hashes(events_path: &Path) -> Result<HashSet<String>> {
    let path = events_path.with_extension("delivery-receipts");
    match std::fs::read_to_string(&path) {
        Ok(contents) => Ok(delivery_receipt_hashes(&contents)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

impl DeliveryReceipts {
    fn open(events_path: &std::path::Path) -> Result<Self> {
        let path = events_path.with_extension("delivery-receipts");
        let existing = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        let mut hashes = delivery_receipt_hashes(&existing);

        // One-time migration for a session whose log predates this file. The
        // same identity already lives in its user-message rows, so seed the
        // compact index once here rather than reparsing that log per send.
        if existing.is_empty()
            && let Ok(bytes) = std::fs::read(events_path)
        {
            for line in String::from_utf8_lossy(&bytes).lines() {
                let Ok(Event::Activity {
                    activity:
                        Activity::UserMessage {
                            message_id: Some(message_id),
                            ..
                        },
                    ..
                }) = serde_json::from_str::<Event>(line)
                else {
                    continue;
                };
                if !message_id.is_empty() {
                    hashes.insert(crate::federation::sha256_hex(message_id.as_bytes()));
                }
            }
        }

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        if existing.is_empty() {
            let mut seeded = hashes.iter().cloned().collect::<Vec<_>>();
            seeded.sort();
            let seeded = if seeded.is_empty() {
                "v1\n".to_string()
            } else {
                format!("v1\n{}\n", seeded.join("\n"))
            };
            file.write_all(seeded.as_bytes())
                .with_context(|| format!("failed to seed {}", path.display()))?;
            file.flush()
                .with_context(|| format!("failed to flush {}", path.display()))?;
        }
        Ok(Self {
            hashes,
            in_flight: HashSet::new(),
            file,
        })
    }
}

impl EventLog {
    pub fn create(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let history_lock = lock_history(&path, false)?;
        if !path.try_exists()? {
            crate::artifacts::restore_retained_events(&path)?;
            crate::retention::register_session_log(&path)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let delivery_receipts = DeliveryReceipts::open(&path)?;
        Ok(EventLog {
            path: path.clone(),
            file: Arc::new(Mutex::new(file)),
            _history_lock: history_lock.map(Arc::new),
            machine_id: crate::machine::this_machine_id(),
            user_seen: Arc::new(Mutex::new(UserMessageDedup::default())),
            pending_user_messages: Arc::new(Mutex::new(VecDeque::new())),
            native_user_message_capture: Arc::new(AtomicBool::new(false)),
            delivery_receipts: Arc::new(Mutex::new(delivery_receipts)),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session_id(&self) -> Option<String> {
        let name = self.path.file_name()?.to_str()?;
        let id = name
            .strip_suffix(".events.jsonl")
            .or_else(|| name.strip_suffix(".events"))
            .unwrap_or(name);
        if id.is_empty() {
            None
        } else {
            Some(id.to_string())
        }
    }

    pub fn set_native_user_message_capture(&self, active: bool) {
        self.native_user_message_capture
            .store(active, Ordering::Release);
    }

    pub fn has_native_user_message_capture(&self) -> bool {
        self.native_user_message_capture.load(Ordering::Acquire)
    }

    /// associate the next matching harness-native prompt with the client's
    /// optimistic message identity. registration happens immediately before
    /// delivery, so server acknowledgement alone never creates a chat row.
    pub fn expect_user_message(&self, message_id: &str, text: &str) {
        self.expect_user_message_as(message_id, text, text);
    }

    /// Match the exact text submitted to the harness while storing the text the
    /// harness actually received. Held mail uses this to remove its transport
    /// envelope and retain the truncated payload that entered the prompt.
    pub fn expect_user_message_as(&self, message_id: &str, observed_text: &str, text: &str) {
        self.expect_user_message_at(message_id, observed_text, text, None, now_ms());
    }

    /// Variant of [`Self::expect_user_message_as`] that also carries the agent
    /// sender so the very first persisted event carries sender attribution
    /// before the harness echo can render as an unattributed human bubble.
    pub fn expect_user_message_as_from(
        &self,
        message_id: &str,
        observed_text: &str,
        text: &str,
        actor: Option<ActionActor>,
    ) {
        self.expect_user_message_at(message_id, observed_text, text, actor, now_ms());
    }

    fn expect_user_message_at(
        &self,
        message_id: &str,
        observed_text: &str,
        text: &str,
        actor: Option<ActionActor>,
        created_at_ms: u64,
    ) {
        let observed_text = observed_text.trim();
        let text = text.trim();
        if message_id.is_empty() || observed_text.is_empty() || text.is_empty() {
            return;
        }
        let mut pending = self
            .pending_user_messages
            .lock()
            .expect("pending user message lock poisoned");
        pending.retain(|message| message.message_id != message_id);
        pending.push_back(ExpectedUserMessage {
            message_id: message_id.to_string(),
            observed_text: observed_text.to_string(),
            text: text.to_string(),
            match_text: user_message_match_text(observed_text),
            actor,
            created_at_ms,
        });
        while pending.len() > MAX_EXPECTED_USER_MESSAGES {
            pending.pop_front();
        }
    }

    /// remove an expectation when native delivery fails before the harness can
    /// accept the prompt.
    pub fn cancel_expected_user_message(&self, message_id: &str) {
        if message_id.is_empty() {
            return;
        }
        self.pending_user_messages
            .lock()
            .expect("pending user message lock poisoned")
            .retain(|message| message.message_id != message_id);
    }

    fn take_expected_user_message_at(
        &self,
        observed: &str,
        observed_at_ms: u64,
    ) -> Option<ExpectedUserMessage> {
        let observed = observed.trim();
        let mut pending = self
            .pending_user_messages
            .lock()
            .expect("pending user message lock poisoned");
        pending.retain(|message| {
            observed_at_ms.saturating_sub(message.created_at_ms) <= EXPECTED_USER_MESSAGE_TTL_MS
        });
        let observed_match = user_message_match_text(observed);
        let index = pending.iter().position(|message| {
            observed == message.observed_text
                || observed
                    .strip_suffix(&message.observed_text)
                    .is_some_and(|prefix| prefix.chars().last().is_some_and(char::is_whitespace))
                || observed_match == message.match_text
        })?;
        pending.remove(index)
    }

    /// Has this exact `client_message_id` already been delivered into the PTY?
    /// O(1) against the in-memory index; see [`DeliveryReceipts`].
    pub fn delivery_was_recorded(&self, message_id: &str) -> bool {
        if message_id.is_empty() {
            return false;
        }
        let hash = crate::federation::sha256_hex(message_id.as_bytes());
        self.delivery_receipts
            .lock()
            .expect("delivery receipt lock poisoned")
            .hashes
            .contains(&hash)
    }

    /// Record that `message_id` reached the PTY. Appends only on the first
    /// sighting, so a retried send costs nothing after the first delivery.
    pub fn record_delivery(&self, message_id: &str) -> Result<()> {
        if message_id.is_empty() {
            return Ok(());
        }
        let hash = crate::federation::sha256_hex(message_id.as_bytes());
        let mut receipts = self
            .delivery_receipts
            .lock()
            .expect("delivery receipt lock poisoned");
        receipts.in_flight.remove(&hash);
        if !receipts.hashes.insert(hash.clone()) {
            return Ok(());
        }
        let line = format!("{hash}\n");
        receipts
            .file
            .write_all(line.as_bytes())
            .context("failed to append delivery receipt")?;
        receipts
            .file
            .flush()
            .context("failed to flush delivery receipt")
    }

    /// Withdraw a receipt whose text was cleared from the composer before the
    /// harness started a turn for it. The sender was told it is safe to
    /// resend, and a held copy of the same identity must still be delivered.
    pub fn revoke_delivery(&self, message_id: &str) {
        if message_id.is_empty() {
            return;
        }
        let hash = crate::federation::sha256_hex(message_id.as_bytes());
        let mut receipts = self
            .delivery_receipts
            .lock()
            .expect("delivery receipt lock poisoned");
        if !receipts.hashes.remove(&hash) {
            return;
        }
        let line = format!("-{hash}\n");
        if let Err(error) = receipts
            .file
            .write_all(line.as_bytes())
            .and_then(|()| receipts.file.flush())
        {
            crate::note!("failed to persist delivery receipt withdrawal: {error:#}");
        }
    }

    /// The one admission point for writing a client identity to the harness.
    /// Every route (a direct control send, the idle mail nudge draining a held
    /// row, the codex relay) claims here before its bytes leave, so two routes
    /// carrying one identity cannot both write it: the first gets the guard and
    /// the second learns whether the identity is already delivered or still in
    /// flight. A claim is released when its guard drops unless the delivery was
    /// receipted first, so a failed attempt never blocks a genuine retry.
    pub fn claim_delivery(&self, message_id: &str) -> DeliveryClaim {
        if message_id.is_empty() {
            return DeliveryClaim::Claimed(DeliveryGuard { tracked: None });
        }
        let hash = crate::federation::sha256_hex(message_id.as_bytes());
        let mut receipts = self
            .delivery_receipts
            .lock()
            .expect("delivery receipt lock poisoned");
        if receipts.hashes.contains(&hash) {
            return DeliveryClaim::Delivered;
        }
        if !receipts.in_flight.insert(hash.clone()) {
            return DeliveryClaim::InFlight;
        }
        DeliveryClaim::Claimed(DeliveryGuard {
            tracked: Some((Arc::clone(&self.delivery_receipts), hash)),
        })
    }

    pub fn write(&self, event: &Event) -> Result<()> {
        let admitted_user_message = match event {
            Event::Activity {
                ts_ms,
                turn_id,
                activity: Activity::UserMessage { text, .. },
                ..
            } => self
                .user_seen
                .lock()
                .expect("user message dedup poisoned")
                .admit_observation(*ts_ms, text, turn_id.as_deref()),
            _ => true,
        };
        if !admitted_user_message {
            return Ok(());
        }
        let expected_message = match event {
            Event::Activity {
                activity: Activity::UserMessage { text, .. },
                ..
            } => self.take_expected_user_message_at(text, now_ms()),
            _ => None,
        };
        let rewritten = expected_message.as_ref().map(|expected| {
            let mut rewritten = event.clone();
            if let Event::Activity {
                activity:
                    Activity::UserMessage {
                        text,
                        message_id: native_message_id,
                        ..
                    },
                ..
            } = &mut rewritten
            {
                *text = expected.text.clone();
                *native_message_id = Some(expected.message_id.clone());
            }
            rewritten
        });
        let event = rewritten.as_ref().unwrap_or(event);
        // One atomic write. When expected held mail carries an agent sender,
        // emit its attributed `Event::Send` immediately ahead of the stripped
        // harness echo and stamp `sender` on the echo so neither Zero's first
        // fold nor live WebSocket streaming renders it as a human bubble.
        let expected_actor = expected_message
            .as_ref()
            .and_then(|expected| expected.actor.as_ref());
        let mut line = String::new();
        if let (Some(expected), Some(actor)) = (expected_message.as_ref(), expected_actor) {
            let send = Event::Send {
                ts_ms: event.ts_ms(),
                text: expected.text.clone(),
                enter: true,
                message_id: Some(expected.message_id.clone()),
                actor: Some(actor.clone()),
                attachment_ids: crate::share::staged_attachment_ids(&expected.text),
            };
            line.push_str(&self.encode(&send)?);
            line.push('\n');
        }
        line.push_str(&encode_with_metadata(
            event,
            self.machine_id.as_deref(),
            expected_actor,
        )?);
        line.push('\n');
        let mut file = self.file.lock().expect("event log poisoned");
        file.write_all(line.as_bytes())
            .context("failed to write event")?;
        file.flush().context("failed to flush event log")?;
        Ok(())
    }

    /// Serialize an event row, stamping a sibling `machine_id` key when
    /// this machine's identity is known. The event enum itself stays
    /// unchanged — `machine_id` rides alongside the `kind`-tagged body.
    fn encode(&self, event: &Event) -> Result<String> {
        encode_with_machine(event, self.machine_id.as_deref())
    }
}

pub(crate) fn lock_history(path: &Path, exclusive: bool) -> Result<Option<File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    if !path.starts_with(crate::paths::state_dir()?.join("scopes")) {
        return Ok(None);
    }
    let lock_path = path.with_extension("history.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .with_context(|| format!("open history lock {}", lock_path.display()))?;
    let operation = if exclusive {
        libc::LOCK_EX | libc::LOCK_NB
    } else {
        libc::LOCK_SH
    };
    if unsafe { libc::flock(file.as_raw_fd(), operation) } != 0 {
        let error = std::io::Error::last_os_error();
        if exclusive && error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(error).context("lock session history");
    }
    Ok(Some(file))
}

/// Append a daemon-owned event without opening the wrapper's delivery-receipt
/// index. Outcome rows never deliver PTY bytes, so reading that index here would
/// add work without protecting any delivery invariant.
pub fn append(path: &Path, event: &Event) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let _history_lock = lock_history(path, false)?;
    if !path.try_exists()? {
        crate::artifacts::restore_retained_events(path)?;
        crate::retention::register_session_log(path)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let machine_id = crate::machine::this_machine_id();
    let mut line = encode_with_machine(event, machine_id.as_deref())?;
    line.push('\n');
    file.write_all(line.as_bytes())
        .context("failed to write event")?;
    file.flush().context("failed to flush event log")
}

/// redacts text the harness or its tools produced, leaving every identity,
/// linkage, discriminator, source and path field exact. user-authored text
/// (send, command, answer, user messages) is delivery identity that receipts
/// and echo matching compare byte for byte, so those rows are never changed.
/// returns None when the event carries no harness text.
fn redact_harness_text(event: &Event) -> Option<Event> {
    use crate::redaction::redact;
    let redact_opt = |text: &mut Option<String>| {
        if let Some(text) = text {
            *text = redact(text);
        }
    };
    let redact_question =
        |prompt: &mut String, options: &mut Option<Vec<crate::activity::QuestionOption>>| {
            *prompt = redact(prompt);
            for option in options.iter_mut().flatten() {
                option.label = redact(&option.label);
                redact_opt(&mut option.description);
            }
        };
    let mut event = event.clone();
    match &mut event {
        Event::State {
            question,
            pending_question,
            ..
        } => {
            redact_opt(question);
            if let Some(question) = pending_question {
                redact_question(&mut question.prompt, &mut question.options);
            }
        }
        Event::TurnEnd { error, .. } => redact_opt(error),
        Event::Activity { activity, .. } => match activity {
            Activity::ToolCall {
                args_preview,
                result,
                ..
            } => {
                *args_preview = redact(args_preview);
                if let Some(crate::activity::ToolResult::Error { message, .. }) = result {
                    redact_opt(message);
                }
            }
            Activity::AssistantMessage { text, .. } => *text = redact(text),
            Activity::Question {
                prompt, options, ..
            } => redact_question(prompt, options),
            Activity::FileChange { diff, .. } => redact_opt(diff),
            Activity::AccountQuotaRefusal { message } => *message = redact(message),
            Activity::UserMessage { .. }
            | Activity::ModelUsage { .. }
            | Activity::SessionDiff { .. } => return None,
        },
        _ => return None,
    }
    Some(event)
}

fn encode_with_machine(event: &Event, machine_id: Option<&str>) -> Result<String> {
    encode_with_metadata(event, machine_id, None)
}

fn encode_with_metadata(
    event: &Event,
    machine_id: Option<&str>,
    sender: Option<&ActionActor>,
) -> Result<String> {
    let redacted = redact_harness_text(event);
    let mut value = serde_json::to_value(redacted.as_ref().unwrap_or(event))
        .context("failed to serialize event")?;
    if let Some(object) = value.as_object_mut() {
        if let Some(machine_id) = machine_id {
            object.insert(
                "machine_id".to_string(),
                serde_json::Value::String(machine_id.to_string()),
            );
        }
        if let Some(sender) = sender {
            object.insert(
                "sender".to_string(),
                serde_json::to_value(sender).context("failed to serialize event sender")?,
            );
        }
    }
    serde_json::to_string(&value).context("failed to encode event row")
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before unix epoch")
        .as_millis() as u64
}

/// Read every well-formed event row, **silently skipping** rows whose
/// `kind` this build does not recognize.
///
/// Forward-compat (per `plans/learning-checkpoints.md` rule "keep
/// `read_all` lenient — unknown `kind` → skip, don't error"): a future
/// Team Machine writer may emit new event variants; an older reader must
/// not crash on them.
pub fn read_all(path: &std::path::Path) -> Result<Vec<Event>> {
    read_all_with(path, false)
}

pub(crate) fn read_all_required(path: &std::path::Path) -> Result<Vec<Event>> {
    read_all_with(path, true)
}

fn read_all_with(path: &Path, require_recovery_events: bool) -> Result<Vec<Event>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if !require_recovery_events && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    let mut out = Vec::new();
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .with_context(|| format!("failed to read {}", path.display()))?
            == 0
        {
            break;
        }
        let line = String::from_utf8_lossy(&line);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(event) = decode_log_event(&line, path, require_recovery_events)? {
            out.push(event);
        }
    }
    Ok(out)
}

fn decode_log_event(
    line: &str,
    path: &Path,
    require_recovery_events: bool,
) -> Result<Option<Event>> {
    if let Ok(event) = serde_json::from_str(line) {
        return Ok(Some(event));
    }
    let value: serde_json::Value = serde_json::from_str(line)
        .with_context(|| format!("malformed event (not JSON) in {}", path.display()))?;
    let Some(kind) = value.get("kind").and_then(serde_json::Value::as_str) else {
        anyhow::bail!("malformed event (missing kind) in {}", path.display());
    };
    if require_recovery_events
        && matches!(kind, "action" | "session_start" | "session_end" | "state")
    {
        anyhow::bail!("malformed recovery event in {}", path.display());
    }
    Ok(None)
}

/// One event log's decoded rows, kept so the next read decodes only what was
/// appended since. `end_offset` ends at a newline: a row still being written
/// waits for the read after its newline lands.
struct SharedLog {
    file_id: (u64, u64),
    end_offset: u64,
    end_seq: u64,
    events: Arc<Vec<Event>>,
    last_read: Instant,
}

impl SharedLog {
    fn empty(now: Instant) -> Self {
        Self {
            file_id: (0, 0),
            end_offset: 0,
            end_seq: 0,
            events: Arc::new(Vec::new()),
            last_read: now,
        }
    }

    fn cached_bytes(&self) -> u64 {
        self.end_offset.saturating_add(
            (std::mem::size_of::<Self>() + self.events.capacity() * std::mem::size_of::<Event>())
                as u64,
        )
    }
}

static SHARED_LOGS: std::sync::LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<SharedLog>>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    static PEEK_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// run `f` with [`read_all_shared`] reading as a peek: it reuses a log another
/// reader keeps resident but neither adds one nor extends its idle window.
/// recurring maintenance passes poll every session's whole log on a period
/// shorter than [`SHARED_LOG_IDLE`]; as ordinary readers they kept every
/// polled log decoded for as long as the session lived.
pub fn with_peek_reads<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PEEK_READS.set(self.0);
        }
    }
    let _restore = Restore(PEEK_READS.replace(true));
    f()
}

/// a log nobody has read for this long is dropped so the cache holds only
/// sessions someone is looking at. a decoded log is ~1.3x its file, so a
/// longer window keeps every briefly inspected session resident.
const SHARED_LOG_IDLE: Duration = Duration::from_secs(60);
const SHARED_LOG_CACHE_BYTES: u64 = 128 * 1024 * 1024;

/// release idle logs and keep the most recently read logs within the budget.
pub fn trim_shared_logs() {
    let now = Instant::now();
    let mut logs = SHARED_LOGS.lock().unwrap_or_else(|e| e.into_inner());
    let mut cached_bytes = 0_u64;
    logs.retain(|_, log| {
        log.try_lock().map_or(true, |log| {
            let bytes = log.cached_bytes();
            if now.saturating_duration_since(log.last_read) >= SHARED_LOG_IDLE
                || bytes > SHARED_LOG_CACHE_BYTES
            {
                return false;
            }
            cached_bytes = cached_bytes.saturating_add(bytes);
            true
        })
    });
    if cached_bytes > SHARED_LOG_CACHE_BYTES {
        let mut oldest: Vec<_> = logs
            .iter()
            .filter_map(|(path, log)| {
                let log = log.try_lock().ok()?;
                Some((log.last_read, log.cached_bytes(), path.clone()))
            })
            .collect();
        oldest.sort_unstable();
        for (_, bytes, path) in oldest {
            logs.remove(&path);
            cached_bytes = cached_bytes.saturating_sub(bytes);
            if cached_bytes <= SHARED_LOG_CACHE_BYTES {
                break;
            }
        }
    }
}

/// [`read_all`] for long-lived readers that re-read the same log: the session
/// view, send dedup, and delivery state. Event logs are append-only, so a
/// repeat read decodes only the rows appended since the last one instead of
/// the whole lifetime of the session (a respawned-in-place coordinator's log
/// reaches tens of megabytes). A replaced or shortened file (new inode, or
/// smaller than what was already decoded) is decoded from the start.
pub fn read_all_shared(path: &Path) -> Result<Arc<Vec<Event>>> {
    use std::os::unix::fs::MetadataExt;
    let now = Instant::now();
    trim_shared_logs();
    let peek = PEEK_READS.get();
    let entry = {
        let mut logs = SHARED_LOGS.lock().unwrap_or_else(|e| e.into_inner());
        if peek {
            logs.get(path).cloned()
        } else {
            Some(
                logs.entry(path.to_path_buf())
                    .or_insert_with(|| Arc::new(Mutex::new(SharedLog::empty(now))))
                    .clone(),
            )
        }
    };
    // a peek never creates an entry: a log nobody else reads is decoded for
    // this call and released with it.
    let Some(entry) = entry else {
        return read_all(path).map(Arc::new);
    };
    let mut log = entry.lock().unwrap_or_else(|e| e.into_inner());
    if !peek {
        log.last_read = now;
    }
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            *log = SharedLog::empty(now);
            return Ok(log.events.clone());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to stat {}", path.display()));
        }
    };
    let file_id = (metadata.dev(), metadata.ino());
    if file_id != log.file_id || metadata.len() < log.end_offset {
        *log = SharedLog::empty(now);
        log.file_id = file_id;
    }
    if metadata.len() == log.end_offset {
        return Ok(log.events.clone());
    }
    // a failed decode leaves the cached rows and cursor as they were, so the
    // next read reports the same malformed row instead of skipping it.
    let suffix = read_indexed_suffix(path, log.end_offset, log.end_seq)?;
    Arc::make_mut(&mut log.events).extend(suffix.events.into_iter().map(|(_, event)| event));
    log.end_offset = suffix.end_offset;
    log.end_seq = suffix.end_seq;
    let events = log.events.clone();
    drop(log);
    trim_shared_logs();
    Ok(events)
}

/// Read every well-formed event paired with its raw 1-based JSONL line
/// number — the same cursor `last_seq` and `/source?kind=activity` use.
///
/// Blank lines and unknown-`kind` rows are skipped for the returned event
/// but still advance the line counter, so a returned `seq` joins back to
/// `/source?kind=activity&from_seq=seq` and to checkpoint/fork `event_seq`
/// exactly. Forward-compat matches `read_all`: unknown `kind` → skip,
/// missing `kind` → error.
pub fn read_all_indexed(path: &std::path::Path) -> Result<Vec<(u64, Event)>> {
    read_all_indexed_before(path, None).map(|(events, _)| events)
}

pub(crate) fn read_all_indexed_before(
    path: &std::path::Path,
    deadline: Option<Instant>,
) -> Result<(Vec<(u64, Event)>, bool)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), false));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok((out, true));
        }
        let seq = idx as u64 + 1;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Event>(line) {
            Ok(event) => out.push((seq, event)),
            Err(_) => {
                let value: serde_json::Value = serde_json::from_str(line)
                    .with_context(|| format!("malformed event (not JSON) in {}", path.display()))?;
                if value
                    .get("kind")
                    .and_then(serde_json::Value::as_str)
                    .is_none()
                {
                    return Err(anyhow::anyhow!(
                        "malformed event (missing kind) in {}",
                        path.display()
                    ));
                }
                // Unknown `kind` — skip the row, the line counter already advanced.
            }
        }
    }
    Ok((out, false))
}

/// Lenient sibling of [`read_all_indexed`] for the search-index rebuild: a row
/// that parses as neither an `Event` nor a kind-carrying object is skipped
/// and counted instead of failing the whole session. Indexing must never void
/// millions of documents over one torn line — garbage has no searchable
/// content, so skipping it keeps the corpus-complete flag honest (the chunks
/// log already reads this way). Returns the skipped line count so the caller
/// can keep the damage visible in the log. Seqs advance per physical line
/// exactly like the strict read, so cursors keep joining back to line numbers.
pub fn read_all_indexed_lenient(path: &std::path::Path) -> Result<(Vec<(u64, Event)>, usize)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), 0));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    let mut skipped = 0usize;
    for (idx, line) in text.lines().enumerate() {
        let seq = idx as u64 + 1;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Event>(line) {
            Ok(event) => out.push((seq, event)),
            Err(_) => {
                let kinded = serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("kind")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string)
                    })
                    .is_some();
                if !kinded {
                    skipped += 1;
                }
                // Unknown `kind` and garbage alike: skip the row, the line
                // counter already advanced.
            }
        }
    }
    Ok((out, skipped))
}

/// a complete-newline snapshot of an append-only event-log suffix.
///
/// `end_offset` and `end_seq` describe exactly the bytes parsed here. A writer
/// may append after the initial metadata read; those later bytes remain beyond
/// this cursor and are picked up by the next call.
pub(crate) struct IndexedEventSuffix {
    pub(crate) events: Vec<(u64, Event)>,
    pub(crate) end_offset: u64,
    pub(crate) end_seq: u64,
}

/// decode complete JSONL rows after a previously committed byte/line cursor.
///
/// The cursor must sit at a newline boundary. Only complete rows advance it,
/// so observing a concurrent partial append cannot make the mirror skip bytes
/// on its next pass.
pub(crate) fn read_indexed_suffix(
    path: &std::path::Path,
    offset: u64,
    seq: u64,
) -> Result<IndexedEventSuffix> {
    let mut events = Vec::new();
    let (end_offset, end_seq) = visit_indexed_suffix(path, offset, seq, |seq, event, _| {
        events.push((seq, event));
    })?;
    Ok(IndexedEventSuffix {
        events,
        end_offset,
        end_seq,
    })
}

pub(crate) fn visit_indexed_suffix(
    path: &Path,
    offset: u64,
    seq: u64,
    mut visit: impl FnMut(u64, Event, usize),
) -> Result<(u64, u64)> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((0, 0));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to open {}", path.display()));
        }
    };
    let target_len = file
        .metadata()
        .with_context(|| format!("failed to stat {}", path.display()))?
        .len();
    if target_len < offset {
        anyhow::bail!(
            "event log {} shrank behind cursor {offset} to {target_len} bytes",
            path.display()
        );
    }
    if offset > 0 {
        file.seek(SeekFrom::Start(offset - 1))
            .with_context(|| format!("failed to seek {}", path.display()))?;
        let mut boundary = [0u8; 1];
        file.read_exact(&mut boundary)
            .with_context(|| format!("failed to read {}", path.display()))?;
        if boundary[0] != b'\n' {
            anyhow::bail!(
                "event log cursor {offset} is not at a newline boundary in {}",
                path.display()
            );
        }
    }
    file.seek(SeekFrom::Start(offset))
        .with_context(|| format!("failed to seek {}", path.display()))?;
    let mut reader = std::io::BufReader::new(file.take(target_len - offset));
    let mut line = Vec::new();
    let mut end_offset = offset;
    let mut end_seq = seq;
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .with_context(|| format!("failed to read {}", path.display()))?;
        if line.last() != Some(&b'\n') {
            break;
        }
        end_offset += read as u64;
        end_seq += 1;
        line.pop();
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if let Some(event) = decode_log_event(&String::from_utf8_lossy(&line), path, false)? {
            visit(end_seq, event, read);
        }
    }
    if reader.get_ref().limit() != 0 {
        anyhow::bail!("event log {} shrank during the read", path.display());
    }
    Ok((end_offset, end_seq))
}

/// Read a bounded tail of an event log through a cursor captured by the live
/// file tailer. A nonzero `end_seq` must describe the same newline-terminated
/// boundary as `end_offset` and keeps absolute raw line sequences. Passing zero
/// assigns tail-local sequences without counting the omitted prefix. Both bytes
/// retained and lines decoded are hard bounded.
pub fn read_indexed_tail_through(
    path: &std::path::Path,
    end_offset: u64,
    end_seq: u64,
    max_lines: usize,
    max_bytes: u64,
) -> Result<Vec<(u64, Event)>> {
    if end_offset == 0 || max_lines == 0 || max_bytes == 0 {
        return Ok(Vec::new());
    }
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to open {}", path.display()));
        }
    };
    let file_len = file
        .metadata()
        .with_context(|| format!("failed to stat {}", path.display()))?
        .len();
    let end = end_offset.min(file_len);
    let start = end.saturating_sub(max_bytes);
    let read_start = start.saturating_sub(1);
    file.seek(SeekFrom::Start(read_start))
        .with_context(|| format!("failed to seek {}", path.display()))?;
    let mut bytes = vec![0; (end - read_start) as usize];
    file.read_exact(&mut bytes)
        .with_context(|| format!("failed to read {}", path.display()))?;

    let body_start = if start == 0 {
        0
    } else if bytes.first() == Some(&b'\n') {
        1
    } else {
        bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|index| index + 1)
            .unwrap_or(bytes.len())
    };
    let complete_end = bytes.last() == Some(&b'\n');
    let mut lines = bytes[body_start..]
        .split(|byte| *byte == b'\n')
        .collect::<Vec<_>>();
    if lines.last().is_some_and(|line| line.is_empty()) || !complete_end {
        lines.pop();
    }
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
    }
    let first_seq = if end_seq == 0 {
        1
    } else {
        end_seq.saturating_sub(lines.len() as u64).saturating_add(1)
    };
    let mut out = Vec::new();
    for (index, line) in lines.into_iter().enumerate() {
        let seq = first_seq + index as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let text = String::from_utf8_lossy(line);
        match serde_json::from_str::<Event>(&text) {
            Ok(event) => out.push((seq, event)),
            Err(_) => {
                let value: serde_json::Value = serde_json::from_str(&text)
                    .with_context(|| format!("malformed event (not JSON) in {}", path.display()))?;
                if value
                    .get("kind")
                    .and_then(serde_json::Value::as_str)
                    .is_none()
                {
                    return Err(anyhow::anyhow!(
                        "malformed event (missing kind) in {}",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(out)
}

/// how long after a person's last app message a session counts as mid
/// conversation with them: an agent may not finish itself in that window and
/// a finish sweep never closes it.
pub const HUMAN_CONVERSATION_MS: u64 = 2 * 60 * 60 * 1000;

/// the newest person-typed app message (see [`Event::is_human_send`]) newer
/// than `since_ms`, or `None`. `Err` only when the log is unreadable.
pub fn human_send_since(path: &Path, since_ms: u64) -> Result<Option<u64>> {
    let mut found = None;
    scan_back_since(path, since_ms, |event| {
        if event.is_human_send() && event.ts_ms() > since_ms {
            found = Some(event.ts_ms());
            return true;
        }
        false
    })?;
    Ok(found)
}

/// walk an event log newest first, in chunks, until `matches` returns true or
/// a row at or older than `stop_at` appears. `Ok(true)` when it matched. a
/// torn or unknown row (the harness appending mid-read) is skipped, and a
/// missing file reads as no rows. callers on hot paths use this so a long log
/// is never parsed whole.
pub fn scan_back_since(
    path: &Path,
    stop_at: u64,
    mut matches: impl FnMut(&Event) -> bool,
) -> Result<bool> {
    const CHUNK_BYTES: u64 = 64 * 1024;
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to open {}", path.display()));
        }
    };
    let mut end = file.metadata()?.len();
    // the head of a row split across the previous chunk boundary
    let mut carry = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(CHUNK_BYTES);
        let mut chunk = vec![0; (end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&carry);
        let first_row = if start == 0 {
            0
        } else {
            match chunk.iter().position(|byte| *byte == b'\n') {
                Some(index) => index + 1,
                None => {
                    carry = chunk;
                    end = start;
                    continue;
                }
            }
        };
        for row in chunk[first_row..].rsplit(|byte| *byte == b'\n') {
            let Ok(event) = serde_json::from_slice::<Event>(row) else {
                continue;
            };
            if event.ts_ms() <= stop_at {
                return Ok(false);
            }
            if matches(&event) {
                return Ok(true);
            }
        }
        carry = chunk[..first_row].to_vec();
        end = start;
    }
    Ok(false)
}

/// return the last 1-based row sequence in an `events.jsonl` file.
///
/// the daemon and `/source?kind=activity` treat the JSONL row index as
/// `event_seq`; this helper exposes the same cursor without decoding rows.
/// blank rows still occupy sequence positions because the on-wire cursor is a
/// line index, not a count of recognized event variants.
pub fn last_seq(path: &std::path::Path) -> Result<u64> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to open {}", path.display()));
        }
    };
    let mut count = 0;
    for line in std::io::BufReader::new(file).lines() {
        line.with_context(|| format!("failed to read {}", path.display()))?;
        count += 1;
    }
    Ok(count)
}

pub fn append_scope_action(scope: &str, row: &ScopeActionRow) -> Result<()> {
    let scope_dir = match crate::paths::scope_dir(scope) {
        Ok(dir) => dir,
        Err(error) => {
            crate::tm_eprintln!("failed to resolve scope dir for action log: {error:#}");
            return Ok(());
        }
    };
    let path = scope_dir.join("actions.jsonl");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let mut line = serde_json::to_string(row)?;
    line.push('\n');
    file.write_all(line.as_bytes())?;
    file.flush()?;
    Ok(())
}

/// every launch path records its spawn once the start row is on disk.
pub fn record_spawn(
    record: &crate::session::SessionRecord,
    launch_actor: &crate::authorization::Actor,
    harness: &str,
) {
    // separate actor resolution (a config refresh when no session launched
    // us) from the action append so a stall names which of the two never
    // finished.
    crate::note!("phase record_spawn_actor");
    let actor = ActionActor::from(launch_actor);
    crate::note!("phase record_spawn_action");
    let _ = record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        SessionActionKind::Spawn,
        actor,
        ActionCause::Direct { reason: None },
        Some(serde_json::json!({
            "command": record.command,
            "cwd": record.cwd,
            "harness": harness,
            "tier_authority": record.tier_authority,
        })),
    );
}

pub fn record_action(
    session_id: &str,
    scope: &str,
    events_path: &Path,
    action: SessionActionKind,
    actor: ActionActor,
    cause: ActionCause,
    detail: Option<serde_json::Value>,
) -> Result<()> {
    let ts_ms = now_ms();
    let receipt = attribution_of(ts_ms, action, &actor, &cause, &detail);
    let event = Event::Action {
        ts_ms,
        action,
        actor: actor.clone(),
        cause: cause.clone(),
        detail: detail.clone(),
    };
    append(events_path, &event)?;
    // the log row above is authoritative; the sidecar is a cache of it. a failed
    // write drops the sidecar so readers rebuild from the log, never a stale end.
    if let Err(error) = record_cause(events_path, receipt) {
        crate::tm_eprintln!("failed to record cause for {session_id}: {error:#}");
        let _ = std::fs::remove_file(events_path.with_extension("causes.json"));
    }
    let row = ScopeActionRow {
        ts_ms,
        session_id: session_id.to_string(),
        action,
        actor,
        cause,
        detail,
    };
    if let Err(e) = append_scope_action(scope, &row) {
        crate::tm_eprintln!("failed to write scope action log for {session_id}: {e:#}");
    }
    Ok(())
}

pub fn read_termination_attribution(events_path: &Path) -> Result<Option<TerminationAttribution>> {
    Ok(read_receipts(events_path)?.termination)
}

pub fn read_stop_attribution(events_path: &Path) -> Result<Option<TerminationAttribution>> {
    if let Some(history) = read_cause_history(events_path)? {
        return Ok(history.last_stop);
    }
    Ok(read_receipts(events_path)?
        .termination
        .filter(|r| r.action == SessionActionKind::Stop))
}

/// read the compact history, or a bounded legacy tail when no history exists.
pub fn read_receipts(events_path: &Path) -> Result<SessionReceipts> {
    if let Some(history) = read_cause_history(events_path)? {
        return Ok(SessionReceipts {
            termination: history.termination,
            last_interrupt: history.last_interrupt,
        });
    }
    let end = match std::fs::metadata(events_path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SessionReceipts::default());
        }
        Err(error) => return Err(error.into()),
    };
    let tail = read_indexed_tail_through(events_path, end, 0, 256, 64 * 1024)?;
    Ok(receipts_from_events(
        &tail.into_iter().map(|(_, event)| event).collect::<Vec<_>>(),
    ))
}

/// Pure receipt scan over already-loaded events, so callers holding the log
/// (the daemon session view) pay no second read.
pub fn receipts_from_events(events: &[Event]) -> SessionReceipts {
    let mut receipts = SessionReceipts::default();
    let mut session_end: Option<(u64, i32)> = None;
    for event in events {
        match event {
            Event::SessionStart { .. } => {
                receipts = SessionReceipts::default();
                session_end = None;
            }
            Event::Action {
                ts_ms,
                action,
                actor,
                cause,
                detail,
            } if matches!(
                action,
                SessionActionKind::Stop | SessionActionKind::UnattributedEnd
            ) =>
            {
                receipts.termination = Some(attribution_of(*ts_ms, *action, actor, cause, detail));
            }
            Event::Action {
                ts_ms,
                action: SessionActionKind::Interrupt,
                actor,
                cause,
                detail,
            } => {
                receipts.last_interrupt = Some(attribution_of(
                    *ts_ms,
                    SessionActionKind::Interrupt,
                    actor,
                    cause,
                    detail,
                ));
            }
            Event::SessionEnd { ts_ms, exit_code } => {
                session_end = Some((*ts_ms, *exit_code));
            }
            _ => {}
        }
    }
    if receipts.termination.is_none()
        && let Some((ts_ms, exit_code)) = session_end
    {
        // Fallback: derive an honest receipt from the observed exit. The
        // actor is the outside process world, never a stop principal, so an
        // ordinary exit can never present a false stop actor.
        receipts.termination = Some(TerminationAttribution {
            ts_ms,
            action: SessionActionKind::UnattributedEnd,
            actor: ActionActor::External {
                source: "process_exit".to_string(),
                signal: None,
            },
            cause: ActionCause::ProcessExit { exit_code },
            detail: None,
        });
    }
    receipts
}

pub fn read_actions(events_path: &Path) -> Result<Vec<TerminationAttribution>> {
    let events = read_all(events_path)?;
    let mut actions = Vec::new();
    for event in events {
        if let Event::Action {
            ts_ms,
            action,
            actor,
            cause,
            detail,
        } = event
        {
            actions.push(TerminationAttribution {
                ts_ms,
                action,
                actor,
                cause,
                detail,
            });
        }
    }
    Ok(actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn termination_receipts_preserve_the_action_when_history_is_damaged() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let path = home.path().join("session.events.jsonl");
            std::fs::write(path.with_extension("causes.json"), "{not json").unwrap();
            let actor = ActionActor::external("test", None);
            record_action(
                "s1",
                "scope",
                &path,
                SessionActionKind::Stop,
                actor,
                ActionCause::Direct {
                    reason: Some("stop".into()),
                },
                None,
            )
            .unwrap();
            let stop = read_termination_attribution(&path).unwrap().unwrap();
            assert_eq!(stop.action, SessionActionKind::Stop);
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let events_path = dir.path().join("events.jsonl");

            // 1. Initially empty
            assert!(
                read_termination_attribution(&events_path)
                    .unwrap()
                    .is_none()
            );

            // 2. Record a Spawn action
            record_action(
                "test-session",
                "default",
                &events_path,
                SessionActionKind::Spawn,
                ActionActor::agent_session("coordinator"),
                ActionCause::Direct {
                    reason: Some("subagent spawn".into()),
                },
                None,
            )
            .unwrap();

            // Still no termination attribution
            assert!(
                read_termination_attribution(&events_path)
                    .unwrap()
                    .is_none()
            );

            // 3. Record a Stop action with cascade cause
            record_action(
                "test-session",
                "default",
                &events_path,
                SessionActionKind::Stop,
                ActionActor::agent_session("coordinator"),
                ActionCause::Cascade {
                    ancestor_id: "p41234".into(),
                    root_actor: ActionActor::agent_session("coordinator-opus"),
                    reason: Some("cascade stop".into()),
                },
                None,
            )
            .unwrap();

            let term = read_termination_attribution(&events_path)
                .unwrap()
                .expect("termination attribution");
            assert_eq!(term.action, SessionActionKind::Stop);
            match term.cause {
                ActionCause::Cascade {
                    ancestor_id,
                    root_actor,
                    reason,
                } => {
                    assert_eq!(ancestor_id, "p41234");
                    assert_eq!(root_actor.display_id(), "session:coordinator-opus");
                    assert_eq!(reason.as_deref(), Some("cascade stop"));
                }
                other => panic!("expected Cascade cause, got {other:?}"),
            }

            let actions = read_actions(&events_path).unwrap();
            assert_eq!(actions.len(), 2);
            assert_eq!(actions[0].action, SessionActionKind::Spawn);
            assert_eq!(actions[1].action, SessionActionKind::Stop);
        }
    }

    #[test]
    fn event_receipts_preserve_human_attribution_through_recovery() {
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.events.jsonl");
            let actor = ActionActor::Principal {
                actor_kind: crate::authorization::ActorKind::HumanDevice,
                id: "phone-1".into(),
                machine_id: Some("machine-1".into()),
                label: None,
            };
            let receipt = |action, reason: &str| TerminationAttribution {
                ts_ms: 1,
                action,
                actor: actor.clone(),
                cause: ActionCause::Direct {
                    reason: Some(reason.into()),
                },
                detail: Some(serde_json::json!({"payload": "x".repeat(100_000)})),
            };
            append(
                &path,
                &Event::Action {
                    ts_ms: 0,
                    action: SessionActionKind::Stop,
                    actor: actor.clone(),
                    cause: ActionCause::Direct {
                        reason: Some("legacy reason ".repeat(100)),
                    },
                    detail: Some(serde_json::json!({"payload": "x".repeat(20_000)})),
                },
            )
            .unwrap();
            record_cause(
                &path,
                receipt(SessionActionKind::WakeRefused, "session ended"),
            )
            .unwrap();
            let legacy = read_receipts(&path).unwrap().termination.unwrap();
            assert!(legacy.detail.is_none());
            assert_eq!(legacy.cause.receipt_reason().chars().count(), 192);
            record_cause(&path, receipt(SessionActionKind::Spawn, "launch")).unwrap();
            let stopped = receipt(SessionActionKind::Stop, "finished from mobile");
            record_cause(&path, stopped.clone()).unwrap();
            std::fs::write(&path, "unreadable transcript\n").unwrap();
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    let path = &path;
                    let refused = receipt(SessionActionKind::WakeRefused, &"é".repeat(500));
                    scope.spawn(move || {
                        for _ in 0..10 {
                            record_cause(path, refused.clone()).unwrap();
                        }
                    });
                }
            });
            let history = read_cause_history(&path).unwrap().unwrap();
            assert_eq!(history.recent.len(), 16);
            assert!(history.recent.iter().all(|r| r.detail.is_none()));
            assert_eq!(
                read_receipts(&path).unwrap().termination.unwrap().actor,
                actor
            );
            assert_eq!(history.termination.unwrap().cause, stopped.cause);
            let bytes = std::fs::metadata(path.with_extension("causes.json"))
                .unwrap()
                .len();
            assert!(bytes <= 16 * 1024);
            eprintln!("bounded lifecycle history: {bytes} bytes after 42 changes");
            record_cause(&path, receipt(SessionActionKind::Spawn, "new run")).unwrap();
            assert!(read_receipts(&path).unwrap().termination.is_none());
            record_cause(
                &path,
                receipt(SessionActionKind::UnattributedEnd, "provider exit"),
            )
            .unwrap();
            record_cause(
                &path,
                receipt(SessionActionKind::Resume, "resume requested"),
            )
            .unwrap();
            assert_eq!(
                read_receipts(&path)
                    .unwrap()
                    .termination
                    .unwrap()
                    .cause
                    .receipt_reason(),
                "provider exit"
            );
            record_cause(&path, receipt(SessionActionKind::Stop, "stay stopped")).unwrap();
            assert_eq!(
                read_termination_attribution(&path)
                    .unwrap()
                    .unwrap()
                    .cause
                    .receipt_reason(),
                "provider exit"
            );
            assert_eq!(
                read_stop_attribution(&path)
                    .unwrap()
                    .unwrap()
                    .cause
                    .receipt_reason(),
                "stay stopped"
            );
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("events.jsonl");
            let row = |ts: u64, id: &str, kind: &str, actor: &str| {
                format!(
                    "{{\"kind\":\"send\",\"ts_ms\":{ts},\"text\":\"x\",\"enter\":true,\"message_id\":{id},\"actor\":{{\"kind\":\"principal\",\"actor_kind\":\"{kind}\",\"id\":\"{actor}\",\"machine_id\":\"m\"}}}}\n"
                )
            };
            // a tm wait notice (no id), agent mail (agent actor) and agent mail a
            // peer daemon relayed (that peer's machine service actor) are not a person.
            // neither is a wait completion wake: it shares the app's daemon-client
            // actor but carries a daemon-minted wait-wake: id, not a local: one.
            let machinery = row(100, "null", "service", "daemon-client@m")
                + &row(200, "\"local:cli:m:1\"", "agent_session", "r1")
                + &row(250, "\"remote:mc-peer:1\"", "service", "mc-peer")
                + &row(
                    275,
                    "\"wait-wake:w-810fba:275\"",
                    "service",
                    "daemon-client@m",
                );
            std::fs::write(&path, &machinery).unwrap();
            assert_eq!(human_send_since(&path, 0).unwrap(), None);
            // an app chat send is, until it falls out of the window.
            std::fs::write(
                &path,
                machinery + &row(300, "\"local:s:300:1\"", "service", "daemon-client@m"),
            )
            .unwrap();
            assert_eq!(human_send_since(&path, 0).unwrap(), Some(300));
            assert_eq!(human_send_since(&path, 300).unwrap(), None);
            assert_eq!(
                human_send_since(&dir.path().join("missing"), 0).unwrap(),
                None
            );
        }

        // Receipts survive a wrapper restart, and a log written before this index
        // existed is migrated once rather than rescanned per send.
        {
            let home = tempfile::tempdir().expect("tempdir");
            let path = home.path().join("receipts.events.jsonl");

            // a legacy log: the identity lives only in a user-message row.
            std::fs::write(
                &path,
                format!(
                    "{}\nnot json at all\n",
                    serde_json::to_string(&Event::Activity {
                        ts_ms: 1,
                        turn_id: None,
                        source: "test".to_string(),
                        confidence: Confidence::Exact,
                        activity: Activity::UserMessage {
                            text: "legacy".to_string(),
                            session_id: None,
                            message_id: Some("legacy-id".to_string()),
                        },
                    })
                    .unwrap()
                ),
            )
            .expect("seed legacy log");

            let log = EventLog::create(path.clone()).expect("event log");
            assert!(
                log.delivery_was_recorded("legacy-id"),
                "a torn row must not stop the legacy migration"
            );
            assert!(!log.delivery_was_recorded("new-id"));
            log.record_delivery("new-id").expect("record receipt");

            // restart: a fresh handle reads the compact file, not the event log.
            let reopened = EventLog::create(path).expect("reopen event log");
            assert!(reopened.delivery_was_recorded("legacy-id"));
            assert!(reopened.delivery_was_recorded("new-id"));
            assert!(!reopened.delivery_was_recorded(""));
        }

        // t-mv6e0gco-cki0: a stop from the user's app reached the owner as a federated stop
        // by `daemon-client@<his machine>`, and nothing read it as his.
        {
            let stop = |actor: ActionActor, origin: &'static str| TerminationAttribution {
                ts_ms: 1,
                action: SessionActionKind::Stop,
                actor,
                cause: ActionCause::direct_origin(origin),
                detail: None,
            };
            let service = |id: &str| ActionActor::Principal {
                actor_kind: crate::authorization::ActorKind::Service,
                id: id.to_string(),
                machine_id: None,
                label: None,
            };
            let app = || service("daemon-client@mc-demo00000008");
            assert!(stop(app(), ActionCause::ORIGIN_FEDERATED_STOP).is_person_stop());
            assert!(stop(app(), ActionCause::ORIGIN_API_STOP).is_person_stop());
            let terminal = ActionActor::Principal {
                actor_kind: crate::authorization::ActorKind::LocalCli,
                id: "n8".to_string(),
                machine_id: None,
                label: None,
            };
            assert!(stop(terminal, ActionCause::ORIGIN_CLI_STOP).is_person_stop());

            assert!(!stop(app(), ActionCause::ORIGIN_INTERNAL_STOP).is_person_stop());
            assert!(
                !stop(
                    ActionActor::agent_session("r89486"),
                    ActionCause::ORIGIN_CLI_STOP
                )
                .is_person_stop()
            );
            assert!(
                !stop(
                    service("machine@mc-demo00000001"),
                    ActionCause::ORIGIN_FEDERATED_STOP
                )
                .is_person_stop()
            );
            assert!(
                !stop(
                    ActionActor::system("agent_reconciler"),
                    ActionCause::ORIGIN_API_STOP
                )
                .is_person_stop()
            );
            let mut cascaded = stop(app(), ActionCause::ORIGIN_API_STOP);
            cascaded.cause = ActionCause::Cascade {
                ancestor_id: "r89486".to_string(),
                root_actor: app(),
                reason: None,
            };
            assert!(!cascaded.is_person_stop());
            let mut interrupted = stop(app(), ActionCause::ORIGIN_API_STOP);
            interrupted.action = SessionActionKind::Interrupt;
            assert!(!interrupted.is_person_stop());
        }
    }

    #[test]
    fn event_log_keeps_concurrent_rows_and_original_cause() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("shared.events.jsonl");
            let first = r#"{"kind":"send","ts_ms":1,"text":"first","enter":true}"#;
            let second = r#"{"kind":"answer","ts_ms":2,"text":"second","enter":true}"#;
            let third = r#"{"kind":"command","ts_ms":3,"text":"third","enter":true}"#;
            std::fs::write(&path, format!("{first}\n")).expect("write first");
            assert_eq!(read_all_shared(&path).expect("first read").len(), 1);

            // a row mid-write stays out until its newline lands, then joins the
            // rows already decoded in file order.
            let split = second.len() / 2;
            let mut file = OpenOptions::new().append(true).open(&path).expect("open");
            file.write_all(second[..split].as_bytes())
                .expect("partial row");
            assert_eq!(read_all_shared(&path).expect("partial read").len(), 1);
            file.write_all(format!("{}\n", &second[split..]).as_bytes())
                .expect("finish row");
            let held = read_all_shared(&path).expect("appended read");
            assert!(matches!(held[1], Event::Answer { .. }));
            assert_eq!(
                held.iter().map(Event::ts_ms).collect::<Vec<_>>(),
                read_all(&path)
                    .expect("full read")
                    .iter()
                    .map(Event::ts_ms)
                    .collect::<Vec<_>>()
            );

            // a reader still holding the earlier rows keeps them unchanged.
            file.write_all(format!("{third}\n").as_bytes())
                .expect("third");
            assert_eq!(read_all_shared(&path).expect("third read").len(), 3);
            assert_eq!(held.len(), 2);

            // a replaced log is decoded from its own start, never appended to the
            // old rows.
            let replacement = dir.path().join("replacement.jsonl");
            std::fs::write(&replacement, format!("{third}\n")).expect("replacement");
            std::fs::rename(&replacement, &path).expect("replace log");
            let replaced = read_all_shared(&path).expect("replaced read");
            assert_eq!(replaced.len(), 1);
            assert!(matches!(replaced[0], Event::Command { .. }));
        }

        // The lenient index read skips garbage rows and counts them instead of
        // failing the session: one torn line must never void the whole corpus.
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("lenient.events.jsonl");
            let lines = [
                r#"{"kind":"send","ts_ms":1,"text":"a","enter":true}"#, // line 1
                r#"{"kind":"send","ts_ms":2,"text":"b""#,               // line 2 (torn → skip)
                r#"{"kind":"send","ts_ms":3}{"kind":"answer","ts_ms":4,"text":"c","enter":true}"#, // line 3 (spliced → skip)
                r#"{"kind":"future_event","ts_ms":5,"payload":{}}"#, // line 4 (unknown → skip)
                r#"{"kind":"answer","ts_ms":6,"text":"d","enter":true}"#, // line 5
            ];
            std::fs::write(&path, lines.join("\n") + "\n").expect("write");

            // The strict read still fails the whole file on the first bad row.
            assert!(read_all_indexed(&path).is_err());

            let (rows, skipped) = read_all_indexed_lenient(&path).expect("lenient read");
            assert_eq!(skipped, 2);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].0, 1);
            assert!(matches!(rows[0].1, Event::Send { .. }));
            // Seqs still track physical lines past every skipped row.
            assert_eq!(rows[1].0, 5);
            assert!(matches!(rows[1].1, Event::Answer { .. }));
        }

        // Regression: a worker and its summarizer sidecar append to one event log
        // from different processes. Two `EventLog` handles model that faithfully —
        // separate file descriptors and separate mutexes, ordered only by O_APPEND.
        // Writing a row's JSON and its newline as two appends let the other writer
        // land in between, splicing two complete rows into one unparseable line and
        // corrupting the session's corpus.
        {
            let home = tempfile::tempdir().expect("home");
            let path = home.path().join("concurrent.events.jsonl");

            const WRITERS: usize = 4;
            const ROWS: usize = 250;

            std::thread::scope(|scope| {
                for writer in 0..WRITERS {
                    let path = path.clone();
                    scope.spawn(move || {
                        // a fresh handle per writer == a separate process.
                        let log = EventLog::create(path).expect("event log");
                        for row in 0..ROWS {
                            log.write(&Event::Send {
                                ts_ms: (writer * ROWS + row) as u64,
                                // padded so a spliced row is wide enough to notice,
                                // mirroring real activity/summary payload sizes.
                                text: format!("writer {writer} row {row} {}", "x".repeat(200)),
                                enter: true,
                                attachment_ids: Vec::new(),
                                message_id: None,
                                actor: None,
                            })
                            .expect("write");
                        }
                    });
                }
            });

            let raw = std::fs::read_to_string(&path).expect("read log");
            let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
            for (i, line) in lines.iter().enumerate() {
                assert!(
                    serde_json::from_str::<serde_json::Value>(line).is_ok(),
                    "line {} is not a single JSON row: {line}",
                    i + 1
                );
            }
            assert_eq!(
                lines.len(),
                WRITERS * ROWS,
                "every row must survive as its own line"
            );
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("redact.events.jsonl");
            let secret = format!("ghp_{}", "a".repeat(36));
            // token-shaped identifiers must survive byte for byte and stay distinct
            let turn_a = format!("ghp_{}", "b".repeat(36));
            let turn_b = format!("ghp_{}", "c".repeat(36));
            let message_id = format!("ghp_{}", "d".repeat(36));
            let call_id = format!("ghp_{}", "e".repeat(36));
            let tool = |status, result| Event::Activity {
                ts_ms: 1,
                turn_id: Some(turn_a.clone()),
                source: "native".to_string(),
                confidence: Confidence::Exact,
                activity: Activity::ToolCall {
                    call_id: Some(call_id.clone()),
                    tool: "exec".to_string(),
                    args_preview: format!("curl -H 'Authorization: Bearer {secret}'"),
                    status,
                    result,
                },
            };
            let events = [
                tool(crate::activity::ToolStatus::Running, None),
                tool(
                    crate::activity::ToolStatus::Done,
                    Some(crate::activity::ToolResult::Error {
                        exit_code: Some(1),
                        message: Some(format!("denied for {secret}")),
                    }),
                ),
                user_message_event(2, "claude_hook", &format!("use {secret}")),
                Event::TurnStart {
                    ts_ms: 3,
                    turn_id: turn_a.clone(),
                    native_turn_id: Some(turn_b.clone()),
                    trigger: TurnTrigger::UserPrompt,
                    source: "native".to_string(),
                },
                Event::TurnEnd {
                    ts_ms: 4,
                    turn_id: turn_b.clone(),
                    status: TurnStatus::Errored,
                    source: "native".to_string(),
                    error: Some(format!("failed with {secret}")),
                },
                Event::SendOutcome {
                    ts_ms: 5,
                    message_id: message_id.clone(),
                    delivery: crate::delivery::SendDelivery::Delivered,
                },
            ];
            for event in &events {
                append(&path, event).expect("append");
            }

            let rows = std::fs::read_to_string(&path).expect("rows");
            let lines: Vec<_> = rows.lines().collect();
            for index in [0, 1, 4] {
                assert!(!lines[index].contains(&secret), "row {index} leaked");
            }
            assert!(lines[2].contains(&secret));
            let decoded = read_all(&path).expect("decode");
            let (
                Event::Activity {
                    turn_id: first_turn,
                    activity:
                        Activity::ToolCall {
                            call_id: first_call,
                            args_preview: first,
                            ..
                        },
                    ..
                },
                Event::Activity {
                    activity:
                        Activity::ToolCall {
                            args_preview: second,
                            ..
                        },
                    ..
                },
            ) = (&decoded[0], &decoded[1])
            else {
                panic!("tool rows");
            };
            assert_eq!(first, second);
            assert_eq!(first_turn.as_deref(), Some(turn_a.as_str()));
            assert_eq!(first_call.as_deref(), Some(call_id.as_str()));
            let Event::TurnStart {
                turn_id,
                native_turn_id,
                ..
            } = &decoded[3]
            else {
                panic!("turn start");
            };
            assert_eq!(turn_id, &turn_a);
            assert_eq!(native_turn_id.as_deref(), Some(turn_b.as_str()));
            let Event::TurnEnd { turn_id, .. } = &decoded[4] else {
                panic!("turn end");
            };
            assert_eq!(turn_id, &turn_b);
            let Event::SendOutcome {
                message_id: outcome_id,
                ..
            } = &decoded[5]
            else {
                panic!("outcome");
            };
            assert_eq!(outcome_id, &message_id);
        }
    }

    fn user_message_event(ts_ms: u64, source: &str, text: &str) -> Event {
        Event::Activity {
            ts_ms,
            turn_id: None,
            source: source.to_string(),
            confidence: Confidence::Exact,
            activity: Activity::UserMessage {
                text: text.to_string(),
                session_id: None,
                message_id: None,
            },
        }
    }

    fn canonical_has_open_for_path(path: &Path) -> bool {
        let events = read_all(path).expect("read all events");
        let turns = crate::turns::build_turns(&events);
        crate::turns::has_open_tool_call(&turns)
    }

    #[test]
    fn open_tool_state_matches_canonical_turn_grouping() {
        use crate::activity::ToolStatus::{Done, Running};

        {
            let dir = tempfile::tempdir().expect("tempdir");
            let turn = Some("t1");

            // out-of-order case 1: append Running ts20 then Done ts10.
            // canonical sorts by ts_ms: Done(10) then Running(20) => has_open is true.
            let path1 = dir.path().join("out_of_order_1.events.jsonl");
            let line_run20 = tool_call_event_line(turn, 20, "tool_a", Running);
            let line_done10 = tool_call_event_line(turn, 10, "tool_a", Done);

            std::fs::write(&path1, &line_run20).expect("write line 1");
            let mut snapshot1 = OpenToolSnapshot::from_path(&path1);
            assert!(snapshot1.has_open());

            let mut file1 = OpenOptions::new().append(true).open(&path1).expect("open");
            file1
                .write_all(line_done10.as_bytes())
                .expect("append line 2");
            file1.flush().expect("flush");

            snapshot1.update_from_path(&path1);
            let canonical1 = canonical_has_open_for_path(&path1);
            assert!(
                canonical1,
                "canonical must be open: Done(10) then Running(20)"
            );
            assert_eq!(
                snapshot1.has_open(),
                canonical1,
                "incremental snapshot must match canonical evaluation"
            );

            // appends after a replay must retain per-tool counts, including overlapping calls.
            for (ts, tool, status, expected) in [
                (30, "tool_a", Done, false),
                (40, "tool_b", Running, true),
                (50, "tool_a", Running, true),
                (60, "tool_a", Running, true),
                (70, "tool_b", Done, true),
                (80, "tool_a", Done, true),
                (90, "tool_a", Done, false),
                (100, "tool_a", Done, false),
            ] {
                file1
                    .write_all(tool_call_event_line(turn, ts, tool, status).as_bytes())
                    .expect("append after replay");
                file1.flush().expect("flush after replay");
                snapshot1.update_from_path(&path1);
                assert_eq!(snapshot1.has_open(), expected, "state at {ts}");
                assert_eq!(snapshot1.has_open(), canonical_has_open_for_path(&path1));
            }

            // out-of-order case 2: append Done ts20 then Running ts10.
            // canonical sorts by ts_ms: Running(10) then Done(20) => has_open is false.
            let path2 = dir.path().join("out_of_order_2.events.jsonl");
            let line_done20 = tool_call_event_line(turn, 20, "tool_b", Done);
            let line_run10 = tool_call_event_line(turn, 10, "tool_b", Running);

            std::fs::write(&path2, &line_done20).expect("write line 1");
            let mut snapshot2 = OpenToolSnapshot::from_path(&path2);
            assert!(!snapshot2.has_open());

            let mut file2 = OpenOptions::new().append(true).open(&path2).expect("open");
            file2
                .write_all(line_run10.as_bytes())
                .expect("append line 2");
            file2.flush().expect("flush");

            snapshot2.update_from_path(&path2);
            let canonical2 = canonical_has_open_for_path(&path2);
            assert!(
                !canonical2,
                "canonical must be closed: Running(10) then Done(20)"
            );
            assert_eq!(
                snapshot2.has_open(),
                canonical2,
                "incremental snapshot must match canonical evaluation"
            );
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");

            // parent sol counterexample: same-ts a done, b done, a running.
            // canonical build_turns groups by turn slot:
            // turn a (slot 0) has [done, running], turn b (slot 1) has [done].
            // flattened order before stable sort is a done, a running, b done.
            // all have same ts_ms (1000), so stable sort preserves relative order:
            // a done (0) -> a running (1) -> b done (0) => canonical has_open is false.
            // raw arrival sequence would be a done (0) -> b done (0) -> a running (1) => raw open (true).
            let path1 = dir.path().join("multi_turn_1.events.jsonl");
            let start_a = turn_start_event_line("turn_a", 1000);
            let start_b = turn_start_event_line("turn_b", 1000);
            let a_done = tool_call_event_line(Some("turn_a"), 1000, "bash", Done);
            let b_done = tool_call_event_line(Some("turn_b"), 1000, "bash", Done);
            let a_run = tool_call_event_line(Some("turn_a"), 1000, "bash", Running);

            std::fs::write(&path1, format!("{start_a}{start_b}{a_done}{b_done}{a_run}"))
                .expect("write");
            let snapshot1 = OpenToolSnapshot::from_path(&path1);
            let canonical1 = canonical_has_open_for_path(&path1);
            assert!(!canonical1, "canonical must evaluate to closed (false)");
            assert_eq!(
                snapshot1.has_open(),
                canonical1,
                "snapshot must match canonical closed state, not raw arrival order"
            );

            // incremental append variant: initial batch has a done and b done; append a running.
            let path1_inc = dir.path().join("multi_turn_1_inc.events.jsonl");
            std::fs::write(&path1_inc, format!("{start_a}{start_b}{a_done}{b_done}"))
                .expect("write");
            let mut snapshot1_inc = OpenToolSnapshot::from_path(&path1_inc);
            assert!(!snapshot1_inc.has_open());
            let mut file1 = OpenOptions::new()
                .append(true)
                .open(&path1_inc)
                .expect("open");
            file1.write_all(a_run.as_bytes()).expect("append");
            file1.flush().expect("flush");
            snapshot1_inc.update_from_path(&path1_inc);
            assert_eq!(
                snapshot1_inc.has_open(),
                canonical_has_open_for_path(&path1_inc)
            );
            assert!(!snapshot1_inc.has_open());

            // reversed turn slot order: turn b registered first (slot 0), turn a second (slot 1).
            // flattened order before stable sort is b done, a done, a running.
            // all ts=1000: b done (0) -> a done (0) -> a running (1) => canonical is open (true).
            let path2 = dir.path().join("multi_turn_2.events.jsonl");
            std::fs::write(&path2, format!("{start_b}{start_a}{a_done}{b_done}{a_run}"))
                .expect("write");
            let snapshot2 = OpenToolSnapshot::from_path(&path2);
            let canonical2 = canonical_has_open_for_path(&path2);
            assert!(
                canonical2,
                "canonical must evaluate to open (true) when B has slot 0"
            );
            assert_eq!(snapshot2.has_open(), canonical2);

            // orphan group (turn_id: none) appears first, so orphan bucket gets slot 0.
            // orphan done (0) -> turn a start (slot 1) -> turn a done (0) -> orphan running (1).
            // flattened: orphan done, orphan running, turn a done.
            // ts=1000: orphan done (0) -> orphan running (1) -> turn a done (0) => canonical is false.
            let path3 = dir.path().join("multi_turn_orphan.events.jsonl");
            let orphan_done = tool_call_event_line(None, 1000, "bash", Done);
            let orphan_run = tool_call_event_line(None, 1000, "bash", Running);
            std::fs::write(
                &path3,
                format!("{orphan_done}{start_a}{a_done}{orphan_run}"),
            )
            .expect("write");
            let snapshot3 = OpenToolSnapshot::from_path(&path3);
            let canonical3 = canonical_has_open_for_path(&path3);
            assert!(
                !canonical3,
                "canonical orphan tie must evaluate to closed (false)"
            );
            assert_eq!(snapshot3.has_open(), canonical3);
        }
    }

    fn tool_call_event_line(
        turn_id: Option<&str>,
        ts_ms: u64,
        tool: &str,
        status: crate::activity::ToolStatus,
    ) -> String {
        let event = Event::Activity {
            ts_ms,
            turn_id: turn_id.map(str::to_string),
            source: "test".into(),
            confidence: Confidence::Exact,
            activity: Activity::ToolCall {
                call_id: None,
                tool: tool.into(),
                args_preview: "preview".into(),
                status,
                result: None,
            },
        };
        format!("{}\n", serde_json::to_string(&event).unwrap())
    }

    fn turn_start_event_line(turn_id: &str, ts_ms: u64) -> String {
        let event = Event::TurnStart {
            ts_ms,
            turn_id: turn_id.into(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
            source: "test".into(),
        };
        format!("{}\n", serde_json::to_string(&event).unwrap())
    }
}
