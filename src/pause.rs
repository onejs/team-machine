//! Pausing a session: nothing automated reaches it, and the session stays
//! alive and idle.
//!
//! The flag is one durable desired state (`paused`) in the agent desired-state
//! store, keyed by the agent id when the session has an agent definition (so a
//! relaunch, respawn or `tm profile start` stays paused and the standing-agent
//! scripts that read `tm profile status` skip it) and by `session:<id>`
//! otherwise. Delivery reads it through [`is_paused`]. Held mail lives in the
//! recipient mailbox's `paused/` directory (`mailbox::hold_paused`), out of
//! reach of the idle nudge, ride-along claims and release.

use anyhow::Result;

use crate::agent_desired_state::{self as desired, DesiredRuntimeState};
use crate::mailbox;
use crate::session::SessionRecord;

/// More held messages than this are not delivered on resume; they go to the
/// app as attachments so the person chooses.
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

/// Message IDs for explicit wakes, including a scheduled `tm session wake --in`.
/// Wakes bypass mail windows and still respect a deliberate session pause.
pub const WAKE_MESSAGE_ID_PREFIX: &str = "wake:";

/// Whether a send is a person's own words. Everything automated carries a
/// source session, a wake id, or arrives as an agent or service actor.
/// Phone and desktop app sends over direct/tunnel auth arrive under the shared
/// `daemon-client@` service actor carrying a client-minted `local:` message id
/// (not `local:cli:` or `local:lane-heal:`).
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
    /// hand the held backlog to the app, which offers it as attachments.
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
    /// held messages delivered the normal way on resume.
    pub delivered: usize,
    /// held messages waiting for the app to offer them.
    pub backlog: usize,
    /// the backlog bodies, returned only by `take`.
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

/// Pause every session sharing this record's subject. Queued agent mail moves
/// into the held directory so the idle nudge cannot submit it.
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

/// Resume: with few held messages, deliver them as one batch the normal way;
/// with more, leave them held for the app, which offers them in the composer.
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

/// The paused flag and held-mail count the session row publishes: this
/// machine's own reading for a session it owns, and the owner's reading,
/// carried on the record by federation, for a mirrored one.
pub fn projection(record: &SessionRecord) -> Option<PauseState> {
    let machine = desired::this_machine_id().ok()?;
    projection_for_machine(record, &machine)
}

/// [`projection`] when the caller already holds this machine's id, avoiding a
/// `machine.json` stat on every session every tick.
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

/// Carries this machine's pause on its own records for federation, reading
/// the desired-state store once for all of them.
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
