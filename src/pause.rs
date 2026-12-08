//! a paused session stays alive and idle; nothing automated reaches it.
//! the flag is durable desired state keyed by agent id (else `session:<id>`), so relaunch, respawn and `tm profile start` stay paused.
//! held mail lives in the mailbox's `paused/` directory, out of reach of the idle nudge and ride-along claims.

use anyhow::Result;

use crate::agent_desired_state::{self as desired, DesiredRuntimeState};
use crate::mailbox;
use crate::session::SessionRecord;

/// more held messages than this go to the app as attachments instead of being delivered on resume.
pub const RESUME_DELIVER_LIMIT: usize = 5;

pub fn subject(record: &SessionRecord) -> String {
    record
        .agent
        .clone()
        .unwrap_or_else(|| format!("session:{}", record.id))
}

pub fn is_paused(record: &SessionRecord) -> Result<bool> {
    Ok(
        desired::get(&subject(record), &desired::this_machine_id()?)?
            == DesiredRuntimeState::Paused,
    )
}

/// explicit wakes, including `tm session wake --in`; they bypass mail windows but respect a pause.
pub const WAKE_MESSAGE_ID_PREFIX: &str = "wake:";

/// whether a send is a person's own words. app sends arrive as the shared `daemon-client@` actor with a client-minted `local:` message id (not `local:cli:` or `local:lane-heal:`).
pub fn is_human_send(
    actor: &crate::authorization::Actor,
    source_session: Option<&str>,
    client_message_id: Option<&str>,
) -> bool {
    use crate::authorization::ActorKind;
    if source_session.is_some()
        || client_message_id.is_some_and(|id| id.starts_with(WAKE_MESSAGE_ID_PREFIX))
    {
        return false;
    }
    match actor.kind {
        ActorKind::HumanDevice | ActorKind::LocalCli => true,
        ActorKind::Service => {
            actor.id.starts_with("daemon-client@")
                && crate::delivery::is_app_composer_row(client_message_id)
                && !client_message_id.is_some_and(|id| id.starts_with("local:lane-heal:"))
        }
        ActorKind::AgentSession => false,
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum PauseOp {
    Pause,
    Resume,
    Take,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct HeldMail {
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_slug: Option<String>,
    pub ts_ms: u64,
    pub body: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct PauseResult {
    pub session: String,
    pub paused: bool,
    pub delivered: usize,
    pub backlog: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<HeldMail>,
}

pub fn apply(
    session_id: &str,
    op: PauseOp,
    actor: &crate::authorization::Actor,
) -> Result<PauseResult> {
    let record = crate::session::load_record(session_id)?;
    let was_paused = is_paused(&record)?;
    let result = match op {
        PauseOp::Pause => pause(&record)?,
        PauseOp::Resume => resume(&record)?,
        PauseOp::Take => apply_take(&record)?,
    };
    let action = match op {
        PauseOp::Pause if !was_paused => Some(crate::events::SessionActionKind::Pause),
        PauseOp::Resume if was_paused => Some(crate::events::SessionActionKind::Unpause),
        _ => None,
    };
    if let Some(action) = action {
        let receipt = crate::events::TerminationAttribution {
            ts_ms: crate::events::now_ms(),
            action,
            actor: crate::events::ActionActor::from(actor),
            cause: crate::events::ActionCause::Direct { reason: None },
            detail: None,
        };
        if let Err(error) = crate::events::record_cause(&record.events_path, receipt) {
            tracing::warn!(
                session_id = record.id,
                "record pause timeline notice failed: {error:#}"
            );
        }
    }
    Ok(result)
}

pub(crate) fn apply_take(record: &SessionRecord) -> Result<PauseResult> {
    let held = mailbox::take_paused(&record.scope, &record.id)?
        .into_iter()
        .map(|message| HeldMail {
            from: message.from,
            from_slug: message.from_slug,
            ts_ms: message.ts_ms,
            body: message.body,
        })
        .collect();
    Ok(PauseResult {
        session: record.id.clone(),
        paused: is_paused(record)?,
        delivered: 0,
        backlog: 0,
        held,
    })
}

pub fn pause(record: &SessionRecord) -> Result<PauseResult> {
    desired::set(
        &subject(record),
        &desired::this_machine_id()?,
        DesiredRuntimeState::Paused,
    )?;
    mailbox::hold_pending_agent_mail(&record.scope, &record.id)?;
    Ok(PauseResult {
        session: record.id.clone(),
        paused: true,
        delivered: 0,
        backlog: mailbox::read_paused(&record.scope, &record.id)?.len(),
        held: Vec::new(),
    })
}

/// with few held messages, deliver them as one batch; with more, leave them held for the app.
pub fn resume(record: &SessionRecord) -> Result<PauseResult> {
    let (delivered, backlog) = crate::session::with_record_lock(&record.id, || {
        desired::set(
            &subject(record),
            &desired::this_machine_id()?,
            DesiredRuntimeState::Running,
        )?;
        mailbox::release_paused(&record.scope, &record.id, RESUME_DELIVER_LIMIT)
    })??;
    Ok(PauseResult {
        session: record.id.clone(),
        paused: false,
        delivered,
        backlog,
        held: Vec::new(),
    })
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
pub struct PauseState {
    pub paused: bool,
    pub held_mail: u32,
}

/// this machine's reading for an owned session; the owner's reading, carried by federation, for a mirrored one.
pub fn projection(record: &SessionRecord) -> Option<PauseState> {
    let machine = desired::this_machine_id().ok()?;
    projection_for_machine(record, &machine)
}

pub fn projection_for_machine(record: &SessionRecord, machine: &str) -> Option<PauseState> {
    if record
        .machine_id
        .as_deref()
        .is_some_and(|owner| owner != machine)
    {
        return record.pause;
    }
    let paused = desired::get(&subject(record), machine).ok()? == DesiredRuntimeState::Paused;
    owned_state(record, paused)
}

pub fn enrich_owned(records: &mut [SessionRecord]) {
    let Ok(machine) = desired::this_machine_id() else {
        return;
    };
    let Ok(paused) = desired::agents_in_state(&machine, DesiredRuntimeState::Paused) else {
        return;
    };
    for record in records {
        record.pause = owned_state(record, paused.contains(&subject(record)));
    }
}

fn owned_state(record: &SessionRecord, paused: bool) -> Option<PauseState> {
    let held = mailbox::read_paused(&record.scope, &record.id).ok()?.len();
    Some(PauseState {
        paused,
        held_mail: held as u32,
    })
}

#[cfg(test)]
mod tests {
    use crate::authorization::{ACTOR_CLAIM_VERSION, Actor, ActorKind};

    fn actor(kind: ActorKind, id: &str) -> Actor {
        Actor {
            claim_version: ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind,
            id: id.to_string(),
            grants: Vec::new(),
            issued_at_ms: 0,
            expires_at_ms: 0,
            machine_id: None,
            project_id: None,
            parent_id: None,
            reply_source_session: None,
            team_run_id: None,
        }
    }

    // a coordinator mirrors a peer's session and cannot read the peer's
    // pause store, so the row shows the pause the owner sent with the record.
    #[test]
    fn paused_session_projection_and_delivery_keep_owner_authority() {
        {
            let _home = crate::machine::TempStateHome::new();
            let dir = tempfile::tempdir().unwrap();
            let mut record = crate::delivery::tests::sample_record_for_policy(dir.path());
            record.machine_id = Some("mc-peer-owner".to_string());
            assert_eq!(super::projection(&record), None);
            let owners = super::PauseState {
                paused: true,
                held_mail: 2,
            };
            record.pause = Some(owners);
            assert_eq!(super::projection(&record), Some(owners));
        }

        {
            let app = actor(ActorKind::Service, "daemon-client@machine-a");
            let human = |actor: &Actor, source: Option<&str>, id: Option<&str>| {
                super::is_human_send(actor, source, id)
            };
            assert!(human(&app, None, Some("local:3f2a")));
            assert!(human(&actor(ActorKind::HumanDevice, "phone"), None, None));
            assert!(!human(&app, None, Some("local:cli:12")));
            assert!(!human(&app, None, Some("local:lane-heal:r1:9")));
            assert!(!human(&app, None, Some("wait-wake:4")));
            assert!(!human(&app, None, None));
            assert!(!human(&app, Some("r2"), Some("local:3f2a")));
            assert!(!human(&app, None, Some("wake:7")));
            assert!(!human(
                &actor(ActorKind::Service, "machine:peer"),
                None,
                Some("local:3f2a")
            ));
            assert!(!human(
                &actor(ActorKind::AgentSession, "r2"),
                None,
                Some("local:3f2a")
            ));
        }
    }

    // the phone relays a person's words as the daemon-client service; the
    // same actor carries daemon automation, which a pause must still hold.
}
