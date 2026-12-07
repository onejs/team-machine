use std::path::Path;

use anyhow::{Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use crate::authorization::{Action, Actor, ActorKind, Resource};

pub(crate) fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name.as_bytes()[0].is_ascii_lowercase()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        bail!(
            "service name must start with a lowercase letter and contain only lowercase letters, digits or hyphens (maximum 64 bytes)"
        );
    }
    Ok(())
}

pub(crate) fn registration_name(source: &str) -> Option<&str> {
    source
        .strip_prefix("service:")
        .filter(|name| !name.contains('@'))
}

pub(crate) fn qualified_name(source: &str) -> Option<(&str, &str)> {
    let (name, machine) = source.strip_prefix("service:")?.split_once('@')?;
    (validate_name(name).is_ok() && !machine.is_empty()).then_some((name, machine))
}

pub(crate) fn validate_source(source: &str, actor: &Actor) -> Result<()> {
    if source.starts_with("service:")
        && (qualified_name(source).is_none()
            || actor.kind != ActorKind::Service
            || actor.id != source)
    {
        bail!("service source attribution requires its registered service actor");
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Registration {
    name: String,
    machine_id: String,
}

// registration is local authorization metadata. the existing send RPC carries
// the resulting source and actor through the fleet; no second message route.
pub(crate) fn register(
    root: &Path,
    machine_id: &str,
    name: &str,
    actor: &Actor,
    now_ms: u64,
) -> Result<Actor> {
    validate_name(name)?;
    if actor.kind != ActorKind::Service
        || actor.id != format!("daemon-client@{machine_id}")
        || actor.machine_id.as_deref() != Some(machine_id)
    {
        bail!("named service registration requires this host's authenticated daemon client");
    }
    crate::authorization::enforce(
        actor,
        Action::ServiceRegister,
        &Resource::machine(machine_id),
        now_ms,
    )
    .map_err(|decision| anyhow::anyhow!("service registration denied: {}", decision.reason))?;
    let registration = Registration {
        name: name.into(),
        machine_id: machine_id.into(),
    };
    let path = root.join("service-senders").join(format!("{name}.json"));
    match std::fs::read(&path) {
        Ok(bytes) => {
            if serde_json::from_slice::<Registration>(&bytes)? != registration {
                bail!("service registration belongs to another machine");
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::paths::atomic_write_private(&path, &serde_json::to_vec(&registration)?)?;
        }
        Err(error) => return Err(error.into()),
    }
    let mut service = actor.clone();
    service.kind = ActorKind::Service;
    service.id = format!("service:{name}@{machine_id}");
    service.machine_id = Some(machine_id.into());
    Ok(service)
}

// the cloud carrier authenticates the sending machine, not its registered
// service. attest the existing actor without replacing it with the relay's grants.
#[derive(Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloudServiceSender {
    actor: Actor,
    target_machine: String,
    target_session: String,
    body_digest: String,
    proof: String,
}

impl CloudServiceSender {
    pub(crate) fn mint(
        machine: &crate::machine::Machine,
        target_machine: &str,
        target_session: &str,
        actor: &Actor,
        body_digest: String,
    ) -> Result<Self> {
        Self::mint_with_key(
            machine.id(),
            target_machine,
            target_session,
            actor,
            body_digest,
            crate::cloud_spawn_privilege::machine_shared_key(machine, target_machine)?,
        )
    }

    fn mint_with_key(
        source: &str,
        target_machine: &str,
        target_session: &str,
        actor: &Actor,
        body_digest: String,
        key: [u8; 32],
    ) -> Result<Self> {
        validate_source(&actor.id, actor)?;
        if qualified_name(&actor.id).map(|(_, host)| host) != Some(source)
            || actor.machine_id.as_deref() != Some(source)
        {
            bail!("cloud service sender must belong to the attesting host");
        }
        let mut value = Self {
            actor: actor.clone(),
            target_machine: target_machine.into(),
            target_session: target_session.into(),
            body_digest,
            proof: String::new(),
        };
        value.proof =
            URL_SAFE_NO_PAD.encode(crate::cloud_devices::hmac_sha256(&key, &value.context()?));
        Ok(value)
    }

    fn context(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "team-machine-cloud-service-sender-v1",
            &self.actor,
            &self.target_machine,
            &self.target_session,
            &self.body_digest,
        ))?)
    }

    pub(crate) fn verify(
        &self,
        machine: &crate::machine::Machine,
        source: &str,
        target_session: &str,
        body_digest: &str,
        now_ms: u64,
    ) -> Result<Actor> {
        self.verify_with_key(
            source,
            machine.id(),
            target_session,
            body_digest,
            now_ms,
            crate::cloud_spawn_privilege::machine_shared_key(machine, source)?,
        )
    }

    fn verify_with_key(
        &self,
        source: &str,
        target_machine: &str,
        target_session: &str,
        body_digest: &str,
        now_ms: u64,
        key: [u8; 32],
    ) -> Result<Actor> {
        validate_source(&self.actor.id, &self.actor)?;
        if qualified_name(&self.actor.id).map(|(_, host)| host) != Some(source)
            || self.actor.machine_id.as_deref() != Some(source)
            || self.target_machine != target_machine
            || self.target_session != target_session
            || self.body_digest != body_digest
            || !self.actor.is_current(now_ms)
        {
            bail!("invalid cloud service sender binding or lifetime");
        }
        let proof = URL_SAFE_NO_PAD.decode(&self.proof)?;
        let expected = crate::cloud_devices::hmac_sha256(&key, &self.context()?);
        if !crate::crypto::constant_time_eq(&proof, &expected) {
            bail!("invalid cloud service sender proof");
        }
        Ok(self.actor.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authorization::{ACTOR_CLAIM_VERSION, ActorGrant};
    use crate::config_engine::{PermissionScope, RelationshipScope};

    fn daemon_client() -> Actor {
        Actor {
            claim_version: ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind: ActorKind::Service,
            id: "daemon-client@host-a".into(),
            grants: vec![ActorGrant {
                action: Action::ServiceRegister.as_str().into(),
                scope: PermissionScope::Relationship(RelationshipScope::Network),
            }],
            issued_at_ms: 1,
            expires_at_ms: 100,
            machine_id: Some("host-a".into()),
            project_id: None,
            parent_id: None,
            reply_source_session: None,
            team_run_id: None,
        }
    }

    #[test]
    fn service_registration_and_delivery_preserve_narrow_verified_grants() {
        {
            let root = tempfile::tempdir().unwrap();
            let actor = daemon_client();
            let service = register(root.path(), "host-a", "land-queue", &actor, 10).unwrap();
            assert_eq!(service.kind, ActorKind::Service);
            assert_eq!(service.id, "service:land-queue@host-a");
            assert!(!service.kind.is_human());
            assert_eq!(service.grants, actor.grants);
            assert_eq!(
                register(root.path(), "host-a", "land-queue", &actor, 11).unwrap(),
                service
            );
            assert!(register(root.path(), "host-b", "land-queue", &actor, 11).is_err());
            assert_eq!(qualified_name(&service.id), Some(("land-queue", "host-a")));
            validate_source(&service.id, &service).unwrap();
            assert!(validate_source(&service.id, &actor).is_err());
            assert!(validate_source("service:land-queue@host-b", &service).is_err());
            assert!(validate_source("service:land-queue", &service).is_err());
            validate_source("ab-worker", &actor).unwrap();
        }

        {
            let root = tempfile::tempdir().unwrap();
            for kind in [
                ActorKind::AgentSession,
                ActorKind::HumanDevice,
                ActorKind::LocalCli,
            ] {
                let mut actor = daemon_client();
                actor.kind = kind;
                assert!(register(root.path(), "host-a", "land-queue", &actor, 10).is_err());
            }
            let mut actor = daemon_client();
            assert!(register(root.path(), "host-a", "land-queue", &actor, 101).is_err());
            actor.grants.clear();
            assert!(register(root.path(), "host-a", "land-queue", &actor, 10).is_err());
            assert!(!root.path().join("service-senders").exists());
        }

        {
            let root = tempfile::tempdir().unwrap();
            let service = register(root.path(), "host-a", "ops", &daemon_client(), 10).unwrap();
            let key = [23; 32];
            let proof = CloudServiceSender::mint_with_key(
                "host-a",
                "host-b",
                "s100",
                &service,
                "message-digest".into(),
                key,
            )
            .unwrap();
            // cross the sidecar's JSON boundary and reload before using the claim.
            let proof: CloudServiceSender =
                serde_json::from_slice(&serde_json::to_vec(&proof).unwrap()).unwrap();
            let verify = |proof: &CloudServiceSender, source, target, session, digest, now, key| {
                proof.verify_with_key(source, target, session, digest, now, key)
            };
            assert_eq!(
                verify(
                    &proof,
                    "host-a",
                    "host-b",
                    "s100",
                    "message-digest",
                    11,
                    key
                )
                .unwrap(),
                service
            );
            for (source, target, session, digest, now, candidate_key) in [
                ("host-c", "host-b", "s100", "message-digest", 11, key),
                ("host-a", "host-c", "s100", "message-digest", 11, key),
                ("host-a", "host-b", "s101", "message-digest", 11, key),
                ("host-a", "host-b", "s100", "changed-message", 11, key),
                ("host-a", "host-b", "s100", "message-digest", 101, key),
                ("host-a", "host-b", "s100", "message-digest", 11, [24; 32]),
            ] {
                assert!(
                    verify(&proof, source, target, session, digest, now, candidate_key).is_err()
                );
            }
            let mut forged = proof.clone();
            forged.actor.grants.clear();
            assert!(
                verify(
                    &forged,
                    "host-a",
                    "host-b",
                    "s100",
                    "message-digest",
                    11,
                    key
                )
                .is_err()
            );
            let mut forged = proof.clone();
            forged.actor.machine_id = Some("host-c".into());
            assert!(
                verify(
                    &forged,
                    "host-a",
                    "host-b",
                    "s100",
                    "message-digest",
                    11,
                    key
                )
                .is_err()
            );
            assert!(
                CloudServiceSender::mint_with_key(
                    "host-c",
                    "host-b",
                    "s100",
                    &service,
                    "message-digest".into(),
                    key,
                )
                .is_err()
            );
            assert!(
                CloudServiceSender::mint_with_key(
                    "host-a",
                    "host-b",
                    "s100",
                    &daemon_client(),
                    "message-digest".into(),
                    key,
                )
                .is_err()
            );
        }
    }
}
