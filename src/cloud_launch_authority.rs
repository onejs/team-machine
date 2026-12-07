//! caller authority bound to one cloud launch, respawn, lookup or settlement.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use crate::authorization::{Action, Actor, Resource};

const MAX_LIFETIME_MS: u64 = 30_000;
const MAX_ENCODED_BYTES: usize = 16_384;
pub(crate) const RESPAWN_HEADER: &str = "x-team-machine-respawn-origin";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LaunchOperation {
    Spawn,
    Respawn,
    Lookup,
    Settle,
}

impl LaunchOperation {
    pub(crate) fn action(self) -> Action {
        match self {
            Self::Lookup => Action::FleetObserve,
            Self::Settle | Self::Spawn => Action::SessionSpawn,
            Self::Respawn => Action::SessionStop,
        }
    }

    fn binds_body(self) -> bool {
        matches!(self, Self::Spawn | Self::Respawn)
    }

    fn valid_token(self, token: &str) -> bool {
        if self == Self::Respawn {
            !token.is_empty() && token.len() <= 200 && !token.chars().any(char::is_control)
        } else {
            crate::launch_receipt::is_launch_token(token)
        }
    }

    pub(crate) fn for_route(method: &str, path: &str) -> Option<Self> {
        match (method, path) {
            ("GET", "/api/fleet/launch-lookup") => Some(Self::Lookup),
            ("POST", "/api/fleet/launch-settle") => Some(Self::Settle),
            _ => None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloudLaunchAuthority {
    version: u8,
    source_machine: String,
    target_machine: String,
    launch_token: String,
    operation: LaunchOperation,
    actor: Actor,
    expires_at_ms: u64,
    proof: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_digest: Option<String>,
}

impl CloudLaunchAuthority {
    pub(crate) fn mint(
        machine: &crate::machine::Machine,
        target: &str,
        launch_token: &str,
        operation: LaunchOperation,
        actor: &Actor,
        deadline_ms: u64,
        now: u64,
    ) -> Result<String> {
        Self::new(
            machine,
            target,
            launch_token,
            operation,
            actor,
            deadline_ms,
            now,
        )?
        .encode(machine)
    }

    fn new(
        machine: &crate::machine::Machine,
        target: &str,
        launch_token: &str,
        operation: LaunchOperation,
        actor: &Actor,
        deadline_ms: u64,
        now: u64,
    ) -> Result<Self> {
        // body operations check their full resource in the owning handler.
        if !operation.binds_body() {
            crate::authorization::enforce(
                actor,
                operation.action(),
                &Resource::machine(target),
                now,
            )
            .map_err(|decision| anyhow::anyhow!(decision.reason))?;
        }
        if actor.machine_id.as_deref() != Some(machine.id()) || !operation.valid_token(launch_token)
        {
            bail!("launch authority must be attested by its authenticated source machine");
        }
        let mut actor = actor.clone();
        // preserve scopes so the target evaluates the original machine grant.
        if !operation.binds_body() {
            actor
                .grants
                .retain(|grant| grant.action == operation.action().as_str());
        }
        actor.reply_source_session = None;
        // bind this fresh attestation's lifetime to its signed issuance rather
        // than the owner's clock. the original caller's expiry still caps it.
        actor.issued_at_ms = now;
        let value = Self {
            version: 1,
            source_machine: machine.id().into(),
            target_machine: target.into(),
            launch_token: launch_token.into(),
            operation,
            expires_at_ms: deadline_ms
                .min(now.saturating_add(MAX_LIFETIME_MS))
                .min(actor.expires_at_ms),
            actor,
            proof: String::new(),
            body_digest: None,
        };
        if value.expires_at_ms <= now {
            bail!("launch authority is expired");
        }
        Ok(value)
    }

    fn encode(mut self, machine: &crate::machine::Machine) -> Result<String> {
        self.proof = URL_SAFE_NO_PAD.encode(crate::cloud_devices::hmac_sha256(
            &crate::cloud_spawn_privilege::machine_shared_key(machine, &self.target_machine)?,
            &self.context()?,
        ));
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&self)?);
        anyhow::ensure!(
            encoded.len() <= MAX_ENCODED_BYTES,
            "launch authority exceeds its bound"
        );
        Ok(encoded)
    }

    pub(crate) fn decode(encoded: &str) -> Result<Self> {
        if encoded.len() > MAX_ENCODED_BYTES {
            bail!("launch authority exceeds its bound");
        }
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?).context("decode launch authority")
    }

    pub(crate) fn mint_body(
        machine: &crate::machine::Machine,
        target: &str,
        launch_token: &str,
        operation: LaunchOperation,
        actor: &Actor,
        body_digest: String,
        now: u64,
    ) -> Result<String> {
        anyhow::ensure!(operation.binds_body(), "launch operation requires no body");
        let mut value = Self::new(
            machine,
            target,
            launch_token,
            operation,
            actor,
            now.saturating_add(MAX_LIFETIME_MS),
            now,
        )?;
        value.body_digest = Some(body_digest);
        value.encode(machine)
    }

    pub(crate) fn verify_body(
        &self,
        machine: &crate::machine::Machine,
        source: &str,
        launch_token: &str,
        operation: LaunchOperation,
        body_digest: &str,
        now: u64,
    ) -> Result<Actor> {
        anyhow::ensure!(
            operation.binds_body()
                && self.source_machine == source
                && self.body_digest.as_deref() == Some(body_digest),
            "invalid launch authority body binding"
        );
        let fingerprint = URL_SAFE_NO_PAD.encode(crate::crypto::sha256(
            crate::cloud_spawn_privilege::machine_key(source)?,
        ));
        self.verify(machine, &fingerprint, launch_token, operation, now)
    }

    fn context(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "team-machine-cloud-launch-authority-v1",
            self.version,
            &self.source_machine,
            &self.target_machine,
            &self.launch_token,
            self.operation,
            &self.actor,
            self.expires_at_ms,
            &self.body_digest,
        ))?)
    }

    pub(crate) fn verify(
        &self,
        machine: &crate::machine::Machine,
        fingerprint: &str,
        launch_token: &str,
        operation: LaunchOperation,
        now: u64,
    ) -> Result<Actor> {
        let source_key = crate::cloud_spawn_privilege::machine_key(&self.source_machine)?;
        if self.version != 1
            || self.target_machine != machine.id()
            || self.launch_token != launch_token
            || self.operation != operation
            || !operation.valid_token(launch_token)
            || self.actor.machine_id.as_deref() != Some(self.source_machine.as_str())
            || !self.actor.is_current(now)
            || self.expires_at_ms <= now
            || self.expires_at_ms > self.actor.issued_at_ms.saturating_add(MAX_LIFETIME_MS)
            || self.expires_at_ms > self.actor.expires_at_ms
            || self.actor.grants.is_empty()
            || (!operation.binds_body()
                && self
                    .actor
                    .grants
                    .iter()
                    .any(|grant| grant.action != operation.action().as_str()))
            || fingerprint != URL_SAFE_NO_PAD.encode(crate::crypto::sha256(source_key))
        {
            bail!("invalid launch authority binding or lifetime");
        }
        let expected = crate::cloud_devices::hmac_sha256(
            &crate::cloud_spawn_privilege::machine_shared_key(machine, &self.source_machine)?,
            &self.context()?,
        );
        if !crate::crypto::constant_time_eq(&URL_SAFE_NO_PAD.decode(&self.proof)?, &expected) {
            bail!("invalid launch authority proof");
        }
        let mut actor = self.actor.clone();
        actor.expires_at_ms = self.expires_at_ms;
        if !operation.binds_body() {
            crate::authorization::enforce(
                &actor,
                operation.action(),
                &Resource::machine(machine.id()),
                now,
            )
            .map_err(|decision| anyhow::anyhow!(decision.reason))?;
        }
        Ok(actor)
    }
}
