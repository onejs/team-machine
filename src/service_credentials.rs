//! durable, revocable bearer bindings to a single service actor and send grant.

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde::{Deserialize, Serialize};

use crate::authorization::{Action, Actor, ActorGrant, ActorKind};
use crate::config_engine::{ExplicitResourceKind, PermissionScope};

const PREFIX: &str = "tm-service-v1.";

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// mint a send credential on the local daemon; write the secret only to this file.
    Mint {
        #[arg(long)]
        service: String,
        #[arg(long)]
        recipient: String,
        #[arg(long)]
        expires_in: String,
        #[arg(long)]
        output: std::path::PathBuf,
    },
    /// revoke a credential by its public id.
    Revoke { id: String },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct MintRequest {
    pub service: String,
    pub recipient: String,
    pub ttl_ms: u64,
}

// deliberately no Debug: neither HTTP diagnostics nor CLI output should print a bearer.
#[derive(Serialize, Deserialize)]
pub(crate) struct Issued {
    pub id: String,
    pub token: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Credential {
    token_hash: String,
    pub actor: Actor,
    pub recipient: String,
    pub recipient_id: String,
}

fn path(id: &str) -> Result<std::path::PathBuf> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid service credential id");
    }
    Ok(crate::paths::state_dir()?
        .join("service-credentials")
        .join(format!("{id}.json")))
}

pub(crate) fn mint(
    request: MintRequest,
    recipient_id: String,
    machine_id: &str,
    now: u64,
) -> Result<Issued> {
    crate::service_sender::validate_name(&request.service)?;
    if request.ttl_ms == 0 || request.ttl_ms > crate::authorization::MAX_SESSION_ACTOR_TTL_MS {
        bail!("credential lifetime must be positive and at most seven days");
    }
    let id = crate::federation::random_hex(16);
    let token = format!("{PREFIX}{id}.{}", crate::federation::random_hex(32));
    let mut actor = Actor::unprivileged(
        ActorKind::Service,
        format!("service:{}@{machine_id}", request.service),
        now,
    );
    actor.machine_id = Some(machine_id.to_owned());
    actor.expires_at_ms = now
        .checked_add(request.ttl_ms)
        .context("credential expiry overflow")?;
    actor.grants = vec![ActorGrant {
        action: Action::SessionSend.as_str().into(),
        scope: PermissionScope::Resource {
            kind: ExplicitResourceKind::Session,
            resource: recipient_id.clone(),
        },
    }];
    let expires_at_ms = actor.expires_at_ms;
    let credential = Credential {
        token_hash: crate::federation::sha256_hex(token.as_bytes()),
        actor,
        recipient: request.recipient,
        recipient_id,
    };
    crate::paths::atomic_write_private(&path(&id)?, &serde_json::to_vec(&credential)?)?;
    Ok(Issued {
        id,
        token,
        expires_at_ms,
    })
}

pub(crate) fn is_credential(token: &str) -> bool {
    token.starts_with(PREFIX)
}

pub(crate) fn verify(token: &str, now: u64) -> Result<Credential> {
    let (id, _) = token
        .strip_prefix(PREFIX)
        .context("invalid service credential")?
        .split_once('.')
        .context("invalid service credential")?;
    let credential: Credential = serde_json::from_slice(&std::fs::read(path(id)?)?)?;
    if !crate::crypto::constant_time_eq(
        credential.token_hash.as_bytes(),
        crate::federation::sha256_hex(token.as_bytes()).as_bytes(),
    ) || !credential.actor.is_current(now)
    {
        bail!("invalid service credential");
    }
    Ok(credential)
}

pub(crate) fn revoke(id: &str) -> Result<()> {
    std::fs::remove_file(path(id)?).context("revoke service credential")
}

pub fn run(command: Command) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load()?;
    match command {
        Command::Mint {
            service,
            recipient,
            expires_in,
            output,
        } => {
            if output.exists() {
                bail!("credential output already exists");
            }
            let ttl_ms = crate::timeutil::parse_duration_ms(&expires_in)?;
            let issued: Issued = client.post_json(
                "/api/service-credentials",
                &MintRequest {
                    service,
                    recipient,
                    ttl_ms,
                },
            )?;
            crate::paths::atomic_write_private(&output, issued.token.as_bytes())?;
            println!(
                "Credential {} created; secret written to the requested file",
                issued.id
            );
        }
        Command::Revoke { id } => {
            let _: serde_json::Value = client.post_json(
                &format!("/api/service-credentials/{id}/revoke"),
                &serde_json::json!({}),
            )?;
            println!("Credential revoked");
        }
    }
    Ok(0)
}

fn service_endpoint(origin: &str) -> Result<reqwest::Url> {
    let endpoint = reqwest::Url::parse(origin).context("invalid service endpoint")?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || endpoint.path() != "/"
    {
        bail!("service endpoint must be an HTTP origin without credentials, query or path");
    }
    if endpoint.scheme() == "http"
        && !endpoint.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    {
        bail!("service endpoint requires HTTPS outside loopback");
    }
    Ok(endpoint)
}

/// the builder path runs before state initialization and never constructs a local daemon client.
pub(crate) fn send(mut request: crate::cli::SendRequest) -> Result<i32> {
    let endpoint =
        std::env::var("TM_SERVICE_ENDPOINT").context("TM_SERVICE_ENDPOINT is required")?;
    let token = std::env::var("TM_SERVICE_TOKEN").context("TM_SERVICE_TOKEN is required")?;
    let mut endpoint = service_endpoint(&endpoint)?;
    let source = request
        .source_session
        .as_deref()
        .context("credential sends require --service")?;
    if request.machine.is_some()
        || request.children_recursive.is_some()
        || request.priority.bypasses_throttle()
        || request.wake_cold
        || request.unverified
        || !request.attachments.is_empty()
        || !request.enter
    {
        bail!("service credentials permit ordinary text sends only");
    }
    if request.read_stdin {
        use std::io::Read;
        request.text.clear();
        std::io::stdin().read_to_string(&mut request.text)?;
    }
    endpoint
        .path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid service endpoint"))?
        .extend(["api", "sessions", &request.session, "send"]);
    let message_id = crate::federation::random_hex(16);
    let response = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(60))
        .build()?
        .post(endpoint)
        .bearer_auth(token)
        .json(&serde_json::json!({
            "text": request.text, "source_session": source,
            "client_message_id": message_id,
        }))
        .send()
        .context("service message request failed")?;
    if !response.status().is_success() {
        bail!("service message refused ({})", response.status());
    }
    let delivery: crate::delivery::SendDelivery = response
        .json()
        .context("invalid service delivery response")?;
    delivery.print_cli_receipt(&request.session, Some(&message_id));
    Ok(delivery.exit_code())
}

#[cfg(test)]
mod tests {
    #[test]
    fn security_service_endpoints_keep_bearers_off_remote_plaintext_connections() {
        for origin in [
            "https://daemon.example",
            "http://localhost:7777",
            "http://127.0.0.1:7777",
            "http://[::1]:7777",
        ] {
            assert!(super::service_endpoint(origin).is_ok(), "{origin}");
        }
        for origin in [
            "http://daemon.example",
            "http://192.168.1.2:7777",
            "http://100.64.0.2:7777",
            "http://localhost.attacker.example",
            "http://[::ffff:192.0.2.1]",
            "https://user:secret@daemon.example",
            "https://daemon.example/path",
        ] {
            assert!(super::service_endpoint(origin).is_err(), "{origin}");
        }
    }
}
