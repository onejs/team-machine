//! Local dev-server discovery (`plans/remote.md` §4b, `plans/apps.md` §5).
//!
//! Team Machine scans listening local processes, probes each with a few cheap
//! HTTP requests, and classifies the framework — so the phone/app can open a
//! project's web/native dev server at the same host/port. This is a
//! first-class engine feature (machine-local evidence + transport), not
//! app-only UI. The algorithm is ported from SootSim's proven scanner but
//! widened: SootSim restricts to node/bun and React-Native frameworks;
//! Team Machine scans every process on development ports below 20000 and adds
//! plain-web probes (Vite, Next, generic HTML). Explicit sharing can classify
//! any port; automatic discovery leaves high-port test listeners alone.
//!
//! Detection priority is taken from sanitized captures of these servers running
//! live (`tests/fixtures/local-servers/CAPTURE_NOTES.md`):
//!
//! 1. **Expo** — the manifest probe (`GET /` with `expo-platform` +
//!    `Accept: application/json`) returns an `expo-protocol-version` header.
//!    Expo runs Metro underneath, so its `/status` *also* looks like Metro —
//!    the manifest header is what tells them apart, so it is checked first.
//! 2. **Metro** — `/status` body `packager-status:running` or the
//!    `X-React-Native-Project-Root` header.
//! 3. **Next.js** — `X-Powered-By: Next.js` or a `Vary` carrying the
//!    `next-router-*` tokens.
//! 4. **Vite** — `/@vite/client` serves JS, or the root HTML imports it.
//! 5. **One / vxrn** — root HTML carries `_virtual_one-entry` / `__one_css_`.
//! 6. **generic** — any other `text/html` server (fallback bucket).
//!
//! The pure [`classify`] step is unit-tested against the captured fixtures;
//! the I/O (lsof enumeration, TCP gate, HTTP probes) sits around it.

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::projects::ProjectRecord;

/// A discovered local dev server (`remote.md` §4b — canonical shape).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct LocalServerRecord {
    pub server_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub framework: Framework,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hmr_url: Option<String>,
    pub last_seen_ms: u64,
}

/// Detected framework. `unknown` is a real listening HTTP server we could
/// not classify (still useful to surface); a non-HTTP listener yields no
/// record at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Framework {
    Vite,
    Next,
    One,
    Vxrn,
    Expo,
    Metro,
    Unknown,
}

impl Framework {
    /// React-Native-family servers expose a Metro bundle + `/hot` HMR.
    fn is_native(self) -> bool {
        matches!(self, Framework::Metro | Framework::Expo)
    }

    /// Human-friendly label for UI / default site titles.
    pub fn label(self) -> &'static str {
        match self {
            Framework::Vite => "Vite",
            Framework::Next => "Next.js",
            Framework::One => "One",
            Framework::Vxrn => "vxrn",
            Framework::Expo => "Expo",
            Framework::Metro => "Metro",
            Framework::Unknown => "Web",
        }
    }
}

/// A parsed HTTP response — the minimal slice [`classify`] needs. Used for
/// both real probe results and fixture-driven tests.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    /// Header names lowercased for case-insensitive lookup.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
    }

    fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }
}

/// One probe's outcome. `detect` stops after a probe **only** for affirmative
/// protocol mismatch: a timeout, transport failure, empty close, or any
/// other unproven failure must not stop the later probes (a slow root must
/// not hide `/@vite/client`).
#[derive(Debug, Clone)]
pub enum ProbeOutcome {
    /// Parsed HTTP response (any status, including 404; body-read errors
    /// are ignored and still yield this).
    Http(HttpResponse),
    /// The peer sent bytes that affirmatively are not an HTTP response.
    NonHttp,
    /// Timeout, transport failure, empty close, or anything else that
    /// proves nothing about the peer's protocol.
    Unknown,
}

impl ProbeOutcome {
    fn http(self) -> Option<HttpResponse> {
        match self {
            ProbeOutcome::Http(response) => Some(response),
            ProbeOutcome::NonHttp | ProbeOutcome::Unknown => None,
        }
    }
}

/// The Expo manifest probe — `GET /` with these headers. **Only sent to a
/// server already shown to be Metro/Expo** (it returned `packager-status`),
/// because this probe is known to crash a One dev server (the SootSim
/// scanner skips it once a port is confirmed non-Metro). `detect` enforces
/// that ordering.
const MANIFEST_HEADERS: &[(&str, &str)] =
    &[("expo-platform", "ios"), ("Accept", "application/json")];

/// Detect a server's framework by **staged** probing: cheap, safe probes
/// first (`GET /status`), identifying Metro before plain web routes can
/// trigger Expo Router server rendering. Only a server that answers with
/// packager-status gets the Expo manifest probe, to split Expo from Metro.
/// Other servers continue with root and Vite probes, so One is never sent
/// the Expo manifest headers that can crash it. A listener whose probe is
/// affirmative non-HTTP stops immediately: no further probes are sent, so a
/// binary RPC port is never sprayed with HTTP. A root timeout, transport
/// failure, or empty close proves nothing and probing continues, so a slow
/// root never hides `/@vite/client`.
///
/// `probe(path, extra_headers)` performs one GET and returns its outcome.
/// This single function is the entire classification path — the real scan
/// injects an HTTP prober, the tests inject a fixture-backed one, so there
/// is exactly one ordering to trust. `None` means "answered TCP but is not
/// a web/dev server we recognize".
pub fn detect<F>(probe: F) -> Option<Framework>
where
    F: Fn(&str, &[(&str, &str)]) -> ProbeOutcome,
{
    // identify metro before web routes can trigger expo router ssr builds.
    // only a confirmed packager receives the expo manifest headers.
    let status = probe("/status", &[]);
    if matches!(status, ProbeOutcome::NonHttp) {
        return None;
    }
    let status = status.http();
    let metroish = status.as_ref().is_some_and(|s| {
        s.header("x-react-native-project-root").is_some()
            || s.body.contains("packager-status:running")
    });
    if metroish {
        // expo runs metro underneath; the manifest header tells them apart.
        let manifest = probe("/", MANIFEST_HEADERS).http();
        let is_expo = manifest.as_ref().is_some_and(|m| {
            m.header("expo-protocol-version").is_some()
                || (m.body.contains("\"launchAsset\"") && m.body.contains("exposdk:"))
        });
        return Some(if is_expo {
            Framework::Expo
        } else {
            Framework::Metro
        });
    }

    let root = probe("/", &[]);
    // affirmative-non-http gate only: the peer answered tcp with bytes that
    // are not http, so no later probe can classify it. a timeout, transport
    // failure, or empty close proves nothing — probing continues.
    if matches!(root, ProbeOutcome::NonHttp) {
        return None;
    }
    let root = root.http();
    let vite_client = probe("/@vite/client", &[]).http();

    // 1. One / vxrn — served-bundle markers in the root HTML.
    if let Some(r) = &root
        && (r.body.contains("_virtual_one-entry") || r.body.contains("__one_css_"))
    {
        return Some(Framework::One);
    }

    // 2. Vite — `/@vite/client` serves JS, or the root HTML imports it.
    let vite_client_js = vite_client.as_ref().is_some_and(|c| {
        c.status == 200 && c.content_type().is_some_and(|ct| ct.contains("javascript"))
    });
    let root_imports_vite = root
        .as_ref()
        .is_some_and(|r| r.body.contains("/@vite/client"));
    if vite_client_js || root_imports_vite {
        return Some(Framework::Vite);
    }

    // 3. Next.js — App Router header signals.
    if let Some(r) = &root {
        let powered_next = r
            .header("x-powered-by")
            .is_some_and(|v| v.contains("Next.js"));
        let vary_next = r.header("vary").is_some_and(|v| v.contains("next-router"));
        if powered_next || vary_next {
            return Some(Framework::Next);
        }
    }

    // 5. generic — any other HTML server is a usable web/dev server.
    if let Some(r) = &root
        && r.content_type()
            .is_some_and(|ct| ct.starts_with("text/html"))
    {
        return Some(Framework::Unknown);
    }

    None
}

// ===========================================================================
// scan — the I/O around the pure classifier
// ===========================================================================

const TCP_GATE: Duration = Duration::from_millis(150);
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const POSITIVE_REPROBE_MS: u64 = 5 * 60_000;
const NEGATIVE_REPROBE_MIN_MS: u64 = 20_000;
const NEGATIVE_REPROBE_MAX_MS: u64 = 5 * 60_000;
/// Max ports probed at once. Ports are scanned concurrently so one slow or
/// hung dev server can't stall the whole scan (a sequential scan over ~40
/// listeners blew past 90s; SootSim probes all ports in parallel too).
const MAX_CONCURRENCY: usize = 32;

#[derive(Debug, Default)]
pub struct Scanner {
    targets: HashMap<(u16, u32), CachedTarget>,
}

#[derive(Debug, Clone)]
struct CachedTarget {
    framework: Option<Framework>,
    cwd: Option<String>,
    misses: u8,
    next_probe_ms: u64,
}

impl CachedTarget {
    fn new() -> Self {
        Self {
            framework: None,
            cwd: None,
            misses: 0,
            next_probe_ms: 0,
        }
    }

    fn record_probe(&mut self, framework: Option<Framework>, now_ms: u64) {
        self.framework = framework;
        if framework.is_some() {
            self.misses = 0;
            self.next_probe_ms = now_ms.saturating_add(POSITIVE_REPROBE_MS);
            return;
        }
        self.cwd = None;
        self.misses = self.misses.saturating_add(1);
        let shift = u32::from(self.misses.saturating_sub(1).min(4));
        let retry_ms = NEGATIVE_REPROBE_MIN_MS
            .saturating_mul(1_u64 << shift)
            .min(NEGATIVE_REPROBE_MAX_MS);
        self.next_probe_ms = now_ms.saturating_add(retry_ms);
    }
}

/// scan listening local processes and classify every dev server found.
/// listener identity is `(port, pid)`, so unchanged listeners reuse their
/// classification while stopped or replaced processes invalidate immediately.
/// misses retry with bounded backoff because most listeners are not HTTP dev
/// servers, while a newly-starting server still gets a prompt second probe.
impl Scanner {
    pub fn scan(
        &mut self,
        exclude_ports: &[u16],
        machine_id: Option<&str>,
    ) -> Vec<LocalServerRecord> {
        let now = crate::events::now_ms();

        let targets: Vec<(u16, u32)> = enumerate_listeners()
            .into_iter()
            .filter(|(port, _)| !exclude_ports.contains(port))
            .collect();
        let live_targets: HashSet<(u16, u32)> = targets.iter().copied().collect();
        self.targets
            .retain(|target, _| live_targets.contains(target));
        for target in &targets {
            self.targets
                .entry(*target)
                .or_insert_with(CachedTarget::new);
        }

        let due: Vec<(u16, u32)> = targets
            .iter()
            .copied()
            .filter(|target| {
                self.targets
                    .get(target)
                    .is_some_and(|cached| cached.next_probe_ms <= now)
            })
            .collect();
        for chunk in due.chunks(MAX_CONCURRENCY) {
            let mut probed: Vec<((u16, u32), Option<Framework>)> = Vec::new();
            std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|&(port, pid)| scope.spawn(move || ((port, pid), detect_port(port))))
                    .collect();
                for handle in handles {
                    if let Ok(result) = handle.join() {
                        probed.push(result);
                    }
                }
            });
            for (target, framework) in probed {
                self.targets
                    .get_mut(&target)
                    .expect("probed listener target exists")
                    .record_probe(framework, now);
            }
        }

        // resolve only newly-detected pids. cached cwd identity is tied to the
        // pid and disappears with its listener entry.
        let mut unresolved_pids: Vec<u32> = self
            .targets
            .iter()
            .filter_map(|((_, pid), cached)| {
                (cached.framework.is_some() && cached.cwd.is_none()).then_some(*pid)
            })
            .collect();
        unresolved_pids.sort_unstable();
        unresolved_pids.dedup();
        let cwds = cwd_for_pids(&unresolved_pids);
        for ((_, pid), cached) in &mut self.targets {
            if cached.framework.is_some()
                && cached.cwd.is_none()
                && let Some(cwd) = cwds.get(pid)
            {
                cached.cwd = Some(cwd.clone());
            }
        }

        let mut out: Vec<LocalServerRecord> = self
            .targets
            .iter()
            .filter_map(|(&(port, pid), cached)| {
                let framework = cached.framework?;
                let cwd = cached.cwd.clone();
                let project_id = cwd
                    .as_deref()
                    .map(|c| ProjectRecord::derive(Path::new(c), machine_id).project_id);
                let name = cwd
                    .as_deref()
                    .and_then(|c| Path::new(c).file_name())
                    .map(|n| n.to_string_lossy().into_owned());
                let (bundle_url, hmr_url) = derive_urls(framework, port);
                Some(LocalServerRecord {
                    server_id: format!("srv-{}-{}", machine_id.unwrap_or("local"), port),
                    machine_id: machine_id.map(str::to_string),
                    project_id,
                    pid,
                    cwd,
                    scheme: "http".to_string(),
                    host: "localhost".to_string(),
                    port,
                    framework,
                    name,
                    url: format!("http://localhost:{port}"),
                    bundle_url,
                    hmr_url,
                    last_seen_ms: now,
                })
            })
            .collect();
        out.sort_by_key(|s| s.port);
        out
    }
}

/// Classify a single localhost port on demand (TCP-gate + the staged HTTP
/// probes). Used by `tm share <port>` to label a deliberately-published
/// dev server with its framework — the same classifier the scan loop uses, so
/// there is exactly one detection path. `None` = not up / not a recognized web
/// server (the caller falls back to a generic title).
pub fn classify_port(port: u16) -> Option<Framework> {
    detect_port(port)
}

/// TCP-gate then HTTP-classify one port. Returns the framework, or `None`
/// for a non-HTTP / unrecognized listener.
fn detect_port(port: u16) -> Option<Framework> {
    // lsof says LISTEN, but the socket may be a zombie or a non-HTTP
    // protocol — don't fire HTTP probes for nothing.
    if !tcp_open(port) {
        return None;
    }
    detect(|path, headers| http_get(port, path, headers))
}

/// Minimal TLS 1.2 ClientHello: version + fixed random + two suites, no
/// extensions. Static bytes are fine — this is a reachability probe, not a
/// handshake; nothing secret is negotiated off it.
const TLS_PROBE_HELLO: &[u8] = &[
    0x16, 0x03, 0x01, 0x00, 0x2f, // record: handshake, 47 bytes follow
    0x01, 0x00, 0x00, 0x2b, // hello, 43 bytes follow
    0x03, 0x03, // TLS 1.2
    // fixed random: a probe negotiates nothing, so it needs no entropy.
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x00, // no session id
    0x00, 0x04, 0xc0, 0x2f, 0x00, 0x2f, // ECDHE-RSA-AES128-GCM, RSA-AES128-SHA
    0x01, 0x00, // null compression
];

/// True when a TLS stack answers on this loopback port. A numeric-port share
/// (`tm share 3260`) must record `https` for an https-only dev server:
/// guessing `http` hands the phone a scheme the server never speaks and aims
/// the site proxy's plaintext dial at a TLS socket. Any TLS record type in
/// reply (handshake, alert, ...) proves a TLS stack — even a version alert is
/// a yes. Plaintext servers answer HTTP bytes or close, which is a no. Sync
/// with short timeouts like the rest of this module, so the share path (which
/// also runs inside the daemon) never blocks on it.
pub fn speaks_tls(port: u16) -> bool {
    use std::io::{Read, Write};

    let Some(mut stream) = tcp_connect(port) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(TCP_GATE));
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    if stream.write_all(TLS_PROBE_HELLO).is_err() {
        return false;
    }
    let mut first = [0u8; 1];
    matches!(stream.read_exact(&mut first), Ok(())) && matches!(first[0], 0x14..=0x17)
}

/// Bundle + HMR URLs by framework (`remote.md` §4b). React-Native servers
/// expose a Metro bundle + `/hot`; Next exposes a webpack/turbopack HMR ws;
/// plain-web servers have neither in a portable form (left `None`).
fn derive_urls(framework: Framework, port: u16) -> (Option<String>, Option<String>) {
    if framework.is_native() {
        return (
            Some(format!(
                "http://localhost:{port}/index.bundle?platform=ios&dev=true"
            )),
            Some(format!("ws://localhost:{port}/hot")),
        );
    }
    if framework == Framework::Next {
        return (
            None,
            Some(format!("ws://localhost:{port}/_next/webpack-hmr")),
        );
    }
    (None, None)
}

/// Connect to a localhost port, IPv4 loopback then IPv6 loopback — some dev
/// servers (e.g. Vite) bind `[::1]` only, and a v4-only connect would miss
/// them. A refused v4 connect returns fast, so the v6 fallback is cheap.
fn tcp_connect(port: u16) -> Option<TcpStream> {
    let v4 = SocketAddr::from(([127, 0, 0, 1], port));
    if let Ok(stream) = TcpStream::connect_timeout(&v4, TCP_GATE) {
        return Some(stream);
    }
    let v6 = SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port));
    TcpStream::connect_timeout(&v6, TCP_GATE).ok()
}

/// TCP-connect gate: true when something still accepts on the port.
fn tcp_open(port: u16) -> bool {
    tcp_connect(port).is_some()
}

/// Cap for one probe's response head. Headers larger than this without a
/// blank line prove nothing (same as a truncated read) and must not grow a
/// buffer without bound.
const MAX_HEAD: usize = 64 * 1024;
/// Cap for one probe's body. Markers all live in the head; a Metro bundle is
/// 44 MB and must never be fully downloaded.
const MAX_BODY: usize = 64 * 1024;

/// One HTTP GET over a single localhost connection, parsed from the same
/// received bytes two ways: a complete `HTTP/` head yields
/// [`ProbeOutcome::Http`], while bytes that affirmatively diverge from the
/// `HTTP/` status-line prefix yield [`ProbeOutcome::NonHttp`]. One request,
/// one classification — a binary RPC listener is never sent a second,
/// confirmatory GET.
///
/// Anything unproven maps to [`ProbeOutcome::Unknown`] without another
/// request: connect/write failure, the [`PROBE_TIMEOUT`] overall deadline
/// (slow HTTP and dead silence look identical), an empty close, a truncated
/// `HTTP/` prefix, oversized or malformed bytes after an `HTTP/` prefix, or a
/// body that never finishes (body errors are ignored and still yield `Http`
/// with whatever arrived). Redirects are never followed — the 3xx status and
/// headers are the response, as with a no-redirect client. `Accept-Encoding:
/// identity` keeps the wire body uncompressed so no decompression stage can
/// hide or rewrite the bytes the classifier matches on. `Transfer-Encoding:
/// chunked` bodies are transfer-decoded on the same connection — the read
/// ends at framing completion (the zero-chunk terminator), never at the
/// close, and framing gaps yield `Http` with the decoded prefix.
fn http_get(port: u16, path: &str, extra_headers: &[(&str, &str)]) -> ProbeOutcome {
    use std::io::{Read, Write};
    use std::time::Instant;

    let start = Instant::now();
    let deadline = start + PROBE_TIMEOUT;

    let Some(mut stream) = tcp_connect(port) else {
        return ProbeOutcome::Unknown;
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return ProbeOutcome::Unknown;
    }
    let _ = stream.set_write_timeout(Some(remaining));
    let mut req = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\nAccept-Encoding: identity\r\n"
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return ProbeOutcome::Unknown;
    }

    // header phase: accumulate until httparse completes a head, the bytes
    // diverge from `HTTP/`, or nothing more can be proven.
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let (status, headers, body_offset) = loop {
        if Instant::now() >= deadline {
            return ProbeOutcome::Unknown;
        }
        if !buf.is_empty() {
            let prefix = buf.len().min(5);
            if !b"HTTP/".starts_with(&buf[..prefix]) {
                return ProbeOutcome::NonHttp;
            }
            if buf.len() >= 5 {
                let mut slots = [httparse::EMPTY_HEADER; 128];
                let mut head = httparse::Response::new(&mut slots);
                match head.parse(&buf) {
                    Ok(httparse::Status::Complete(offset)) => {
                        let Some(status) = head.code else {
                            return ProbeOutcome::Unknown;
                        };
                        // interim 1xx (except 101 upgrade, which is final):
                        // discard and keep reading for the real head.
                        if (100..200).contains(&status) && status != 101 {
                            buf.drain(..offset);
                            continue;
                        }
                        // a non-UTF8 header value blanks to "" — harmless:
                        // every marker the classifier matches on
                        // (content-type, x-powered-by, expo-*, …) is ASCII.
                        let headers: Vec<(String, String)> = head
                            .headers
                            .iter()
                            .map(|h| {
                                (
                                    h.name.to_ascii_lowercase(),
                                    std::str::from_utf8(h.value).unwrap_or("").to_string(),
                                )
                            })
                            .collect();
                        break (status, headers, offset);
                    }
                    Ok(httparse::Status::Partial) => {}
                    Err(_) => return ProbeOutcome::Unknown,
                }
            }
            if buf.len() > MAX_HEAD {
                return ProbeOutcome::Unknown;
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return ProbeOutcome::Unknown;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) => return ProbeOutcome::Unknown,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return ProbeOutcome::Unknown,
        }
    };

    // body phase: already-read bytes plus bounded reads. every exit yields
    // `Http` — the head already proved the peer speaks HTTP.
    let head = buf[body_offset..].to_vec();
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        // chunked framing overrides any content-length (rfc 9112 §6.3): the
        // classifier matches on payload bytes, so transfer-decode on this
        // same connection — the same bytes the pre-single-request reqwest
        // path saw. framing completion ends the read, never the close.
        read_chunked_body(&mut stream, &head, deadline)
    } else {
        let content_length: Option<usize> = headers
            .iter()
            .filter(|(k, _)| *k == "content-length")
            .find_map(|(_, v)| v.trim().parse::<u64>().ok())
            .and_then(|n| usize::try_from(n).ok());
        // with an explicit length, read exactly that many bytes instead of
        // waiting for the close that a keep-alive server may never send.
        let want = content_length.unwrap_or(MAX_BODY).min(MAX_BODY);
        let mut body = head;
        body.truncate(want);
        while body.len() < want {
            if Instant::now() >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = stream.set_read_timeout(Some(remaining));
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let room = want - body.len();
                    body.extend_from_slice(&chunk[..n.min(room)]);
                }
                Err(_) => break,
            }
        }
        body
    };
    ProbeOutcome::Http(HttpResponse {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

/// Bound for unconsumed chunked-framing wire bytes (chunk-size lines, chunk
/// data in flight, trailers). Decoded output stops at [`MAX_BODY`]; framing
/// that needs more than this slack past it stops decoding with the prefix.
const MAX_CHUNK_WIRE: usize = MAX_BODY + 16 * 1024;

/// Decode one `Transfer-Encoding: chunked` body (rfc 9112 §7.1) from `head`
/// (framing bytes already read past the head) plus bounded reads on the same
/// connection. Returns the payload bytes capped at [`MAX_BODY`], stopping at
/// the zero-chunk terminator — a complete framed body never waits for the
/// close or the deadline. Any framing gap (deadline, close, read error,
/// oversized wire, malformed chunk line) returns the prefix decoded so far:
/// the head already proved HTTP, so body gaps stay `Http`, never `Unknown`.
///
/// hyper 1.9 carries no public sync chunked decoder (`proto::h1::decode` is
/// `pub(crate)`, verified in registry source), and neither do httparse or
/// reqwest's blocking seam — while a new single-purpose framing crate would
/// buy supply-chain cost for deadline/cap/prefix semantics no library
/// provides. this loop is the whole framing integration: chunk-size lines
/// with optional `;` extensions, exact-sized chunk payloads, chunk CRLFs, and
/// trailer consumption.
fn read_chunked_body(stream: &mut TcpStream, head: &[u8], deadline: std::time::Instant) -> Vec<u8> {
    let mut wire: Vec<u8> = head.to_vec();
    let mut out: Vec<u8> = Vec::new();
    loop {
        if out.len() >= MAX_BODY {
            break;
        }
        // chunk-size line: hex digits, optional `;` extensions, CRLF (a bare
        // LF is tolerated the same way the head split tolerates it).
        let Some(end) = take_chunk_line(stream, &mut wire, deadline) else {
            break;
        };
        let mut line = &wire[..end - 1];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        let size_text = std::str::from_utf8(line)
            .ok()
            .and_then(|l| l.split(';').next())
            .unwrap_or("")
            .trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            break;
        };
        wire.drain(..end);
        if size == 0 {
            // zero chunk: consume trailers through the blank line, then the
            // framing is complete — return without waiting for the close.
            while let Some(end) = take_chunk_line(stream, &mut wire, deadline) {
                let mut trailer = &wire[..end - 1];
                if trailer.last() == Some(&b'\r') {
                    trailer = &trailer[..trailer.len() - 1];
                }
                let blank = trailer.is_empty();
                wire.drain(..end);
                if blank {
                    break;
                }
            }
            break;
        }
        // chunk payload: exactly `size` wire bytes, capped into the output.
        let mut remaining = size;
        let mut truncated = false;
        while remaining > 0 {
            if wire.is_empty() && !pull_chunk_wire(stream, &mut wire, deadline) {
                truncated = true;
                break;
            }
            let room = MAX_BODY.saturating_sub(out.len());
            if room == 0 {
                return out;
            }
            let take = wire.len().min(remaining).min(room);
            out.extend_from_slice(&wire[..take]);
            wire.drain(..take);
            remaining -= take;
        }
        if truncated {
            break;
        }
        // chunk-terminating CRLF (bare LF tolerated); anything else is
        // malformed framing — the decoded prefix stands.
        if !take_chunk_crlf(stream, &mut wire, deadline) {
            break;
        }
    }
    out
}

/// Take one CRLF/LF-terminated framing line from `wire`, pulling more bytes
/// as needed. Returns the line's total wire length (line + terminator), or
/// `None` when no complete line arrives (deadline, close, error, wire cap).
fn take_chunk_line(
    stream: &mut TcpStream,
    wire: &mut Vec<u8>,
    deadline: std::time::Instant,
) -> Option<usize> {
    loop {
        if let Some(nl) = wire.iter().position(|&b| b == b'\n') {
            return Some(nl + 1);
        }
        if !pull_chunk_wire(stream, wire, deadline) {
            return None;
        }
    }
}

/// Consume one chunk-terminating CRLF (bare LF tolerated). False when the
/// bytes never arrive or are not a line break (malformed framing).
fn take_chunk_crlf(
    stream: &mut TcpStream,
    wire: &mut Vec<u8>,
    deadline: std::time::Instant,
) -> bool {
    loop {
        if !wire.is_empty() {
            if wire[0] == b'\n' {
                wire.drain(..1);
                return true;
            }
            if wire[0] == b'\r' {
                if wire.len() >= 2 {
                    if wire[1] == b'\n' {
                        wire.drain(..2);
                        return true;
                    }
                    return false;
                }
            } else {
                return false;
            }
        }
        if !pull_chunk_wire(stream, wire, deadline) {
            return false;
        }
    }
}

/// Pull one more read into `wire` unless past the deadline, closed, errored,
/// or over the wire cap. False means no more framing bytes will arrive.
fn pull_chunk_wire(
    stream: &mut TcpStream,
    wire: &mut Vec<u8>,
    deadline: std::time::Instant,
) -> bool {
    use std::io::Read;
    if std::time::Instant::now() >= deadline || wire.len() >= MAX_CHUNK_WIRE {
        return false;
    }
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return false;
    }
    let _ = stream.set_read_timeout(Some(remaining));
    let mut chunk = [0u8; 4096];
    match stream.read(&mut chunk) {
        Ok(0) => false,
        Ok(n) => {
            let room = MAX_CHUNK_WIRE.saturating_sub(wire.len());
            wire.extend_from_slice(&chunk[..n.min(room)]);
            true
        }
        Err(_) => false,
    }
}

/// Run `lsof` with `args`, bounded by `timeout`. `lsof` can hang
/// indefinitely on a stuck mount or zombie pid, and `Command::output()` has
/// no timeout — a single hang would otherwise stall a whole scan thread (and
/// its `join`) forever. We run it on a throwaway thread and abandon it on
/// overrun; the orphaned process exits on its own. `None` on launch failure
/// or timeout; callers interpret status with the rows their query returned.
fn lsof_capture(args: Vec<String>, timeout: Duration) -> Option<Output> {
    let mut cmd = Command::new("lsof");
    cmd.args(&args);
    cmd.current_dir("/");
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    crate::session_resources::run_command_with_timeout(cmd, timeout).ok()
}

const DISCOVERY_PORT_LIMIT: u16 = 20_000;

/// Enumerate listening TCP sockets as `(port, pid)`, first pid per port
/// winning. every process is eligible, but only fixed development ports below
/// 20000: automatic probes must not connect to ephemeral test listeners.
fn enumerate_listeners() -> Vec<(u16, u32)> {
    let output = match lsof_capture(
        vec!["-nP".into(), "-iTCP".into(), "-sTCP:LISTEN".into()],
        Duration::from_secs(4),
    ) {
        Some(out) if out.status.success() => out.stdout,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&output);
    let mut seen: Vec<(u16, u32)> = Vec::new();
    for line in text.lines().skip(1) {
        let Some((port, pid)) = parse_lsof_line(line) else {
            continue;
        };
        if !seen.iter().any(|(p, _)| *p == port) {
            seen.push((port, pid));
        }
    }
    seen
}

/// Parse one `lsof -nP -iTCP -sTCP:LISTEN` row into `(port, pid)`. Columns:
/// `COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME [(LISTEN)]`; NAME is
/// the `host:port` field (`127.0.0.1:3000`, `*:3000`, `[::1]:3000`).
/// only discovery ports are accepted; explicit sharing bypasses enumeration.
fn parse_lsof_line(line: &str) -> Option<(u16, u32)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let pid = fields.get(1)?.parse::<u32>().ok()?;
    // the address field is the last token shaped `host:port` (the trailing
    // `(LISTEN)` token has no colon-port).
    let port = fields
        .iter()
        .rev()
        .find_map(|f| f.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()))?;
    (port > 0 && port < DISCOVERY_PORT_LIMIT).then_some((port, pid))
}

/// Resolve working directories directly from the kernel (`proc_pidinfo` on
/// macOS, `/proc/<pid>/cwd` on Linux) without spawning `lsof`, so heavy host
/// load cannot time out cwd lookups. Exited or unreadable pids are omitted.
pub(crate) fn cwd_for_pids(pids: &[u32]) -> std::collections::HashMap<u32, String> {
    let mut map = std::collections::HashMap::new();
    for &pid in pids {
        if map.contains_key(&pid) {
            continue;
        }
        if let Some(path) = crate::session_resources::process_cwd(pid) {
            let text = path.to_string_lossy();
            if !text.is_empty() {
                map.insert(pid, text.into_owned());
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_inventory_uses_the_live_process_and_parses_spaced_paths() {
        {
            // ipv4, wildcard, ipv6 with the trailing (LISTEN) token.
            assert_eq!(
                parse_lsof_line(
                    "node      123 n8   23u  IPv4 0x1  0t0  TCP 127.0.0.1:3000 (LISTEN)"
                ),
                Some((3000, 123))
            );
            assert_eq!(
                parse_lsof_line("bun       456 n8   10u  IPv6 0x2  0t0  TCP *:5173 (LISTEN)"),
                Some((5173, 456))
            );
            assert_eq!(
                parse_lsof_line("Python    789 n8   3u   IPv6 0x3  0t0  TCP [::1]:8099 (LISTEN)"),
                Some((8099, 789))
            );
            assert_eq!(parse_lsof_line("garbage line with no port"), None);
            assert_eq!(
                parse_lsof_line("bun 42 n8 23u IPv4 0x1 0t0 TCP 127.0.0.1:19999 (LISTEN)"),
                Some((19999, 42))
            );
            for port in [0, DISCOVERY_PORT_LIMIT, 32768, 49152, 65535] {
                assert_eq!(
                    parse_lsof_line(&format!(
                        "bun 42 n8 23u IPv4 0x1 0t0 TCP 127.0.0.1:{port} (LISTEN)"
                    )),
                    None,
                    "automatic discovery must not probe port {port}"
                );
            }
        }

        {
            let tree = tempfile::tempdir().expect("tree");
            let canonical = std::fs::canonicalize(tree.path()).expect("canonical tree");
            let mut live = Command::new("cat")
                .current_dir(tree.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("spawn live holder");
            let mut ended = Command::new("true").spawn().expect("spawn exiting holder");
            assert!(ended.wait().expect("wait for exiting holder").success());
            let live_pid = live.id();
            let ended_pid = ended.id();
            let control = cwd_for_pids(&[live_pid]);
            let mixed = cwd_for_pids(&[live_pid, ended_pid]);
            let absent = cwd_for_pids(&[ended_pid]);
            live.kill().expect("stop live holder");
            live.wait().expect("reap live holder");

            let expected = canonical.to_string_lossy().into_owned();
            assert_eq!(
                control.get(&live_pid),
                Some(&expected),
                "live holder pins its cwd"
            );
            assert_eq!(
                mixed.get(&live_pid),
                Some(&expected),
                "an exited peer cannot hide a live cwd"
            );
            assert!(
                !mixed.contains_key(&ended_pid),
                "an exited pid has no cwd evidence"
            );
            assert!(absent.is_empty(), "an all-exited batch has no cwd evidence");
        }
    }
}
