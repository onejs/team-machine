//! `tm machine network <subcommand>` provides multi-machine federation control
//! (`plans/remote.md` §7, phase R5).
//!
//!   invite  — coordinator: mint a one-shot pairing token, print + QR the
//!             join URL
//!   join    — participant: POST our pubkey to a `/pair/<token>` URL,
//!             write `network.json`, and the daemon's federation client
//!             picks it up
//!   status  — print this machine's federation role + network + peers
//!   peers   — coordinator: list paired peers
//!   kick    — coordinator: revoke a peer
//!   update  — coordinator: push this Team Machine binary to peer(s), then restart
//!   restart-daemon — coordinator: restart peer daemon(s) without SSH
//!   leave   — participant: drop `network.json`

use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::cli::NetworkRequest;
use crate::federation::{
    ENCRYPTION_ENROLLMENT_VERSION, EncryptionEnrollmentRecordV1, EncryptionEnrollmentRequestV1,
    EncryptionEnrollmentState, Network, OfflineQueue, PairRequestBody, PairResponseBody,
    PeerRecord, pairing_challenge_v1, pairing_transcript_hash_v1,
};
use crate::machine::Machine;
use crate::paths;
use crate::serve::ServeInfo;

pub fn run(request: NetworkRequest) -> Result<i32> {
    match request {
        NetworkRequest::Invite {
            label,
            coordinator_url,
            no_qr,
        } => invite(&label, coordinator_url.as_deref(), no_qr),
        NetworkRequest::Join { url, new_key } => join(&url, new_key),
        NetworkRequest::Status { json } => status(json),
        NetworkRequest::Peers { json } => peers(json),
        NetworkRequest::Kick { machine_id } => kick(&machine_id),
        NetworkRequest::Update { target } => update(&target),
        NetworkRequest::RestartDaemon { target } => restart_daemon(&target),
        NetworkRequest::Leave => leave(),
    }
}

// --- the running coordinator daemon ----------------------------------------

const LOCAL_TEAM_MACHINE_VERSION: &str = env!("CARGO_PKG_VERSION");
const BINARY_UPDATE_TIMEOUT: Duration = Duration::from_secs(600);

/// Read `serve.info` to find the local daemon's address + bearer.
fn local_daemon() -> Result<ServeInfo> {
    crate::commands::daemon::load_serve_info_waiting()
}

fn http_client() -> reqwest::blocking::Client {
    crate::http::blocking(std::time::Duration::from_secs(10)).expect("build http client")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MachineInfo {
    pub(crate) machine_id: String,
    pub(crate) label: String,
    #[serde(rename = "team_machine_version")]
    team_machine_version: Option<String>,
    pub(crate) online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    projection_state: Option<String>,
    pub(crate) last_seen_ms: u64,
    #[serde(default)]
    pub(crate) load: Option<crate::machine::MachineLoad>,
    #[serde(default)]
    retention: Option<crate::retention::RetentionReport>,
    pub(crate) role: String,
}

impl From<crate::serve::MachineInfo> for MachineInfo {
    fn from(machine: crate::serve::MachineInfo) -> Self {
        Self {
            machine_id: machine.machine_id,
            label: machine.label,
            team_machine_version: machine.team_machine_version,
            online: machine.online,
            projection_state: machine.projection_state.map(|state| {
                use crate::fleet::ProjectionState;
                match state {
                    ProjectionState::Complete => "complete",
                    ProjectionState::Stale => "stale",
                    ProjectionState::Missing => "missing",
                }
                .into()
            }),
            last_seen_ms: machine.last_seen_ms,
            load: machine.load,
            retention: machine.retention,
            role: machine.role.into(),
        }
    }
}

#[derive(Serialize)]
struct PublicNetworkStatus<'a> {
    network_id: &'a str,
    name: &'a str,
    coordinator_url: &'a str,
    joined_at_ms: u64,
    trust_fingerprint: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    encryption_enrollment: Option<&'a EncryptionEnrollmentRecordV1>,
    coordinator_lan_urls: &'a [String],
}

/// Every machine with its live load, as the coordinator sees it. A
/// participant's own daemon holds only the cloud projection, which omits a
/// machine whose cloud writer is off (desk) though federation still carries
/// its fresh load.
pub(crate) fn daemon_machines() -> Result<Vec<MachineInfo>> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    daemon_machines_with_client(&client)
}

pub(crate) fn daemon_fleet_state() -> Result<crate::fleet_state::FleetState> {
    let snapshot: crate::fleet_state::FleetState =
        crate::commands::federated::DaemonClient::load_fleet()?
            .get_json("/api/machines?state=true")?;
    anyhow::ensure!(
        snapshot
            .machines
            .iter()
            .all(|machine| snapshot.policies.contains_key(&machine.machine_id)),
        "fleet state is missing a machine policy"
    );
    Ok(snapshot)
}

fn daemon_machines_with_client(
    client: &crate::commands::federated::DaemonClient,
) -> Result<Vec<MachineInfo>> {
    client.get_json("/api/machines")
}

// --- invite ----------------------------------------------------------------

fn invite(label: &str, coordinator_url: Option<&str>, no_qr: bool) -> Result<i32> {
    let daemon = local_daemon()?;
    let bound: std::net::SocketAddr = daemon
        .addr
        .parse()
        .with_context(|| format!("serve.info has an unexpected addr `{}`", daemon.addr))?;
    let base = format!("http://{}", crate::serve::loopback_reachable_addr(bound));
    let candidates = if coordinator_url.is_none() && bound.ip().is_unspecified() {
        let machine = Machine::load_or_init().context("load machine identity")?;
        let request = crate::cli::ConnectRequest {
            simulator: None,
            setup: false,
            bind: String::new(),
            token: None,
            url: None,
            tailnet_only: false,
            lan_only: false,
            no_qr: true,
        };
        crate::commands::connect::candidate_urls(&request, bound.port(), &machine)
    } else {
        Vec::new()
    };
    let coord = invite_coordinator_url(coordinator_url, bound, &candidates)?;

    let client = http_client();
    let mut req = client
        .post(format!("{base}/api/network/invite"))
        .json(&serde_json::json!({ "label": label }));
    if let Some(token) = &daemon.token {
        req = req.bearer_auth(token);
    }
    let resp = req.send().context("call /api/network/invite")?;
    if !resp.status().is_success() {
        let status = resp.status();
        if status == 404 || status == 405 {
            bail!(
                "the running daemon has no coordinator route ({status}). It is not running as a \
                 coordinator (a participant, or started without coordinator support). Note: phones \
                 connect with `tm app connect`, not `network invite`. This command is for \
                 pairing another machine into a federation."
            );
        }
        let body = resp.text().unwrap_or_default();
        bail!("coordinator rejected invite ({status}): {body}");
    }
    let body: Json = resp.json().context("parse invite response")?;
    let token = body
        .get("token")
        .and_then(|v| v.as_str())
        .context("invite response missing token")?;
    let network_id = body
        .get("network_id")
        .and_then(|v| v.as_str())
        .context("invite response missing encryption network_id")?;

    let join_url = format!("{coord}/pair/{token}?network_id={network_id}");

    println!("pairing invite for `{label}` (valid ~10 minutes, one-shot):\n");
    println!("  tm machine network join {join_url}\n");
    if !no_qr {
        match crate::qr::render_qr(&join_url) {
            Ok(qr) => println!("{qr}"),
            Err(e) => eprintln!("Team Machine: could not render QR ({e:#}); use the URL above"),
        }
    }
    Ok(0)
}

fn invite_coordinator_url(
    explicit: Option<&str>,
    bound: std::net::SocketAddr,
    reachable_candidates: &[String],
) -> Result<String> {
    if let Some(url) = explicit {
        return Ok(url.trim_end_matches('/').to_string());
    }
    if bound.ip().is_unspecified() {
        return reachable_candidates.first().cloned().context(
            "the daemon uses a wildcard bind, but this machine has no reachable LAN or tailnet address; pass --url http://<reachable-host>:<port>",
        );
    }
    Ok(format!("http://{bound}"))
}

// --- join ------------------------------------------------------------------

fn join(url: &str, new_key: bool) -> Result<i32> {
    // Reject re-joining — one network per machine for v1.
    if Network::load()?.is_some() {
        bail!("this machine is already in a network. `tm machine network leave` first.");
    }

    // Split `<coordinator-url>/pair/<token>?network_id=<id>` into its signed
    // pairing transcript inputs.
    let parsed = reqwest::Url::parse(url).with_context(|| format!("parse pairing URL {url}"))?;
    let network_id = parsed
        .query_pairs()
        .find_map(|(key, value)| (key == "network_id").then(|| value.into_owned()))
        .filter(|value| !value.is_empty())
        .context("pairing URL is missing network_id; create a fresh invite")?;
    let path = parsed.path();
    let Some(idx) = path.rfind("/pair/") else {
        bail!("expected a `<coordinator-url>/pair/<token>` URL, got `{url}`");
    };
    let token = &path[idx + "/pair/".len()..];
    if token.is_empty() {
        bail!("pairing URL has an empty token");
    }
    let mut coordinator = parsed.clone();
    coordinator.set_query(None);
    coordinator.set_fragment(None);
    coordinator.set_path(&path[..idx]);
    let coordinator_url = coordinator.as_str().trim_end_matches('/').to_string();

    // pairing and cloud enrollment are separate steps. flag the missing writer
    // before consuming the invite, while still allowing first-time enrollment.
    if !crate::cloud_outbox::is_configured() {
        eprintln!(
            "Team Machine: WARNING: no cloud writer is configured on this machine. \
             Joining without cloud enrollment leaves its fleet projection route and cursor \
             unpublished and makes the fleet view incomplete. Have the owner provision \
             cloud enrollment and run `tm app relay writer start`; if the writer is disabled, \
             `tm app relay writer start` re-enables its retained configuration."
        );
    }

    // Generating the independent X25519 keypair is the first enrollment
    // side effect. Ordinary machine startup never creates it.
    let mut machine = Machine::load_or_init().context("load machine identity")?;
    let encryption_public_key = if new_key {
        machine
            .rotate_encryption_keypair()
            .context("rotate encryption key")?
    } else {
        machine
            .begin_encryption_enrollment()
            .context("begin encryption enrollment")?
    }
    .public_key
    .clone();
    let pairing_challenge = pairing_challenge_v1(token);
    let transcript = pairing_transcript_hash_v1(
        &network_id,
        machine.id(),
        &encryption_public_key,
        &pairing_challenge,
    );
    let enrollment_request = EncryptionEnrollmentRequestV1 {
        version: ENCRYPTION_ENROLLMENT_VERSION,
        algorithm: crate::machine::EncryptionKeyAlgorithm::X25519,
        network_id: network_id.clone(),
        public_key: encryption_public_key,
        pairing_challenge,
        identity_signature: machine
            .keypair
            .sign(&transcript)
            .context("sign encryption enrollment transcript")?,
    };
    let pair_request = PairRequestBody {
        machine_id: machine.id().to_string(),
        label: machine.label().to_string(),
        session_prefix: machine.session_prefix().to_string(),
        session_prefix_locked: crate::session_id::sequence_started(machine.session_prefix())?,
        pubkey: machine.keypair.public.clone(),
        encryption_enrollment: enrollment_request.clone(),
    };

    let client = http_client();
    let resp = client
        .post(format!("{coordinator_url}/pair/{token}"))
        .json(&pair_request)
        .send()
        .with_context(|| format!("POST {coordinator_url}/pair/{token}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().unwrap_or_default();
        bail!("pairing failed ({status}): {body}");
    }
    let body: PairResponseBody = resp.json().context("parse pairing response")?;
    if body.network_id != network_id {
        bail!("pairing response network_id does not match the signed invite");
    }
    if !body
        .encryption_enrollment
        .matches_request(&enrollment_request)
    {
        bail!("pairing response encryption enrollment does not match the signed request");
    }
    if body.encryption_enrollment.state != EncryptionEnrollmentState::Pending {
        bail!("a new encryption enrollment must start in pending state");
    }
    machine
        .set_session_prefix(&body.session_prefix)
        .context("persist coordinator session prefix assignment")?;

    let network = Network {
        network_id: body.network_id.clone(),
        name: body.network_id.clone(),
        coordinator_url: coordinator_url.clone(),
        machine_token: body.machine_token.into(),
        joined_at_ms: crate::session::now_ms(),
        trust_fingerprint: body.trust_fingerprint,
        encryption_enrollment: Some(body.encryption_enrollment),
        coordinator_lan_urls: crate::federation::seed_lan_urls(&coordinator_url),
    };
    network.persist().context("write network.json")?;

    println!("joined network {network_id}");
    println!("  coordinator   {coordinator_url}");
    println!("  this machine  {} ({})", machine.id(), machine.label());
    println!();
    println!("the federation client starts on the next `tm daemon serve`.");
    println!("if a daemon is already running, restart it to dial the coordinator.");
    Ok(0)
}

// --- status ----------------------------------------------------------------

fn status(json: bool) -> Result<i32> {
    let machine = Machine::load_or_init().context("load machine identity")?;
    let network = Network::load()?;
    let peers = PeerRecord::load_all().unwrap_or_default();
    // Asking the daemon is how this command learns peer liveness, and that ask
    // can fail for reasons that say nothing about the peers: no daemon running,
    // or this session's own actor bearer rejected. Discarding the error and
    // rendering `online=false` turns "I could not ask" into "they are all down".
    // A coordinator whose claims had lapsed reported exactly that — four peers
    // offline, version unknown — while every peer was in fact up, and the wrong
    // reading was passed on as fact. Keep the error and say "unknown".
    let live_machines = daemon_machines();
    let machines_error = live_machines
        .as_ref()
        .err()
        .map(|error| format!("{error:#}"));
    let live_machines = live_machines.ok();
    // Role: coordinator if there are peers and no network.json; participant
    // if network.json exists; standalone otherwise. (A coordinator with no
    // peers yet still reads as standalone here — `serve --coordinator` is
    // the authoritative role; this is a best-effort disk view.)
    let role = if network.is_some() {
        "participant"
    } else if !peers.is_empty() {
        "coordinator"
    } else {
        "standalone"
    };

    // Participant: how many events are queued waiting for the coordinator.
    let queue_depth = if network.is_some() {
        OfflineQueue::depth().unwrap_or(0)
    } else {
        0
    };

    if json {
        let public_network = network.as_ref().map(|network| PublicNetworkStatus {
            network_id: &network.network_id,
            name: &network.name,
            coordinator_url: &network.coordinator_url,
            joined_at_ms: network.joined_at_ms,
            trust_fingerprint: &network.trust_fingerprint,
            encryption_enrollment: network.encryption_enrollment.as_ref(),
            coordinator_lan_urls: &network.coordinator_lan_urls,
        });
        let out = serde_json::json!({
            "machine_id": machine.id(),
            "label": machine.label(),
            "team_machine_version": env!("CARGO_PKG_VERSION"),
            "role": role,
            "network": public_network,
            "peer_count": peers.len(),
            "machines": live_machines,
            // present only when the daemon could not be asked. a consumer that
            // sees this must treat `machines` as unknown, never as an empty or
            // offline fleet.
            "machines_error": machines_error,
            "offline_queue_depth": queue_depth,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }

    println!("machine   {} ({})", machine.id(), machine.label());
    if let Some(self_load) = live_machines
        .as_ref()
        .and_then(|machines| {
            machines
                .iter()
                .find(|entry| entry.machine_id == machine.id())
        })
        .and_then(|entry| entry.load.as_ref())
    {
        println!("load      {}", format_machine_load(self_load));
    }
    println!("version   {}", env!("CARGO_PKG_VERSION"));
    println!("role      {role}");
    let retention = crate::retention::report_snapshot();
    println!(
        "retention {}{}{} total={} over={} planned_reclaim={}",
        if retention.armed { "armed" } else { "UNARMED" },
        if retention.over_budget() {
            " [PTY:OVER-BUDGET]"
        } else {
            ""
        },
        if retention.has_error() {
            " [PTY:REAPER-ERROR]"
        } else {
            ""
        },
        retention.total_bytes,
        retention.over_budget_bytes,
        retention.planned_reclaim_bytes,
    );
    match &network {
        Some(net) => {
            println!("network   {} ({})", net.network_id, net.name);
            println!("coord     {}", net.coordinator_url);
            if net.coordinator_lan_urls.is_empty() {
                println!("lan       (none cached — tailnet only)");
            } else {
                println!("lan       {}", net.coordinator_lan_urls.join(", "));
            }
            println!("joined    {}", net.joined_at_ms);
            println!("queued    {queue_depth} event(s) awaiting the coordinator");
        }
        None => {
            if peers.is_empty() {
                println!("network   (none — standalone)");
            } else {
                println!(
                    "network   coordinator with {} locally paired peer(s)",
                    peers.len()
                );
            }
        }
    }
    if let Some(error) = &machines_error {
        println!("peers     UNKNOWN — could not ask this daemon: {error}");
    }
    for peer in &peers {
        let live = live_machines
            .as_ref()
            .and_then(|machines| machines.iter().find(|m| m.machine_id == peer.machine_id));
        let version = live
            .and_then(|machine| machine.team_machine_version.as_deref())
            .unwrap_or("unknown");
        // None means the daemon could not be asked, which is distinct from a
        // daemon that answered and did not list this peer as online.
        let online = if machines_error.is_some() {
            None
        } else {
            Some(live.is_some_and(|machine| machine.online))
        };
        let pty_marker = live
            .and_then(|machine| machine.retention.as_ref())
            .map(retention_health_suffix)
            .unwrap_or_else(|| " [PTY:RETENTION-UNKNOWN]".to_string());
        println!(
            "  peer    {} ({})  version={}  online={}{}{}{}",
            peer.machine_id,
            peer.label,
            version,
            match online {
                Some(online) => online.to_string(),
                None => "unknown".to_string(),
            },
            pty_marker,
            peer_context_health_suffix(&peer.machine_id, online),
            live.and_then(|machine| machine.load.as_ref())
                .map(|load| format!("  {}", format_machine_load(load)))
                .unwrap_or_default(),
        );
    }
    Ok(0)
}

/// How this peer's managed context compares to what the writer wants for it.
///
/// The writer's own deployment record is not evidence about the peer: a peer
/// that was never deployed to, or that has since been rolled back or
/// hand-edited, is only visible by asking it. So this prefers the peer's live
/// self-report and falls back to the local record when the peer is offline,
/// labelling which one it used. Silence here is what let alpha-24 sit on default
/// launch config until a spawn failed on it.
fn peer_context_health_suffix(machine_id: &str, online: Option<bool>) -> String {
    // `None` is "liveness could not be determined", so nothing below is knowable
    // either: the peer's self-report comes through the same daemon that just
    // failed. Do not label an unknown peer as offline or never-deployed. This
    // returns before `expected`, whose `global_context::status` shells out to git
    // twice per peer — work that was pure waste on the unreachable-daemon path.
    let Some(online) = online else {
        return " [CTX:UNKNOWN]".to_string();
    };
    let expected = crate::global_context::status(Some(machine_id))
        .ok()
        .and_then(|status| status.desired);
    if !online {
        return match expected {
            Some(_) => " [CTX:PEER-OFFLINE]".to_string(),
            None => " [CTX:NEVER-DEPLOYED]".to_string(),
        };
    }
    let Some(reported) = peer_context_status(machine_id) else {
        return " [CTX:UNKNOWN]".to_string();
    };
    match (expected.as_deref(), reported.applied.as_deref()) {
        (_, None) => " [CTX:NEVER-DEPLOYED]".to_string(),
        (Some(expected), Some(applied)) if expected != applied => {
            format!(" [CTX:STALE applied={}]", short_commit(applied))
        }
        _ if reported.state != "clean" => format!(" [CTX:{}]", reported.state.to_uppercase()),
        _ => String::new(),
    }
}

fn peer_context_status(machine_id: &str) -> Option<crate::global_context::ContextStatus> {
    let client = crate::commands::federated::DaemonClient::load_fleet().ok()?;
    crate::commands::context_manager::peer_context_status(&client, machine_id).ok()
}

fn short_commit(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}

// --- peers -----------------------------------------------------------------

/// The empty-peer-list line, told from this machine's actual role.
///
/// A participant joined someone else's coordinator, so it owns no peer sockets
/// and an empty list is its normal shape. Blaming "not a coordinator, or none
/// have joined" there reads as "this machine is alone in the fleet", which is
/// the opposite of true.
fn no_peers_line() -> Result<String> {
    Ok(match Network::load()? {
        Some(network) => format!(
            "no paired peers of this machine; it is a participant in {} and its peers belong to the coordinator at {}",
            network.network_id, network.coordinator_url
        ),
        None => {
            "no paired peers (this machine is not a coordinator, or none have joined)".to_string()
        }
    })
}

fn peers(json: bool) -> Result<i32> {
    let live = crate::commands::federated::DaemonClient::load_fleet()
        .and_then(|client| daemon_machines_with_client(&client));
    // Same rule as `status`: a failed ask is not a fact about the peers. This
    // path already declines to print liveness, so name the reason rather than
    // letting the paired-only view read as the whole truth.
    let live_error = live.as_ref().err().map(|error| format!("{error:#}"));
    if let Ok(machines) = live {
        let self_machine_id = crate::machine::Machine::load_or_init()?.id().to_string();
        let peer_machines: Vec<_> = machines
            .into_iter()
            .filter(|machine| machine.machine_id != self_machine_id)
            .collect();
        if json {
            println!("{}", serde_json::to_string_pretty(&peer_machines)?);
            return Ok(0);
        }
        if peer_machines.is_empty() {
            println!("no peers in the daemon fleet view");
            return Ok(0);
        }
        println!(
            "{} peer(s) in the daemon fleet view; command authorization is checked when requested:",
            peer_machines.len()
        );
        for peer in &peer_machines {
            if let Some(projection) = &peer.projection_state {
                println!(
                    "  {}  {}  cloud_projection={projection}  command_reachability=unknown",
                    peer.machine_id, peer.label
                );
                continue;
            }
            println!(
                "  {}  {}  version={}  online={}  last_seen={}{}{}",
                peer.machine_id,
                peer.label,
                peer.team_machine_version.as_deref().unwrap_or("unknown"),
                peer.online,
                peer.last_seen_ms,
                peer.retention
                    .as_ref()
                    .map(retention_health_suffix)
                    .unwrap_or_else(|| " [PTY:RETENTION-UNKNOWN]".to_string()),
                peer.load
                    .as_ref()
                    .map(|load| format!("  {}", format_machine_load(load)))
                    .unwrap_or_default(),
            );
        }
        return Ok(0);
    }

    let peers = PeerRecord::load_all().context("load peer records")?;
    // The ask failed, so everything below is the on-disk pairing record rather
    // than the live fleet. Name that FIRST: the empty case used to return
    // before this line, so "no paired peers" was asserted exactly when the
    // command had no way to know. stderr keeps it out of `--json` stdout.
    if let Some(error) = &live_error {
        eprintln!("liveness UNKNOWN — could not ask this daemon: {error}");
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&peers)?);
        return Ok(0);
    }
    if peers.is_empty() {
        println!("{}", no_peers_line()?);
        return Ok(0);
    }
    println!("{} locally paired peer(s):", peers.len());
    for peer in &peers {
        println!(
            "  {}  {}  paired={}",
            peer.machine_id, peer.label, peer.paired_at_ms
        );
    }
    Ok(0)
}

fn format_machine_load(load: &crate::machine::MachineLoad) -> String {
    fn percent(value: Option<f64>) -> String {
        value.map_or_else(|| "?".to_string(), |value| format!("{value:.0}%"))
    }
    format!(
        "cpu_idle={} gpu_busy={} mem_available={} live_sessions={} sampled_at_ms={}",
        percent(load.cpu_idle_percent),
        percent(load.gpu_busy_percent),
        load.memory_available_bytes
            .map_or_else(|| "?".to_string(), |value| value.to_string()),
        load.live_sessions
            .map_or_else(|| "?".to_string(), |value| value.to_string()),
        load.sampled_at_ms
            .map_or_else(|| "?".to_string(), |value| value.to_string()),
    )
}

fn retention_health_suffix(report: &crate::retention::RetentionReport) -> String {
    let mut flags = Vec::new();
    if !report.armed {
        flags.push("PTY:RETENTION-UNARMED".to_string());
    }
    if report.over_budget() {
        flags.push(format!("PTY:OVER-BUDGET+{}", report.over_budget_bytes));
    }
    if report.has_error() {
        flags.push("PTY:REAPER-ERROR".to_string());
    }
    if flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", flags.join("]["))
    }
}

// --- kick ------------------------------------------------------------------

fn kick(machine_id: &str) -> Result<i32> {
    // Prefer the running daemon — it can also drop a live connection. Fall
    // back to a pure on-disk revoke if no daemon is up.
    match local_daemon() {
        Ok(daemon) => {
            let client = http_client();
            let mut req = client
                .post(format!("http://{}/api/network/kick", daemon.addr))
                .json(&serde_json::json!({ "machine_id": machine_id }));
            if let Some(token) = &daemon.token {
                req = req.bearer_auth(token);
            }
            let resp = req.send().context("call /api/network/kick")?;
            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().unwrap_or_default();
                bail!("coordinator rejected kick ({status}): {body}");
            }
            let body: Json = resp.json().context("parse kick response")?;
            let revoked = body
                .get("revoked")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if revoked {
                println!("revoked peer {machine_id}");
            } else {
                println!("no peer record for {machine_id} (already revoked?)");
            }
        }
        Err(_) => {
            // No daemon — revoke straight on disk.
            let revoked = PeerRecord::revoke(machine_id).context("revoke peer record")?;
            if revoked {
                println!("revoked peer {machine_id} (no daemon running — disk-only)");
            } else {
                println!("no peer record for {machine_id}");
            }
        }
    }
    Ok(0)
}

// --- update / restart ------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteBinaryStatus {
    version: Option<String>,
    sha256: Option<String>,
    git_sha: Option<String>,
    agent_sha256: Option<String>,
    agent_promotion_supported: Option<bool>,
    os: Option<String>,
    arch: Option<String>,
    update_protocol: u32,
    managed_lwcr: Option<bool>,
    registration_current: Option<bool>,
    can_refresh_gui_registration: Option<bool>,
    promotion_mode: Option<String>,
    upgrade: Option<RemoteUpgradeStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteUpgradeStatus {
    phase: String,
    expected_sha256: Option<String>,
    expected_agent_sha256: Option<String>,
    error: Option<String>,
}

fn peer_update_protocol_supported(version: u32) -> bool {
    version >= crate::commands::daemon::PEER_UPDATE_PROTOCOL_MIN_SUPPORTED
}

fn peer_update_target_failure(status: &RemoteBinaryStatus) -> Option<String> {
    // the candidate is this process's own binary, so it always matches the
    // local native target. a peer that predates target advertisement reports
    // neither field and refuses: its receiver predates the executable check
    // too, so passing it through would re-open the wrong-os transfer.
    crate::federation::peer_target_refusal(
        status.os.as_deref(),
        status.arch.as_deref(),
        Some(crate::federation::native_target_os()),
        Some(crate::federation::native_target_arch()),
    )
    .map(|refusal| {
        format!(
            "{refusal}; update that peer natively with scripts/deploy-daemon.sh on the peer, then retry the fleet update"
        )
    })
}

fn peer_update_preflight_failure(status: &RemoteBinaryStatus) -> Option<String> {
    if !peer_update_protocol_supported(status.update_protocol) {
        return Some(format!(
            "uses legacy update protocol {}; it cannot enforce paired peer binary promotion. Complete the one-time checked bootstrap with `scripts/deploy-daemon.sh --artifact-key <key>` on that peer, then retry the fleet update",
            status.update_protocol
        ));
    }

    match (
        status.promotion_mode.as_deref(),
        status.can_refresh_gui_registration,
    ) {
        (Some("restart" | "reregister"), Some(true)) => None,
        (Some("local_install_required"), Some(false)) => Some(
            "must refresh its launchd registration before promotion, and its update helper cannot access the GUI launchd domain. Run `tm daemon install` from a fresh local Terminal session on that peer, then retry the fleet update".to_string(),
        ),
        _ => Some(format!(
            "reported an invalid promotion preflight (managed_lwcr={:?}, registration_current={:?}, can_refresh_gui_registration={:?}, promotion_mode={:?}). Update it once with scripts/deploy-daemon.sh, then retry the fleet update",
            status.managed_lwcr,
            status.registration_current,
            status.can_refresh_gui_registration,
            status.promotion_mode
        )),
    }
}

enum PeerUpdateOutcome {
    Current,
    Success(Box<RemoteBinaryStatus>),
    Failure(String),
}

fn update_fleet_peers(
    peers: Vec<MachineInfo>,
    source_version: &str,
    source_sha256: &str,
    mut attempt: impl FnMut(&MachineInfo) -> PeerUpdateOutcome,
) -> i32 {
    let mut updated = 0usize;
    let mut current = 0usize;
    let mut failed = 0usize;
    for peer in peers {
        match attempt(&peer) {
            PeerUpdateOutcome::Current => {
                current += 1;
                println!(
                    "current {} ({}) version={source_version} sha256={source_sha256}",
                    peer.machine_id, peer.label
                );
            }
            PeerUpdateOutcome::Success(verified) => {
                updated += 1;
                println!(
                    "success {} ({}) running git={} sha256={}",
                    peer.machine_id,
                    peer.label,
                    verified.git_sha.as_deref().unwrap_or("unknown"),
                    verified.sha256.as_deref().unwrap_or("unknown")
                );
            }
            PeerUpdateOutcome::Failure(error) => {
                failed += 1;
                println!("failure {} ({}): {error}", peer.machine_id, peer.label);
            }
        }
    }
    println!("fleet update: {updated} success, {current} current, {failed} failure");
    if failed == 0 { 0 } else { 1 }
}

fn binary_update_reason(
    source_version: &str,
    source_sha256: &str,
    source_git_sha: &str,
    remote_version: Option<&str>,
    remote_sha256: Option<&str>,
    remote_git_sha: Option<&str>,
) -> Option<&'static str> {
    match remote_version {
        Some(version) if version == source_version => {}
        Some(_) => return Some("version differs"),
        None => return Some("remote version unknown"),
    }

    if remote_git_sha == Some(source_git_sha) {
        return None;
    }
    if remote_git_sha.is_some() {
        return Some("build differs");
    }

    match remote_sha256 {
        Some(sha) if sha.eq_ignore_ascii_case(source_sha256) => None,
        Some(_) => Some("sha256 differs"),
        None => Some("remote sha256 unknown"),
    }
}

fn peer_update_reason(
    source_version: &str,
    source_sha256: &str,
    source_git_sha: &str,
    remote: &RemoteBinaryStatus,
    expected_agent_sha256: Option<&str>,
) -> Option<&'static str> {
    binary_update_reason(
        source_version,
        source_sha256,
        source_git_sha,
        remote.version.as_deref(),
        remote.sha256.as_deref(),
        remote.git_sha.as_deref(),
    )
    .or_else(|| {
        (remote.agent_promotion_supported != Some(false))
            .then_some(expected_agent_sha256)
            .flatten()
            .filter(|expected| {
                !remote
                    .agent_sha256
                    .as_deref()
                    .is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
            })
            .map(|_| "agent executable differs or is missing")
    })
}

pub(crate) fn target_peers(
    client: &crate::commands::federated::DaemonClient,
    target: &str,
) -> Result<Vec<MachineInfo>> {
    let machines = daemon_machines_with_client(client)?;
    let self_machine_id = crate::machine::Machine::load_or_init()?.id().to_string();
    if target == "all" {
        let mut peers: Vec<MachineInfo> = machines
            .into_iter()
            .filter(|machine| machine.machine_id != self_machine_id)
            .collect();
        // update the coordinator last so its restart cannot interrupt peer transfers.
        peers.sort_by_key(|machine| machine.role == "self");
        if peers.is_empty() {
            bail!("no remote machines in the fleet roster");
        }
        return Ok(peers);
    }
    paths::validate_machine_id(target).with_context(|| format!("invalid machine id `{target}`"))?;
    let Some(peer) = machines
        .into_iter()
        .find(|machine| machine.machine_id == target)
    else {
        bail!("no connected peer `{target}`");
    };
    if peer.machine_id == self_machine_id {
        bail!("{target} is this machine; use its local daemon commands");
    }
    Ok(vec![peer])
}

fn remote_binary_status(
    client: &crate::commands::federated::DaemonClient,
    machine_id: &str,
) -> Result<RemoteBinaryStatus> {
    let route = format!("/api/machines/{machine_id}/version");
    let response: Json = client
        .post_json(&route, &serde_json::json!({}))
        .with_context(|| format!("read binary status from {machine_id}"))?;
    let payload = response
        .get("payload")
        .context("machine version response missing payload")?;
    Ok(RemoteBinaryStatus {
        version: payload
            .get("version")
            .and_then(Json::as_str)
            .map(str::to_string),
        sha256: payload
            .get("sha256")
            .and_then(Json::as_str)
            .map(str::to_string),
        git_sha: payload
            .pointer("/build/git_sha")
            .and_then(Json::as_str)
            .map(str::to_string),
        agent_sha256: payload
            .get("agent_sha256")
            .and_then(Json::as_str)
            .map(str::to_string),
        agent_promotion_supported: payload
            .get("agent_promotion_supported")
            .and_then(Json::as_bool),
        os: payload.get("os").and_then(Json::as_str).map(str::to_string),
        arch: payload
            .get("arch")
            .and_then(Json::as_str)
            .map(str::to_string),
        update_protocol: payload
            .get("update_protocol")
            .and_then(Json::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(1),
        managed_lwcr: payload.get("managed_lwcr").and_then(Json::as_bool),
        registration_current: payload.get("registration_current").and_then(Json::as_bool),
        can_refresh_gui_registration: payload
            .get("can_refresh_gui_registration")
            .and_then(Json::as_bool),
        promotion_mode: payload
            .get("promotion_mode")
            .and_then(Json::as_str)
            .map(str::to_string),
        upgrade: payload.get("upgrade").and_then(|upgrade| {
            (!upgrade.is_null()).then(|| RemoteUpgradeStatus {
                phase: upgrade
                    .get("phase")
                    .and_then(Json::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                expected_sha256: upgrade
                    .get("expected_sha256")
                    .and_then(Json::as_str)
                    .map(str::to_string),
                expected_agent_sha256: upgrade
                    .get("expected_agent_sha256")
                    .and_then(Json::as_str)
                    .map(str::to_string),
                error: upgrade
                    .get("error")
                    .and_then(Json::as_str)
                    .map(str::to_string),
            })
        }),
    })
}

fn peer_update_verified(
    status: &RemoteBinaryStatus,
    expected_sha256: Option<&str>,
    expected_git_sha: Option<&str>,
    expected_agent_sha256: Option<&str>,
) -> bool {
    let exact_bytes = expected_sha256.is_none_or(|expected| {
        status
            .sha256
            .as_deref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(expected))
    });
    let exact_build = expected_git_sha.is_none_or(|sha| status.git_sha.as_deref() == Some(sha));
    let terminal = status.upgrade.as_ref().is_some_and(|upgrade| {
        upgrade.phase == "succeeded"
            && upgrade.expected_sha256.as_deref().is_some_and(|expected| {
                status
                    .sha256
                    .as_deref()
                    .is_some_and(|running| running.eq_ignore_ascii_case(expected))
            })
            && expected_agent_sha256.is_none_or(|expected| {
                upgrade
                    .expected_agent_sha256
                    .as_deref()
                    .is_some_and(|running| running.eq_ignore_ascii_case(expected))
                    && status
                        .agent_sha256
                        .as_deref()
                        .is_some_and(|running| running.eq_ignore_ascii_case(expected))
            })
    });
    exact_bytes && exact_build && terminal
}

fn wait_for_peer_update(
    client: &crate::commands::federated::DaemonClient,
    machine_id: &str,
    expected_sha256: Option<&str>,
    expected_git_sha: Option<&str>,
    expected_agent_sha256: Option<&str>,
) -> Result<RemoteBinaryStatus> {
    let started = std::time::Instant::now();
    let timeout = Duration::from_secs(240);
    let mut last_phase = None;
    let mut last_error = None;
    let mut last_status = None;
    while started.elapsed() < timeout {
        match remote_binary_status(client, machine_id) {
            Ok(status) => {
                last_error = None;
                if let Some(upgrade) = &status.upgrade {
                    if last_phase.as_deref() != Some(upgrade.phase.as_str()) {
                        println!("{machine_id}: peer update journal {}", upgrade.phase);
                        last_phase = Some(upgrade.phase.clone());
                    }
                    if matches!(
                        upgrade.phase.as_str(),
                        "failed" | "rolled_back" | "rollback_failed"
                    ) {
                        bail!(
                            "peer {machine_id} update {}; {}",
                            upgrade.phase,
                            upgrade.error.as_deref().unwrap_or("no error reported")
                        );
                    }
                }
                if peer_update_verified(
                    &status,
                    expected_sha256,
                    expected_git_sha,
                    expected_agent_sha256,
                ) {
                    return Ok(status);
                }
                last_status = Some(status);
            }
            Err(error) => {
                last_error = Some(format!("{error:#}"));
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let status_detail = last_status
        .map(|status| {
            let upgrade = status.upgrade.as_ref();
            format!(
                "; last observed git={}, sha256={}, upgrade_phase={}, upgrade_expected_sha256={}",
                status.git_sha.as_deref().unwrap_or("unknown"),
                status.sha256.as_deref().unwrap_or("unknown"),
                upgrade.map(|state| state.phase.as_str()).unwrap_or("none"),
                upgrade
                    .and_then(|state| state.expected_sha256.as_deref())
                    .unwrap_or("none")
            )
        })
        .unwrap_or_default();
    bail!(
        "peer {machine_id} did not verify the replacement within {}s{}{}",
        timeout.as_secs(),
        last_error
            .map(|error| format!("; last error: {error}"))
            .unwrap_or_default(),
        status_detail
    )
}

fn restart_daemon(target: &str) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let peers = target_peers(&client, target)?;
    for peer in peers {
        let machine_id = peer.machine_id;
        let path = format!("/api/machines/{machine_id}/restart-daemon");
        let response: Json = client
            .post_json(&path, &serde_json::json!({}))
            .with_context(|| format!("restart daemon on {machine_id}"))?;
        let scheduled = response
            .get("payload")
            .and_then(|payload| payload.get("restart_scheduled"))
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let helper_pid = response
            .get("payload")
            .and_then(|payload| payload.get("restart_helper_pid"))
            .and_then(Json::as_u64);
        if scheduled {
            match helper_pid {
                Some(pid) => {
                    println!("scheduled daemon restart on {machine_id} (helper pid {pid})")
                }
                None => println!("scheduled daemon restart on {machine_id}"),
            }
        } else {
            println!("restart request completed on {machine_id}");
        }
    }
    Ok(0)
}

fn update(target: &str) -> Result<i32> {
    let path = std::env::current_exe().context("resolve current executable")?;
    let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    if bytes.is_empty() {
        bail!("binary {} is empty", path.display());
    }
    let sha256 = crate::federation::sha256_hex(&bytes);
    let agent_sha256 = crate::commands::daemon::peer_agent_sha256(&bytes)?;
    let git_sha = Some(crate::build_info::current().git_sha)
        .filter(|sha| !sha.is_empty() && sha != "unknown")
        .context("fleet updates require exact build provenance")?;
    let runtime_path = crate::commands::cloud_writer::writer_runtime_for_build(&path, &git_sha)?;
    let runtime_bytes =
        std::fs::read(&runtime_path).with_context(|| format!("read {}", runtime_path.display()))?;
    if runtime_bytes.is_empty() {
        bail!("cloud writer runtime {} is empty", runtime_path.display());
    }
    let runtime_sha256 = crate::federation::sha256_hex(&runtime_bytes);
    let bytes_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let runtime_bytes_b64 = base64::engine::general_purpose::STANDARD.encode(&runtime_bytes);
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let peers = target_peers(&client, target)?;
    Ok(update_fleet_peers(
        peers,
        LOCAL_TEAM_MACHINE_VERSION,
        &sha256,
        |peer| {
            let machine_id = &peer.machine_id;
            let status = match remote_binary_status(&client, machine_id) {
                Ok(status) => status,
                Err(error) => return PeerUpdateOutcome::Failure(format!("{error:#}")),
            };
            let Some(reason) = peer_update_reason(
                LOCAL_TEAM_MACHINE_VERSION,
                &sha256,
                &git_sha,
                &status,
                agent_sha256.as_deref(),
            ) else {
                return PeerUpdateOutcome::Current;
            };
            if let Some(error) = peer_update_target_failure(&status) {
                return PeerUpdateOutcome::Failure(error);
            }
            if let Some(error) = peer_update_preflight_failure(&status) {
                return PeerUpdateOutcome::Failure(error);
            }
            let expected_agent_sha256 = (status.agent_promotion_supported != Some(false))
                .then_some(agent_sha256.as_deref())
                .flatten();
            let outcome = (|| -> Result<RemoteBinaryStatus> {
                let route = format!("/api/machines/{machine_id}/update-binary");
                let response = client.post_json_with_timeout::<_, Json>(
                    &route,
                    &serde_json::json!({
                        "bytes_b64": bytes_b64,
                        "sha256": sha256,
                        "git_sha": git_sha,
                        "runtime_bytes_b64": runtime_bytes_b64,
                        "runtime_sha256": runtime_sha256,
                    }),
                    BINARY_UPDATE_TIMEOUT,
                );
                match response {
                    Ok(response) => {
                        let payload = response.get("payload").unwrap_or(&Json::Null);
                        let remote_sha = payload
                            .get("sha256")
                            .and_then(Json::as_str)
                            .unwrap_or(&sha256);
                        let helper_pid = payload.get("restart_helper_pid").and_then(Json::as_u64);
                        let previous_version = payload
                            .get("previous_version")
                            .and_then(Json::as_str)
                            .or(status.version.as_deref())
                            .unwrap_or("unknown");
                        match helper_pid {
                            Some(pid) => println!(
                                "staged {machine_id} ({}) with {} because {reason}; previous version={previous_version}; sha256={remote_sha}; guarded restart scheduled (helper pid {pid})",
                                peer.label,
                                path.display()
                            ),
                            None => println!(
                                "staged {machine_id} ({}) with {} because {reason}; previous version={previous_version}; sha256={remote_sha}; restart scheduled",
                                peer.label,
                                path.display()
                            ),
                        }
                        wait_for_peer_update(
                            &client,
                            machine_id,
                            Some(remote_sha),
                            Some(&git_sha),
                            expected_agent_sha256,
                        )
                    }
                    Err(stage_error) => {
                        if crate::commands::federated::daemon_rejection_status(&stage_error)
                            == Some(413)
                            || format!("{stage_error:#}")
                                .contains(crate::serve::PEER_UPDATE_TRANSFER_INTERRUPTED)
                        {
                            bail!("update binary on {machine_id}: {stage_error:#}");
                        }
                        println!(
                            "{machine_id}: stage acknowledgement ended; verifying the restarted peer"
                        );
                        wait_for_peer_update(
                            &client,
                            machine_id,
                            None,
                            Some(&git_sha),
                            expected_agent_sha256,
                        )
                        .with_context(|| {
                            format!(
                                "update binary on {machine_id}; staging response: {stage_error}"
                            )
                        })
                    }
                }
            })();
            match outcome {
                Ok(verified) => PeerUpdateOutcome::Success(Box::new(verified)),
                Err(error) => PeerUpdateOutcome::Failure(format!("{error:#}")),
            }
        },
    ))
}

// --- leave -----------------------------------------------------------------

fn leave() -> Result<i32> {
    let removed = Network::remove().context("remove network.json")?;
    if removed {
        println!("left the network. restart `tm daemon serve` to stop the federation client.");
    } else {
        println!("this machine is not in a network (no network.json)");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::{
        RemoteBinaryStatus, RemoteUpgradeStatus, peer_update_preflight_failure,
        peer_update_target_failure, peer_update_verified,
    };

    #[test]
    fn peer_update_preflight_isolates_refusals_and_checks_target_platform() {
        {
            let ready = RemoteBinaryStatus {
                version: Some("0.1.0".to_string()),
                sha256: Some("sha".to_string()),
                git_sha: Some("git-a".to_string()),
                agent_sha256: Some("agent-a".to_string()),
                agent_promotion_supported: Some(true),
                os: None,
                arch: None,
                update_protocol: crate::commands::daemon::PEER_UPDATE_PROTOCOL_CURRENT,
                managed_lwcr: Some(true),
                registration_current: Some(true),
                can_refresh_gui_registration: Some(true),
                promotion_mode: Some("restart".to_string()),
                upgrade: None,
            };
            let legacy = RemoteBinaryStatus {
                update_protocol: crate::commands::daemon::PEER_UPDATE_PROTOCOL_CURRENT - 1,
                ..ready.clone()
            };
            let local_install_required = RemoteBinaryStatus {
                can_refresh_gui_registration: Some(false),
                promotion_mode: Some("local_install_required".to_string()),
                ..ready.clone()
            };

            assert_eq!(peer_update_preflight_failure(&ready), None);
            assert!(
                peer_update_preflight_failure(&legacy)
                    .unwrap()
                    .contains("legacy update protocol")
            );
            assert!(
                peer_update_preflight_failure(&legacy)
                    .unwrap()
                    .contains("scripts/deploy-daemon.sh --artifact-key <key>")
            );
            assert!(
                peer_update_preflight_failure(&local_install_required)
                    .unwrap()
                    .contains("must refresh its launchd registration")
            );
        }

        {
            let native_os = crate::federation::native_target_os();
            let native_arch = crate::federation::native_target_arch();
            let (peer_os, peer_arch) = if native_os == "linux" {
                ("macos", "aarch64")
            } else {
                ("linux", "x86_64")
            };
            let status = RemoteBinaryStatus {
                version: Some("0.1.0".to_string()),
                sha256: Some("sha".to_string()),
                git_sha: Some("git-a".to_string()),
                agent_sha256: None,
                agent_promotion_supported: Some(true),
                os: Some(peer_os.to_string()),
                arch: Some(peer_arch.to_string()),
                update_protocol: crate::commands::daemon::PEER_UPDATE_PROTOCOL_CURRENT,
                managed_lwcr: Some(true),
                registration_current: Some(true),
                can_refresh_gui_registration: Some(true),
                promotion_mode: Some("restart".to_string()),
                upgrade: None,
            };
            // this is the exact decision `update` runs before staging any bytes.
            let failure = peer_update_target_failure(&status).expect("a wrong-os peer refuses");
            assert!(
                failure.contains(&format!("needs a {peer_os}/{peer_arch} artifact")),
                "{failure}"
            );
            assert!(
                failure.contains(&format!("{native_os}/{native_arch}")),
                "{failure}"
            );

            let mut same_target = status.clone();
            same_target.os = Some(native_os.to_string());
            same_target.arch = Some(native_arch.to_string());
            assert_eq!(peer_update_target_failure(&same_target), None);

            // a peer that predates target advertisement refuses before the
            // sender posts any bytes: its receiver predates the executable
            // check, so passing it through would re-open the wrong-os transfer.
            // this is the exact old-peer input from the review probe.
            let mut unknown = status.clone();
            unknown.os = None;
            unknown.arch = None;
            let missing = peer_update_target_failure(&unknown).expect("unknown identity refuses");
            assert!(
                missing.contains("cannot authorize the candidate"),
                "{missing}"
            );
            assert!(
                missing.contains("scripts/deploy-daemon.sh on the peer"),
                "{missing}"
            );
        }

        {
            let status = RemoteBinaryStatus {
                version: Some("0.1.0".to_string()),
                sha256: Some("peer-signed-sha".to_string()),
                git_sha: Some("git-a".to_string()),
                agent_sha256: Some("agent-signed-sha".to_string()),
                agent_promotion_supported: Some(true),
                os: None,
                arch: None,
                update_protocol: crate::commands::daemon::PEER_UPDATE_PROTOCOL_CURRENT,
                managed_lwcr: Some(true),
                registration_current: Some(true),
                can_refresh_gui_registration: Some(true),
                promotion_mode: Some("restart".to_string()),
                upgrade: Some(RemoteUpgradeStatus {
                    phase: "succeeded".to_string(),
                    expected_sha256: Some("PEER-SIGNED-SHA".to_string()),
                    expected_agent_sha256: Some("AGENT-SIGNED-SHA".to_string()),
                    error: None,
                }),
            };

            assert!(peer_update_verified(
                &status,
                None,
                Some("git-a"),
                Some("agent-signed-sha")
            ));
            assert!(!peer_update_verified(
                &status,
                None,
                Some("git-b"),
                Some("agent-signed-sha")
            ));
            assert!(!peer_update_verified(
                &status,
                Some("coordinator-sha"),
                Some("git-a"),
                Some("agent-signed-sha")
            ));
            assert!(!peer_update_verified(
                &status,
                None,
                Some("git-a"),
                Some("stale-agent")
            ));
        }

        {
            let status = RemoteBinaryStatus {
                version: Some("0.1.0".to_string()),
                sha256: Some("running-sha".to_string()),
                git_sha: Some("git-a".to_string()),
                agent_sha256: None,
                agent_promotion_supported: Some(true),
                os: None,
                arch: None,
                update_protocol: crate::commands::daemon::PEER_UPDATE_PROTOCOL_CURRENT,
                managed_lwcr: Some(true),
                registration_current: Some(true),
                can_refresh_gui_registration: Some(true),
                promotion_mode: Some("restart".to_string()),
                upgrade: Some(RemoteUpgradeStatus {
                    phase: "succeeded".to_string(),
                    expected_sha256: Some("other-sha".to_string()),
                    expected_agent_sha256: None,
                    error: None,
                }),
            };

            assert!(!peer_update_verified(&status, None, Some("git-a"), None));
        }
    }
}
