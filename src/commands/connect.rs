//! `tm app connect` pairs the phone app (a client, not `network invite`, which pairs another machine; `plans/phone-pairing.md`) with this daemon: a `team-machine://connect?...` link plus QR decoding to `{ url(s), token }`.
//! the link carries several candidate URLs (tailnet first, then LAN) so the app can happy-eyeball whichever it reaches, and pins the machine's X25519 public key for hostile-edge detection since the QR is a trusted physical channel.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::cli::ConnectRequest;
use crate::netif::{AddrKind, ReachableAddr, reachable_ipv4s};
use crate::serve::ServeInfo;

pub fn run(req: ConnectRequest) -> Result<i32> {
    if let Some(simulator) = &req.simulator {
        if simulator.len() != 36
            || !simulator.bytes().enumerate().all(|(index, byte)| {
                if [8, 13, 18, 23].contains(&index) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
        {
            bail!("--simulator requires an explicit simulator UUID");
        }
    } else {
        refuse_captured_pairing_output(std::env::var_os("TM_SESSION").as_deref())?;
    }

    // optionally bring the daemon up phone-ready first, through the same launchd install path as `daemon install --bind … --token …`.
    if req.setup {
        let code =
            crate::commands::daemon::install(None, Some(req.bind.clone()), req.token.clone())?;
        if code != 0 {
            return Ok(code);
        }
    }

    let info = ServeInfo::load().context(
        "no running daemon. Start one with `tm daemon install` (add `--bind 0.0.0.0 \
         --token <hex>` to reach it from a phone), or rerun `tm app connect --setup`",
    )?;
    let (host, port) = split_host_port(&info.addr)
        .with_context(|| format!("serve.info has an unexpected addr `{}`", info.addr))?;
    let loopback_only = is_loopback_host(&host);
    let token = info.token.clone();

    let mut machine = crate::machine::Machine::load_or_init().context("load machine identity")?;
    let urls = candidate_urls(&req, port, &machine);
    if urls.is_empty() {
        bail!(
            "no reachable network address found — join wifi or a tailnet, or pass an explicit \
             `--url http://<host>:{port}`"
        );
    }

    let encryption = machine_encryption_anchor(&mut machine)?;
    let cloud = match load_cloud_connect()? {
        Some(config) => {
            if loopback_only || token.is_none() {
                bail!(
                    "cloud phone pairing is configured, but the daemon is not reachable with a bearer; run `tm app connect --setup` before emitting the cloud credential"
                );
            }
            // with no tailnet address the cloud credential cannot be emitted, but the owner must still get a pairing code: the link carries every direct route and the tunnel, the one route that works away from home.
            let payload = cloud_connect_payload(config, port)?;
            if payload.is_none() {
                eprintln!(
                    "Team Machine: no Tailscale address here, so this code carries no cloud credential."
                );
                eprintln!(
                    "  it still carries this machine's direct routes and its tunnel, so pairing works."
                );
            }
            payload
        }
        None => None,
    };
    // a live tunnel's URL and PIN go in too so one scan configures home and away: local first, tunnel as fallback.
    let tunnel = crate::commands::daemon_tunnel::public_endpoint();
    let link = match &cloud {
        Some(_) => build_bootstrap_link(
            &urls,
            token
                .as_deref()
                .context("cloud pairing requires a daemon bearer")?,
            tunnel.as_ref(),
            &encryption,
        ),
        None => {
            // only an uncaptured human terminal can arm a single-use direct-QR pairing proof.
            let direct_nonce = if std::env::var_os("TM_SESSION").is_none() && token.is_some() {
                crate::cloud_devices::arm_direct_pairing_nonce(crate::session::now_ms()).ok()
            } else {
                None
            };
            build_link(
                &urls,
                token.as_deref(),
                tunnel.as_ref(),
                &encryption,
                None,
                direct_nonce.as_deref(),
            )
        }
    };

    if let Some(simulator) = &req.simulator {
        // try the Dev app's scheme first, then Release. simctl can print the secret URL in errors, so report only the status.
        let dev_link = link.replacen("team-machine://", "team-machine-dev://", 1);
        let mut status = None;
        for (candidate, app) in [(&dev_link, "Dev"), (&link, "Release")] {
            let output = std::process::Command::new("xcrun")
                .args(["simctl", "openurl", simulator, candidate])
                .output()
                .context("could not launch simulator pairing")?;
            if output.status.success() {
                println!("pairing link opened in the simulator's Team Machine {app} app");
                return Ok(0);
            }
            status = Some(output.status);
        }
        bail!(
            "simulator pairing failed ({})",
            status.expect("two attempts ran")
        );
    }

    println!("scan this in the Team Machine app (the \"+\" → Scan QR):\n");
    if !req.no_qr {
        match crate::qr::render_qr(&link) {
            Ok(qr) => println!("{qr}"),
            Err(e) => eprintln!("Team Machine: could not render QR ({e:#}); use the link below"),
        }
    }
    println!("link:   {link}\n");
    println!("or enter manually (the \"+\" → Enter Manually):");
    println!("  url:    {}", urls[0]);
    if urls.len() > 1 {
        for u in &urls[1..] {
            println!("          {u}   (alternate)");
        }
    }
    match &token {
        Some(t) => println!("  token:  {t}"),
        None => println!("  token:  (none — daemon is open on loopback)"),
    }
    if let Some((url, pin)) = &tunnel {
        println!("  tunnel: {url}   (away-from-home, via PIN)");
        println!("  pin:    {pin}");
    } else {
        println!();
        println!("  (no tunnel running — phone will only reach this machine on the same network.");
        println!("   for away-from-home access: `tm daemon tunnel start`, then re-run this.)");
    }

    if req.url.is_none() && loopback_only {
        println!();
        println!(
            "⚠ the daemon is bound to {host} (loopback) — a phone CANNOT reach the URLs above."
        );
        println!("  make it phone-reachable in one step:");
        println!(
            "      tm app connect --setup        # binds 0.0.0.0 + a token, then reprints this"
        );
    }
    if token.is_none() && !loopback_only {
        println!();
        println!(
            "⚠ the daemon has no token but is on a non-loopback bind — connections will fail."
        );
        println!("  fix:  tm app connect --setup");
    }

    Ok(0)
}

fn refuse_captured_pairing_output(session: Option<&std::ffi::OsStr>) -> Result<()> {
    if session.is_some() {
        bail!(
            "refusing to print a live pairing credential inside a captured agent session; run \
             `tm app connect` from an ordinary terminal, or use `tm app connect --simulator <UDID>` \
             to pair a claimed Dev simulator without displaying credentials"
        );
    }
    Ok(())
}

/// `--url` overrides everything; otherwise every reachable interface address (filtered by `--tailnet`/`--lan`). a dev box advertises many private addresses (docker bridges, VPN taps), which bloat the QR, so keep the stable tailnet address(es) plus a couple of LAN fallbacks.
const MAX_LAN_CANDIDATES: usize = 2;

pub(crate) struct CandidateFilter<'a> {
    pub explicit_url: Option<&'a str>,
    pub tailnet_only: bool,
    pub lan_only: bool,
}

impl CandidateFilter<'_> {
    pub(crate) fn all() -> Self {
        Self {
            explicit_url: None,
            tailnet_only: false,
            lan_only: false,
        }
    }
}

impl<'a> From<&'a ConnectRequest> for CandidateFilter<'a> {
    fn from(req: &'a ConnectRequest) -> Self {
        Self {
            explicit_url: req.url.as_deref(),
            tailnet_only: req.tailnet_only,
            lan_only: req.lan_only,
        }
    }
}

pub(crate) fn candidate_urls(
    req: &ConnectRequest,
    port: u16,
    machine: &crate::machine::Machine,
) -> Vec<String> {
    let hostname = mdns_hostname().or_else(|| stable_local_hostname(&machine.hostname));
    candidate_urls_from(
        &CandidateFilter::from(req),
        port,
        reachable_ipv4s(),
        hostname.as_deref(),
    )
}

/// our own addresses answer or refuse at loopback speed; the budget only covers a name that must resolve first.
const ENDPOINT_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

/// advertised reachability must be measured: a proxy left bound to loopback was advertised on its LAN address, and an mDNS name on a network whose resolver did not answer for it, both invisible from here.
pub(crate) fn endpoint_answers(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let Some(port) = parsed.port_or_known_default() else {
        return false;
    };
    // resolution is part of the question: a `.local` candidate only helps where mDNS answers.
    let Ok(addresses) = std::net::ToSocketAddrs::to_socket_addrs(&(host, port)) else {
        return false;
    };
    std::thread::scope(|scope| {
        let probes: Vec<_> = addresses
            // a loopback answer is never evidence: this host resolves its mDNS name to both 127.0.0.1 and its LAN address, so probing loopback reported it reachable while a phone would be refused. probe only addresses a phone could dial.
            .filter(|address| !address.ip().is_loopback())
            .take(4)
            .map(|address| {
                scope.spawn(move || {
                    std::net::TcpStream::connect_timeout(&address, ENDPOINT_PROBE_TIMEOUT).is_ok()
                })
            })
            .collect();
        probes.into_iter().any(|probe| probe.join().unwrap())
    })
}

/// the mDNS/Bonjour name survives DHCP lease changes. macOS publishes it as `LocalHostName`, which differs from `gethostname()` when a router hands out a search domain (`host-alpha.lan` vs `host-alpha.local`), so deriving from `gethostname()` drops the stable name.
fn mdns_hostname() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        static CACHED: std::sync::Mutex<Option<(std::time::Instant, Option<String>)>> =
            std::sync::Mutex::new(None);
        let now = std::time::Instant::now();
        if let Ok(guard) = CACHED.lock()
            && let Some((cached_at, ref val)) = *guard
            && now.duration_since(cached_at) < std::time::Duration::from_secs(60)
        {
            return val.clone();
        }
        let output = std::process::Command::new("/usr/sbin/scutil")
            .arg("--get")
            .arg("LocalHostName")
            .output()
            .ok();
        let resolved = output.and_then(|output| {
            if output.status.success() {
                stable_local_hostname(String::from_utf8(output.stdout).ok()?.trim())
            } else {
                None
            }
        });
        if let Ok(mut guard) = CACHED.lock() {
            *guard = Some((now, resolved.clone()));
        }
        resolved
    }
    #[cfg(not(target_os = "macos"))]
    {
        stable_local_hostname(
            tm_machine::machine::hostname()
                .ok()?
                .into_string()
                .ok()?
                .trim(),
        )
    }
}

/// the one definition of how to reach this machine: the pairing QR renders it once and `/api/endpoints` re-serves it to paired phones so a DHCP change never costs another scan.
pub(crate) fn live_candidate_urls(port: u16) -> Vec<String> {
    candidate_urls_from(
        &CandidateFilter::all(),
        port,
        reachable_ipv4s(),
        mdns_hostname().as_deref(),
    )
}

fn stable_local_hostname(value: &str) -> Option<String> {
    let value = value.trim().trim_end_matches('.');
    if value.eq_ignore_ascii_case("unknown-host") {
        return None;
    }
    let value = if cfg!(target_os = "macos") && !value.contains('.') {
        format!("{value}.local")
    } else {
        value.to_string()
    };
    (value.len() <= 253
        && value.to_ascii_lowercase().ends_with(".local")
        && value.split('.').all(|label| {
            label.len() <= 63
                && label
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_alphanumeric())
                && label
                    .chars()
                    .last()
                    .is_some_and(|character| character.is_ascii_alphanumeric())
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        }))
    .then_some(value)
}

fn candidate_urls_from(
    filter: &CandidateFilter<'_>,
    port: u16,
    addresses: Vec<ReachableAddr>,
    hostname: Option<&str>,
) -> Vec<String> {
    if let Some(u) = filter.explicit_url {
        return vec![u.trim_end_matches('/').to_string()];
    }

    let addresses: Vec<_> = addresses
        .into_iter()
        .filter(|a| match (filter.tailnet_only, filter.lan_only) {
            (true, _) => a.kind == AddrKind::Tailnet,
            (_, true) => a.kind == AddrKind::Lan,
            _ => true,
        })
        .collect();
    let mut urls: Vec<_> = addresses
        .iter()
        .filter(|address| address.kind == AddrKind::Tailnet)
        .map(|address| format!("http://{}:{port}", address.ip))
        .collect();

    // a .local hostname survives DHCP changes; literal LAN addresses are fallbacks for networks that block mDNS.
    if !filter.tailnet_only
        && addresses
            .iter()
            .any(|address| address.kind == AddrKind::Lan)
    {
        let hostname = hostname.and_then(stable_local_hostname);
        if let Some(hostname) = hostname {
            urls.push(format!("http://{hostname}:{port}"));
        }
    }

    // addresses are already ordered and exclude loopback/link-local: keep a couple of LAN fallbacks without bloating the QR.
    let mut lan_kept = 0usize;
    urls.extend(addresses.into_iter().filter_map(|address| {
        if address.kind == AddrKind::Lan {
            lan_kept += 1;
            if lan_kept <= MAX_LAN_CANDIDATES {
                return Some(format!("http://{}:{port}", address.ip));
            }
        }
        None
    }));
    urls
}

fn build_link(
    urls: &[String],
    token: Option<&str>,
    tunnel: Option<&(String, String)>,
    encryption: &MachineEncryptionAnchor,
    cloud: Option<&CloudConnectPayload>,
    direct_nonce: Option<&str>,
) -> String {
    let mut parts: Vec<String> = vec!["v=2".to_string()];
    if let Some(t) = token {
        parts.push(format!("t={t}")); // hex — url-safe
    }
    for u in urls {
        parts.push(format!("u={u}")); // http://host:port — no &,=,space → safe
    }
    if let Some((url, pin)) = tunnel {
        parts.push(format!("x={}", pct(url))); // https://… → pct keeps :// safe
        parts.push(format!("p={}", pct(pin)));
    }
    parts.push(format!("i={}", encryption.machine_id));
    parts.push(format!("k={}", encryption.public_key));
    if let Some(cloud) = cloud {
        parts.push(format!("o={}", pct(&cloud.origin_host)));
        parts.push(format!("d={}", pct(&cloud.config.cloud_device_id)));
        parts.push(format!("b={}", pct(&cloud.config.cloud_device_token)));
        parts.push(format!("a={}", pct(&encryption.identity_public_key)));
    } else if let Some(nonce) = direct_nonce {
        parts.push(format!("q={nonce}"));
    }
    format!("team-machine://connect?{}", parts.join("&"))
}

fn build_bootstrap_link(
    urls: &[String],
    token: &str,
    tunnel: Option<&(String, String)>,
    encryption: &MachineEncryptionAnchor,
) -> String {
    let mut parts = vec!["v=3".to_string(), format!("t={token}")];
    // the QR is only the first authenticated contact: keep its two strongest routes; /api/endpoints restores the rest once the phone connects.
    if let Some(url) = urls.first() {
        parts.push(format!("u={url}"));
    }
    if urls.len() > 1
        && let Some(url) = urls.last()
    {
        parts.push(format!("u={url}"));
    }
    // the tunnel must be in the QR: `/api/connect-profile` refuses tunnel-borne requests on purpose (`require_direct_pairing_credential`: the tunnel is a reachability path, not a pairing authority), so leaving it out made a machine harder to pair away from home. this restores only the route; a tunnel-borne request still cannot mint or read a cloud device credential.
    if let Some((url, pin)) = tunnel {
        parts.push(format!("x={}", pct(url)));
        parts.push(format!("p={}", pct(pin)));
    }
    parts.push(format!("i={}", encryption.machine_id));
    parts.push(format!("k={}", encryption.public_key));
    format!("team-machine://connect?{}", parts.join("&"))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CloudConnectV1 {
    version: u8,
    cloud_origin: String,
    cloud_device_id: String,
    cloud_device_token: String,
}

struct CloudConnectPayload {
    config: CloudConnectV1,
    pairing_url: String,
    origin_host: String,
}

fn machine_encryption_anchor(
    machine: &mut crate::machine::Machine,
) -> Result<MachineEncryptionAnchor> {
    let public_key = machine
        .begin_encryption_enrollment()
        .context("prepare machine encryption trust anchor")?
        .public_key
        .clone();
    Ok(MachineEncryptionAnchor {
        machine_id: machine.id().to_string(),
        public_key,
        identity_public_key: machine.keypair.public.clone(),
    })
}

/// `None` without a Tailscale IPv4 address: a cloud bearer is never emitted without its authenticated tailnet pairing URL. cloud pairing is unavailable, not pairing, so the caller emits a QR without it.
fn cloud_connect_payload(config: CloudConnectV1, port: u16) -> Result<Option<CloudConnectPayload>> {
    let Some(tailnet) = reachable_ipv4s()
        .into_iter()
        .find(|address| address.kind == AddrKind::Tailnet)
    else {
        return Ok(None);
    };
    let origin_host = cloud_origin_host(&config.cloud_origin)?;
    Ok(Some(CloudConnectPayload {
        config,
        pairing_url: format!("http://{}:{port}", tailnet.ip),
        origin_host,
    }))
}

/// only the cloud group is conditional: a machine without cloud pairing still has direct routes, a tunnel and a trust anchor worth refreshing.
pub(crate) fn connect_profile_link(port: u16, token: &str) -> Result<String> {
    let cloud = match load_cloud_connect()? {
        Some(config) => cloud_connect_payload(config, port)?,
        None => None,
    };
    profile_link(port, token, cloud.as_ref())
}

pub(crate) fn cloud_connect_profile_link(port: u16, token: &str) -> Result<String> {
    let config = load_cloud_connect()?.context("cloud phone pairing is not configured")?;
    // the device-proof refresh exists only to hand back the cloud profile: nothing to return without a tailnet pairing URL.
    let cloud = cloud_connect_payload(config, port)?.context(
        "cloud phone pairing is configured, but this machine has no Tailscale IPv4 address; \
         refusing to emit a cloud bearer without its authenticated tailnet pairing URL",
    )?;
    profile_link(port, token, Some(&cloud))
}

fn profile_link(port: u16, token: &str, cloud: Option<&CloudConnectPayload>) -> Result<String> {
    let mut machine = crate::machine::Machine::load_or_init().context("load machine identity")?;
    let encryption = machine_encryption_anchor(&mut machine)?;
    let urls = match cloud {
        Some(cloud) => vec![cloud.pairing_url.clone()],
        None => live_candidate_urls(port),
    };
    Ok(build_link(
        &urls,
        Some(token),
        crate::commands::daemon_tunnel::public_endpoint().as_ref(),
        &encryption,
        cloud,
        None,
    ))
}

fn cloud_origin_host(origin: &str) -> Result<String> {
    let authority = origin
        .strip_prefix("https://")
        .and_then(|value| value.split('/').next())
        .filter(|value| !value.is_empty())
        .context("cloud connect origin has no host")?;
    Ok(authority.to_string())
}

fn load_cloud_connect() -> Result<Option<CloudConnectV1>> {
    if !crate::cloud_outbox::is_configured() {
        return Ok(None);
    }
    let path = crate::paths::state_dir()?.join("cloud-connect.json");
    load_cloud_connect_at(&path)
}

fn load_cloud_connect_at(path: &Path) -> Result<Option<CloudConnectV1>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let metadata = fs::metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    if !metadata.is_file()
        || metadata.len() > 16 * 1024
        || metadata.permissions().mode() & 0o077 != 0
    {
        bail!("{} must be an owner-only regular file", path.display());
    }
    if let Some(parent) = path.parent() {
        let parent_metadata = fs::metadata(parent)
            .with_context(|| format!("inspect cloud connect directory {}", parent.display()))?;
        if !parent_metadata.is_dir() || parent_metadata.permissions().mode() & 0o077 != 0 {
            bail!("{} must be an owner-only directory", parent.display());
        }
    }
    let value: CloudConnectV1 =
        serde_json::from_slice(&bytes).context("parse owner-only cloud connect configuration")?;
    Ok(Some(validate_cloud_connect(value)?))
}

fn validate_cloud_connect(value: CloudConnectV1) -> Result<CloudConnectV1> {
    if value.version != 1 {
        bail!("unsupported cloud connect configuration");
    }
    if !valid_cloud_identifier(&value.cloud_device_id)
        || value.cloud_device_token.is_empty()
        || value.cloud_device_token.len() > 2_048
        || !value
            .cloud_device_token
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        bail!("invalid cloud connect device credential");
    }
    if value.cloud_origin.len() > 2_048 {
        bail!("invalid cloud connect origin");
    }
    let origin = reqwest::Url::parse(&value.cloud_origin).context("parse cloud connect origin")?;
    let segments = origin
        .path_segments()
        .map(|segments| {
            segments
                .filter(|segment| !segment.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if origin.scheme() != "https"
        || origin.host_str().is_none()
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.query().is_some()
        || origin.fragment().is_some()
        || segments.len() != 1
        || !valid_cloud_network_id(segments[0])
        || origin.path().ends_with('/')
    {
        bail!("cloud connect origin must be literal HTTPS with one network path segment");
    }
    Ok(value)
}

fn valid_cloud_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn valid_cloud_network_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

struct MachineEncryptionAnchor {
    machine_id: String,
    public_key: String,
    identity_public_key: String,
}

fn split_host_port(addr: &str) -> Option<(String, u16)> {
    let (h, p) = addr.rsplit_once(':')?;
    Some((h.to_string(), p.parse().ok()?))
}

fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

fn pct(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    fn query_keys(link: &str) -> Vec<String> {
        reqwest::Url::parse(link)
            .unwrap()
            .query_pairs()
            .map(|(key, _)| key.into_owned())
            .collect()
    }

    #[test]
    fn pairing_uses_private_authenticated_bootstrap_without_printing_secrets() {
        {
            assert!(refuse_captured_pairing_output(None).is_ok());
            let err = refuse_captured_pairing_output(Some(std::ffi::OsStr::new("ab-test")))
                .unwrap_err()
                .to_string();
            assert!(err.contains("captured agent session"));
        }

        {
            let link = build_bootstrap_link(
                &[
                    "http://100.64.0.11:7777".to_string(),
                    "http://host-alpha.example.invalid:7777".to_string(),
                    "http://192.168.12.69:7777".to_string(),
                    "http://192.168.12.70:7777".to_string(),
                ],
                &"a".repeat(64),
                // real shapes: the tunnel PIN is 32 hex chars and a machine id is `mc-` plus 12; shorter fixtures fit byte bounds real values blow past.
                Some(&(
                    "https://tunnel-alpha.example.invalid".to_string(),
                    "f".repeat(32),
                )),
                &test_anchor(),
            );
            assert_eq!(query_keys(&link), ["v", "t", "u", "u", "x", "p", "i", "k"]);
            // the away-from-home route must be in the code: a phone off the LAN and tailnet cannot fetch it afterwards (`require_direct_pairing_credential` refuses tunnel-borne requests).
            assert!(link.contains("x=https%3A%2F%2Ftunnel-alpha.example.invalid"));
            assert!(link.contains(&format!("p={}", "f".repeat(32))));
            let embedded_urls: Vec<_> = reqwest::Url::parse(&link)
                .unwrap()
                .query_pairs()
                .filter_map(|(key, value)| (key == "u").then(|| value.into_owned()))
                .collect();
            assert_eq!(
                embedded_urls,
                ["http://100.64.0.11:7777", "http://192.168.12.70:7777"]
            );
            // scannability is the constraint: 65 modules is QR version 12, which phone cameras read reliably at arm's length, and version 12 at EC level M holds 322 bytes, so that is the byte bound.
            let code =
                qrcode::QrCode::with_error_correction_level(link.as_bytes(), qrcode::EcLevel::M)
                    .unwrap();
            assert!(
                code.width() <= 65,
                "cloud QR grew to {} modules, past the version-12 size a phone reads reliably",
                code.width()
            );
            assert!(
                link.len() <= 322,
                "cloud QR grew to {} bytes, past what version 12 holds at EC level M",
                link.len()
            );
        }

        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt as _;

            let root = tempfile::tempdir().unwrap();
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let path = root.path().join("cloud-connect.json");
            let write = |origin: &str, mode: u32| {
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .mode(mode)
                    .open(&path)
                    .unwrap();
                write!(
                file,
                "{{\"version\":1,\"cloud_origin\":\"{origin}\",\"cloud_device_id\":\"phone-1\",\"cloud_device_token\":\"token\"}}"
            )
            .unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            };

            write("https://edge.example.com/network-1", 0o600);
            assert!(load_cloud_connect_at(&path).unwrap().is_some());
            write("http://edge.example.com/network-1", 0o600);
            assert!(load_cloud_connect_at(&path).is_err());
            write("https://edge.example.com/network-1", 0o644);
            assert!(load_cloud_connect_at(&path).is_err());
        }
    }

    fn test_anchor() -> MachineEncryptionAnchor {
        let public_key = URL_SAFE_NO_PAD.encode([7_u8; 32]);
        MachineEncryptionAnchor {
            machine_id: "mc-test".into(),
            public_key,
            identity_public_key: base64::engine::general_purpose::STANDARD.encode([9_u8; 32]),
        }
    }
}
