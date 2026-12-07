//! attenuated caller authority for cloud session content reads. the transport
//! authenticates a machine; only its proof carries the original caller.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use crate::authorization::{Action, Actor, Resource};

pub(crate) const HEADER: &str = "x-team-machine-content-reader";
const MAX_LIFETIME_MS: u64 = 30_000;
const MAX_ENCODED_BYTES: usize = 16_384;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloudContentReader {
    version: u8,
    source_machine: String,
    target_machine: String,
    session_id: String,
    actor: Actor,
    expires_at_ms: u64,
    proof: String,
}

impl CloudContentReader {
    pub(crate) fn mint(
        machine: &crate::machine::Machine,
        target: &str,
        session_id: &str,
        actor: &Actor,
        resource: &Resource,
        deadline_ms: u64,
        now: u64,
    ) -> Result<String> {
        crate::authorization::enforce(actor, Action::SessionContentRead, resource, now)
            .map_err(|decision| anyhow::anyhow!(decision.reason))?;
        if actor.machine_id.as_deref() != Some(machine.id())
            || !matches!(resource, Resource::Session { id, machine_id, .. }
                if id == session_id && machine_id.as_deref() == Some(target))
            || !crate::session_id::is_canonical(session_id)
        {
            bail!("content reader must be attested by its authenticated source machine");
        }
        let mut actor = actor.clone();
        // retain the original scopes: converting a relationship to an explicit
        // session grant would hide changed relationships from the owner.
        actor
            .grants
            .retain(|grant| grant.action == Action::SessionContentRead.as_str());
        actor.reply_source_session = None;
        // the signed issuance bounds this fresh attestation's lifetime without
        // requiring the owner's clock to be at least as far ahead as ours.
        // the authenticated caller's expiry still caps the read authority.
        actor.issued_at_ms = now;
        let mut value = Self {
            version: 1,
            source_machine: machine.id().into(),
            target_machine: target.into(),
            session_id: session_id.into(),
            expires_at_ms: deadline_ms
                .min(now.saturating_add(MAX_LIFETIME_MS))
                .min(actor.expires_at_ms),
            actor,
            proof: String::new(),
        };
        if value.expires_at_ms <= now {
            bail!("content reader is expired");
        }
        value.proof = URL_SAFE_NO_PAD.encode(crate::cloud_devices::hmac_sha256(
            &crate::cloud_spawn_privilege::machine_shared_key(machine, target)?,
            &value.context()?,
        ));
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value)?);
        if encoded.len() > MAX_ENCODED_BYTES {
            bail!("content reader exceeds its bound");
        }
        Ok(encoded)
    }

    pub(crate) fn decode(encoded: &str) -> Result<Self> {
        if encoded.len() > MAX_ENCODED_BYTES {
            bail!("content reader exceeds its bound");
        }
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?).context("decode content reader")
    }

    fn context(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "team-machine-cloud-content-reader-v1",
            self.version,
            &self.source_machine,
            &self.target_machine,
            &self.session_id,
            &self.actor,
            self.expires_at_ms,
        ))?)
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(crate) fn verify(
        &self,
        machine: &crate::machine::Machine,
        fingerprint: &str,
        session_id: &str,
        now: u64,
    ) -> Result<Actor> {
        let source_key = crate::cloud_spawn_privilege::machine_key(&self.source_machine)?;
        if self.version != 1
            || self.target_machine != machine.id()
            || self.session_id != session_id
            || !crate::session_id::is_canonical(session_id)
            || self.actor.machine_id.as_deref() != Some(self.source_machine.as_str())
            || !self.actor.is_current(now)
            || self.expires_at_ms <= now
            || self.expires_at_ms > self.actor.issued_at_ms.saturating_add(MAX_LIFETIME_MS)
            || self.expires_at_ms > self.actor.expires_at_ms
            || self.actor.grants.is_empty()
            || self
                .actor
                .grants
                .iter()
                .any(|grant| grant.action != Action::SessionContentRead.as_str())
            || fingerprint != URL_SAFE_NO_PAD.encode(crate::crypto::sha256(source_key))
        {
            bail!("invalid content reader binding or lifetime");
        }
        let expected = crate::cloud_devices::hmac_sha256(
            &crate::cloud_spawn_privilege::machine_shared_key(machine, &self.source_machine)?,
            &self.context()?,
        );
        if !crate::crypto::constant_time_eq(&URL_SAFE_NO_PAD.decode(&self.proof)?, &expected) {
            bail!("invalid content reader proof");
        }
        let mut actor = self.actor.clone();
        actor.expires_at_ms = self.expires_at_ms;
        Ok(actor)
    }
}
