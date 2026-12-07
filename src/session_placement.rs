//! Where a new session sits in the session tree. The tree's
//! `rules/session-parent.ts` may move a launch from the parent the engine
//! would give it: anywhere for a launch with no parent, and only inside the
//! launcher's own subtree otherwise, so the launcher still owns and stops it.

use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::federated::{DaemonClient, session_path};
use crate::commands::spawn::SpawnRequest;

#[derive(Serialize)]
struct Request<'a> {
    parent: Option<&'a str>,
    spawner: Option<&'a str>,
    launcher: Option<&'a str>,
    slug: Option<&'a str>,
    agent: Option<&'a str>,
    permissions: Option<&'a str>,
    harness: &'static str,
    command: &'a [String],
    cwd: String,
    project: String,
    task: Option<&'a str>,
}

#[derive(Deserialize, Default)]
struct Decision {
    #[serde(default)]
    parent: Option<References>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum References {
    One(String),
    Ordered(Vec<String>),
}

/// The live session a reference (id, slug or agent name) names anywhere in
/// the fleet, as its session view.
pub(crate) fn live_session(client: &DaemonClient, reference: &str) -> Result<Option<Value>> {
    Ok(client
        .get_json_if_found::<Value>(&session_path(reference, ""))?
        .filter(|view| view.get("live").and_then(Value::as_bool) == Some(true)))
}

fn view_id(view: &Value) -> Option<&str> {
    view.get("id").and_then(Value::as_str)
}

/// The parent a launch records: the rule's first live choice that is allowed,
/// else `default`. Placement never refuses a launch, so a broken rule or an
/// unreachable daemon leaves the session where it would have gone.
pub(crate) fn place(
    request: &SpawnRequest,
    cwd: &Path,
    default: Option<String>,
    spawner: Option<&str>,
) -> Option<String> {
    // a succession keeps its predecessor's place, and a roster-hidden job
    // (an exec shell, a canary) has no place on the roster to choose
    if request.adopt_session_id.is_some()
        || request.env.contains_key(crate::agent_holder::SUCCEEDS_ENV)
        || request.env.contains_key(crate::session::ROSTER_HIDDEN_ENV)
    {
        return default;
    }
    match placed(request, cwd, default.as_deref(), spawner) {
        Ok(Some(parent)) => Some(parent),
        Ok(None) => default,
        Err(error) => {
            eprintln!("warning: {error:#}");
            default
        }
    }
}

fn launcher_kind(request: &SpawnRequest) -> Option<&'static str> {
    let kind = request
        .env
        .get(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
        .and_then(|kind| serde_json::from_str::<crate::authorization::ActorKind>(kind).ok())?;
    // the local desktop/web app connects as `service:daemon-client@<machine>`;
    // a person's direct launch there is not a scheduled job or daemon service.
    if kind == crate::authorization::ActorKind::Service
        && request
            .env
            .get(crate::commands::spawn::FIRST_PROMPT_ACTOR_ENV)
            .and_then(|raw| serde_json::from_str::<crate::events::ActionActor>(raw).ok())
            .is_some_and(|actor| {
                matches!(
                    &actor,
                    crate::events::ActionActor::Principal {
                        actor_kind: crate::authorization::ActorKind::Service,
                        ..
                    }
                ) && request.is_person_launch(&actor)
            })
    {
        return Some(crate::authorization::ActorKind::HumanDevice.as_str());
    }
    Some(kind.as_str())
}

fn placed(
    request: &SpawnRequest,
    cwd: &Path,
    default: Option<&str>,
    spawner: Option<&str>,
) -> Result<Option<String>> {
    let input = Request {
        parent: default,
        spawner,
        launcher: launcher_kind(request),
        slug: request.launch.slug.as_deref(),
        agent: request.launch.agent.as_deref(),
        permissions: request.launch.permissions.as_deref(),
        harness: crate::harness::Harness::detect(&request.command).as_str(),
        command: &request.command,
        project: crate::projects::ProjectRecord::derive(cwd, None).name,
        cwd: cwd.display().to_string(),
        task: request.launch.task.as_deref(),
    };
    let decision: Decision =
        crate::policy_command::decide("session-parent", &serde_json::json!({}), &input)?;
    let references = match decision.parent {
        None => return Ok(None),
        Some(References::One(reference)) => vec![reference],
        Some(References::Ordered(references)) => references,
    };
    let client = DaemonClient::load_fleet()?;
    for reference in references {
        let Some(view) = live_session(&client, &reference)? else {
            continue;
        };
        let Some(id) = view_id(&view) else { continue };
        if default.is_none_or(|owner| within(&client, &view, owner).unwrap_or(false)) {
            return Ok(Some(id.to_string()));
        }
    }
    Ok(None)
}

/// Is `view` the session `owner` or one of its descendants?
fn within(client: &DaemonClient, view: &Value, owner: &str) -> Result<bool> {
    let mut current = view.clone();
    for _ in 0..32 {
        if view_id(&current) == Some(owner) {
            return Ok(true);
        }
        let Some(parent) = current.get("parent_id").and_then(Value::as_str) else {
            return Ok(false);
        };
        if parent == owner {
            return Ok(true);
        }
        let Some(next) = client.get_json_if_found::<Value>(&session_path(parent, ""))? else {
            return Ok(false);
        };
        current = next;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authorization::{ActorKind, LAUNCH_ACTOR_KIND_ENV};
    use crate::commands::spawn::FIRST_PROMPT_ACTOR_ENV;
    use crate::events::ActionActor;

    fn spawn_with(
        launch_kind: ActorKind,
        first_actor: ActionActor,
        lifecycle_managed: bool,
    ) -> SpawnRequest {
        let mut req = SpawnRequest::default();
        req.lifecycle_managed = lifecycle_managed;
        req.env.insert(
            LAUNCH_ACTOR_KIND_ENV.to_string(),
            serde_json::to_string(&launch_kind).unwrap(),
        );
        req.env.insert(
            FIRST_PROMPT_ACTOR_ENV.to_string(),
            serde_json::to_string(&first_actor).unwrap(),
        );
        req
    }

    #[test]
    fn direct_app_person_launch_is_not_classified_as_service() {
        let app = ActionActor::Principal {
            actor_kind: ActorKind::Service,
            id: "daemon-client@mc-test".into(),
            label: None,
            machine_id: Some("mc-test".into()),
        };
        assert_eq!(
            launcher_kind(&spawn_with(ActorKind::Service, app.clone(), false)),
            Some("human_device")
        );
        assert_eq!(
            launcher_kind(&spawn_with(ActorKind::Service, app, true)),
            Some("service")
        );
        let scheduled = ActionActor::Principal {
            actor_kind: ActorKind::LocalCli,
            id: "cli:scheduled-run@mc-test".into(),
            label: None,
            machine_id: Some("mc-test".into()),
        };
        assert_eq!(
            launcher_kind(&spawn_with(ActorKind::Service, scheduled, false)),
            Some("service")
        );
        let peer = ActionActor::Principal {
            actor_kind: ActorKind::Service,
            id: "machine:mc-peer".into(),
            label: None,
            machine_id: Some("mc-peer".into()),
        };
        assert_eq!(
            launcher_kind(&spawn_with(ActorKind::Service, peer, false)),
            Some("service")
        );
    }
}
