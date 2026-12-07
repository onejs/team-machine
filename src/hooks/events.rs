use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tm_policy::hooks::HookEvent;
use utoipa::{ToSchema, openapi::RefOr, openapi::schema::Schema};

use crate::events::{Event, now_ms};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct HookSession {
    pub id: String,
    pub slug: Option<String>,
    pub machine: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub cwd: String,
    pub scope: String,
    pub parent: Option<String>,
    pub agent: Option<String>,
    /// the permission set in force: the launch override, else the configured one
    pub permissions: Option<String>,
}

impl From<&crate::session::SessionRecord> for HookSession {
    fn from(record: &crate::session::SessionRecord) -> Self {
        Self {
            id: record.id.clone(),
            slug: record.slug.clone(),
            machine: record.machine_id.clone(),
            provider: record.harness.as_str().into(),
            model: record.model.clone(),
            cwd: record.cwd.clone(),
            scope: record.scope.clone(),
            parent: record.parent_id.clone(),
            agent: record.agent.clone(),
            permissions: record
                .permission_override
                .clone()
                .or_else(|| record.permissions.clone()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HookEnvelope {
    pub event: HookEvent,
    pub ts_ms: u64,
    pub hook: String,
    pub session: Option<HookSession>,
    pub payload: Value,
}

impl HookEnvelope {
    pub(crate) fn new(
        event: HookEvent,
        ts_ms: u64,
        session: Option<HookSession>,
        payload: impl Serialize,
    ) -> Result<Self> {
        Ok(Self {
            event,
            ts_ms,
            hook: String::new(),
            session,
            payload: serde_json::to_value(payload)?,
        })
    }

    pub(crate) fn from_event(event: &Event, session: &HookSession) -> Result<Option<Self>> {
        let name = match event {
            Event::SessionStart { .. } => HookEvent::SessionStarted,
            Event::SessionEnd { .. } => HookEvent::SessionEnded,
            Event::TurnStart { .. } => HookEvent::TurnStarted,
            Event::TurnEnd { .. } => HookEvent::TurnEnded,
            Event::State {
                awaiting_answer: true,
                ..
            } => HookEvent::QuestionAsked,
            Event::State { .. } => HookEvent::SessionState,
            Event::Send { .. } | Event::Command { .. } | Event::Answer { .. } => {
                HookEvent::MessageSent
            }
            Event::Action { .. } => HookEvent::SessionAction,
            _ => return Ok(None),
        };
        Self::new(name, event.ts_ms(), Some(session.clone()), event).map(Some)
    }

    pub(crate) fn standing_transition(&self) -> Option<HookEvent> {
        match self.event {
            HookEvent::QuestionAsked => Some(HookEvent::SessionState),
            HookEvent::SessionAction if self.payload["action"] == "finish" => {
                Some(HookEvent::SessionFinished)
            }
            HookEvent::SessionStarted
            | HookEvent::SessionEnded
            | HookEvent::SessionState
            | HookEvent::TurnStarted
            | HookEvent::TurnEnded
            | HookEvent::TaskUpdated
            | HookEvent::AccountLimited => Some(self.event),
            _ => None,
        }
    }
}

/// The normalized input from a provider hook adapter.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct HarnessPayload {
    pub tool: Option<String>,
    pub command: String,
    pub cwd: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TaskCreate<'a> {
    pub title: &'a str,
    pub body: Option<&'a str>,
    pub priority: Option<u8>,
    pub parent_id: Option<&'a str>,
    pub labels: &'a [String],
    pub global: bool,
    pub launch_actor_kind: Option<crate::authorization::ActorKind>,
    pub actor: super::task::TaskActor,
    pub sessions: Vec<super::task::TaskSession>,
    pub lanes: Vec<super::task::TaskFacts>,
    pub parent: Option<Vec<super::task::TaskFacts>>,
    /// open children already under `parent_id`.
    pub parent_open_children: Option<usize>,
}

/// A share created on this machine.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct ShareCreated {
    pub share_id: String,
    pub session_id: String,
    pub kind: crate::share::ShareKind,
    pub title: String,
    pub caption: Option<String>,
    pub path: Option<String>,
    pub url: Option<String>,
}

/// A person's answer to an inbox question.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct InboxAnswered {
    pub item_id: String,
    pub session_id: Option<String>,
    pub answer: String,
}

/// The identity and new state of a committed task.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct TaskUpdated {
    pub id: String,
    pub project: String,
    pub status: crate::tasks::TaskStatus,
    pub claimed_by: Option<String>,
    pub version: Option<u64>,
}

/// A provider account has become rate limited or exhausted.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct AccountLimited {
    pub provider: String,
    pub account: String,
    pub status: crate::accounts::AccountStatus,
    pub reset_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PressureResource {
    LoadPerCore,
    AvailableMemoryMib,
    FreeDiskGib,
    HomeFreeDiskGib,
}

/// A resource crossed its machine admission threshold.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct MachinePressure {
    pub machine: String,
    pub resource: PressureResource,
    pub value: f64,
    pub threshold: f64,
}

/// The local scheduler selected this hook to run.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct Schedule {
    pub machine: String,
}

pub(crate) fn sample(name: HookEvent) -> Result<HookEnvelope> {
    let ts = now_ms();
    let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
    let session = || HookSession {
        id: "ab-example".into(),
        slug: Some("example".into()),
        machine: Some("mc-example".into()),
        provider: "claude".into(),
        model: None,
        cwd: cwd.clone(),
        scope: "example".into(),
        parent: None,
        agent: None,
        permissions: None,
    };
    let (session, payload) = match name {
        HookEvent::ToolBefore
        | HookEvent::ToolAfter
        | HookEvent::PromptSubmit
        | HookEvent::TurnStop
        | HookEvent::SessionStart
        | HookEvent::SessionEnd
        | HookEvent::Notification => (
            Some(session()),
            serde_json::to_value(HarnessPayload {
                tool: matches!(name, HookEvent::ToolBefore | HookEvent::ToolAfter)
                    .then(|| "Bash".into()),
                command: if matches!(name, HookEvent::ToolBefore | HookEvent::ToolAfter) {
                    "pwd".into()
                } else {
                    String::new()
                },
                cwd: session().cwd,
            })?,
        ),
        HookEvent::SessionStarted => (
            Some(session()),
            json!({
                "kind": "session_start", "ts_ms": ts, "id": "ab-example", "pid": 1234,
                "command": ["claude"], "cwd": cwd, "scope": "example", "harness": "claude"
            }),
        ),
        HookEvent::SessionEnded => (
            Some(session()),
            json!({
                "kind": "session_end", "ts_ms": ts, "exit_code": 0
            }),
        ),
        HookEvent::SessionState => (
            Some(session()),
            json!({ "kind": "state", "ts_ms": ts, "state": "errored", "awaiting_answer": false, "question": null }),
        ),
        HookEvent::SessionFinished => (
            Some(session()),
            json!({ "kind": "action", "ts_ms": ts, "action": "finish", "actor": { "kind": "system", "component": "finish" }, "cause": { "type": "direct" } }),
        ),
        HookEvent::TurnStarted => (
            Some(session()),
            json!({
                "kind": "turn_start", "ts_ms": ts, "turn_id": "turn-1", "trigger": "user_prompt", "source": "harness"
            }),
        ),
        HookEvent::TurnEnded => (
            Some(session()),
            json!({
                "kind": "turn_end", "ts_ms": ts, "turn_id": "turn-1", "status": "completed", "source": "harness"
            }),
        ),
        HookEvent::QuestionAsked => (
            Some(session()),
            json!({
                "kind": "state", "ts_ms": ts, "state": "idle", "awaiting_answer": true, "question": "Use the staging account?"
            }),
        ),
        HookEvent::MessageSent => (
            Some(session()),
            json!({
                "kind": "send", "ts_ms": ts, "text": "Run the check", "enter": true, "message_id": null,
                "actor": { "kind": "system", "component": "scheduler" }
            }),
        ),
        HookEvent::SessionAction => (
            Some(session()),
            json!({
                "kind": "action", "ts_ms": ts, "action": "stop",
                "actor": { "kind": "system", "component": "scheduler" },
                "cause": { "type": "direct" }
            }),
        ),
        HookEvent::ShareCreated => (
            Some(session()),
            json!({
                "share_id": "share-example", "session_id": "ab-example", "kind": "Url",
                "title": "Example", "caption": null, "path": null, "url": "https://example.com/"
            }),
        ),
        HookEvent::InboxAnswered => (
            Some(session()),
            json!({
                "item_id": "inbox-example", "session_id": "ab-example", "answer": "Yes"
            }),
        ),
        HookEvent::TaskCreateBefore => (
            Some(session()),
            serde_json::to_value(TaskCreate {
                title: "Fix a typo",
                body: Some("Why: the setup guide names the wrong command."),
                priority: Some(1),
                parent_id: None,
                labels: &[],
                global: false,
                launch_actor_kind: Some(crate::authorization::ActorKind::LocalCli),
                actor: super::task::TaskActor {
                    kind: crate::authorization::ActorKind::LocalCli,
                    id: "cli:example".into(),
                    grants: Vec::new(),
                },
                sessions: Vec::new(),
                lanes: Vec::new(),
                parent: None,
                parent_open_children: None,
            })?,
        ),
        HookEvent::TaskUpdateBefore | HookEvent::TaskSlotsBefore => {
            (None, super::task::sample(name))
        }
        HookEvent::SessionResumeBefore => (Some(session()), super::resume::sample(&cwd)?),
        HookEvent::TaskUpdated => (
            None,
            json!({
                "id": "t-example", "project": "example", "status": "done", "claimed_by": null, "version": 2
            }),
        ),
        HookEvent::AccountLimited => (
            None,
            json!({
                "provider": "claude", "account": "work", "status": "rate_limited", "reset_at_ms": null
            }),
        ),
        HookEvent::MachinePressure => (
            None,
            json!({
                "machine": "mc-example", "resource": "free_disk_gib", "value": 18.0, "threshold": 20.0
            }),
        ),
        HookEvent::ProcessSampled => (
            None,
            serde_json::to_value(crate::process_hygiene::ProcessSample::default())?,
        ),
        HookEvent::Schedule | HookEvent::Standing => (None, json!({ "machine": "mc-example" })),
    };
    let mut event = HookEnvelope::new(name, ts, session, payload)?;
    event.hook = "example".to_owned();
    Ok(event)
}

const HARNESS_EVENTS: &[(HookEvent, &str)] = &[
    (HookEvent::ToolBefore, "Before a provider tool call."),
    (HookEvent::ToolAfter, "After a provider tool call."),
    (
        HookEvent::PromptSubmit,
        "When a prompt is submitted to the provider.",
    ),
    (
        HookEvent::TurnStop,
        "When the provider requests to stop a turn.",
    ),
    (
        HookEvent::SessionStart,
        "When the provider reports session startup.",
    ),
    (
        HookEvent::SessionEnd,
        "When the provider reports session shutdown.",
    ),
    (
        HookEvent::Notification,
        "When the provider emits a notification.",
    ),
];

const SESSION_EVENTS: &[(HookEvent, &[&str], &str)] = &[
    (
        HookEvent::SessionStarted,
        &["session_start"],
        "A session began.",
    ),
    (
        HookEvent::SessionEnded,
        &["session_end"],
        "A session exited.",
    ),
    (
        HookEvent::SessionState,
        &["state"],
        "A session changed state.",
    ),
    (
        HookEvent::SessionFinished,
        &["action"],
        "A session recorded a finish.",
    ),
    (
        HookEvent::TurnStarted,
        &["turn_start"],
        "A conversation turn began.",
    ),
    (
        HookEvent::TurnEnded,
        &["turn_end"],
        "A conversation turn finished.",
    ),
    (
        HookEvent::QuestionAsked,
        &["state"],
        "A session is awaiting an answer.",
    ),
    (
        HookEvent::MessageSent,
        &["send", "command", "answer"],
        "A message, command, or answer reached the session.",
    ),
    (
        HookEvent::SessionAction,
        &["action"],
        "An action was recorded against the session.",
    ),
];

fn register<T: ToSchema>(schemas: &mut Vec<(String, RefOr<Schema>)>) {
    schemas.push((T::name().into_owned(), T::schema()));
    T::schemas(schemas);
}

pub(crate) fn schema() -> Result<Value> {
    let mut schemas = Vec::new();
    register::<Event>(&mut schemas);
    register::<HookSession>(&mut schemas);
    register::<HarnessPayload>(&mut schemas);
    register::<ShareCreated>(&mut schemas);
    register::<InboxAnswered>(&mut schemas);
    register::<TaskCreate>(&mut schemas);
    register::<super::task::TaskMutation>(&mut schemas);
    register::<super::resume::ResumeState>(&mut schemas);
    register::<TaskUpdated>(&mut schemas);
    register::<AccountLimited>(&mut schemas);
    register::<MachinePressure>(&mut schemas);
    register::<Schedule>(&mut schemas);
    register::<crate::process_hygiene::ProcessSample>(&mut schemas);
    let mut defs = Map::new();
    for (name, schema) in schemas {
        defs.insert(name, serde_json::to_value(schema)?);
    }

    let mut events = Vec::new();
    let reference = |name| json!({ "$ref": format!("#/$defs/{name}") });
    let branch = |name: HookEvent, description: &str, payload, session| {
        json!({
            "title": name.as_str(),
            "description": description,
            "properties": {
                "event": { "const": name.as_str() },
                "payload": payload,
                "session": session
            }
        })
    };
    let optional_session = json!({ "anyOf": [reference("HookSession"), { "type": "null" }] });
    for (name, description) in HARNESS_EVENTS {
        events.push(branch(
            *name,
            description,
            reference("HarnessPayload"),
            optional_session.clone(),
        ));
    }
    for (name, kinds, description) in SESSION_EVENTS {
        let mut properties = json!({ "kind": { "enum": kinds } });
        if *name == HookEvent::QuestionAsked {
            properties["awaiting_answer"] = json!({ "const": true });
        }
        events.push(branch(
            *name,
            description,
            json!({
                "allOf": [reference("Event"), { "properties": properties }]
            }),
            reference("HookSession"),
        ));
    }
    for (name, payload, description) in [
        (
            HookEvent::ShareCreated,
            "ShareCreated",
            "A share was created.",
        ),
        (
            HookEvent::InboxAnswered,
            "InboxAnswered",
            "A person answered an inbox question.",
        ),
        (
            HookEvent::TaskCreateBefore,
            "TaskCreate",
            "Before a new task is written.",
        ),
        (
            HookEvent::TaskUpdateBefore,
            "TaskMutation",
            "Before a task update, claim or release is written.",
        ),
        (
            HookEvent::TaskSlotsBefore,
            "TaskMutation",
            "Before a slot rule is set, paused or removed.",
        ),
        (
            HookEvent::SessionResumeBefore,
            "ResumeState",
            "Before an existing session is relaunched under the same id.",
        ),
        (
            HookEvent::TaskUpdated,
            "TaskUpdated",
            "A task change was committed.",
        ),
        (
            HookEvent::AccountLimited,
            "AccountLimited",
            "A provider refused an account due to rate or quota limits.",
        ),
        (
            HookEvent::MachinePressure,
            "MachinePressure",
            "A resource crossed its machine admission threshold.",
        ),
        (
            HookEvent::ProcessSampled,
            "ProcessSample",
            "A local process census was sampled for standing scripts.",
        ),
        (HookEvent::Schedule, "Schedule", "A scheduled hook is due."),
        (HookEvent::Standing, "Schedule", "A standing script starts."),
    ] {
        let session = if matches!(
            name,
            HookEvent::ShareCreated
                | HookEvent::InboxAnswered
                | HookEvent::TaskCreateBefore
                | HookEvent::TaskUpdateBefore
                | HookEvent::TaskSlotsBefore
                | HookEvent::SessionResumeBefore
                | HookEvent::TaskUpdated
        ) {
            optional_session.clone()
        } else {
            json!({ "type": "null" })
        };
        events.push(branch(name, description, reference(payload), session));
    }

    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Team Machine hook event",
        "type": "object",
        "required": ["event", "ts_ms", "hook", "session", "payload"],
        "properties": {
            "event": { "type": "string" },
            "ts_ms": { "type": "integer", "minimum": 0 },
            "hook": { "type": "string" },
            "session": {},
            "payload": { "type": "object" }
        },
        "oneOf": events,
        "$defs": defs
    });
    Ok(serde_json::from_str(
        &serde_json::to_string(&schema)?.replace("#/components/schemas/", "#/$defs/"),
    )?)
}

pub(crate) fn observe_pressure(
    machine: &str,
    load: &crate::machine::MachineLoad,
    policy: &crate::config_engine::MachinePolicy,
) {
    let reading = crate::admission::Reading::of(load);
    let memory_floor = policy.minimum_available_memory_mib as f64;
    let samples = [
        (
            PressureResource::AvailableMemoryMib,
            reading
                .memory_available_bytes
                .map(|bytes| bytes as f64 / (1024.0 * 1024.0)),
            memory_floor,
            reading.memory_available_bytes.is_some_and(|bytes| {
                bytes
                    < policy
                        .minimum_available_memory_mib
                        .saturating_mul(1024 * 1024)
            }),
        ),
        (
            PressureResource::FreeDiskGib,
            reading.free_disk_gib,
            policy.minimum_free_disk_gib,
            reading
                .free_disk_gib
                .is_some_and(|gib| gib < policy.minimum_free_disk_gib),
        ),
        (
            PressureResource::HomeFreeDiskGib,
            reading.home_free_disk_gib,
            policy.minimum_home_free_disk_gib,
            reading
                .home_free_disk_gib
                .is_some_and(|gib| gib < policy.minimum_home_free_disk_gib),
        ),
    ];
    observe_thresholds(machine, load.sampled_at_ms, &samples);
}

pub(crate) fn observe_load_pressure(
    machine: &str,
    sampled_at_ms: Option<u64>,
    pressure: Option<crate::window_policy::LoadPressure>,
) {
    let (value, threshold, over_limit) = pressure
        .map(|pressure| (pressure.value, pressure.threshold, true))
        .unwrap_or_default();
    observe_thresholds(
        machine,
        sampled_at_ms,
        &[(
            PressureResource::LoadPerCore,
            Some(value),
            threshold,
            over_limit,
        )],
    );
}

fn observe_thresholds(
    machine: &str,
    sampled_at_ms: Option<u64>,
    samples: &[(PressureResource, Option<f64>, f64, bool)],
) {
    use std::collections::HashSet;
    use std::sync::{LazyLock, Mutex};

    if !super::dispatch::available() {
        return;
    }
    static PRESSURE: LazyLock<Mutex<HashSet<PressureResource>>> =
        LazyLock::new(|| Mutex::new(HashSet::new()));
    let Ok(mut crossed) = PRESSURE.lock() else {
        return;
    };
    for &(resource, value, threshold, over_limit) in samples {
        let Some(value) = value else { continue };
        if !over_limit {
            crossed.remove(&resource);
        } else if crossed.insert(resource) {
            super::publish(super::FleetEvent::Pressure {
                sampled_at: sampled_at_ms.unwrap_or_else(now_ms),
                pressure: MachinePressure {
                    machine: machine.into(),
                    resource,
                    value,
                    threshold,
                },
            });
        }
    }
}
