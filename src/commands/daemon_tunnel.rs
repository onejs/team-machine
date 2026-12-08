//! `tm daemon tunnel`: Cloudflare Tunnel access for phones. A tiny TCP proxy gates the local daemon (`127.0.0.1:7777`) behind a PIN (`X-Team-Machine-Pin` header, `agentbus_pin` query param, an `Authorization: Bearer`, or Zero's WebSocket subprotocol), checked on every request so keep-alive cannot smuggle one past it, and injects the daemon's own bearer so the phone only needs the PIN. Normal requests are forwarded with `Connection: close`; a WebSocket upgrade becomes a transparent relay.
//! ## Lifecycle
//! the proxy and cloudflared run inside one long-lived detached supervisor (`tm daemon tunnel run`, hidden), spawned by `tunnel start` and the daemon's auto-start so it outlives the launcher and daemon restarts. it restarts cloudflared with backoff and tears down on SIGTERM/SIGINT.
//!
//! ## Files
//!
//! | Path | Contents |
//! |------|----------|
//! | `~/.team-machine/tunnel.info` | JSON tunnel state (url, port, pids) |
//! | `~/.team-machine/tunnel.log`  | supervisor + cloudflared output |

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;

use crate::config::{Config, TunnelConfig};
use crate::crypto::constant_time_eq;

const DAEMON_ADDR: &str = "127.0.0.1:7777";
/// the encrypted capability sidecar: capability-bearing requests bypass the PIN proxy path and are authorized cryptographically by this listener.
pub(crate) const CAPABILITY_SIDECAR_PORT: u16 = 5_853;
const CLOUDFLARED_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// matches the encrypted carrier's request limit (`CAPABILITY_MAX_BODY_BYTES` in gui/features/tm/cloud/capabilityCarrier.ts) so unauthenticated peers cannot make the proxy buffer an arbitrarily large body, while a 10 MiB encrypted attachment still fits.
const MAX_REQUEST_BODY_BYTES: usize = 12 * 1024 * 1024;
/// bounds accepted connections before any per-connection thread or sidecar socket exists.
const MAX_PROXY_CONNECTIONS: usize = 128;
/// absolute budget for receiving headers from an unauthenticated public peer.
const PROXY_HEADER_DEADLINE: Duration = Duration::from_secs(15);
const PROXY_HTTP_DEADLINE: Duration = Duration::from_secs(60);
/// this host answering itself: a working carrier connects in microseconds and a dead one refuses at once.
const CARRIER_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
/// 6 alphanumeric chars (62^6 ≈ 5.7e10) plus the failure delay makes online brute force infeasible.
const PIN_MIN: usize = 6;
const PIN_MAX: usize = 128;
/// fixed delay on every failed attempt, the primary online brute-force brake.
const FAILURE_DELAY: Duration = Duration::from_millis(300);
/// consecutive failures per client IP before lockout.
const LOCKOUT_THRESHOLD: u32 = 5;
const EDGE_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const EDGE_HEALTH_INTERVAL: Duration = Duration::from_secs(60);
/// grace after a spawn before an unanswered probe counts: cloudflared must register with the edge (and wait for DNS for a named tunnel), and probing inside that window would restart a tunnel still coming up.
const EDGE_HEALTH_GRACE: Duration = Duration::from_secs(120);
/// unanswered probes before the supervisor restarts cloudflared; three at the interval above is ~3 minutes of the edge not reaching us, which no transient blip survives.
const EDGE_HEALTH_FAILURES: u32 = 3;
/// kept far below the edge interval because the fast-exit backoff classifies an exit by how soon it happened, so noticing one late would erase the crash-loop brake.
const CHILD_POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub enum TunnelRequest {
    Start,
    Stop,
    Status {
        json: bool,
    },
    Setup(TunnelSetup),
    Logs {
        follow: bool,
        lines: u64,
    },
    Run,
    Carrier,
    /// hidden: run a standalone PIN auth proxy on a fixed port, giving a second (named) tunnel its own proxy independent of the quick tunnel's supervisor.
    Proxy {
        port: u16,
        target: std::net::SocketAddr,
        capability_target: std::net::SocketAddr,
    },
}

#[derive(Debug, Clone)]
pub enum TunnelSetup {
    Pin {
        pin: String,
    },
    Cloudflare {
        cf_type: Option<String>,
        tunnel_name: Option<String>,
        hostname: Option<String>,
        tunnel_id: Option<String>,
        credentials_file: Option<String>,
    },
    AutoStart {
        value: String,
    },
    PublicUrl {
        url: Option<String>,
    },
    Show,
}

pub fn run(request: TunnelRequest) -> Result<i32> {
    match request {
        TunnelRequest::Start => start(),
        TunnelRequest::Stop => stop(),
        TunnelRequest::Status { json } => status(json),
        TunnelRequest::Setup(cmd) => setup(cmd),
        TunnelRequest::Logs { follow, lines } => logs(follow, lines),
        TunnelRequest::Run => run_supervisor(),
        TunnelRequest::Carrier => run_direct_carrier(),
        TunnelRequest::Proxy {
            port,
            target,
            capability_target,
        } => run_standalone_proxy(port, target, capability_target),
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct TunnelInfo {
    url: String,
    auth_port: u16,
    /// the supervisor process (`tunnel run`); `stop` targets it.
    supervisor_pid: u32,
    /// the supervisor's process start time, so a recycled pid is not taken for it (after a reboot a recorded pid had been inherited by a system extension, which `ensure_running` saw as live and never restarted cloudflared). older records have none and fall back to the pid.
    #[serde(default)]
    supervisor_started_ms: Option<u64>,
    cloudflared_pid: u32,
    #[serde(default)]
    cloudflared_started_ms: Option<u64>,
    started_at: u64,
    active: bool,
    cf_type: String,
}

impl TunnelInfo {
    fn supervisor_is_live(&self) -> bool {
        same_process(self.supervisor_pid, self.supervisor_started_ms)
    }

    fn cloudflared_is_live(&self) -> bool {
        same_process(self.cloudflared_pid, self.cloudflared_started_ms)
    }
}

fn same_process(pid: u32, started_ms: Option<u64>) -> bool {
    pid_is_live(pid)
        && started_ms.is_none_or(|started| crate::windows::process_started_ms(pid) == Some(started))
}

fn tunnel_info_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("tunnel.info"))
}

fn read_tunnel_info() -> Result<Option<TunnelInfo>> {
    let path = tunnel_info_path()?;
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// state for the direct carrier: the auth proxy bound on every interface for the LAN/tailnet route. it owns its own lifetime and file, independent of Cloudflare, because it used to be a side effect of the supervisor and its port was published only through `tunnel.info`, written after cloudflared yields a URL: a machine with no cloudflared or a stopped tunnel advertised no tailnet route and every direct fleet read failed with "no authenticated fleet route available". the supervisor now consumes it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct DirectCarrierInfo {
    port: u16,
    supervisor_pid: u32,
    started_at: u64,
    #[serde(default)]
    header_revision: u8,
}

const DIRECT_CARRIER_HEADER_REVISION: u8 = 2;

fn direct_carrier_info_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("direct-carrier.info"))
}

fn read_direct_carrier_info() -> Result<Option<DirectCarrierInfo>> {
    let path = direct_carrier_info_path()?;
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn write_direct_carrier_info(info: &DirectCarrierInfo) -> Result<()> {
    let path = direct_carrier_info_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, serde_json::to_vec_pretty(info)?)?;
    Ok(())
}

/// whether the carrier's recorded port is actually served. a recorded pid is not evidence: pids are recycled and `pid_is_live` cannot tell the carrier from an unrelated process that inherited its number (a reused pid once made `ensure_direct_carrier` keep a dead carrier for days). the answering socket is the source of truth, as in session liveness.
fn carrier_port_answers(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, CARRIER_PROBE_TIMEOUT).is_ok()
}

fn running_direct_carrier() -> Option<DirectCarrierInfo> {
    read_direct_carrier_info()
        .ok()
        .flatten()
        .filter(|info| carrier_port_answers(info.port))
}

/// `serve.rs` builds every tailnet route candidate from this; `None` when no carrier is live.
pub(crate) fn direct_proxy_port() -> Result<Option<u16>> {
    Ok(running_direct_carrier().map(|info| info.port))
}

/// the carrier has its own lifetime, so a daemon restart alone does not replace its HTTP reader.
pub fn ensure_direct_carrier() -> Result<bool> {
    if let Some(info) = running_direct_carrier() {
        if info.header_revision == DIRECT_CARRIER_HEADER_REVISION {
            return Ok(false);
        }
        if !evict_carrier_predecessor(info.port, Some(&info)) {
            bail!(
                "could not replace direct carrier on port {} (pid {})",
                info.port,
                info.supervisor_pid
            );
        }
    }
    spawn_detached(&["daemon", "tunnel", "carrier"], "direct carrier")?;
    Ok(true)
}

/// the daemon respawns this if it dies; it holds no child process.
fn run_direct_carrier() -> Result<i32> {
    let config = Config::load().context("load config")?;
    let (pin, port) = if let Some(ref cfg) = config.tunnel {
        let pin = if cfg.pin.is_empty() {
            String::new()
        } else {
            resolve_pin(cfg)?
        };
        (pin, cfg.direct_carrier_port)
    } else {
        (
            String::new(),
            crate::config::TunnelConfig::default().direct_carrier_port,
        )
    };
    if let Some(existing) = running_direct_carrier() {
        bail!(
            "direct carrier already running on port {} (pid {})",
            existing.port,
            existing.supervisor_pid
        );
    }
    // the PIN is shared, not cloned: `setup pin` only persists config, so a carrier started earlier would gate on the old PIN. the watcher below swaps in the new PIN within seconds with no restart.
    let pin: SharedPin = Arc::new(RwLock::new(pin));
    let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
    let bound = match start_auth_proxy(&pin, DAEMON_ADDR, port, throttle.clone()) {
        Ok(bound) => bound,
        // a predecessor can outlive its record and hold the port with a stale PIN while every respawn dies on "address in use"; replace only a listener proven to be a `tm daemon tunnel carrier`, anything else keeps failing loudly.
        Err(error) if bind_in_use(&error) && evict_carrier_predecessor(port, None) => {
            start_auth_proxy(&pin, DAEMON_ADDR, port, throttle)?
        }
        Err(error) => return Err(error),
    };
    write_direct_carrier_info(&DirectCarrierInfo {
        port: bound,
        supervisor_pid: std::process::id(),
        started_at: now_secs(),
        header_revision: DIRECT_CARRIER_HEADER_REVISION,
    })?;
    log_line(&format!("direct carrier listening on 0.0.0.0:{bound}"));
    spawn_pin_watcher(pin);
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

/// a younger carrier may still be writing its record, so it is never treated as a stale predecessor.
const CARRIER_PREDECESSOR_MIN_AGE: Duration = Duration::from_secs(60);

fn evict_carrier_predecessor(port: u16, expected: Option<&DirectCarrierInfo>) -> bool {
    if running_direct_carrier().as_ref() != expected {
        return false;
    }
    let pids = listening_pids(port);
    let [pid] = pids[..] else {
        return false;
    };
    let Some(started) = crate::windows::process_started_ms(pid) else {
        return false;
    };
    let min_age = if expected.is_some() {
        Duration::ZERO
    } else {
        CARRIER_PREDECESSOR_MIN_AGE
    };
    if pid == std::process::id()
        || expected.is_some_and(|info| info.supervisor_pid != pid)
        || !is_carrier_process(pid, min_age)
    {
        return false;
    }
    // the identity read above and the start time must describe one process.
    if crate::windows::process_started_ms(pid) != Some(started) {
        return false;
    }
    log_line(&format!(
        "replacing stale direct carrier pid {pid} on port {port}"
    ));
    let outcome = crate::session_resources::terminate_checked(pid, || {
        crate::windows::holder_alive(pid, started)
    });
    if !matches!(
        outcome,
        crate::session_resources::TerminateOutcome::Killed
            | crate::session_resources::TerminateOutcome::AlreadyGone
    ) {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if TcpListener::bind(("0.0.0.0", port)).is_ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(200));
    }
    false
}

fn is_carrier_process(pid: u32, min_age: Duration) -> bool {
    let Ok(output) = Command::new("ps")
        .args(["-o", "uid=,etime=,args=", "-p", &pid.to_string()])
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let words: Vec<&str> = text.split_whitespace().collect();
    let [uid, etime, exe, args @ ..] = &words[..] else {
        return false;
    };
    uid.parse::<u32>().ok() == Some(unsafe { libc::getuid() })
        && parse_etime(etime).is_some_and(|age| age >= min_age)
        && matches!(exe.rsplit('/').next(), Some("tm" | "tm-agent"))
        && args.ends_with(&["daemon", "tunnel", "carrier"])
}

fn parse_etime(text: &str) -> Option<Duration> {
    let (days, rest) = match text.split_once('-') {
        Some((days, rest)) => (days.parse::<u64>().ok()?, rest),
        None => (0, text),
    };
    let mut seconds = 0u64;
    for part in rest.split(':') {
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(days * 86_400 + seconds))
}

fn listening_pids(port: u16) -> Vec<u32> {
    let output = if cfg!(target_os = "linux") {
        Command::new("ss")
            .args(["-H", "-ltnp", &format!("sport = :{port}")])
            .output()
    } else {
        Command::new("lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fp"])
            .output()
    };
    let Ok(output) = output else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut pids: Vec<u32> = if cfg!(target_os = "linux") {
        text.split("pid=")
            .skip(1)
            .filter_map(|rest| {
                rest.split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse()
                    .ok()
            })
            .collect()
    } else {
        text.lines()
            .filter_map(|line| line.strip_prefix('p')?.parse().ok())
            .collect()
    };
    pids.sort_unstable();
    pids.dedup();
    pids
}

fn bind_in_use(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|cause| cause.kind() == io::ErrorKind::AddrInUse)
}

/// one small config load per interval in a background thread, never on the request path.
const CARRIER_PIN_POLL: Duration = Duration::from_secs(5);

/// swap in a changed `setup pin` PIN so the old one stops working at once; a missing or invalid config keeps the current PIN.
fn spawn_pin_watcher(pin: SharedPin) {
    thread::spawn(move || {
        loop {
            thread::sleep(CARRIER_PIN_POLL);
            match configured_pin() {
                Ok(Some(next)) => {
                    let mut current = pin.write().unwrap();
                    if *current != next {
                        *current = next;
                        log_line("direct carrier picked up a changed tunnel PIN");
                    }
                }
                Ok(None) => {}
                Err(e) => log_line(&format!("direct carrier PIN refresh: {e:#}")),
            }
        }
    });
}

/// an invalid PIN is an error, never a value to serve.
fn configured_pin() -> Result<Option<String>> {
    let config = Config::load().context("load config")?;
    let Some(cfg) = config.tunnel else {
        return Ok(None);
    };
    if cfg.pin.is_empty() {
        return Ok(None);
    }
    validate_pin(&cfg.pin)?;
    Ok(Some(cfg.pin))
}

/// the Cloudflare supervisor points cloudflared here rather than binding a second proxy, so the machine has one auth surface.
fn direct_carrier_port_blocking() -> Result<u16> {
    if let Some(info) = running_direct_carrier() {
        return Ok(info.port);
    }
    ensure_direct_carrier()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(info) = running_direct_carrier() {
            return Ok(info.port);
        }
        if Instant::now() > deadline {
            bail!("direct carrier did not come up within 15s");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn write_tunnel_info(info: &TunnelInfo) -> Result<()> {
    let path = tunnel_info_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, serde_json::to_vec_pretty(info)?)?;
    Ok(())
}

fn remove_tunnel_info() {
    if let Ok(path) = tunnel_info_path() {
        let _ = fs::remove_file(&path);
    }
}

fn running_info() -> Option<TunnelInfo> {
    match read_tunnel_info().ok().flatten() {
        Some(info) if info.active && info.supervisor_is_live() => Some(info),
        _ => None,
    }
}

/// close enough for supervision: a zombie supervisor still means one was launched, and `stop` reaps it.
fn pid_is_live(pid: u32) -> bool {
    pid > 0 && unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("team-machine"))
}

fn validate_pin(pin: &str) -> Result<()> {
    if pin.len() < PIN_MIN || pin.len() > PIN_MAX {
        bail!("PIN must be {PIN_MIN}-{PIN_MAX} characters");
    }
    if !pin.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("PIN must contain only alphanumeric characters");
    }
    Ok(())
}

/// a bare HTTPS origin only: the phone appends its own paths and carries the PIN separately, so a path, query or credentials would produce an unusable pairing.
fn normalize_public_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url =
        reqwest::Url::parse(trimmed).with_context(|| format!("parse public URL \"{raw}\""))?;
    if url.scheme() != "https" {
        bail!("public URL must be https:// (got \"{raw}\")");
    }
    if url.host_str().unwrap_or_default().is_empty() {
        bail!("public URL must have a hostname (got \"{raw}\")");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("public URL must not embed credentials");
    }
    if !matches!(url.path(), "" | "/") {
        bail!(
            "public URL must be a bare origin, with no path (got \"{}\")",
            url.path()
        );
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("public URL must not carry a query or fragment");
    }
    Ok(url.origin().ascii_serialization())
}

fn resolve_pin(cfg: &TunnelConfig) -> Result<String> {
    if cfg.pin.is_empty() {
        bail!("no PIN set. Run `tm daemon tunnel setup pin <PIN>` first");
    }
    validate_pin(&cfg.pin)?;
    Ok(cfg.pin.clone())
}

fn cf_type_of(cfg: &TunnelConfig) -> &'static str {
    match cfg.cloudflare.cf_type.as_str() {
        "named" => "named",
        _ => "quick",
    }
}

fn validate_cloudflared() -> Result<()> {
    let out = Command::new("cloudflared")
        .arg("--version")
        .output()
        .map_err(|_| anyhow!("cloudflared not found. Install it: brew install cloudflared"))?;
    if !out.status.success() {
        bail!("`cloudflared --version` failed. Reinstall: brew install cloudflared");
    }
    Ok(())
}

/// detached (own session, stdio to tunnel.log); the single way a tunnel is launched, for CLI `start` and daemon auto-start.
fn spawn_detached_runner() -> Result<u32> {
    spawn_detached(&["daemon", "tunnel", "run"], "tunnel supervisor")
}

/// shared by the Cloudflare supervisor and the direct carrier so both get the same session/reaping treatment.
fn spawn_detached(args: &[&str], label: &str) -> Result<u32> {
    let log_path = crate::paths::tunnel_log_path()?;
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("open tunnel log {}", log_path.display()))?;
    let log_err = log.try_clone()?;

    let mut cmd = Command::new(current_exe());
    cmd.args(args);
    crate::process_env::mark_independent(&mut cmd);
    detach_tunnel_command(&mut cmd)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));

    let child = cmd.spawn().with_context(|| format!("spawn {label}"))?;
    let pid = child.id();
    // the daemon never exits, so a dropped handle would leave a zombie under `tm serve` after it restarts; reap in the background.
    crate::reaper::reap_detached(child);
    Ok(pid)
}

// the daemon and tunnel have independent lifetimes: a detached tunnel must not keep its launcher's listener or any non-stdio descriptor alive.
fn detach_tunnel_command(cmd: &mut Command) -> Result<()> {
    crate::process_env::isolate_descriptors(cmd)?;
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

/// `true` if it spawned a supervisor, `false` if one was live; errors go to the caller for logging.
pub fn ensure_running() -> Result<bool> {
    if running_info().is_some() {
        return Ok(false);
    }
    let config = Config::load().context("load config")?;
    let state_dir = crate::paths::state_dir()?;
    crate::supervisor::require_no_failure(&state_dir, "tunnel")?;
    let cfg = config
        .tunnel
        .as_ref()
        .ok_or_else(|| anyhow!("tunnel is not configured"))?;
    resolve_pin(cfg)?;
    validate_cloudflared()?;
    remove_tunnel_info(); // clear any stale record
    spawn_detached_runner()?;
    Ok(true)
}

fn start() -> Result<i32> {
    let config = Config::load().context("load config")?;
    let cfg = config.tunnel.as_ref().ok_or_else(|| {
        anyhow!("tunnel is not configured. Run `tm daemon tunnel setup pin <PIN>` first.")
    })?;

    // preflight so errors show synchronously rather than only in logs.
    let pin = resolve_pin(cfg)?;
    validate_cloudflared()?;

    if let Some(info) = running_info() {
        println!("tunnel is already running ({})", info.url);
        return Ok(0);
    }
    crate::supervisor::clear_failure(&crate::paths::state_dir()?, "tunnel")?;
    remove_tunnel_info();

    spawn_detached_runner()?;
    eprintln!("starting tunnel…");

    let deadline = Instant::now() + CLOUDFLARED_STARTUP_TIMEOUT + Duration::from_secs(5);
    let info = loop {
        if let Some(info) = read_tunnel_info()? {
            if !info.url.is_empty() && !info.url.starts_with('(') {
                break Some(info);
            }
            if Instant::now() > deadline {
                break Some(info);
            }
        } else if Instant::now() > deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(250));
    };

    match info {
        Some(info) => print_start_banner(&info, &pin, cfg),
        None => {
            eprintln!("tunnel did not come up in time; check `tm daemon tunnel logs`");
            return Ok(1);
        }
    }
    Ok(0)
}

/// named tunnels resolve to their configured hostname; quick tunnels to the live `*.trycloudflare.com` URL the supervisor captured.
fn public_url(info: &TunnelInfo, cfg: &TunnelConfig) -> String {
    if info.cf_type == "named" {
        cfg.cloudflare
            .hostname
            .as_deref()
            .map(|h| format!("https://{h}"))
            .unwrap_or_else(|| info.url.clone())
    } else {
        info.url.clone()
    }
}

/// shared client for edge probes.
fn edge_probe_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Some(client);
    }
    let client = crate::http::blocking(EDGE_PROBE_TIMEOUT).ok()?;
    let _ = CLIENT.set(client);
    CLIENT.get()
}

/// whether the public tunnel origin answers from the internet side. a live supervised `cloudflared` proves nothing: one ran eight days with a failing control stream and an unresolvable hostname while `tunnel.info` read active. any HTTP status, including the 403 an unauthenticated probe gets, proves the edge reached us; only a transport failure means down.
pub(crate) fn tunnel_answers(url: &str) -> bool {
    let Some(client) = edge_probe_client() else {
        return false;
    };
    client.get(format!("{url}/health")).send().is_ok()
}

/// `tm app connect` embeds this in the QR so a phone away from home reaches the daemon with one scan.
pub fn public_endpoint() -> Option<(String, String)> {
    let cfg = Config::load().ok()?.tunnel?;
    if cfg.pin.is_empty() {
        return None;
    }
    // this machine's own running tunnel wins: a stale configured `public_url` once handed the phone a different machine's URL behind a different machine's PIN gate. live truth beats remembered config.
    if let Some(info) = running_info() {
        let url = public_url(&info, &cfg);
        if !url.is_empty() {
            return Some((url, cfg.pin));
        }
    }
    // the configured endpoint covers a tunnel managed outside Team Machine (launchd, say), which publishes no `tunnel.info` and would leave the QR with only LAN and tailnet candidates.
    let configured = cfg.public_url.as_deref()?.trim().trim_end_matches('/');
    if configured.is_empty() {
        return None;
    }
    Some((configured.to_string(), cfg.pin))
}

fn print_start_banner(info: &TunnelInfo, pin: &str, cfg: &TunnelConfig) {
    let url = public_url(info, cfg);
    println!("tunnel is active");
    println!();
    println!("  URL: {url}");
    println!("  PIN: {pin}");
    println!();
    println!("On your phone: open the Team Machine app, set the daemon URL and PIN above.");
    println!();
    println!("Stop it with `tm daemon tunnel stop`.");
}

fn stop() -> Result<i32> {
    let info =
        read_tunnel_info()?.ok_or_else(|| anyhow!("tunnel is not running (no tunnel.info)"))?;

    if info.supervisor_is_live() {
        eprintln!("stopping tunnel supervisor (pid {})…", info.supervisor_pid);
        unsafe {
            libc::kill(info.supervisor_pid as i32, libc::SIGTERM);
        }
        for _ in 0..30 {
            if read_tunnel_info()?.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if info.supervisor_is_live() {
            unsafe {
                libc::kill(info.supervisor_pid as i32, libc::SIGKILL);
            }
        }
    } else if info.cloudflared_is_live() {
        eprintln!("supervisor gone; killing orphaned cloudflared…");
        unsafe {
            libc::kill(info.cloudflared_pid as i32, libc::SIGTERM);
        }
    }

    remove_tunnel_info();
    println!("tunnel stopped");
    Ok(0)
}

fn status(json: bool) -> Result<i32> {
    let failed = crate::supervisor::failure_path(&crate::paths::state_dir()?, "tunnel");
    let info = match read_tunnel_info()? {
        Some(i) => i,
        None => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "active": false,
                        "failure_marker": failed.is_file().then(|| failed.display().to_string()),
                    })
                );
            } else {
                println!("tunnel is not running");
                if failed.is_file() {
                    println!("tunnel crash-loop marker: {}", failed.display());
                }
            }
            return Ok(if failed.is_file() { 1 } else { 0 });
        }
    };

    let supervisor_alive = info.supervisor_is_live();
    let cloudflared_alive = info.cloudflared_is_live();
    // live PIDs are necessary but not sufficient: ask the edge.
    let serving = if supervisor_alive && cloudflared_alive {
        Config::load()
            .ok()
            .and_then(|config| config.tunnel)
            .and_then(|cfg| probe_public(&info, &cfg))
    } else {
        None
    };
    let active = serving == Some(200);
    let uptime = now_secs().saturating_sub(info.started_at);

    if json {
        let value = serde_json::json!({
            "active": active,
            "serving_http": serving,
            "url": info.url,
            "auth_port": info.auth_port,
            "supervisor_pid": info.supervisor_pid,
            "cloudflared_pid": info.cloudflared_pid,
            "type": info.cf_type,
            "uptime_secs": uptime,
            "started_at": info.started_at,
        });
        println!("{value}");
    } else {
        println!("Tunnel status:");
        println!("  URL:         {}", info.url);
        println!("  Type:        {}", info.cf_type);
        println!("  Active:      {}", if active { "yes" } else { "no" });
        println!("  Serving:     {}", serving_str(serving));
        println!(
            "  Supervisor:  pid {} ({})",
            info.supervisor_pid,
            alive_str(supervisor_alive)
        );
        println!(
            "  cloudflared: pid {} ({})",
            info.cloudflared_pid,
            alive_str(cloudflared_alive)
        );
        println!("  Auth port:   {}", info.auth_port);
        if uptime > 0 {
            println!("  Uptime:      {uptime}s");
        }
        if !active {
            println!();
            match serving {
                // a quick tunnel Cloudflare has reclaimed looks like this: both PIDs up, nothing served. restarting mints a new URL, so the phone must be re-paired.
                None => println!(
                    "the tunnel is down. Run `tm daemon tunnel start` to restart \
                     (a quick tunnel gets a NEW url — re-pair the phone with it)."
                ),
                Some(c) => println!(
                    "the edge is reachable but answered HTTP {c} — the daemon or the PIN \
                     gate is refusing requests, so the phone still cannot connect."
                ),
            }
        }
    }
    Ok(0)
}

fn alive_str(alive: bool) -> &'static str {
    if alive { "running" } else { "not running" }
}

/// HTTP status from a real request to the public URL, or `None` if the edge never answered or there is no PIN. the caller's config is passed in: a long-lived supervisor must never re-read config files a later layout move can strand. two live PIDs prove nothing: an expired quick tunnel leaves cloudflared retrying its control stream and serving nothing.
/// the probe carries the PIN on purpose: an unauthenticated one counts as a failed attempt, and a phone on home wifi shares this machine's public IP, so repeated `status` could lock it out; authenticating clears the throttle entry.
fn probe_public(info: &TunnelInfo, cfg: &TunnelConfig) -> Option<u16> {
    let url = public_url(info, cfg);
    if url.is_empty() || cfg.pin.is_empty() {
        return None;
    }
    let client = edge_probe_client()?;
    let resp = client
        .get(format!("{}/api/version", url.trim_end_matches('/')))
        .header("x-team-machine-pin", &cfg.pin)
        .send()
        .ok()?;
    Some(resp.status().as_u16())
}

/// whether a status came from Cloudflare failing to reach any origin rather than from us, which decides whether restarting cloudflared can help. 530 (error 1033) means no connected origin and is the permanent signature of a dead named tunnel, whose hostname never expires so no DNS failure appears. the 520-527 family is the same class and nothing in our stack emits those codes.
/// 502 and 504 are not here: our own proxy returns them when the local daemon is unreachable or slow (see RESP_502), which proves cloudflared is registered and the daemon is down, and respawning would only churn a working tunnel. likewise 403 is our PIN gate answering.
fn edge_origin_failure(code: u16) -> bool {
    matches!(code, 520..=527 | 530)
}

fn serving_str(code: Option<u16>) -> String {
    match code {
        Some(200) => "yes (HTTP 200 through the public URL)".to_string(),
        // 530 means no origin is connected at all: total outage, so "degraded" would undersell it.
        Some(c) if edge_origin_failure(c) => format!(
            "no (edge answered HTTP {c} — cloudflared is not connected, so nothing reaches this machine)"
        ),
        Some(c) => format!("degraded (public URL answered HTTP {c})"),
        None => {
            "no (public URL unreachable — cloudflared is not registered with the edge)".to_string()
        }
    }
}

fn setup(cmd: TunnelSetup) -> Result<i32> {
    match cmd {
        TunnelSetup::Pin { pin } => {
            validate_pin(&pin)?;
            let mut config = Config::load().context("load config")?;
            config.tunnel.get_or_insert_with(TunnelConfig::default).pin = pin;
            config.save_tunnel().context("save config")?;
            println!("PIN set");
        }
        TunnelSetup::Cloudflare {
            cf_type,
            tunnel_name,
            hostname,
            tunnel_id,
            credentials_file,
        } => {
            let wants_named = tunnel_name.is_some()
                || hostname.is_some()
                || tunnel_id.is_some()
                || credentials_file.is_some();
            let cf_type = cf_type.unwrap_or_else(|| {
                if wants_named {
                    "named".to_string()
                } else {
                    "quick".to_string()
                }
            });
            if cf_type != "quick" && cf_type != "named" {
                bail!("cf_type must be \"quick\" or \"named\", got \"{cf_type}\"");
            }
            let mut config = Config::load().context("load config")?;
            let tunnel = config.tunnel.get_or_insert_with(TunnelConfig::default);
            if cf_type == "quick" {
                if wants_named {
                    bail!(
                        "quick tunnels do not take --tunnel-name, --hostname, --tunnel-id, or --credentials-file"
                    );
                }
                tunnel.cloudflare = crate::config::CloudflareConfig::default();
                config.save_tunnel().context("save config")?;
                println!("cloudflare config updated for quick tunnels");
                return Ok(0);
            }

            // the credentials file alone is the authority for running a tunnel by UUID; create the tunnel with `cloudflared tunnel create`.
            let tunnel_id = tunnel_id.ok_or_else(|| {
                anyhow!("named tunnels require --tunnel-id (create one with `cloudflared tunnel create`)")
            })?;
            let hostname =
                hostname.ok_or_else(|| anyhow!("--tunnel-id also requires --hostname"))?;
            let credentials = match credentials_file {
                Some(path) => PathBuf::from(path),
                None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                    .join(".cloudflared")
                    .join(format!("{tunnel_id}.json")),
            };
            // fail here rather than at the first supervisor spawn, where a bad credentials path shows only as a restart loop in a log nobody watches.
            let raw = std::fs::read_to_string(&credentials)
                .with_context(|| format!("read credentials file {}", credentials.display()))?;
            let parsed: serde_json::Value = serde_json::from_str(&raw)
                .with_context(|| format!("parse {}", credentials.display()))?;
            match parsed.get("TunnelID").and_then(|v| v.as_str()) {
                Some(id) if id == tunnel_id => {}
                Some(id) => bail!(
                    "{} holds credentials for tunnel {id}, not {tunnel_id}",
                    credentials.display()
                ),
                None => bail!("{} has no TunnelID field", credentials.display()),
            }
            tunnel.cloudflare.cf_type = "named".to_string();
            tunnel.cloudflare.tunnel_name = tunnel_name;
            tunnel.cloudflare.tunnel_id = Some(tunnel_id.clone());
            tunnel.cloudflare.credentials_file = Some(credentials.to_string_lossy().into_owned());
            tunnel.cloudflare.hostname = Some(hostname.clone());
            config.save_tunnel().context("save config")?;
            println!("cloudflare named tunnel configured");
            println!("  hostname:    {hostname}");
            println!("  tunnel id:   {tunnel_id}");
            println!("  credentials: {}", credentials.display());
            println!();
            println!("Run `tm daemon tunnel start` to serve it.");
            return Ok(0);
        }
        TunnelSetup::AutoStart { value } => {
            let auto = match value.to_lowercase().as_str() {
                "yes" | "y" | "true" | "1" | "on" => true,
                "no" | "n" | "false" | "0" | "off" => false,
                _ => bail!("expected yes/no, got \"{value}\""),
            };
            let mut config = Config::load().context("load config")?;
            config
                .tunnel
                .get_or_insert_with(TunnelConfig::default)
                .auto_start = auto;
            config.save_tunnel().context("save config")?;
            println!(
                "tunnel auto-start {}",
                if auto { "enabled" } else { "disabled" }
            );
        }
        TunnelSetup::PublicUrl { url } => {
            let mut config = Config::load().context("load config")?;
            let tunnel = config.tunnel.get_or_insert_with(TunnelConfig::default);
            match url {
                Some(raw) => {
                    let normalized = normalize_public_url(&raw)?;
                    println!("public URL set to {normalized}");
                    tunnel.public_url = Some(normalized);
                }
                None => {
                    tunnel.public_url = None;
                    println!("public URL cleared");
                }
            }
            config.save_tunnel().context("save config")?;
        }
        TunnelSetup::Show => {
            let config = Config::load().context("load config")?;
            match config.tunnel {
                Some(ref t) => {
                    println!("Tunnel configuration:");
                    println!(
                        "  PIN:        {}",
                        if t.pin.is_empty() {
                            "(not set)"
                        } else {
                            "****"
                        }
                    );
                    println!("  Auto-start: {}", if t.auto_start { "yes" } else { "no" });
                    println!("  Type:       {}", t.cloudflare.cf_type);
                    if let Some(ref name) = t.cloudflare.tunnel_name {
                        println!("  Name:       {name}");
                    }
                    if let Some(ref id) = t.cloudflare.tunnel_id {
                        println!("  Tunnel ID:  {id}");
                    }
                    if let Some(ref path) = t.cloudflare.credentials_file {
                        println!("  Creds:      {path}");
                    }
                    if let Some(ref host) = t.cloudflare.hostname {
                        println!("  Hostname:   {host}");
                    }
                }
                None => println!("tunnel is not configured"),
            }
        }
    }
    Ok(0)
}

fn logs(follow: bool, lines: u64) -> Result<i32> {
    let path = crate::paths::tunnel_log_path()?;
    if follow {
        if !path.exists() {
            bail!("tunnel log not found at {}", path.display());
        }
        let status = Command::new("tail")
            .args(["-n", &lines.to_string(), "-f", &path.to_string_lossy()])
            .status()
            .context("run tail")?;
        return Ok(status.code().unwrap_or(0));
    }

    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            println!("(no tunnel log entries)");
            return Ok(0);
        }
        Err(e) => bail!("read {}: {e}", path.display()),
    };
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines as usize);
    for line in &all[start..] {
        println!("{line}");
    }
    Ok(0)
}

fn log_line(msg: &str) {
    eprintln!("[tunnel] {msg}");
}

/// an independent auth surface for a second, named tunnel: the same PIN check and daemon forwarding as the quick tunnel's proxy on a caller-chosen fixed port, so the named tunnel works while the quick one is down. a supervisor (userland keepalive or launchd) restarts it on exit.
fn run_standalone_proxy(
    port: u16,
    target: std::net::SocketAddr,
    capability_target: std::net::SocketAddr,
) -> Result<i32> {
    validate_standalone_target(target, "daemon")?;
    validate_standalone_target(capability_target, "capability sidecar")?;
    let config = Config::load().context("load config")?;
    let cfg = config.tunnel.clone().ok_or_else(|| {
        anyhow!("tunnel is not configured. Run `tm daemon tunnel setup pin <PIN>` first")
    })?;
    let pin = resolve_pin(&cfg)?;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("bind standalone auth proxy on 127.0.0.1:{port}"))?;
    let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
    // fixed at startup: only the direct carrier watches config for PIN changes.
    let pin: SharedPin = Arc::new(RwLock::new(pin));
    serve_auth_proxy(
        listener,
        &pin,
        &target.to_string(),
        &capability_target.to_string(),
        throttle,
    );
    eprintln!("standalone auth proxy listening on 127.0.0.1:{port}");
    // serve on the background thread and park until a signal ends the process.
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

fn validate_standalone_target(target: std::net::SocketAddr, label: &str) -> Result<()> {
    if !target.ip().is_loopback() || target.port() == 0 {
        bail!("standalone {label} target must be a loopback address with a nonzero port");
    }
    Ok(())
}

fn run_supervisor() -> Result<i32> {
    let config = Config::load().context("load config")?;
    let cfg = config
        .tunnel
        .clone()
        .ok_or_else(|| anyhow!("tunnel is not configured"))?;
    validate_cloudflared()?;
    let cf_type = cf_type_of(&cfg);

    // point cloudflared at the direct carrier instead of binding a second proxy: one auth surface per machine, and stopping the Cloudflare tunnel must not take the LAN/tailnet route down.
    let auth_port = direct_carrier_port_blocking()?;
    log_line(&format!("using direct carrier on 0.0.0.0:{auth_port}"));

    let shutdown = Arc::new(AtomicBool::new(false));
    let cloudflared_pid = Arc::new(AtomicU32::new(0));
    install_signal_handler(shutdown.clone(), cloudflared_pid.clone())?;

    let mut consecutive_fast_exits = 0u32;
    let mut unhealthy_probes = 0u32;
    let mut crash_budget = crate::supervisor::CrashBudget::new();
    let mut exit_code = 0;
    let state_dir = crate::paths::state_dir()?;
    log_line(&format!(
        "tunnel supervisor pid={} started_at_ms={}",
        std::process::id(),
        crate::session::now_ms()
    ));
    while !shutdown.load(Ordering::SeqCst) {
        let started = Instant::now();
        let mut child = match spawn_cloudflared(cf_type, auth_port, &cfg) {
            Ok(c) => c,
            Err(e) => {
                let failure = format!("failed to spawn cloudflared: {e:#}");
                log_line(&failure);
                if crash_budget.record_exit(
                    Instant::now(),
                    "tunnel",
                    crate::supervisor::network_is_reachable(),
                ) {
                    crate::supervisor::escalate(&state_dir, "tunnel", &failure, false)?;
                    exit_code = 1;
                    break;
                }
                if !sleep_interruptible(Duration::from_secs(5), &shutdown) {
                    break;
                }
                continue;
            }
        };
        cloudflared_pid.store(child.id(), Ordering::SeqCst);

        let url = capture_url(&mut child, cf_type, &cfg);
        let info = TunnelInfo {
            url: url.clone(),
            auth_port,
            supervisor_pid: std::process::id(),
            supervisor_started_ms: crate::windows::process_started_ms(std::process::id()),
            cloudflared_pid: child.id(),
            cloudflared_started_ms: crate::windows::process_started_ms(child.id()),
            started_at: now_secs(),
            active: true,
            cf_type: cf_type.to_string(),
        };
        write_tunnel_info(&info)?;
        log_line(&format!("cloudflared up (pid {}) — {url}", child.id()));

        // supervise on whether the edge can reach us, not on whether cloudflared exists: when Cloudflare reclaims a quick hostname the process retries its control stream forever, so a plain `child.wait()` blocks on a long-dead tunnel.
        // restart when the probe gets no answer or Cloudflare failed to reach an origin (see `edge_origin_failure`). anything our own stack produced (502, 403) is a daemon or PIN problem a respawn cannot fix, and a needless quick-tunnel respawn mints a new URL and strands the phone.
        // the probe is `probe_public`, the one authenticated health definition `status` also uses; an unauthenticated probe each minute would count as failed PIN attempts and lock out a phone sharing the public IP.
        let mut next_probe = Instant::now() + EDGE_HEALTH_INTERVAL;
        let waited = loop {
            if !sleep_interruptible(CHILD_POLL_INTERVAL, &shutdown) {
                break None;
            }
            match child.try_wait() {
                Ok(Some(status)) => break Some(Ok(status)),
                Err(error) => break Some(Err(error)),
                Ok(None) => {}
            }
            if Instant::now() < next_probe || started.elapsed() < EDGE_HEALTH_GRACE {
                continue;
            }
            next_probe = Instant::now() + EDGE_HEALTH_INTERVAL;
            let probed = probe_public(&info, &cfg);
            let reached_us = matches!(probed, Some(code) if !edge_origin_failure(code));
            if reached_us {
                if unhealthy_probes > 0 {
                    log_line("edge reached this machine again; tunnel is back");
                }
                unhealthy_probes = 0;
                continue;
            }
            unhealthy_probes += 1;
            let url = public_url(&info, &cfg);
            log_line(&match probed {
                Some(code) => format!(
                    "edge answered {code} for {url}: no origin connected ({unhealthy_probes}/{EDGE_HEALTH_FAILURES})"
                ),
                None => {
                    format!("edge did not answer {url} ({unhealthy_probes}/{EDGE_HEALTH_FAILURES})")
                }
            });
            if unhealthy_probes >= EDGE_HEALTH_FAILURES {
                // restart through the normal path (kill and let the loop respawn) so the crash budget and backoff apply.
                log_line("cloudflared is alive but unreachable from the edge; restarting it");
                let _ = child.kill();
                break Some(child.wait());
            }
        };
        cloudflared_pid.store(0, Ordering::SeqCst);
        unhealthy_probes = 0;
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Some(waited) = waited else { break };

        let failure = match waited {
            Ok(status) => format!("cloudflared exited with {status}"),
            Err(error) => format!("failed to wait for cloudflared: {error}"),
        };

        // cloudflared cannot find an edge without DNS or a route, so an exit with neither says nothing about cloudflared and must not spend the crash budget; the backoff below still runs and it returns when the network does.
        if crash_budget.record_exit(
            Instant::now(),
            "tunnel",
            crate::supervisor::network_is_reachable(),
        ) {
            crate::supervisor::escalate(&state_dir, "tunnel", &failure, false)?;
            exit_code = 1;
            break;
        }

        if started.elapsed() < Duration::from_secs(10) {
            consecutive_fast_exits += 1;
        } else {
            consecutive_fast_exits = 0;
        }
        let backoff = restart_backoff(consecutive_fast_exits);
        log_line(&format!("{failure}; restarting in {}s", backoff.as_secs()));
        if !sleep_interruptible(backoff, &shutdown) {
            break;
        }
    }

    let pid = cloudflared_pid.load(Ordering::SeqCst);
    if pid_is_live(pid) {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
    remove_tunnel_info();
    log_line("tunnel stopped");
    Ok(exit_code)
}

/// 0, 2, 4, 8… capped at 60s; only fast exits (<10s) accumulate.
fn restart_backoff(fast_exits: u32) -> Duration {
    if fast_exits == 0 {
        return Duration::from_secs(0);
    }
    let secs = (1u64 << fast_exits.min(6)).min(60); // 2,4,8,16,32,64→60
    Duration::from_secs(secs)
}

/// returns `false` if shutdown fired.
fn sleep_interruptible(dur: Duration, shutdown: &AtomicBool) -> bool {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if shutdown.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
    !shutdown.load(Ordering::SeqCst)
}

fn install_signal_handler(
    shutdown: Arc<AtomicBool>,
    cloudflared_pid: Arc<AtomicU32>,
) -> Result<()> {
    use signal_hook::consts::signal::{SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;
    let mut signals = Signals::new([SIGTERM, SIGINT]).context("install tunnel signal handler")?;
    thread::spawn(move || {
        if signals.forever().next().is_some() {
            shutdown.store(true, Ordering::SeqCst);
            let pid = cloudflared_pid.load(Ordering::SeqCst);
            if pid_is_live(pid) {
                unsafe {
                    libc::kill(pid as i32, libc::SIGTERM);
                }
            }
        }
    });
    Ok(())
}

fn spawn_cloudflared(cf_type: &str, auth_port: u16, cfg: &TunnelConfig) -> Result<Child> {
    let proxy_url = format!("http://127.0.0.1:{auth_port}");
    let mut cmd = Command::new("cloudflared");
    // http2 instead of the default quic: quic keepalives are read off a UDP socket by a userspace loop, so on a machine saturated by agent workloads cloudflared is scheduled late, the edge idle timer fires and every connection drops and reconnects on a ~30s cycle. http2 rides a kernel-managed TCP socket and survives the delay.
    match cf_type {
        "named" => {
            let tunnel_id = cfg
                .cloudflare
                .tunnel_id
                .as_deref()
                .ok_or_else(|| {
                    anyhow!(
                        "named tunnel requires tunnel_id in config. run `tm daemon tunnel setup cloudflare --tunnel-id <uuid> --hostname <host>`"
                    )
                })?;
            let credentials_file = cfg
                .cloudflare
                .credentials_file
                .as_deref()
                .ok_or_else(|| {
                    anyhow!(
                        "named tunnel requires credentials_file in config. run `tm daemon tunnel setup cloudflare --tunnel-id <uuid> --hostname <host>`"
                    )
                })?;
            // `--url` forces ingress through our auth proxy so a named tunnel's own config cannot bypass the PIN.
            cmd.args([
                "tunnel",
                "--protocol",
                "http2",
                "run",
                "--credentials-file",
                credentials_file,
                "--url",
                &proxy_url,
                tunnel_id,
            ]);
        }
        _ => {
            cmd.args(["tunnel", "--protocol", "http2", "--url", &proxy_url]);
        }
    }
    // cloudflared logs everything, the URL included, to stderr; pipe it to scrape the URL and tee to tunnel.log.
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    cmd.spawn().context("spawn cloudflared")
}

/// the drain thread keeps running after return so the pipe never fills.
fn capture_url(child: &mut Child, cf_type: &str, cfg: &TunnelConfig) -> String {
    let stderr = match child.stderr.take() {
        Some(s) => s,
        None => return fallback_url(cf_type, cfg),
    };
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut sent = false;
        for line in reader.lines().map_while(Result::ok) {
            log_line(&format!("[cloudflared] {line}"));
            if !sent && let Some(url) = extract_tunnel_url(&line) {
                let _ = tx.send(url);
                sent = true;
            }
        }
    });

    // named tunnels print no trycloudflare URL; use the configured host.
    if cf_type == "named" {
        return fallback_url(cf_type, cfg);
    }
    match rx.recv_timeout(CLOUDFLARED_STARTUP_TIMEOUT) {
        Ok(url) => url,
        Err(_) => fallback_url(cf_type, cfg),
    }
}

fn fallback_url(cf_type: &str, cfg: &TunnelConfig) -> String {
    if cf_type == "named" {
        cfg.cloudflare
            .hostname
            .as_deref()
            .map(|h| format!("https://{h}"))
            .unwrap_or_else(|| {
                format!(
                    "(named tunnel: {})",
                    cfg.cloudflare.tunnel_name.as_deref().unwrap_or("?")
                )
            })
    } else {
        "(unknown — check tunnel logs)".to_string()
    }
}

/// only trycloudflare hosts match: named tunnels resolve via config, so never guess at other `https://` links in the banner.
fn extract_tunnel_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let tail = &line[start..];
    let end = tail
        .find(|c: char| c.is_whitespace() || c == '|')
        .unwrap_or(tail.len());
    let url = tail[..end].trim_end_matches(['.', ',']);
    if url.contains(".trycloudflare.com") {
        Some(url.to_string())
    } else {
        None
    }
}

type Throttle = Arc<Mutex<HashMap<String, Attempt>>>;

/// shared, not cloned, so the direct carrier can swap in a new PIN without rebinding; each connection reads it from memory once.
type SharedPin = Arc<RwLock<String>>;

#[derive(Default)]
struct Gate {
    fails: u32,
    locked_until: Option<Instant>,
}

/// a client key is throttled in two independent classes. a wrong credential is a guess, which the lockout exists to stop; no credential guesses nothing, and letting it drive the lockout would let any unauthenticated party deny service to a client sharing its address (the fleet and the owner's phone leave home behind one NAT address, so routine agent probes locked the phone out of the capability and paired-machine routes, which consult the lockout before their own credential).
#[derive(Default)]
struct Attempt {
    /// wrong credentials: the only class that may refuse a credentialed client.
    credentialed: Gate,
    /// requests that presented nothing to check.
    anonymous: Gate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CredentialClass {
    Presented,
    Absent,
}

const RESP_403: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\nConnection: close\r\n\r\nForbidden";
const RESP_400: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\nConnection: close\r\n\r\nBad Request";
const RESP_429: &[u8] =
    b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 17\r\nConnection: close\r\n\r\nToo Many Requests";
const RESP_413: &[u8] =
    b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 17\r\nConnection: close\r\n\r\nPayload Too Large";
const RESP_502: &[u8] =
    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 11\r\nConnection: close\r\n\r\nBad Gateway";
const RESP_CORS_PREFLIGHT: &[u8] = b"HTTP/1.1 204 No Content\r\n\
Access-Control-Allow-Origin: *\r\n\
Access-Control-Allow-Methods: GET, POST, HEAD, OPTIONS\r\n\
Access-Control-Allow-Headers: Authorization, Content-Type, X-Team-Machine-Pin\r\n\
Content-Length: 0\r\n\
Connection: close\r\n\r\n";

/// bind the auth proxy on every host interface at `port` (`0` picks a free one) and serve it on a background thread; returns the bound port. every request enters the same PIN/capability gate, and this is also the direct LAN/Tailscale carrier advertised to paired devices.
fn start_auth_proxy(pin: &SharedPin, target: &str, port: u16, throttle: Throttle) -> Result<u16> {
    start_auth_proxy_with_capability(
        pin,
        target,
        &format!("127.0.0.1:{CAPABILITY_SIDECAR_PORT}"),
        port,
        throttle,
    )
}

fn start_auth_proxy_with_capability(
    pin: &SharedPin,
    target: &str,
    capability_target: &str,
    port: u16,
    throttle: Throttle,
) -> Result<u16> {
    let listener = bind_auth_proxy_listener(port)?;
    let bound = listener.local_addr()?.port();
    serve_auth_proxy(listener, pin, target, capability_target, throttle);
    Ok(bound)
}

// direct LAN and tailnet carriers need every interface; tests stay on loopback, the one address the macOS firewall never prompts about for a new test binary.
const AUTH_PROXY_HOST: std::net::Ipv4Addr = if cfg!(test) {
    std::net::Ipv4Addr::LOCALHOST
} else {
    std::net::Ipv4Addr::UNSPECIFIED
};

fn bind_auth_proxy_listener(port: u16) -> Result<TcpListener> {
    TcpListener::bind((AUTH_PROXY_HOST, port))
        .with_context(|| format!("bind auth proxy listener on {AUTH_PROXY_HOST}:{port}"))
}

/// shared by the quick-tunnel supervisor (random port) and the standalone named-tunnel proxy (fixed port) so both run the same auth and forwarding path.
fn serve_auth_proxy(
    listener: TcpListener,
    pin: &SharedPin,
    target: &str,
    capability_target: &str,
    throttle: Throttle,
) {
    let pin = pin.clone();
    let target = target.to_string();
    let capability_target = capability_target.to_string();
    let active_connections = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            if !reserve_proxy_connection(&active_connections) {
                let _ = stream.write_all(RESP_429);
                continue;
            }
            let pin = pin.clone();
            let target = target.clone();
            let capability_target = capability_target.clone();
            let throttle = throttle.clone();
            let active_connections = active_connections.clone();
            thread::spawn(move || {
                let _connection = ProxyConnectionGuard(active_connections);
                handle_connection(stream, &pin, &target, &capability_target, &throttle);
            });
        }
    });
}

struct ProxyConnectionGuard(Arc<AtomicUsize>);

impl Drop for ProxyConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn reserve_proxy_connection(active: &AtomicUsize) -> bool {
    active
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current < MAX_PROXY_CONNECTIONS).then_some(current + 1)
        })
        .is_ok()
}

fn remaining_before(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
}

fn handle_connection(
    mut stream: TcpStream,
    pin: &SharedPin,
    target: &str,
    capability_target: &str,
    throttle: &Throttle,
) {
    let peer_ip = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default();
    // this socket is the public and carrier path for a terminal; Nagle on either side holds keystrokes behind the previous packet.
    let _ = stream.set_nodelay(true);
    // bounds total header time, including peers dribbling bytes before each socket timeout expires.
    let header_deadline = Instant::now() + PROXY_HEADER_DEADLINE;

    // read one header block (to the blank line), capped; body bytes from the same read stay in `buf[headers_end..total]`.
    let mut buf = vec![0u8; MAX_HEADER_BYTES];
    let mut total = 0;
    let headers_end = loop {
        let Some(timeout) = remaining_before(header_deadline) else {
            return;
        };
        let _ = stream.set_read_timeout(Some(timeout));
        match stream.read(&mut buf[total..]) {
            Ok(0) => return,
            Ok(n) => {
                total += n;
                if let Some(p) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                    break p + 4;
                }
                if total >= buf.len() {
                    let _ = stream.write_all(RESP_413);
                    return;
                }
            }
            Err(_) => return,
        }
    };
    let mut header_block = String::from_utf8_lossy(&buf[..headers_end - 4]).into_owned();
    let capability = is_capability_request(&header_block);
    let local_destination = stream
        .local_addr()
        .map(|address| address.ip())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    if !request_allowed_on_destination(capability, local_destination) {
        let _ = stream.write_all(RESP_403);
        return;
    }

    // answer browser preflights here, route-agnostic so an unauthenticated caller cannot use OPTIONS to enumerate per-route method sets.
    if is_cors_preflight(&header_block) {
        let _ = stream.write_all(RESP_CORS_PREFLIGHT);
        return;
    }

    // cloudflared connects from loopback and supplies the original client IP; direct LAN/Tailscale callers can send any header, so they are throttled by socket peer. ambiguous, duplicate or malformed Cloudflare headers collapse to the loopback peer rather than creating attacker-chosen buckets.
    let client_key = client_throttle_key(&header_block, &peer_ip);

    // capability requests carry their own proof (verified by the sidecar) and never present the PIN, so they obey the credentialed lockout up front and are not exposed to the anonymous class. for the PIN path, authenticate the PIN before consulting the lockout: a valid credential must never be refused because the IP was previously locked, and a correct PIN clears both classes. the PIN arrives as a header (REST) or query param (WebSocket/WebView cannot set headers), mirroring the daemon's access_token. a signed peer machine is like a capability request: its own credential, authorized upstream. snapshot at authentication so incomplete headers cannot retain a revoked credential.
    let pin = pin.read().unwrap().clone();
    let paired_machine = is_paired_machine_request(&header_block);
    if capability || paired_machine {
        if throttle_locked(throttle, &client_key, CredentialClass::Presented) {
            let _ = stream.write_all(RESP_429);
            return;
        }
    } else {
        let presented = header_value(&header_block, "x-team-machine-pin")
            .map(str::to_string)
            .or_else(|| request_query_pin(&header_block).map(str::to_string))
            .or_else(|| zero_subprotocol_pin(&header_block))
            .or_else(|| authorization_bearer(&header_block).map(str::to_string));
        let authorized = if pin.is_empty() {
            false
        } else {
            presented
                .as_deref()
                .map(|v| constant_time_eq(v.as_bytes(), pin.as_bytes()))
                .unwrap_or(false)
        };
        if authorized {
            record_success(throttle, &client_key);
        } else {
            let class = match presented {
                Some(_) => CredentialClass::Presented,
                None => CredentialClass::Absent,
            };
            record_failure(throttle, &client_key, class);
            thread::sleep(FAILURE_DELAY);
            if throttle_locked(throttle, &client_key, class) {
                let _ = stream.write_all(RESP_429);
            } else {
                let _ = stream.write_all(RESP_403);
            }
            return;
        }
    }

    let websocket = is_websocket_upgrade(&header_block);
    let mut content_len = None;
    let mut empty_chunked = false;
    for line in header_block.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("transfer-encoding") {
            if empty_chunked || !value.trim().eq_ignore_ascii_case("chunked") {
                let _ = stream.write_all(RESP_400);
                return;
            }
            empty_chunked = true;
        }
        if name.trim().eq_ignore_ascii_case("content-length") {
            if content_len.is_some() {
                let _ = stream.write_all(RESP_400);
                return;
            }
            content_len = match value.trim().parse::<usize>() {
                Ok(length) if length <= MAX_REQUEST_BODY_BYTES => Some(length),
                Ok(_) => {
                    let _ = stream.write_all(RESP_413);
                    return;
                }
                Err(_) => {
                    let _ = stream.write_all(RESP_400);
                    return;
                }
            };
        }
    }
    if empty_chunked && content_len.is_some() {
        let _ = stream.write_all(RESP_400);
        return;
    }
    let content_len = content_len.unwrap_or(0);
    if websocket && (content_len != 0 || empty_chunked) {
        let _ = stream.write_all(RESP_400);
        return;
    }
    let http_deadline = Instant::now() + PROXY_HTTP_DEADLINE;
    if empty_chunked {
        // cloudflared's go transport sends an empty unknown-length GET as chunked when its body probe exceeds 200ms; consume exactly its empty body before normalizing, nonempty chunks and trailers stay refused.
        let Some(timeout) = remaining_before(http_deadline) else {
            return;
        };
        let _ = stream.set_read_timeout(Some(timeout));
        let mut end = [0u8; 5];
        if io::Cursor::new(&buf[headers_end..total])
            .chain(&mut stream)
            .read_exact(&mut end)
            .is_err()
            || end != *b"0\r\n\r\n"
        {
            let _ = stream.write_all(RESP_400);
            return;
        }
        log_line(&format!(
            "normalized empty chunked tunnel request; cf-ray={:?}",
            header_value(&header_block, "cf-ray")
        ));
        header_block = header_block
            .split("\r\n")
            .filter(|line| {
                !line
                    .split_once(':')
                    .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("transfer-encoding"))
            })
            .collect::<Vec<_>>()
            .join("\r\n");
        header_block.push_str("\r\nContent-Length: 0");
    }

    let selected_target = if capability {
        capability_target
    } else {
        target
    };
    let mut upstream = match TcpStream::connect(selected_target) {
        Ok(s) => {
            let _ = s.set_nodelay(true);
            s
        }
        Err(e) => {
            log_line(&format!(
                "connect to local tunnel target {selected_target}: {e}"
            ));
            let _ = stream.write_all(RESP_502);
            return;
        }
    };

    // inject the daemon's bearer for a PIN-authenticated client, which has none. a PIN is not a daemon credential, so one presented as `Authorization` (Zero's HTTP sync has no other header) is replaced like no header; any other Authorization is the client's own. a paired machine is excluded: it authenticates by signature, and injecting the daemon's credential into a request we have not verified would hand it what the signature check decides.
    let authorization_carried_the_pin = authorization_bearer(&header_block)
        .is_some_and(|value| constant_time_eq(value.as_bytes(), pin.as_bytes()));
    let token = if !capability
        && !paired_machine
        && (authorization_carried_the_pin || header_value(&header_block, "authorization").is_none())
    {
        daemon_bearer_token()
    } else {
        None
    };

    if websocket {
        // forward the handshake with the token injected and Upgrade preserved. whether to relay is decided by what the daemon answered, never by the client's `Upgrade` header: relay pipes bytes both ways with no further PIN check, so entering it on a request to a path that does not upgrade (404, 401) made the connection an unauthenticated pipe, a second request on it bypassed the gate, and cloudflared's pooled connections could let a poisoned pipe answer an unrelated client's request without the bearer. only a 101 means a WebSocket session exists.
        let req = build_forwarded(
            &header_block,
            &buf[headers_end..total],
            token.as_deref(),
            false,
        );
        if upstream.write_all(&req).is_err() {
            return;
        }
        let deadline = Instant::now() + PROXY_HTTP_DEADLINE;
        let mut head = Vec::new();
        let mut chunk = [0u8; 8192];
        let upgraded = loop {
            let Some(timeout) = remaining_before(deadline) else {
                return;
            };
            let _ = upstream.set_read_timeout(Some(timeout));
            match upstream.read(&mut chunk) {
                Ok(0) => break false,
                Ok(read) => {
                    head.extend_from_slice(&chunk[..read]);
                    if head.windows(4).any(|window| window == b"\r\n\r\n") {
                        break head.starts_with(b"HTTP/1.1 101")
                            || head.starts_with(b"HTTP/1.0 101");
                    }
                    if head.len() > MAX_HEADER_BYTES {
                        return;
                    }
                }
                Err(_) => return,
            }
        };
        if stream.write_all(&head).is_err() {
            return;
        }
        if !upgraded {
            // no session was established: pass the daemon's answer through and close both sockets as the normal path does; client to daemon is never pumped, so the connection cannot become a pipe.
            loop {
                let Some(timeout) = remaining_before(deadline) else {
                    return;
                };
                let _ = upstream.set_read_timeout(Some(timeout));
                let _ = stream.set_write_timeout(Some(timeout));
                match upstream.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => {
                        if stream.write_all(&chunk[..read]).is_err() {
                            return;
                        }
                    }
                }
            }
        }
        // clear the handshake read deadline: a live session idles for long stretches and the timeout would error the relay's copy loop when the daemon goes quiet, which reads as the terminal dropping.
        let _ = stream.set_read_timeout(None);
        let _ = stream.set_write_timeout(None);
        let _ = upstream.set_read_timeout(None);
        let _ = upstream.set_write_timeout(None);
        relay(stream, upstream, &[]);
        return;
    }

    // normal request: forward exactly the declared, bounded body with `Connection: close` (so the daemon ends with EOF), then copy the response. the client to daemon direction is not relayed past this request, or a reused keep-alive connection could smuggle a second unauthenticated request past the PIN check; each request is re-validated.
    let Some(timeout) = remaining_before(http_deadline) else {
        return;
    };
    let _ = upstream.set_write_timeout(Some(timeout));
    let req = build_forwarded(&header_block, &[], token.as_deref(), true);
    if upstream.write_all(&req).is_err() {
        return;
    }
    let buffered_body = &buf[headers_end..total];
    let buffered_len = buffered_body.len().min(content_len);
    if upstream.write_all(&buffered_body[..buffered_len]).is_err() {
        return;
    }
    let remaining = content_len - buffered_len;
    if remaining > 0 {
        let mut left = remaining;
        let mut chunk = [0u8; 8192];
        while left > 0 {
            let Some(timeout) = remaining_before(http_deadline) else {
                return;
            };
            let _ = stream.set_read_timeout(Some(timeout));
            let _ = upstream.set_write_timeout(Some(timeout));
            let chunk_len = left.min(chunk.len());
            let read = match stream.read(&mut chunk[..chunk_len]) {
                Ok(0) | Err(_) => return,
                Ok(read) => read,
            };
            if upstream.write_all(&chunk[..read]).is_err() {
                return;
            }
            left -= read;
        }
    }
    // do not half-close the write side: the daemon's HTTP server treats an early write-FIN as a client cancellation and aborts the response. `Connection: close` makes the daemon close after responding and the copy loop sees that EOF.
    let mut chunk = [0u8; 8192];
    loop {
        let Some(timeout) = remaining_before(http_deadline) else {
            return;
        };
        let _ = upstream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        let read = match upstream.read(&mut chunk) {
            Ok(0) => return,
            Ok(read) => read,
            Err(_) => return,
        };
        if stream.write_all(&chunk[..read]).is_err() {
            return;
        }
    }
}

fn request_allowed_on_destination(capability: bool, destination: std::net::IpAddr) -> bool {
    if destination.is_loopback() {
        return true;
    }
    capability
        && matches!(
            destination,
            std::net::IpAddr::V4(ip)
                if crate::netif::classify(ip) == Some(crate::netif::AddrKind::Tailnet)
        )
}

fn client_throttle_key(header_block: &str, peer_ip: &str) -> String {
    let Ok(peer) = peer_ip.parse::<std::net::IpAddr>() else {
        return peer_ip.to_string();
    };
    if !peer.is_loopback() {
        return peer_ip.to_string();
    }
    let mut values = header_block.lines().skip(1).filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("cf-connecting-ip")
            .then_some(value.trim())
    });
    let Some(value) = values.next() else {
        return peer_ip.to_string();
    };
    if values.next().is_some() || value.parse::<std::net::IpAddr>().is_err() {
        return peer_ip.to_string();
    }
    value.to_string()
}

/// an `OPTIONS` request carrying the preflight marker header; answered without a route or daemon bearer, and the browser's real request still passes the PIN gate.
fn is_cors_preflight(header_block: &str) -> bool {
    header_block
        .lines()
        .next()
        .is_some_and(|line| line.starts_with("OPTIONS "))
        && header_value(header_block, "access-control-request-method").is_some()
}

fn is_websocket_upgrade(header_block: &str) -> bool {
    header_value(header_block, "upgrade")
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
}

/// any request presenting capability credentials goes to the sidecar; a malformed or partial one fails closed there and never falls through to the PIN-authenticated plaintext path.
fn is_capability_request(header_block: &str) -> bool {
    if header_value(header_block, "x-team-machine-capability").is_some()
        || header_value(header_block, "x-team-machine-capability-proof").is_some()
    {
        return true;
    }
    header_value(header_block, "sec-websocket-protocol")
        .map(|value| {
            value.split(',').map(str::trim).any(|protocol| {
                protocol.starts_with("agentbus-capability.")
                    || protocol.starts_with("agentbus-proof.")
            })
        })
        .unwrap_or(false)
}

/// a complete paired-machine credential set: another Mac signs every request with the ed25519 key recorded at pairing and has no reason to know the phone's PIN (demanding one would hand the fleet a human secret or leave `list`, `send` and `attach` without a tunnel route).
/// this proxy does not verify the signature and must not be read as trusting the caller; the daemon (`request_actor`) re-derives identity from the same headers and answers 401 for a bad signature, stale timestamp, rotated bearer or unpaired machine. all four headers are required so naming a machine without proof does not skip the PIN.
fn is_paired_machine_request(header_block: &str) -> bool {
    [
        crate::federation::MACHINE_ID_HEADER,
        crate::federation::MACHINE_TOKEN_HEADER,
        crate::federation::MACHINE_SIGNED_AT_HEADER,
        crate::federation::MACHINE_SIGNATURE_HEADER,
    ]
    .iter()
    .all(|name| header_value(header_block, name).is_some())
}

/// rebuild a request to forward upstream, marked tunnel-originated: inject `Authorization: Bearer <token>` when supplied (replacing the client's, since the caller supplies one only once the client's is judged not a daemon credential) and, when `force_close`, set `Connection: close`. the body is appended unchanged.
fn build_forwarded(
    header_block: &str,
    body: &[u8],
    token: Option<&str>,
    force_close: bool,
) -> Vec<u8> {
    let mut head = String::with_capacity(header_block.len() + 96);
    for line in header_block.split("\r\n") {
        let lower = line.to_ascii_lowercase();
        if token.is_some() && lower.starts_with("authorization:") {
            continue; // replaced by the injected daemon bearer below
        }
        if lower.split_once(':').is_some_and(|(name, _)| {
            let name = name.trim();
            name == "x-team-machine-tunnel" || name.starts_with("x-agentbus-")
        }) {
            continue; // replace any client value with the proxy's marker below
        }
        if force_close && lower.starts_with("connection:") {
            continue; // replaced below
        }
        head.push_str(line);
        head.push_str("\r\n");
    }
    if force_close {
        head.push_str("Connection: close\r\n");
    }
    if let Some(t) = token {
        head.push_str("Authorization: Bearer ");
        head.push_str(t);
        head.push_str("\r\n");
    }
    head.push_str("X-Team-Machine-Tunnel: 1\r\n");
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}

/// read per request (a small 0600 file) so token rotation or a late daemon start needs no tunnel restart; only consulted when the client sent no Authorization of its own.
fn daemon_bearer_token() -> Option<String> {
    crate::serve::ServeInfo::load().ok().and_then(|i| i.token)
}

/// writes the buffered request bytes to the daemon then copies both directions until EOF, so bodies, chunked responses and WebSocket frames pass unmodified.
fn relay(mut client: TcpStream, mut upstream: TcpStream, initial: &[u8]) {
    if upstream.write_all(initial).is_err() {
        return;
    }
    let (mut client_rd, mut upstream_rd) = match (client.try_clone(), upstream.try_clone()) {
        (Ok(c), Ok(u)) => (c, u),
        _ => return,
    };
    let pump = thread::spawn(move || {
        let _ = io::copy(&mut client_rd, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut upstream_rd, &mut client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = pump.join();
}

/// anchored to a real `Name: value` header line, so a string in the body or request line does not match.
fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    for line in headers.lines() {
        if line.is_empty() {
            break; // end of header block — don't scan the body
        }
        if let Some((n, v)) = line.split_once(':')
            && n.trim().eq_ignore_ascii_case(name)
        {
            return Some(v.trim());
        }
    }
    None
}

/// PINs are alphanumeric so no percent-decoding is needed; lets WebSocket/WebView clients that cannot set headers authenticate.
fn request_query_pin(headers: &str) -> Option<&str> {
    let request_line = headers.lines().next()?;
    let target = request_line.split(' ').nth(1)?;
    let query = target.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("agentbus_pin=") {
            let end = value.find([' ', '&']).unwrap_or(value.len());
            return Some(&value[..end]);
        }
    }
    None
}

/// Zero's HTTP sync transport POSTs `/zero/pull` and `/zero/push` with its auth token here, the tunnel PIN for a tunnel client: a fourth place the PIN arrives, alongside the header, query param and WebSocket subprotocol.
fn authorization_bearer(headers: &str) -> Option<&str> {
    let value = header_value(headers, "authorization")?;
    let bearer = value.strip_prefix("Bearer ")?.trim();
    (!bearer.is_empty()).then_some(bearer)
}

/// Zero cannot put auth in a custom WebSocket header or query string, so the mobile client puts the PIN in the encoded subprotocol field Zero uses for its token.
fn zero_subprotocol_pin(headers: &str) -> Option<String> {
    let raw = header_value(headers, "sec-websocket-protocol")?;
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let decoded = match percent_decode(part) {
            Some(s) => s,
            None => continue,
        };
        let bytes = match base64::engine::general_purpose::STANDARD.decode(decoded.as_bytes()) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let json: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(json) => json,
            Err(_) => continue,
        };
        if let Some(pin) = json.get("authToken").and_then(|v| v.as_str())
            && !pin.is_empty()
        {
            return Some(pin.to_string());
        }
    }
    None
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn gate_for(attempt: &mut Attempt, class: CredentialClass) -> &mut Gate {
    match class {
        CredentialClass::Presented => &mut attempt.credentialed,
        CredentialClass::Absent => &mut attempt.anonymous,
    }
}

fn gate_locked(gate: &mut Gate) -> bool {
    if let Some(until) = gate.locked_until {
        if Instant::now() < until {
            return true;
        }
        gate.locked_until = None;
    }
    false
}

fn throttle_locked(throttle: &Throttle, key: &str, class: CredentialClass) -> bool {
    let mut map = throttle.lock().unwrap();
    let Some(attempt) = map.get_mut(key) else {
        return false;
    };
    gate_locked(gate_for(attempt, class))
}

fn record_failure(throttle: &Throttle, key: &str, class: CredentialClass) {
    let mut map = throttle.lock().unwrap();
    let attempt = map.entry(key.to_string()).or_default();
    let gate = gate_for(attempt, class);
    gate.fails += 1;
    if gate.fails >= LOCKOUT_THRESHOLD {
        let over = gate.fails - LOCKOUT_THRESHOLD;
        let secs = (5u64 << over.min(6)).min(300); // 5,10,…,cap 5min
        gate.locked_until = Some(Instant::now() + Duration::from_secs(secs));
    }
}

fn record_success(throttle: &Throttle, key: &str) {
    throttle.lock().unwrap().remove(key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    /// stand-in daemon that echoes each request body, to assert the proxy delivers bodies intact.
    fn spawn_echo_daemon() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let mut buf = vec![0u8; 8192];
                    let mut total = 0;
                    let header_end = loop {
                        match stream.read(&mut buf[total..]) {
                            Ok(0) => return,
                            Ok(n) => {
                                total += n;
                                if let Some(p) =
                                    buf[..total].windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    break p + 4;
                                }
                                if total >= buf.len() {
                                    return;
                                }
                            }
                            Err(_) => return,
                        }
                    };
                    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let want = header_value(&headers, "content-length")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    while total - header_end < want {
                        match stream.read(&mut buf[total..]) {
                            Ok(0) => break,
                            Ok(n) => total += n,
                            Err(_) => break,
                        }
                    }
                    let body = &buf[header_end..total];
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body);
                    let _ = stream.shutdown(Shutdown::Write);
                });
            }
        });
        addr
    }

    fn read_response(stream: &mut TcpStream) -> String {
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).to_string()
    }

    fn shared_pin(value: &str) -> SharedPin {
        Arc::new(RwLock::new(value.to_string()))
    }

    fn send_request(port: u16, raw: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let _ = stream.shutdown(Shutdown::Write);
        read_response(&mut stream)
    }

    #[test]
    fn tunnel_rechecks_authority_and_bounds_the_forwarded_request() {
        {
            let capability = spawn_echo_daemon();
            let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
            let port = start_auth_proxy_with_capability(
                &shared_pin("secret12"),
                "127.0.0.1:1",
                &capability,
                0,
                throttle,
            )
            .unwrap();
            let response = send_request(
                port,
                "POST /api/sessions/s/terminal HTTP/1.1\r\nHost: h\r\nX-Team-Machine-Capability: malformed\r\nContent-Length: 7\r\n\r\nsidecar",
            );
            assert!(response.starts_with("HTTP/1.1 200 OK"));
            assert!(response.ends_with("sidecar"));
        }

        {
            let daemon = spawn_echo_daemon();
            let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
            let port = start_auth_proxy_with_capability(
                &shared_pin("secret12"),
                &daemon,
                "127.0.0.1:1",
                0,
                throttle,
            )
            .unwrap();

            let signed = format!(
                "GET /api/sessions HTTP/1.1\r\nHost: h\r\n{}: alpha-24\r\n{}: tok\r\n{}: 1785880000000\r\n{}: sig\r\n\r\n",
                crate::federation::MACHINE_ID_HEADER,
                crate::federation::MACHINE_TOKEN_HEADER,
                crate::federation::MACHINE_SIGNED_AT_HEADER,
                crate::federation::MACHINE_SIGNATURE_HEADER,
            );
            assert!(send_request(port, &signed).starts_with("HTTP/1.1 200 OK"));

            // a partial machine proof and a retired PIN header give no authority.
            let unsigned = format!(
                "GET /api/sessions HTTP/1.1\r\nHost: h\r\n{}: alpha-24\r\nX-Agentbus-Pin: secret12\r\n\r\n",
                crate::federation::MACHINE_ID_HEADER,
            );
            assert!(send_request(port, &unsigned).starts_with("HTTP/1.1 403 Forbidden"));
        }

        {
            let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
            let port = start_auth_proxy_with_capability(
                &shared_pin("secret12"),
                "127.0.0.1:1",
                "127.0.0.1:1",
                0,
                throttle,
            )
            .unwrap();
            let response = send_request(
                port,
                &format!(
                    "POST /api/sessions/s/terminal HTTP/1.1\r\nHost: h\r\nX-Team-Machine-Capability: malformed\r\nContent-Length: {}\r\n\r\n",
                    MAX_REQUEST_BODY_BYTES + 1
                ),
            );
            assert!(response.starts_with("HTTP/1.1 413 Payload Too Large"));
        }

        {
            // the keep-alive bypass: an authenticated first request must not open the door for a second, unauthenticated one on the same connection; only the validated first request is forwarded.
            let seen = Arc::new(Mutex::new(Vec::new()));
            let upstream = spawn_recording_upstream(seen.clone());
            let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
            let port = start_auth_proxy(&shared_pin("secret12"), &upstream, 0, throttle).unwrap();
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            // req1 (valid PIN) and req2 (no PIN) pipelined on one connection.
            s.write_all(
            b"GET /first HTTP/1.1\r\nHost: x\r\nConnection: keep-alive\r\nX-Team-Machine-Pin: secret12\r\n\r\nGET /second HTTP/1.1\r\nHost: x\r\n\r\n",
        )
        .unwrap();
            let _ = read_response(&mut s);
            thread::sleep(Duration::from_millis(150));
            let recorded = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
            assert!(
                recorded.contains("/first"),
                "first request should reach upstream"
            );
            assert!(
                !recorded.contains("/second"),
                "second pipelined request must NOT bypass the PIN: {recorded:?}"
            );
        }
    }

    #[test]
    fn empty_configured_pin_refuses_unauthenticated_requests_but_allows_signed() {
        let daemon = spawn_echo_daemon();
        let capability = spawn_echo_daemon();
        let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
        let port =
            start_auth_proxy_with_capability(&shared_pin(""), &daemon, &capability, 0, throttle)
                .unwrap();

        // an empty PIN header cannot match an empty configured PIN.
        let empty_pin_req = "GET /api/sessions HTTP/1.1\r\nHost: h\r\nX-Team-Machine-Pin: \r\n\r\n";
        assert!(send_request(port, empty_pin_req).contains("403"));

        let no_pin_req = "GET /api/sessions HTTP/1.1\r\nHost: h\r\n\r\n";
        assert!(send_request(port, no_pin_req).contains("403"));

        let signed = format!(
            "GET /api/sessions HTTP/1.1\r\nHost: h\r\n{}: alpha-24\r\n{}: tok\r\n{}: 1785880000000\r\n{}: sig\r\n\r\n",
            crate::federation::MACHINE_ID_HEADER,
            crate::federation::MACHINE_TOKEN_HEADER,
            crate::federation::MACHINE_SIGNED_AT_HEADER,
            crate::federation::MACHINE_SIGNATURE_HEADER,
        );
        assert!(send_request(port, &signed).starts_with("HTTP/1.1 200 OK"));

        let cap = "POST /api/sessions/s/terminal HTTP/1.1\r\nHost: h\r\nX-Team-Machine-Capability: req\r\nContent-Length: 4\r\n\r\ntest";
        assert!(send_request(port, cap).starts_with("HTTP/1.1 200 OK"));
    }

    /// answers one request then records every byte the proxy forwards on that connection, so a test can see whether a second pipelined request was relayed.
    fn spawn_recording_upstream(seen: Arc<Mutex<Vec<u8>>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            // read the forwarded head before answering so a port sweep cannot be mistaken for the proxy.
            let (mut stream, mut all) =
                crate::test_loopback::accept_http_request(&listener, "GET /first ");
            // answer and close our write half so the proxy's response copy ends, then drain what else it forwarded.
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.shutdown(Shutdown::Write);
            let _ = stream.read_to_end(&mut all);
            *seen.lock().unwrap() = all;
        });
        addr
    }

    #[test]
    fn upgrade_to_a_non_upgrading_path_does_not_become_an_unauthenticated_pipe() {
        // the same bypass through the WebSocket door: relay mode pipes both directions with no further PIN check and used to be entered on the client's `Upgrade` header, so an upgrade aimed at a path that never upgrades turned the connection into an open pipe. this upstream answers 200, never 101.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let upstream = spawn_recording_upstream(seen.clone());
        let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
        let port = start_auth_proxy(&shared_pin("secret12"), &upstream, 0, throttle).unwrap();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(
            b"GET /first HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              X-Team-Machine-Pin: secret12\r\n\r\n",
        )
        .unwrap();
        let _ = read_response(&mut s);
        // the smuggle: no PIN, same connection, after the upgrade was refused.
        let _ = s.write_all(b"GET /smuggled HTTP/1.1\r\nHost: x\r\n\r\n");
        thread::sleep(Duration::from_millis(250));
        let recorded = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
        assert!(
            recorded.contains("/first"),
            "the authenticated upgrade attempt should still reach the daemon"
        );
        assert!(
            !recorded.contains("/smuggled"),
            "a request after a REFUSED upgrade must not bypass the PIN: {recorded:?}"
        );
    }

    /// a changed tunnel PIN reaches the running carrier: swapping the shared PIN (as the config watcher does after `setup pin`) passes the new PIN and fails the old one, while capability and paired-machine routes and the throttle keep working on the same port.
    #[test]
    fn carrier_pin_swap_rejects_old_and_accepts_new() {
        let daemon = spawn_echo_daemon();
        let capability = spawn_echo_daemon();
        let throttle: Throttle = Arc::new(Mutex::new(HashMap::new()));
        let pin = shared_pin("oldpin1");
        let port =
            start_auth_proxy_with_capability(&pin, &daemon, &capability, 0, throttle).unwrap();

        let old_req = "GET /api/version HTTP/1.1\r\nHost: x\r\nX-Team-Machine-Pin: oldpin1\r\n\r\n";
        let new_req = "GET /api/version HTTP/1.1\r\nHost: x\r\nX-Team-Machine-Pin: newpin2\r\n\r\n";
        assert!(send_request(port, old_req).contains("200 OK"));
        assert!(send_request(port, new_req).contains("403"));

        *pin.write().unwrap() = "newpin2".to_string();

        assert!(
            send_request(port, new_req).contains("200 OK"),
            "new PIN must pass after the update"
        );
        assert!(
            send_request(port, old_req).contains("403"),
            "old PIN must stop working after the update"
        );

        // a correct PIN still clears a lockout built up by wrong guesses.
        let wrong = "GET /api/version HTTP/1.1\r\nHost: x\r\nX-Team-Machine-Pin: wrong12\r\n\r\n";
        for _ in 0..LOCKOUT_THRESHOLD {
            send_request(port, wrong);
        }
        assert!(
            send_request(port, new_req).contains("200 OK"),
            "a proven credential must clear the throttle"
        );

        // capability and paired-machine auth never present the PIN, so the swap must not disturb them.
        let cap = "POST /api/sessions/s/terminal HTTP/1.1\r\nHost: h\r\nX-Team-Machine-Capability: malformed\r\nContent-Length: 7\r\n\r\nsidecar";
        assert!(send_request(port, cap).starts_with("HTTP/1.1 200 OK"));
        let signed = format!(
            "GET /api/sessions HTTP/1.1\r\nHost: h\r\n{}: alpha-24\r\n{}: tok\r\n{}: 1785880000000\r\n{}: sig\r\n\r\n",
            crate::federation::MACHINE_ID_HEADER,
            crate::federation::MACHINE_TOKEN_HEADER,
            crate::federation::MACHINE_SIGNED_AT_HEADER,
            crate::federation::MACHINE_SIGNATURE_HEADER,
        );
        assert!(send_request(port, &signed).starts_with("HTTP/1.1 200 OK"));
    }
}
