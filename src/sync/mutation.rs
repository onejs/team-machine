use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use sync_core::{SqlValue, SyncDb};

/// The `session.state` a stop writes the moment it is asked for: the row leaves
/// the live board at once, and a row still holding it past a short grace is a
/// stop that has not landed. The daemon's dismiss deletes the row on success,
/// and a failure restores the recorded state
/// (`SyncWriter::write_session_stop_failed`).
pub const SESSION_STOPPING: &str = "stopping";

pub type MutationTrigger = Arc<
    dyn Fn(crate::authorization::Actor, DaemonMutation) -> Result<(), String>
        + Send
        + Sync
        + 'static,
>;

#[derive(Clone, Debug, PartialEq)]
pub enum DaemonMutation {
    SessionSend(SessionSend),
    MessageDiscard(MessageDiscard),
    SessionStop(SessionId),
    SessionChatControls(SessionChatControls),
    SessionAnswer(SessionAnswer),
    SessionCommand(SessionCommand),
    MachineAccountStatus(MachineAccountStatus),
    MachineAppendFleetPolicy(MachineAppendFleetPolicy),
    WorktreeSpawn(WorktreeSpawn),
    TaskCreate(TaskCreate),
    TaskUpdate(TaskUpdate),
    TaskLink(TaskLink),
    TaskSetSlots(TaskSetSlots),
    InboxRead(InboxRead),
    InboxAnswer(InboxAnswer),
    InboxMute(InboxMute),
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxRead {
    pub ids: Vec<String>,
    /// `false` marks it unread again. Read state is user intent, so both
    /// directions are a real thing to want.
    #[serde(default = "yes")]
    pub read: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InboxAnswer {
    pub id: String,
    /// Exactly one of `text` or `optionIndex`. `optionIndex` is the inline-pill path
    /// (one tap from the list row), `text` is what a reply or interactive share carries back.
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub option_index: Option<usize>,
    /// Optional structured interactive-share payload (`{ version: 1, shareDigest, answers, note? }`).
    #[serde(default)]
    pub answer_data: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxMute {
    pub thread_key: String,
    #[serde(default = "yes")]
    pub muted: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSend {
    pub id: String,
    pub session_id: String,
    pub text: String,
    pub ts_ms: u64,
    /// Mail delivery priority.
    #[serde(default)]
    pub priority: crate::delivery::SendPriority,
    /// hold the send for the session's next wake or a deadline.
    #[serde(default)]
    pub hold: Option<crate::delivery::SendHold>,
}

/// Drop an outgoing row the user no longer wants: a `failed` one at push, or,
/// once the daemon has authorized and withdrawn it from the session's
/// mailbox, a `queued` one. A delivered prompt is durable history and stays.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageDiscard {
    pub id: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SessionId {
    pub id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChatControls {
    pub id: String,
    #[serde(default)]
    pub throttle_ms: Option<u64>,
    #[serde(default)]
    pub restart_policy: Option<crate::session::RestartPolicy>,
    #[serde(default)]
    pub final_updates: Option<bool>,
    #[serde(default)]
    pub attention_settled_ms: Option<u64>,
    #[serde(default)]
    pub attention_snooze_until_ms: Option<u64>,
}

impl SessionChatControls {
    pub(crate) fn is_empty(&self) -> bool {
        self.throttle_ms.is_none()
            && self.restart_policy.is_none()
            && self.final_updates.is_none()
            && self.attention_settled_ms.is_none()
            && self.attention_snooze_until_ms.is_none()
    }

    pub(crate) fn apply_to(&self, controls: &mut crate::session::ChatControls) {
        if let Some(ms) = self.throttle_ms {
            controls.throttle_ms = Some(ms);
            controls.next_wake = false;
        }
        if let Some(policy) = self.restart_policy {
            controls.restart_policy = Some(policy);
        }
        if let Some(on) = self.final_updates {
            controls.final_updates = Some(on);
        }
        if let Some(ms) = self.attention_settled_ms {
            controls.attention_settled_ms = Some(ms);
        }
        if let Some(ms) = self.attention_snooze_until_ms {
            controls.attention_snooze_until_ms = Some(ms);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAnswer {
    pub id: String,
    /// Exactly one of these: free text, the option's label, or its index.
    pub text: Option<String>,
    pub option_label: Option<String>,
    #[serde(default)]
    pub option_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SessionCommand {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineAccountStatus {
    pub operation_id: String,
    pub machine_id: String,
    pub provider: String,
    pub account: String,
    #[serde(default)]
    pub paused: Option<bool>,
    #[serde(default)]
    pub disabled_agents: Option<Vec<String>>,
    pub issued_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineAppendFleetPolicy {
    pub machine_id: String,
    pub draft: crate::fleet_policies::Draft,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSpawn {
    pub operation_id: String,
    pub tree_id: String,
    pub body_json: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct TaskCreate {
    #[serde(default)]
    pub request_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub assignees: Option<Vec<String>>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub placement: Option<String>,
    #[serde(default)]
    pub queue_order: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct TaskUpdate {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    /// Owner lane report in `STATE: one line` form (working|blocked|needs|landed).
    #[serde(default)]
    pub owner_status: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub assignees: Option<Vec<String>>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub remove_labels: Vec<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub remove_blockers: Vec<String>,
    #[serde(default)]
    pub claim: Option<String>,
    #[serde(default)]
    pub release: Option<bool>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub placement: Option<String>,
    #[serde(default)]
    pub slot_park: Option<String>,
    #[serde(default)]
    pub unassign: Vec<String>,
    #[serde(default)]
    pub queue_order: Option<f64>,
}

// full desired slot rule for a lane; empty strings clear optional fields.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct TaskSetSlots {
    pub id: String,
    pub limit: usize,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub permissions: Option<String>,
    #[serde(default)]
    pub execution_target: Option<String>,
    #[serde(default)]
    pub placement: Option<String>,
    #[serde(default)]
    pub workflow: Option<String>,
    #[serde(default)]
    pub max: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct TaskLink {
    pub id: String,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
}

/// What a failed mutation has to say about itself so a client can find the
/// optimistic row it already drew and mark that exact one failed.
///
/// The client mints `client_id` (the message/control id it keyed its pending
/// row on), so echoing it back is what makes the failure addressable rather
/// than a bare toast the user has to map onto a message themselves.
pub struct MutationSubject {
    pub name: &'static str,
    pub session_id: Option<String>,
    pub client_id: Option<String>,
}

impl DaemonMutation {
    /// Whether running this again after a restart interrupted it cannot repeat
    /// its effect. Sends deduplicate on their client message id; the others set
    /// state rather than append it.
    pub fn replay_safe(&self) -> bool {
        match self {
            DaemonMutation::SessionSend(_)
            | DaemonMutation::MessageDiscard(_)
            | DaemonMutation::SessionStop(_)
            | DaemonMutation::SessionChatControls(_)
            | DaemonMutation::MachineAccountStatus(_)
            | DaemonMutation::MachineAppendFleetPolicy(_)
            | DaemonMutation::TaskUpdate(_)
            | DaemonMutation::TaskLink(_)
            | DaemonMutation::TaskSetSlots(_)
            | DaemonMutation::InboxRead(_)
            | DaemonMutation::InboxMute(_) => true,
            DaemonMutation::TaskCreate(input) => input.request_id.is_some(),
            DaemonMutation::SessionAnswer(_)
            | DaemonMutation::SessionCommand(_)
            | DaemonMutation::WorktreeSpawn(_)
            | DaemonMutation::InboxAnswer(_) => false,
        }
    }

    pub fn subject(&self) -> MutationSubject {
        match self {
            DaemonMutation::SessionSend(input) => MutationSubject {
                name: "message|send",
                session_id: Some(input.session_id.clone()),
                client_id: Some(input.id.clone()),
            },
            DaemonMutation::MessageDiscard(input) => MutationSubject {
                name: "message|discard",
                session_id: None,
                client_id: Some(input.id.clone()),
            },
            // stop carries only the session it acts on: the client
            // draws no per-message row for them, so there is no client id to
            // echo and the session is the whole address.
            DaemonMutation::SessionStop(input) => MutationSubject {
                name: "session|stop",
                session_id: Some(input.id.clone()),
                client_id: None,
            },
            DaemonMutation::SessionChatControls(input) => MutationSubject {
                name: "session|setChatControls",
                session_id: Some(input.id.clone()),
                client_id: None,
            },
            // answer/command address the session by `id`; the optimistic row
            // the client drew for them is a local control row it keys by
            // session + text, so the session id is what it needs back.
            DaemonMutation::SessionAnswer(input) => MutationSubject {
                name: "session|answer",
                session_id: Some(input.id.clone()),
                client_id: None,
            },
            DaemonMutation::SessionCommand(input) => MutationSubject {
                name: "session|command",
                session_id: Some(input.id.clone()),
                client_id: None,
            },
            // task mutations belong to no session. They still report, so the
            // class is visible rather than silently dropped.
            DaemonMutation::TaskCreate(_) => MutationSubject {
                name: "task|create",
                session_id: None,
                client_id: None,
            },
            DaemonMutation::MachineAccountStatus(input) => MutationSubject {
                name: "machine|setAccountStatus",
                session_id: None,
                client_id: Some(input.operation_id.clone()),
            },
            DaemonMutation::MachineAppendFleetPolicy(input) => MutationSubject {
                name: "machine|appendFleetPolicy",
                session_id: None,
                client_id: Some(input.draft.id.clone()),
            },
            DaemonMutation::WorktreeSpawn(input) => MutationSubject {
                name: "worktree|spawn",
                session_id: None,
                client_id: Some(input.operation_id.clone()),
            },
            DaemonMutation::TaskUpdate(input) => MutationSubject {
                name: "task|update",
                session_id: None,
                client_id: Some(input.id.clone()),
            },
            DaemonMutation::TaskLink(input) => MutationSubject {
                name: "task|link",
                session_id: None,
                client_id: Some(input.id.clone()),
            },
            DaemonMutation::TaskSetSlots(input) => MutationSubject {
                name: "task|setSlots",
                session_id: None,
                client_id: Some(input.id.clone()),
            },
            // inbox mutations belong to no session either: the item names the
            // session it came FROM, which is not the session being acted on.
            DaemonMutation::InboxRead(input) => MutationSubject {
                name: "inbox_item|read",
                session_id: None,
                client_id: input.ids.first().cloned(),
            },
            DaemonMutation::InboxAnswer(input) => MutationSubject {
                name: "inbox_item|answer",
                session_id: None,
                client_id: Some(input.id.clone()),
            },
            DaemonMutation::InboxMute(input) => MutationSubject {
                name: "inbox_item|mute",
                session_id: None,
                client_id: Some(input.thread_key.clone()),
            },
        }
    }
}

pub fn parse(name: &str, args: &Value) -> Result<DaemonMutation, String> {
    if !args.is_object() {
        return Err(format!("mutator `{name}` requires one object argument"));
    }
    let input = args.clone();
    match name {
        "message|send" => decode(input).map(DaemonMutation::SessionSend),
        "message|discard" => decode(input).map(DaemonMutation::MessageDiscard),
        "machine|setAccountStatus" => decode(input).map(DaemonMutation::MachineAccountStatus),
        "machine|appendFleetPolicy" => {
            let mut policy: MachineAppendFleetPolicy = decode(input)?;
            if policy.machine_id.trim().is_empty() {
                return Err("machine.appendFleetPolicy requires a machineId".into());
            }
            policy
                .draft
                .validate()
                .map_err(|error| format!("invalid policy draft: {error}"))?;
            Ok(DaemonMutation::MachineAppendFleetPolicy(policy))
        }
        "worktree|spawn" => {
            let spawn: WorktreeSpawn = decode(input)?;
            let body: Value = serde_json::from_str(&spawn.body_json)
                .map_err(|error| format!("invalid worktree spawn body: {error}"))?;
            if spawn.operation_id.is_empty()
                || spawn.tree_id.is_empty()
                || !body
                    .get("request_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.is_empty())
            {
                return Err("worktree.spawn requires an operation, tree and request id".into());
            }
            Ok(DaemonMutation::WorktreeSpawn(spawn))
        }
        "session|stop" => decode(input).map(DaemonMutation::SessionStop),
        "session|setChatControls" => {
            let controls: SessionChatControls = decode(input)?;
            if controls.id.trim().is_empty() || controls.is_empty() {
                return Err(
                    "session.setChatControls requires an id and at least one control value".into(),
                );
            }
            Ok(DaemonMutation::SessionChatControls(controls))
        }
        "session|answer" => {
            let answer: SessionAnswer = decode(input)?;
            let given = [
                answer.text.is_some(),
                answer.option_label.is_some(),
                answer.option_index.is_some(),
            ];
            if given.iter().filter(|given| **given).count() != 1 {
                return Err(
                    "session.answer requires exactly one of text, optionLabel or optionIndex"
                        .into(),
                );
            }
            Ok(DaemonMutation::SessionAnswer(answer))
        }
        "session|command" => {
            let command: SessionCommand = decode(input)?;
            if !command.text.starts_with('/') {
                return Err("session.command text must start with `/`".into());
            }
            Ok(DaemonMutation::SessionCommand(command))
        }
        "inbox_item|read" => {
            let read: InboxRead = decode(input)?;
            if read.ids.is_empty() {
                return Err("inbox_item.read requires at least one id".into());
            }
            Ok(DaemonMutation::InboxRead(read))
        }
        "inbox_item|answer" => {
            let answer: InboxAnswer = decode(input)?;
            if answer.text.is_some() == answer.option_index.is_some() {
                return Err("inbox_item.answer requires exactly one of text or optionIndex".into());
            }
            Ok(DaemonMutation::InboxAnswer(answer))
        }
        "inbox_item|mute" => decode(input).map(DaemonMutation::InboxMute),
        "task|create" => decode(input).map(DaemonMutation::TaskCreate),
        "task|update" => decode(input).map(DaemonMutation::TaskUpdate),
        "task|setStatus" => {
            #[derive(Deserialize)]
            struct SetStatus {
                id: String,
                status: String,
            }
            let input: SetStatus = decode(input)?;
            Ok(DaemonMutation::TaskUpdate(TaskUpdate {
                id: input.id,
                status: Some(input.status),
                ..empty_task_update()
            }))
        }
        "task|assign" => {
            #[derive(Deserialize)]
            struct Assign {
                id: String,
                assignee: String,
            }
            let input: Assign = decode(input)?;
            Ok(DaemonMutation::TaskUpdate(TaskUpdate {
                id: input.id,
                assignees: Some(vec![input.assignee]),
                ..empty_task_update()
            }))
        }
        "task|link" => decode(input).map(DaemonMutation::TaskLink),
        "task|setSlots" => decode(input).map(DaemonMutation::TaskSetSlots),
        _ => Err(format!("unknown mutator `{name}`")),
    }
}

/// The rows a mutation owns in the replica, written inside the push transaction
/// so they survive the client's rebase. Zero drops a client's optimistic write
/// the moment the push is acknowledged and shows the server's rows instead, so a
/// send that seeded nothing here would blank out of the feed until the wrapper's
/// injection row reached the timeline fold, and a held send (question pending,
/// human attached, provider limit) would vanish for as long as it is held.
///
/// The seeded `message` row is the outgoing bubble itself: `status = sending`
/// until the durable event log says otherwise. The timeline fold later upserts
/// the same id with its real seq at PTY delivery, and folds each recorded
/// `send_outcome` onto it as `queued`/`failed`, so Zero holds one row per send
/// from the keystroke to the settled state and the GUI never draws its own.
pub fn seed_rows(db: &mut dyn SyncDb, mutation: &DaemonMutation) -> Result<(), String> {
    match mutation {
        DaemonMutation::MachineAccountStatus(input) => db
            .exec(
                "INSERT INTO mutation_receipt (id, state, error) VALUES (?, 'queued', NULL)",
                &[SqlValue::Text(input.operation_id.clone())],
            )
            .map_err(|error| error.to_string()),
        DaemonMutation::WorktreeSpawn(input) => db
            .exec(
                "INSERT INTO mutation_receipt (id, state, error) VALUES (?, 'queued', NULL)",
                &[SqlValue::Text(input.operation_id.clone())],
            )
            .map_err(|error| error.to_string()),
        DaemonMutation::SessionSend(input) => {
            // one past the newest row the session already holds keeps the bubble
            // at the bottom of the window until the real seq replaces it.
            let seq = db
                .query(
                    "SELECT COALESCE(MAX(\"seq\"), 0) + 1 FROM \"message\" WHERE \"session_id\" = ?",
                    &[SqlValue::Text(input.session_id.clone())],
                )
                .map_err(|error| format!("seed message row: {error}"))?
                .first()
                .and_then(|row| row.values.first().cloned())
                .and_then(|value| match value {
                    SqlValue::Integer(seq) => Some(seq),
                    _ => None,
                })
                .unwrap_or(1);
            db.exec(
                "INSERT INTO \"message\" (\"id\", \"session_id\", \"seq\", \"kind\", \"title\", \"body\", \"status\", \"options\", \"ts_ms\") \
                 VALUES (?, ?, ?, 'message', 'user', ?, 'sending', NULL, ?) \
                 ON CONFLICT(\"id\") DO UPDATE SET \"seq\" = excluded.\"seq\", \"body\" = excluded.\"body\", \
                 \"status\" = excluded.\"status\", \"ts_ms\" = excluded.\"ts_ms\"",
                &[
                    SqlValue::Text(input.id.clone()),
                    SqlValue::Text(input.session_id.clone()),
                    SqlValue::Integer(seq),
                    SqlValue::Text(input.text.clone()),
                    SqlValue::Integer(input.ts_ms as i64),
                ],
            )
            .map_err(|error| format!("seed message row: {error}"))
        }
        // the same write the client's optimistic mutator made, so the rebase
        // keeps it. An exited row is history and stays as it is.
        DaemonMutation::SessionStop(input) => {
            let now = SqlValue::Integer(crate::session::now_ms() as i64);
            db.exec(
                "UPDATE \"session\" SET \"state\" = ?, \"last_state_change_ms\" = ? \
                 WHERE \"id\" = ? AND \"state\" != 'exited' AND \"exited_at_ms\" IS NULL",
                &[
                    SqlValue::Text(SESSION_STOPPING.into()),
                    now.clone(),
                    SqlValue::Text(input.id.clone()),
                ],
            )
            .map_err(|error| format!("seed session stop: {error}"))?;
            // the roster follows the session's accepted authority: it moves to
            // `stopping` exactly when the session seed does, in the same tick,
            // so a roster reader leaves the live board together with the list.
            db.exec(
                "UPDATE \"session_roster\" SET \"state\" = ?, \"last_state_change_ms\" = ?, \
                 \"metadata\" = json_set(\"metadata\", '$.state', ?, '$.last_state_change_ms', ?) \
                 WHERE \"id\" = ? AND EXISTS (SELECT 1 FROM \"session\" WHERE \"id\" = ? \
                 AND \"state\" != 'exited' AND \"exited_at_ms\" IS NULL)",
                &[
                    SqlValue::Text(SESSION_STOPPING.into()),
                    now.clone(),
                    SqlValue::Text(SESSION_STOPPING.into()),
                    now,
                    SqlValue::Text(input.id.clone()),
                    SqlValue::Text(input.id.clone()),
                ],
            )
            .map_err(|error| format!("seed session roster stop: {error}"))
        }
        DaemonMutation::SessionChatControls(input) => {
            let existing = db
                .query(
                    "SELECT \"chat_controls\" FROM \"session\" WHERE \"id\" = ?",
                    &[SqlValue::Text(input.id.clone())],
                )
                .map_err(|error| format!("read session chat_controls: {error}"))?
                .first()
                .and_then(|row| row.values.first().cloned())
                .and_then(|value| match value {
                    SqlValue::Text(raw) => Some(raw),
                    _ => None,
                });
            let Some(updated) = existing
                .as_deref()
                .and_then(|raw| patch_chat_controls_json(raw, input))
            else {
                return Ok(());
            };
            db.exec(
                "UPDATE \"session\" SET \"chat_controls\" = ? WHERE \"id\" = ?",
                &[
                    SqlValue::Text(updated.clone()),
                    SqlValue::Text(input.id.clone()),
                ],
            )
            .map_err(|error| format!("seed session chat_controls: {error}"))?;
            db.exec(
                "UPDATE \"session_roster\" SET \"metadata\" = json_set(\"metadata\", '$.chat_controls', json(?)) \
                 WHERE \"id\" = ? AND json_type(\"metadata\", '$.chat_controls') = 'object'",
                &[SqlValue::Text(updated), SqlValue::Text(input.id.clone())],
            )
            .map_err(|error| format!("seed session roster chat_controls: {error}"))
        }
        // the client's optimistic answer, so the question leaves every
        // needs-you surface on the tap instead of after the handler's round
        // trip. a handler failure re-projects the stored item.
        DaemonMutation::InboxAnswer(input) => {
            let now = SqlValue::Integer(crate::session::now_ms() as i64);
            let (answer_sql, answer_value) = match (&input.text, input.option_index) {
                (Some(text), _) => ("?", SqlValue::Text(text.clone())),
                (None, Some(index)) => (
                    "json_extract(\"payload\", '$.options[' || ? || '].label')",
                    SqlValue::Integer(index as i64),
                ),
                (None, None) => return Ok(()),
            };
            let answer_data = match &input.answer_data {
                Some(data) => SqlValue::Text(data.to_string()),
                None => SqlValue::Null,
            };
            // the asking chat's bubble, under the id its delivered mail carries
            // (`inbox::answer_mail_key`), so delivery replaces it in place.
            db.exec(
                &format!(
                    "INSERT INTO \"message\" (\"id\", \"session_id\", \"seq\", \"kind\", \"title\", \"body\", \"status\", \"options\", \"ts_ms\") \
                     SELECT 'inbox-answer:' || \"item_id\", \"session_id\", \
                     (SELECT COALESCE(MAX(m.\"seq\"), 0) + 1 FROM \"message\" m WHERE m.\"session_id\" = \"inbox_item\".\"session_id\"), \
                     'message', 'user', 'inbox answer ' || \"item_id\" || ' (' || \"title\" || '): ' || {answer_sql}, 'sending', NULL, ? \
                     FROM \"inbox_item\" WHERE \"item_id\" = ? AND \"answered_at_ms\" IS NULL AND \"session_id\" IS NOT NULL \
                     AND json_extract(\"payload\", '$.secret_request') IS NULL \
                     ON CONFLICT(\"id\") DO NOTHING"
                ),
                &[
                    answer_value.clone(),
                    now.clone(),
                    SqlValue::Text(input.id.clone()),
                ],
            )
            .map_err(|error| format!("seed inbox answer message: {error}"))?;
            db.exec(
                &format!(
                    "UPDATE \"inbox_item\" SET \"answered_at_ms\" = ?, \"answer\" = {answer_sql}, \
                     \"answer_data\" = COALESCE(?, \"answer_data\"), \
                     \"read_at_ms\" = COALESCE(\"read_at_ms\", ?) \
                     WHERE \"item_id\" = ? AND \"answered_at_ms\" IS NULL"
                ),
                &[
                    now.clone(),
                    answer_value,
                    answer_data,
                    now,
                    SqlValue::Text(input.id.clone()),
                ],
            )
            .map_err(|error| format!("seed inbox answer: {error}"))
        }
        DaemonMutation::MessageDiscard(input) => db
            .exec(
                "DELETE FROM \"message\" WHERE \"id\" = ? AND \"status\" = 'failed'",
                &[SqlValue::Text(input.id.clone())],
            )
            .map_err(|error| format!("discard message row: {error}")),
        _ => Ok(()),
    }
}

// patches the projected json in place so keys this build does not know survive
pub fn patch_chat_controls_json(raw: &str, patch: &SessionChatControls) -> Option<String> {
    let mut controls: Value = serde_json::from_str(raw).ok()?;
    let object = controls.as_object_mut()?;
    if let Some(ms) = patch.throttle_ms {
        object.insert("throttle_ms".into(), Value::from(ms));
        object.insert("next_wake".into(), Value::Bool(false));
    }
    if let Some(policy) = patch.restart_policy {
        object.insert("restart_policy".into(), serde_json::to_value(policy).ok()?);
    }
    if let Some(on) = patch.final_updates {
        object.insert("final_updates".into(), Value::Bool(on));
    }
    if let Some(ms) = patch.attention_settled_ms {
        object.insert("attention_settled_ms".into(), Value::from(ms));
    }
    if let Some(ms) = patch.attention_snooze_until_ms {
        object.insert("attention_snooze_until_ms".into(), Value::from(ms));
    }
    serde_json::to_string(&controls).ok()
}

fn decode<T: for<'de> Deserialize<'de>>(input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|error| format!("invalid mutation input: {error}"))
}

fn empty_task_update() -> TaskUpdate {
    TaskUpdate {
        id: String::new(),
        title: None,
        status: None,
        owner_status: None,
        placement: None,
        body: None,
        priority: None,
        assignees: None,
        labels: None,
        remove_labels: Vec::new(),
        blocked_by: Vec::new(),
        remove_blockers: Vec::new(),
        claim: None,
        release: None,
        parent_id: None,
        slot_park: None,
        unassign: Vec::new(),
        queue_order: None,
    }
}

#[cfg(test)]
mod subject_tests {
    use super::*;

    // A failure can only be shown against the right optimistic row if the
    // subject echoes back the id the client minted. A send that reports the
    // wrong id (or none) is indistinguishable from the silent loss this whole
    // path exists to end.
    #[test]
    fn mutation_subjects_follow_the_public_action_scope() {
        {
            let mutation = parse(
                "message|send",
                &serde_json::json!({
                    "id": "local:s1:100:1",
                    "sessionId": "s1",
                    "text": "the long considered message",
                    "tsMs": 100,
                }),
            )
            .expect("send parses");
            let subject = mutation.subject();
            assert_eq!(subject.name, "message|send");
            assert_eq!(subject.session_id.as_deref(), Some("s1"));
            assert_eq!(subject.client_id.as_deref(), Some("local:s1:100:1"));
        }

        {
            for (name, args) in [
                ("session|stop", serde_json::json!({ "id": "s1" })),
                (
                    "session|setChatControls",
                    serde_json::json!({ "id": "s1", "throttleMs": 600_000 }),
                ),
                (
                    "session|answer",
                    serde_json::json!({ "id": "s1", "text": "yes" }),
                ),
                (
                    "session|command",
                    serde_json::json!({ "id": "s1", "text": "/compact" }),
                ),
            ] {
                let subject = parse(name, &args)
                    .unwrap_or_else(|error| panic!("{name} parses: {error}"))
                    .subject();
                assert_eq!(subject.name, name);
                assert_eq!(
                    subject.session_id.as_deref(),
                    Some("s1"),
                    "{name} must name its session"
                );
            }
        }

        {
            let subject = parse(
                "task|setStatus",
                &serde_json::json!({ "id": "t-1", "status": "done" }),
            )
            .expect("task status parses")
            .subject();
            assert_eq!(subject.name, "task|update");
            assert_eq!(subject.session_id, None);
            assert_eq!(subject.client_id.as_deref(), Some("t-1"));
        }

        {
            let mutation = parse(
                "machine|appendFleetPolicy",
                &serde_json::json!({
                    "machineId": "m-1",
                    "createdAtMs": 1234,
                    "draft": {
                        "id": "p-2",
                        "topic": "Status",
                        "kind": "standing",
                        "text": "focusing on demos"
                    }
                }),
            )
            .expect("policy append parses");
            assert!(mutation.replay_safe());
            let subject = mutation.subject();
            assert_eq!(subject.name, "machine|appendFleetPolicy");
            assert_eq!(subject.client_id.as_deref(), Some("p-2"));
        }
    }

    // stop/answer/command draw no per-message row, but they still
    // name their session so the failure lands in that session's feed rather
    // than the log only.
    // the task lane has no session. It must still report, so the class stays
    // visible instead of being dropped for lack of somewhere obvious to put it.
}
