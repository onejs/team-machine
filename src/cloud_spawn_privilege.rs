//! machine-to-machine privilege provenance over the existing cloud carrier.
//! the shared proof key comes from the same pinned X25519 identities as cloud
//! capabilities, never from a key or model asserted by a requesting device.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloudSpawnPrivilege {
    version: u8,
    source_machine: String,
    target_machine: String,
    source_session: String,
    origin: crate::policy::PrivilegeOrigin,
    issued_at_ms: u64,
    body_digest: String,
    proof: String,
}

pub(crate) fn machine_key(machine_id: &str) -> Result<[u8; 32]> {
    // devices and machines are separate principal classes. an approved phone
    // must never acquire session privilege authority, even on an ID collision.
    if crate::cloud_fleet::is_device_active(machine_id)? {
        bail!("privilege provenance requires a machine principal");
    }
    let key = crate::cloud_fleet::active_machine_key(machine_id)?
        .context("privilege provenance machine is not approved")?;
    URL_SAFE_NO_PAD
        .decode(key)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid pinned machine key"))
}

fn shared_key(private: [u8; 32], public: [u8; 32]) -> Result<[u8; 32]> {
    tm_machine::crypto::x25519_shared(&private, &public)
        .context("invalid privilege provenance shared key")
}

pub(crate) fn machine_shared_key(
    machine: &crate::machine::Machine,
    peer: &str,
) -> Result<[u8; 32]> {
    let private = machine
        .encryption_private_key()?
        .context("machine encryption key unavailable")?;
    shared_key(private, machine_key(peer)?)
}

impl CloudSpawnPrivilege {
    pub(crate) fn mint(
        machine: &crate::machine::Machine,
        target: &str,
        session: &str,
        origin: crate::policy::PrivilegeOrigin,
        body_digest: String,
    ) -> Result<Self> {
        Self::mint_with_key(
            machine.id(),
            target,
            session,
            origin,
            body_digest,
            crate::session::now_ms(),
            machine_shared_key(machine, target)?,
        )
    }

    fn mint_with_key(
        source: &str,
        target: &str,
        session: &str,
        origin: crate::policy::PrivilegeOrigin,
        body_digest: String,
        issued_at_ms: u64,
        key: [u8; 32],
    ) -> Result<Self> {
        let mut value = Self {
            version: 1,
            source_machine: source.into(),
            target_machine: target.into(),
            source_session: session.into(),
            origin,
            issued_at_ms,
            body_digest,
            proof: String::new(),
        };
        value.proof =
            URL_SAFE_NO_PAD.encode(crate::cloud_devices::hmac_sha256(&key, &value.context()?));
        Ok(value)
    }

    fn context(&self) -> Result<Vec<u8>> {
        // serialize an explicit tuple so the proof never includes itself and
        // JSON object ordering on the JavaScript bridge cannot change it.
        Ok(serde_json::to_vec(&(
            "team-machine-cloud-spawn-privilege-v1",
            self.version,
            &self.source_machine,
            &self.target_machine,
            &self.source_session,
            &self.origin,
            self.issued_at_ms,
            &self.body_digest,
        ))?)
    }

    pub(crate) fn verify(
        &self,
        machine: &crate::machine::Machine,
        source: &str,
        body_digest: &str,
        now: u64,
    ) -> Result<crate::policy::PrivilegeOrigin> {
        self.verify_with_key(
            source,
            machine.id(),
            body_digest,
            now,
            machine_shared_key(machine, source)?,
        )
    }

    fn verify_with_key(
        &self,
        source: &str,
        target: &str,
        body_digest: &str,
        now: u64,
        key: [u8; 32],
    ) -> Result<crate::policy::PrivilegeOrigin> {
        if self.version != 1
            || self.source_machine != source
            || self.target_machine != target
            || self.body_digest != body_digest
            || self.source_session.trim().is_empty()
            || self.origin.session.trim().is_empty()
            || now.abs_diff(self.issued_at_ms)
                > crate::cloud_devices::DEVICE_PROOF_SKEW_TOLERANCE_MS
        {
            bail!("invalid privilege provenance binding or lifetime");
        }
        let proof = URL_SAFE_NO_PAD.decode(&self.proof)?;
        let expected = crate::cloud_devices::hmac_sha256(&key, &self.context()?);
        if !crate::crypto::constant_time_eq(&proof, &expected) {
            bail!("invalid privilege provenance proof");
        }
        Ok(self.origin.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(model: &str, effort: &str) -> crate::policy::PrivilegeOrigin {
        crate::policy::PrivilegeOrigin {
            session: "origin-lg".into(),
            model: Some(model.into()),
            effort: Some(effort.into()),
            runner: Some("codex".into()),
        }
    }

    #[test]
    fn cloud_privilege_proofs_bind_the_command_and_session() {
        {
            let source = [17; 32];
            let target = [29; 32];
            let target_public = x25519_dalek::x25519(target, x25519_dalek::X25519_BASEPOINT_BYTES);
            let source_public = x25519_dalek::x25519(source, x25519_dalek::X25519_BASEPOINT_BYTES);
            let source_key = shared_key(source, target_public).unwrap();
            let target_key = shared_key(target, source_public).unwrap();
            assert_eq!(source_key, target_key);
            assert!(shared_key(source, [0; 32]).is_err());
            let proof = CloudSpawnPrivilege::mint_with_key(
                "source",
                "target",
                "session-auth",
                origin("gpt-6.1-sol", "high"),
                "body-digest".into(),
                1000,
                source_key,
            )
            .unwrap();
            assert_eq!(
                proof
                    .verify_with_key("source", "target", "body-digest", 2000, target_key)
                    .unwrap(),
                origin("gpt-6.1-sol", "high")
            );
            for (source, target, digest, now, key) in [
                ("other", "target", "body-digest", 2000, target_key),
                ("source", "other", "body-digest", 2000, target_key),
                ("source", "target", "other-command", 2000, target_key),
                (
                    "source",
                    "target",
                    "body-digest",
                    crate::cloud_devices::DEVICE_PROOF_SKEW_TOLERANCE_MS + 1_001,
                    target_key,
                ),
                ("source", "target", "body-digest", 2000, [99; 32]),
            ] {
                assert!(
                    proof
                        .verify_with_key(source, target, digest, now, key)
                        .is_err()
                );
            }
            for field in ["source_session", "origin", "proof", "version"] {
                let mut forged = proof.clone();
                match field {
                    "source_session" => forged.source_session = "borrowed-session".into(),
                    "origin" => forged.origin.model = Some("forged-model".into()),
                    "proof" => forged.proof = URL_SAFE_NO_PAD.encode([0; 32]),
                    _ => forged.version = 2,
                }
                assert!(
                    forged
                        .verify_with_key("source", "target", "body-digest", 2000, target_key)
                        .is_err()
                );
            }
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            std::fs::create_dir_all(home.join("config")).unwrap();
            std::fs::write(
                home.join("config/hooks.yaml"),
                r#"privilege:
  enabled: true
  confirm_window_ms: 300000
  allowed_models:
    - model_regex: '(?i)(?:^|[^a-z0-9])alpha(?:$|[^a-z0-9])'
      effort_regex: '(?i)^(high|xhigh)$'
"#,
            )
            .unwrap();
            let caller = |session: &str, origin| crate::policy::PrivilegeCaller {
                session: session.into(),
                permissions: Some("global:worker".into()),
                model: None,
                effort: None,
                runner: None,
                origin,
            };
            // the existing cloud bridge drops the origin. repeated requests cannot
            // reach confirmation without authenticated propagation.
            for now in [1000, 2000] {
                let denied = crate::policy::privilege_verdict(
                    "sudo -n true",
                    &caller("baseline", None),
                    now,
                )
                .unwrap();
                assert!(denied.is_block());
                assert!(!denied.reason.unwrap().contains("Rerun"));
            }
            let proof = CloudSpawnPrivilege::mint_with_key(
                "source",
                "target",
                "session-auth",
                origin("gpt-6.1-alpha", "high"),
                "digest".into(),
                1000,
                [7; 32],
            )
            .unwrap();
            let verified = proof
                .verify_with_key("source", "target", "digest", 2000, [7; 32])
                .unwrap();
            let first = crate::policy::privilege_verdict(
                "sudo -n true",
                &caller("shell-a", Some(verified.clone())),
                2000,
            )
            .unwrap();
            assert!(first.is_block());
            assert!(first.reason.unwrap().contains("Rerun"));
            assert!(
                crate::policy::privilege_verdict(
                    "sudo -n true",
                    &caller("shell-b", Some(verified.clone())),
                    3000
                )
                .is_none()
            );
            assert!(
                crate::policy::privilege_verdict(
                    "sudo -n true",
                    &caller("shell-c", Some(verified)),
                    4000
                )
                .unwrap()
                .is_block()
            );
            let proof = CloudSpawnPrivilege::mint_with_key(
                "source",
                "target",
                "session-md",
                origin("gpt-6.1-alpha", "medium"),
                "digest".into(),
                1000,
                [7; 32],
            )
            .unwrap();
            for now in [2000, 3000] {
                let verified = proof
                    .verify_with_key("source", "target", "digest", now, [7; 32])
                    .unwrap();
                let denied = crate::policy::privilege_verdict(
                    "sudo -n true",
                    &caller("medium", Some(verified)),
                    now,
                )
                .unwrap();
                assert!(denied.is_block());
                assert!(!denied.reason.unwrap().contains("Rerun"));
            }
        }
    }
}
