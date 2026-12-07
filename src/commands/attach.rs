use std::collections::HashSet;
use std::io::{self, IsTerminal};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::cli::AttachRequest;
use crate::netif::AddrKind;
use crate::tui::{AttachPhases, OwnerDial};
use crate::{federation, fleet, machine, session};

const DIRECT_OWNER_PROBE: Duration = Duration::from_millis(250);

pub fn run(request: AttachRequest) -> Result<i32> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("attach requires an interactive terminal");
    }

    // Attach latency has only ever reproduced on the user's own terminal, so
    // every phase is timed from a real attach and logged once the first screen
    // paints. A probe run from another session measures a different machine
    // state and has repeatedly reported a healthy number for a slow attach.
    let started = Instant::now();
    let mut phases = AttachPhases::default();

    let id = session::resolve_attach_id(&request.session)?;
    phases.resolve_ms = started.elapsed().as_millis();
    let local_err = match session::load_record(&id) {
        Ok(record) => {
            phases.load_record_ms = started.elapsed().as_millis();
            if !session::is_record_live(&record) {
                bail!("session `{id}` is not live");
            }
            phases.liveness_ms = started.elapsed().as_millis();
            crate::tui::attach_record(&record, started, phases)?;
            return Ok(0);
        }
        Err(local_err) => local_err,
    };
    phases.load_record_ms = started.elapsed().as_millis();

    if let Some(network) = federation::Network::load()? {
        let machine = machine::Machine::load_or_init()?;
        if let Some(websocket_url) = direct_owner_websocket(&id, &machine, &network) {
            match crate::tui::attach_federated_coordinator(
                &id,
                &websocket_url,
                machine.id(),
                network.machine_token.expose(),
                &machine.keypair,
                started,
                phases,
            ) {
                Ok(()) => return Ok(0),
                Err(error) => {
                    eprintln!("direct owner attach unavailable ({error:#}); trying coordinator");
                    crate::tui::log_attach_event(
                        &id,
                        "direct_owner_fallback",
                        &format!("{error:#}"),
                    );
                }
            }
        }
        let attempt = (|| -> Result<()> {
            // One route decision per attach: cached LAN first, tailnet
            // fallback, same resolver the REST path uses.
            let base = crate::commands::federated::coordinator_base(&network)?;
            let mut websocket_url = reqwest::Url::parse(&base).context("parse coordinator URL")?;
            let websocket_scheme = match websocket_url.scheme() {
                "http" => "ws",
                "https" => "wss",
                scheme => bail!("unsupported coordinator URL scheme `{scheme}`"),
            };
            websocket_url
                .set_scheme(websocket_scheme)
                .map_err(|_| anyhow::anyhow!("set coordinator WebSocket scheme"))?;
            websocket_url.set_path("/federation/terminal");
            websocket_url.set_query(None);
            websocket_url.set_fragment(None);
            crate::tui::attach_federated_coordinator(
                &id,
                websocket_url.as_str(),
                machine.id(),
                network.machine_token.expose(),
                &machine.keypair,
                started,
                phases,
            )
        })();
        match attempt {
            Ok(()) => return Ok(0),
            Err(error) => {
                eprintln!(
                    "direct coordinator attach unavailable ({error:#}); trying cloud capability"
                );
                crate::tui::log_attach_event(&id, "federation_fallback", &format!("{error:#}"));
            }
        }
    } else {
        // A coordinator has no `network.json`, so it has no paired coordinator
        // to relay through — but it is the machine already holding a live
        // socket to every participant. Its own daemon routes the terminal lens
        // over that socket, so attaching is one local hop. Without this branch
        // the coordinator skipped straight to the cloud capability and could
        // not attach to any participant at all while the cloud writer was down.
        let daemon = crate::commands::federated::DaemonClient::load()?;
        phases.daemon_client_ms = started.elapsed().as_millis();
        let websocket_url = daemon.websocket_url("/ws/attach")?;
        match crate::tui::attach_daemon_terminal(
            &id,
            &websocket_url,
            daemon.actor_credentials(),
            started,
            phases,
        ) {
            Ok(()) => return Ok(0),
            Err(error) => {
                eprintln!("daemon attach unavailable ({error:#}); trying cloud capability");
                crate::tui::log_attach_event(&id, "daemon_fallback", &format!("{error:#}"));
            }
        }
    }

    let client = crate::commands::federated::DaemonClient::load()?;
    phases.daemon_client_ms = started.elapsed().as_millis();
    // Opening the terminal capability already resolves the session, and answers
    // an id that does not exist with `unknown_target` in about 200ms, so attach
    // does not first fetch a session view it then throws away. That read went out
    // as an addressed command to the owning peer and took 1.3-5.4s against a 5s
    // deadline, so attaching to a healthy remote session failed about half the
    // time, and the deadline it tripped also invalidated the fleet registration.
    let path = crate::commands::federated::session_path(&id, "capability/terminal");
    let capability: fleet::CapabilityOpenResponse =
        crate::commands::federated::session_lookup_context(
            client.get_json(&path),
            &id,
            Some(&local_err),
        )?;
    phases.capability_ms = started.elapsed().as_millis();
    let terminal_session_id = capability.terminal_session_id()?.to_string();
    let refresh_path =
        crate::commands::federated::session_path(&terminal_session_id, "capability/terminal");
    crate::tui::attach_remote(
        &terminal_session_id,
        &capability.bridge.url,
        || {
            let refreshed: fleet::CapabilityOpenResponse = client
                .get_json(&refresh_path)
                .context("refresh remote terminal capability")?;
            if refreshed.terminal_session_id()? != terminal_session_id {
                bail!("refreshed terminal capability changed its canonical session id");
            }
            Ok(refreshed.bridge.url)
        },
        started,
        phases,
    )?;
    Ok(0)
}

/// LAN, then that machine's Tailscale, when the sibling directory is present.
/// An empty directory, the coordinator's own sessions, and a remembered 401
/// stay on the existing relay and cost nothing.
fn direct_owner_websocket(
    session_id: &str,
    machine: &machine::Machine,
    network: &federation::Network,
) -> Option<String> {
    let compact = crate::session_id::parse(session_id)?;
    let prefix = compact.machine_prefix;
    let snapshot = federation::DirectPeerSnapshot::load().ok()?;
    if snapshot.peers.is_empty() {
        return None;
    }
    let owner = snapshot
        .peers
        .iter()
        .find(|peer| peer.session_prefix == prefix && peer.machine_id != machine.id())?;
    if owner.session_prefix.is_empty() {
        return None;
    }
    let mut skip = federation::DirectDialSkip::load();
    if skip.denies(snapshot.generation, &owner.machine_id) {
        return None;
    }
    let client = crate::commands::federated::DaemonClient::load().ok()?;
    let catalog: federation::FleetEndpointsV1 = client
        .get_json_with_timeout("/api/fleet/endpoints", Duration::from_millis(200))
        .ok()?;
    let endpoints = catalog
        .machines
        .iter()
        .find(|entry| entry.machine_id == owner.machine_id)?;
    if endpoints.role == federation::FleetEndpointRole::Coordinator {
        return None;
    }
    let candidates = direct_terminal_urls(&endpoints.urls);
    let token = network.machine_token.expose();
    for base in candidates {
        let Ok(websocket_url) = terminal_websocket_url(&base) else {
            continue;
        };
        match crate::tui::probe_owner_terminal(
            &websocket_url,
            machine.id(),
            token,
            &machine.keypair,
            DIRECT_OWNER_PROBE,
        ) {
            OwnerDial::Open => return Some(websocket_url),
            OwnerDial::Unauthorized => {
                skip.deny(snapshot.generation, &owner.machine_id);
                let _ = skip.store();
                return None;
            }
            OwnerDial::Unavailable => {}
        }
    }
    None
}

fn terminal_websocket_url(base: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(base).context("parse owner URL")?;
    let scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        scheme => bail!("unsupported owner URL scheme `{scheme}`"),
    };
    url.set_scheme(scheme)
        .map_err(|_| anyhow::anyhow!("set owner WebSocket scheme"))?;
    url.set_path("/federation/terminal");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

/// Up to two LAN urls, then up to two tailnet urls. Tunnel and public hosts
/// stay on the relay. This machine's own addresses are not candidates.
fn direct_terminal_urls(urls: &[String]) -> Vec<String> {
    let own: HashSet<String> = crate::netif::reachable_ipv4s()
        .into_iter()
        .map(|addr| addr.ip.to_string())
        .collect();
    let mut lan = Vec::new();
    let mut tailnet = Vec::new();
    for url in urls {
        let Ok(parsed) = reqwest::Url::parse(url) else {
            continue;
        };
        let Some(host) = parsed.host_str() else {
            continue;
        };
        if own.contains(host) || host == "127.0.0.1" || host == "localhost" {
            continue;
        }
        let kind = if host.ends_with(".local") {
            Some(AddrKind::Lan)
        } else {
            host.parse::<Ipv4Addr>()
                .ok()
                .and_then(crate::netif::classify)
        };
        match kind {
            Some(AddrKind::Lan) if lan.len() < 2 => lan.push(url.clone()),
            Some(AddrKind::Tailnet) if tailnet.len() < 2 => tailnet.push(url.clone()),
            _ => {}
        }
    }
    lan.extend(tailnet);
    lan
}
