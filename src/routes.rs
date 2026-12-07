//! This machine's per-transport reachability, reported in its load sample.
//!
//! The coordinator's `online` flag proves one socket works. It does not say
//! which network carried it: a Mac whose Tailscale is logged in but stopped
//! keeps its LAN socket while every host that dials it over the tailnet fails.
//! The tailnet state comes from Tailscale's own daemon; the LAN list from the
//! interfaces this host holds.

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, ClientBuilder, RequestBuilder, Response};

use crate::machine::{RouteReport, TailnetState};

const CACHE_TTL: Duration = Duration::from_secs(30);
/// A wedged tailscaled must not stall the load sample.
const STATUS_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(target_os = "macos")]
const TAILSCALED_SOCKET: &str = "/var/run/tailscaled.socket";
#[cfg(not(target_os = "macos"))]
const TAILSCALED_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
const STATUS_PATH: &str = "/localapi/v0/status?peers=false";

/// The standalone macOS app names its local API port with this link and keeps
/// the API token in `sameuserproof-<port>` beside it. Its CLI is the GUI binary,
/// and every run re-saves the VPN configuration, which makes the system
/// rewrite the preboot volume.
const MACSYS_DIR: &str = "/Library/Tailscale";

#[derive(serde::Deserialize)]
struct Status {
    #[serde(rename = "BackendState")]
    backend_state: String,
}

pub(crate) fn sample() -> RouteReport {
    RouteReport {
        tailnet: tailnet_state(),
        lan: crate::netif::reachable_ipv4s()
            .into_iter()
            .filter(|addr| addr.kind == crate::netif::AddrKind::Lan)
            .map(|addr| addr.ip.to_string())
            .collect(),
    }
}

fn tailnet_state() -> TailnetState {
    static CACHE: Mutex<Option<(Instant, TailnetState)>> = Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((at, state)) = *cache
        && at.elapsed() < CACHE_TTL
    {
        return state;
    }
    let state = read_tailnet_state();
    *cache = Some((Instant::now(), state));
    state
}

fn read_tailnet_state() -> TailnetState {
    if let Ok(port) = std::fs::read_link(Path::new(MACSYS_DIR).join("ipnport")) {
        return read_macsys_state(&port.to_string_lossy());
    }
    let state = read_unix_state();
    #[cfg(target_os = "macos")]
    if state != TailnetState::Up {
        let app = Path::new("/Applications/Tailscale.app/Contents");
        // the app store extension and tailscaled use separate state.
        if app.join("PlugIns/IPNExtension.appex").is_dir() {
            use std::process::{Command, Stdio};

            let mut command = Command::new(app.join("MacOS/Tailscale"));
            command
                .env("TAILSCALE_BE_CLI", "1")
                .args(["status", "--json", "--peers=false"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            return crate::session_resources::run_command_with_timeout(command, STATUS_TIMEOUT)
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| serde_json::from_slice::<Status>(&output.stdout).ok())
                .map_or(TailnetState::Unknown, |status| {
                    classify(&status.backend_state)
                });
        }
    }
    state
}

fn read_unix_state() -> TailnetState {
    if !Path::new(TAILSCALED_SOCKET).exists() {
        return if ["/opt/homebrew/bin/tailscale", "/usr/bin/tailscale"]
            .iter()
            .any(|path| Path::new(path).exists())
        {
            TailnetState::Unknown
        } else {
            TailnetState::Absent
        };
    }
    static CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| client_builder().unix_socket(TAILSCALED_SOCKET).build().ok())
        .as_ref()
        .map_or(TailnetState::Unknown, |client| {
            read_status(client.get(format!("http://local-tailscaled.sock{STATUS_PATH}")))
        })
}

fn read_macsys_state(port: &str) -> TailnetState {
    let Ok(token) =
        std::fs::read_to_string(Path::new(MACSYS_DIR).join(format!("sameuserproof-{port}")))
    else {
        return TailnetState::Unknown;
    };
    static CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| client_builder().build().ok())
        .as_ref()
        .map_or(TailnetState::Unknown, |client| {
            read_status(
                client
                    .get(format!("http://127.0.0.1:{port}{STATUS_PATH}"))
                    .basic_auth("", Some(token.trim())),
            )
        })
}

fn client_builder() -> ClientBuilder {
    Client::builder().no_proxy().timeout(STATUS_TIMEOUT)
}

fn read_status(request: RequestBuilder) -> TailnetState {
    request
        .header("Sec-Tailscale", "localapi")
        .send()
        .and_then(Response::error_for_status)
        .and_then(Response::json::<Status>)
        .map_or(TailnetState::Unknown, |status| {
            classify(&status.backend_state)
        })
}

fn classify(backend_state: &str) -> TailnetState {
    match backend_state {
        "Running" => TailnetState::Up,
        "Stopped" => TailnetState::Stopped,
        "NeedsLogin" | "NeedsMachineAuth" => TailnetState::NeedsLogin,
        _ => TailnetState::Unknown,
    }
}
