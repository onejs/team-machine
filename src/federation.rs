//! federation: N Team Machine daemons as one unified view. one daemon is the
//! coordinator; participants dial out to it and stay fully usable locally.
//! owns the `/federation` wire envelope, on-disk state (`network.json`, `peers/`,
//! `federation/queue/`), pairing, the participant client (`run_participant_client`) and the
//! coordinator-side `PeerFanout` and inbound loop.
//! `hello` is always signed: the participant signs `machine_id:token:signed_at_ms` with its ed25519
//! key and the coordinator verifies it against the stored pubkey. the bearer is short-lived: the
//! coordinator issues a fresh one via `rotate` and stale tokens stop matching. `kick` drops the
//! peer's record, token and pubkey and tears down its client.

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::sync::{Mutex, RwLock};

use crate::config_engine::NetworkSettings;
use crate::paths;
use crate::session::SessionRecord;

pub const ENCRYPTION_ENROLLMENT_VERSION: u8 = 1;
/// protocol 1 is the unstamped legacy shape; 2 adds range negotiation; 3 the fleet endpoint request
/// and catalog; 4 the fleet share snapshot.
pub const FEDERATION_PROTOCOL_LEGACY: u32 = 1;
pub const FEDERATION_PROTOCOL_FLEET_ENDPOINTS: u32 = 3;
pub const FEDERATION_PROTOCOL_SHARE_SNAPSHOT: u32 = 4;
pub const FEDERATION_PROTOCOL_SESSION_CENSUS: u32 = 5;
pub const FEDERATION_PROTOCOL_PAGED_HISTORY: u32 = 6;
pub const FEDERATION_PROTOCOL_HELD_SEND: u32 = 7;
pub const FEDERATION_PROTOCOL_FLEET_POLICIES: u32 = 8;
pub const FEDERATION_PROTOCOL_TASK_SLOT_PREVIEW: u32 = 9;
pub const FEDERATION_PROTOCOL_FLEET_ACCOUNTS: u32 = 10;
pub const FEDERATION_PROTOCOL_INSTALL_RELEASE: u32 = 11;
pub const FEDERATION_PROTOCOL_GZIP_SNAPSHOTS: u32 = 12;
pub const FEDERATION_PROTOCOL_CURRENT: u32 = FEDERATION_PROTOCOL_GZIP_SNAPSHOTS;
pub const FEDERATION_PROTOCOL_MIN_SUPPORTED: u32 = FEDERATION_PROTOCOL_LEGACY;

fn legacy_federation_protocol() -> u32 {
    FEDERATION_PROTOCOL_LEGACY
}

pub fn federation_protocols_overlap(
    local_min: u32,
    local_current: u32,
    remote_min: u32,
    remote_current: u32,
) -> bool {
    local_min <= local_current
        && remote_min <= remote_current
        && local_min <= remote_current
        && remote_min <= local_current
}

/// lives at `~/.team-machine/network.json`, mode 0600 (holds the bearer).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Network {
    pub network_id: String,
    pub name: String,
    pub coordinator_url: String,
    pub machine_token: FederationBearer,
    pub joined_at_ms: u64,
    pub trust_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_enrollment: Option<EncryptionEnrollmentRecordV1>,
    /// full base URLs for the coordinator over the LAN, learned from its advertisements or seeded
    /// at join. tried before `coordinator_url`, the roaming-safe fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordinator_lan_urls: Vec<String>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct FederationBearer(String);

impl FederationBearer {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for FederationBearer {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl std::fmt::Debug for FederationBearer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

#[derive(Serialize)]
struct PersistedNetwork<'a> {
    network_id: &'a str,
    name: &'a str,
    coordinator_url: &'a str,
    machine_token: &'a str,
    joined_at_ms: u64,
    trust_fingerprint: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    encryption_enrollment: Option<&'a EncryptionEnrollmentRecordV1>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    coordinator_lan_urls: &'a [String],
}

impl Network {
    pub fn load() -> Result<Option<Network>> {
        let path = paths::network_path()?;
        crate::paths::read_json_opt(&path)
    }

    pub fn persist(&self) -> Result<()> {
        let path = paths::network_path()?;
        let persisted = PersistedNetwork {
            network_id: &self.network_id,
            name: &self.name,
            coordinator_url: &self.coordinator_url,
            machine_token: self.machine_token.expose(),
            joined_at_ms: self.joined_at_ms,
            trust_fingerprint: &self.trust_fingerprint,
            encryption_enrollment: self.encryption_enrollment.as_ref(),
            coordinator_lan_urls: &self.coordinator_lan_urls,
        };
        let json =
            serde_json::to_vec_pretty(&persisted).context("serialize private network.json")?;
        paths::atomic_write_private(&path, &json)
    }

    pub fn remove() -> Result<bool> {
        let path = paths::network_path()?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }

    /// two writers share this file: the daemon adopts rotated tokens and both daemon and
    /// short-lived CLIs learn LAN URLs. a plain load-modify-persist drops the other's field, and a
    /// dropped rotation revokes the daemon on its next restart. the lock spans the whole
    /// read-modify-write.
    pub fn update_locked(update: impl FnOnce(&mut Network)) -> Result<()> {
        let root = paths::state_dir()?;
        let lock_path = root.join("network.lock");
        let lock = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("open {}", lock_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;

            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("lock {}", lock_path.display()));
            }
        }
        let _held = lock;
        let Some(mut network) = Network::load()? else {
            bail!("no network.json — not a participant");
        };
        update(&mut network);
        network.persist()
    }
}

/// tailnet addresses are excluded: the participant already reaches the coordinator over the tailnet
/// via `coordinator_url`.
pub fn current_lan_ips() -> Vec<std::net::Ipv4Addr> {
    crate::netif::reachable_ipv4s()
        .into_iter()
        .filter(|addr| addr.kind == crate::netif::AddrKind::Lan)
        .map(|addr| addr.ip)
        .collect()
}

pub fn lan_header_value() -> Option<String> {
    const LAN_HEADER_TTL: Duration = Duration::from_secs(10);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<(std::time::Instant, Option<String>)>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        std::sync::Mutex::new((
            std::time::Instant::now()
                .checked_sub(LAN_HEADER_TTL)
                .unwrap_or_else(std::time::Instant::now),
            None,
        ))
    });
    if let Ok(guard) = cache.lock()
        && guard.0.elapsed() < LAN_HEADER_TTL
    {
        return guard.1.clone();
    }
    let ips = current_lan_ips();
    let value = (!ips.is_empty()).then(|| {
        ips.iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    });
    if let Ok(mut guard) = cache.lock() {
        *guard = (std::time::Instant::now(), value.clone());
    }
    value
}

/// at most 8 survive: a corrupt advertisement must not become a long probe list.
pub fn parse_lan_ips(value: &str) -> Vec<std::net::Ipv4Addr> {
    let mut kept = Vec::new();
    for part in value.split(',') {
        let Ok(ip) = part.trim().parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if kept.len() < 8 && !kept.contains(&ip) {
            kept.push(ip);
        }
    }
    kept
}

/// an empty advertisement never clears the cache: a stale route that might work beats no route.
pub fn note_coordinator_lan_advertisement(
    coordinator_url: &str,
    advertised: &[String],
) -> Result<bool> {
    let joined = advertised.join(",");
    let urls = lan_urls_for(coordinator_url, &parse_lan_ips(&joined));
    if urls.is_empty() {
        return Ok(false);
    }
    let current = Network::load()?
        .map(|network| network.coordinator_lan_urls)
        .unwrap_or_default();
    if current == urls {
        return Ok(false);
    }
    Network::update_locked(|network| {
        network.coordinator_lan_urls.clone_from(&urls);
    })?;
    Ok(true)
}

/// VM and container bridges hand every Mac the same private address, so such a route reaches this
/// machine's own daemon, which answers /health and then 401s the paired credential. filtered at
/// dial time, so a poisoned cache or join seed can never be dialed.
pub fn dialable_lan_urls(cached: &[String], own: &[std::net::Ipv4Addr]) -> Vec<String> {
    cached
        .iter()
        .filter(|url| {
            reqwest::Url::parse(url)
                .ok()
                .and_then(|url| url.host_str()?.parse::<std::net::Ipv4Addr>().ok())
                .is_none_or(|ip| !own.contains(&ip))
        })
        .cloned()
        .collect()
}

impl Network {
    pub fn coordinator_lan_routes(&self) -> Vec<String> {
        dialable_lan_urls(&self.coordinator_lan_urls, &current_lan_ips())
    }
}

/// when the invite URL is itself a LAN address, the participant provably shares the coordinator's
/// network, so it doubles as the first cached route.
pub fn seed_lan_urls(coordinator_url: &str) -> Vec<String> {
    let is_lan = reqwest::Url::parse(coordinator_url)
        .ok()
        .and_then(|url| url.host_str()?.parse::<std::net::Ipv4Addr>().ok())
        .and_then(crate::netif::classify)
        .is_some_and(|kind| kind == crate::netif::AddrKind::Lan);
    if is_lan {
        vec![coordinator_url.to_string()]
    } else {
        Vec::new()
    }
}

pub fn lan_urls_for(coordinator_url: &str, ips: &[std::net::Ipv4Addr]) -> Vec<String> {
    let mut urls = Vec::new();
    for ip in ips {
        let Ok(mut url) = reqwest::Url::parse(coordinator_url) else {
            return Vec::new();
        };
        if url.set_host(Some(&ip.to_string())).is_err() {
            continue;
        }
        url.set_path("");
        url.set_query(None);
        url.set_fragment(None);
        urls.push(url.as_str().trim_end_matches('/').to_string());
    }
    urls
}

/// lives at `peers/<machine-id>.json`; holds the pubkey and a hash of the current bearer, never the
/// bearer or private key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerRecord {
    pub machine_id: String,
    pub label: String,
    #[serde(default)]
    pub session_prefix: String,
    /// the signed `hello` is verified against this: the cryptographic identity anchor.
    pub pubkey: String,
    /// a `rotate` updates this; the prior token keeps working only until the peer presents the new
    /// one (`previous_token_hash`).
    pub token_hash: String,
    #[serde(default)]
    pub token_issued_at_ms: u64,
    /// a `rotate` frame lost to a disconnect must not lock the peer out for good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_token_hash: Option<String>,
    pub paired_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_enrollment: Option<Box<EncryptionEnrollmentRecordV1>>,
}

impl PeerRecord {
    pub fn rotate_token(&mut self, new_token: &str) -> Result<()> {
        if self.token_issued_at_ms != 0 || self.previous_token_hash.is_none() {
            self.previous_token_hash = Some(std::mem::take(&mut self.token_hash));
        }
        self.token_hash = sha256_hex(new_token.as_bytes());
        self.token_issued_at_ms = crate::session::now_ms();
        self.persist()
    }

    /// the current bearer confirms the rotation and retires the previous one; the previous one
    /// means the `rotate` never landed, so the token is marked stale and re-sent.
    pub fn settle_presented_token(&mut self, token: &str) -> Result<()> {
        let Some(previous) = &self.previous_token_hash else {
            return Ok(());
        };
        let presented = sha256_hex(token.as_bytes());
        if presented == self.token_hash {
            self.previous_token_hash = None;
        } else if &presented == previous {
            self.token_issued_at_ms = 0;
        } else {
            return Ok(());
        }
        self.persist()
    }

    fn token_is_stale(&self, now_ms: u64, rotate_after_ms: u64) -> bool {
        now_ms.saturating_sub(self.token_issued_at_ms) >= rotate_after_ms
    }

    pub fn persist(&self) -> Result<()> {
        let path = paths::peer_record_path(&self.machine_id)?;
        let json = serde_json::to_vec_pretty(self).context("serialize peer record")?;
        paths::atomic_write_private(&path, &json)
    }

    pub fn load(machine_id: &str) -> Result<Option<PeerRecord>> {
        let Some(mut record) = Self::load_stored(machine_id)? else {
            return Ok(None);
        };
        apply_configured_peer_label(
            &mut record,
            &crate::config_engine::runtime_global_engine()?.network,
        );
        Ok(Some(record))
    }

    fn load_stored(machine_id: &str) -> Result<Option<PeerRecord>> {
        let path = paths::peer_record_path(machine_id)?;
        crate::paths::read_json_opt(&path)
    }

    pub fn stored_token_is_stale(
        machine_id: &str,
        now_ms: u64,
        rotate_after_ms: u64,
    ) -> Result<Option<bool>> {
        Ok(Self::load_stored(machine_id)?
            .map(|record| record.token_is_stale(now_ms, rotate_after_ms)))
    }

    pub fn load_all() -> Result<Vec<PeerRecord>> {
        let dir = paths::peers_dir()?;
        let mut out = Vec::new();
        if !dir.exists() {
            return Ok(out);
        }
        let snapshot = crate::config_engine::runtime_global_snapshot()?;
        let default_network = NetworkSettings::default();
        let network = snapshot
            .engine
            .as_ref()
            .map_or(&default_network, |engine| &engine.value.network);
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            // only `<id>.json` is a peer record; siblings such as `<id>.cursor.json` (megabytes on
            // a hub) would be parsed on every call just to be rejected.
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name
                .strip_suffix(".json")
                .is_none_or(|stem| stem.contains('.'))
            {
                continue;
            }
            if let Ok(bytes) = fs::read(&path)
                && let Ok(mut rec) = serde_json::from_slice::<PeerRecord>(&bytes)
            {
                apply_configured_peer_label(&mut rec, network);
                out.push(rec);
            }
        }
        out.sort_by(|a, b| a.machine_id.cmp(&b.machine_id));
        Ok(out)
    }

    /// idempotent startup migration; existing config always wins.
    pub fn ensure_configured_labels() -> Result<()> {
        let peers = Self::load_all()?;
        if peers.is_empty() {
            return Ok(());
        }
        let engine = crate::config_engine::runtime_global_engine()?;
        let configured = &engine.network.peer_labels;
        let missing: Vec<_> = peers
            .into_iter()
            .filter(|peer| !configured.contains_key(&peer.machine_id))
            .map(|peer| (peer.machine_id, peer.label))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let engine_path = crate::paths::config_dir()?.join("engine.yaml");
        if crate::global_context::is_applied_target(&engine_path) {
            return crate::fleet::record_learned_member_labels(missing);
        }
        crate::config_engine::update_network(move |network| {
            for (machine_id, label) in missing {
                network.peer_labels.entry(machine_id).or_insert(label);
            }
            Ok(())
        })
    }

    pub fn revoke(machine_id: &str) -> Result<bool> {
        let rec = paths::peer_record_path(machine_id)?;
        let cursor = paths::peer_cursor_path(machine_id)?;
        let mut removed = false;
        if rec.exists() {
            fs::remove_file(&rec)?;
            removed = true;
        }
        let _ = fs::remove_file(&cursor);
        let _ = fs::remove_file(peer_cursor_journal_path(machine_id)?);
        let _ = paths::peer_shares_path(machine_id).and_then(|path| {
            fs::remove_file(&path)
                .or_else(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(error)
                    }
                })
                .map_err(anyhow::Error::from)
        });
        Ok(removed)
    }
}

fn apply_configured_peer_label(record: &mut PeerRecord, network: &NetworkSettings) {
    if let Some(label) = network.peer_labels.get(&record.machine_id) {
        record.label.clone_from(label);
    }
}

/// old peers omit this and use a machine-wide counter; new peers use the raw per-session
/// `events.jsonl` line seq.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FedEventSeqMode {
    #[default]
    LegacyMachine,
    RawEventLine,
}

fn is_default_event_seq_mode(mode: &FedEventSeqMode) -> bool {
    *mode == FedEventSeqMode::LegacyMachine
}

/// sent back in `hello`'s `resume_from`. moved cursors append to `peers/<id>.cursor.log` between
/// rewrites: rewriting the whole map each flush cost a busy coordinator ~11 MB of writes a minute.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeerCursors {
    #[serde(default)]
    pub event_seq_mode: FedEventSeqMode,
    #[serde(default)]
    pub sessions: HashMap<String, u64>,
    #[serde(skip)]
    changed: std::collections::HashSet<String>,
    #[serde(skip)]
    rewrite: bool,
    #[serde(skip)]
    journal_lines: usize,
}

pub enum CursorWrite {
    Rewrite(PeerCursors),
    Append(Vec<(String, u64)>),
}

fn peer_cursor_journal_path(machine_id: &str) -> Result<std::path::PathBuf> {
    Ok(paths::peer_cursor_path(machine_id)?.with_extension("log"))
}

impl PeerCursors {
    pub fn load(machine_id: &str) -> Result<PeerCursors> {
        let path = paths::peer_cursor_path(machine_id)?;
        let mut cursors: PeerCursors = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => PeerCursors::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let journal = peer_cursor_journal_path(machine_id)?;
        match fs::read_to_string(&journal) {
            Ok(text) => {
                for line in text.lines() {
                    cursors.journal_lines += 1;
                    // a torn final line costs re-delivery only.
                    let Some((session_id, seq)) = line.split_once('\t') else {
                        continue;
                    };
                    let Ok(seq) = seq.parse::<u64>() else {
                        continue;
                    };
                    let entry = cursors.sessions.entry(session_id.to_string()).or_insert(0);
                    *entry = (*entry).max(seq);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("reading {}", journal.display())),
        }
        Ok(cursors)
    }

    pub fn take_write(&mut self) -> Option<CursorWrite> {
        if self.rewrite || self.journal_lines + self.changed.len() > self.sessions.len().max(1024) {
            self.rewrite = false;
            self.changed.clear();
            self.journal_lines = 0;
            return Some(CursorWrite::Rewrite(self.clone()));
        }
        if self.changed.is_empty() {
            return None;
        }
        let rows: Vec<(String, u64)> = self
            .changed
            .drain()
            .map(|session_id| {
                let seq = self.sessions.get(&session_id).copied().unwrap_or(0);
                (session_id, seq)
            })
            .collect();
        self.journal_lines += rows.len();
        Some(CursorWrite::Append(rows))
    }

    pub fn persist(&self, machine_id: &str) -> Result<()> {
        // the journal goes first: a crash before the map lands costs re-delivery, while a journal
        // outliving a cleared map would skip events.
        let journal = peer_cursor_journal_path(machine_id)?;
        match fs::remove_file(&journal) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("remove {}", journal.display())),
        }
        let json = serde_json::to_vec(self).context("serialize peer cursors")?;
        paths::atomic_write_private(&paths::peer_cursor_path(machine_id)?, &json)
    }

    fn append(machine_id: &str, rows: &[(String, u64)]) -> Result<()> {
        use std::io::Write as _;
        let journal = peer_cursor_journal_path(machine_id)?;
        let mut text = String::new();
        for (session_id, seq) in rows {
            text.push_str(&format!("{session_id}\t{seq}\n"));
        }
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&journal)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .with_context(|| format!("append {}", journal.display()))
    }
}

/// the keypair's private half is never sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineSummary {
    pub id: String,
    pub label: String,
    pub hostname: String,
    pub pubkey: String,
    #[serde(default)]
    pub session_prefix: String,
    #[serde(default)]
    pub session_prefix_locked: bool,
    #[serde(
        default,
        rename = "team_machine_version",
        skip_serializing_if = "Option::is_none"
    )]
    pub team_machine_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<crate::machine::MachineLoad>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<crate::retention::RetentionReport>,
}

/// the same payload as `/api/endpoints` and `MachineAction::Endpoints`, so a participant cannot
/// advertise a broader set to the coordinator than to a paired phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineEndpointsV1 {
    pub version: u8,
    pub machine_id: String,
    pub name: String,
    pub urls: Vec<String>,
    pub tunnel_url: Option<String>,
    pub refreshed_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FleetEndpointRole {
    Coordinator,
    Participant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetMachineEndpointsV1 {
    pub machine_id: String,
    pub label: String,
    pub role: FleetEndpointRole,
    pub online: bool,
    pub urls: Vec<String>,
    pub tunnel_url: Option<String>,
    pub refreshed_at: u64,
    /// missing on a catalog pushed by an older coordinator; attach then keeps the relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_prefix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetEndpointsV1 {
    pub version: u8,
    pub refreshed_at: u64,
    pub coordinator_machine_id: String,
    pub machines: Vec<FleetMachineEndpointsV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectPeerView {
    pub machine_id: String,
    pub label: String,
    pub session_prefix: String,
    pub pubkey: String,
    pub token_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_token_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectPeerSnapshot {
    pub generation: u64,
    pub peers: Vec<DirectPeerView>,
}

impl DirectPeerSnapshot {
    pub fn load() -> Result<Self> {
        let path = paths::direct_peers_path()?;
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                generation: 0,
                peers: Vec::new(),
            }),
            Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn store(&self) -> Result<()> {
        let path = paths::direct_peers_path()?;
        let json = serde_json::to_vec_pretty(self).context("serialize direct peers")?;
        paths::atomic_write_private(&path, &json)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DirectDialSkip {
    pub generation: u64,
    pub machines: Vec<String>,
}

impl DirectDialSkip {
    pub fn load() -> Self {
        let Ok(path) = paths::direct_peer_skip_path() else {
            return Self::default();
        };
        let Ok(bytes) = fs::read(&path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn store(&self) -> Result<()> {
        let path = paths::direct_peer_skip_path()?;
        let json = serde_json::to_vec_pretty(self).context("serialize direct dial skip")?;
        paths::atomic_write_private(&path, &json)
    }

    pub fn denies(&self, generation: u64, machine_id: &str) -> bool {
        self.generation == generation && self.machines.iter().any(|id| id == machine_id)
    }

    pub fn deny(&mut self, generation: u64, machine_id: &str) {
        if self.generation != generation {
            self.generation = generation;
            self.machines.clear();
        }
        if !self.machines.iter().any(|id| id == machine_id) {
            self.machines.push(machine_id.to_string());
        }
    }
}

/// a miss stays a miss: this does not promote the sibling into `peers/`.
pub fn direct_peer_hello_ok(
    machine_id: &str,
    token: &str,
    signed_at_ms: u64,
    signature: &str,
) -> bool {
    let Ok(snapshot) = DirectPeerSnapshot::load() else {
        return false;
    };
    let Some(peer) = snapshot
        .peers
        .iter()
        .find(|peer| peer.machine_id == machine_id)
    else {
        return false;
    };
    hello_verdict(
        machine_id,
        token,
        signed_at_ms,
        signature,
        &peer.pubkey,
        &peer.token_hash,
        peer.previous_token_hash.as_deref(),
    )
    .is_ok()
}

enum HelloCheck {
    BadToken,
    BadSignature,
    StaleHello,
}

fn hello_verdict(
    machine_id: &str,
    token: &str,
    signed_at_ms: u64,
    signature: &str,
    pubkey: &str,
    token_hash: &str,
    previous_token_hash: Option<&str>,
) -> Result<(), HelloCheck> {
    let now = crate::session::now_ms();
    if now.abs_diff(signed_at_ms) > HELLO_SKEW_TOLERANCE_MS {
        return Err(HelloCheck::StaleHello);
    }
    let payload = hello_signing_payload(machine_id, token, signed_at_ms);
    if crate::machine::verify_signature(pubkey, &payload, signature).is_err() {
        return Err(HelloCheck::BadSignature);
    }
    let presented = sha256_hex(token.as_bytes());
    if presented != token_hash && previous_token_hash != Some(presented.as_str()) {
        return Err(HelloCheck::BadToken);
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FedClientMsg {
    /// `resume_from` is the participant's view of per-session last-seq; the coordinator may
    /// override it. `signature` is the base64 ed25519 signature of [`hello_signing_payload`],
    /// verified against the stored pubkey before the bearer is trusted.
    Hello {
        machine: Box<MachineSummary>,
        token: String,
        #[serde(default = "legacy_federation_protocol")]
        protocol_version: u32,
        #[serde(default = "legacy_federation_protocol")]
        protocol_min_supported: u32,
        /// bound into the signed payload; checked against the coordinator clock for skew.
        signed_at_ms: u64,
        signature: String,
        #[serde(default, skip_serializing_if = "is_default_event_seq_mode")]
        event_seq_mode: FedEventSeqMode,
        #[serde(default)]
        resume_from: HashMap<String, u64>,
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        share_digests: HashMap<String, String>,
    },
    /// announce-once per connection: a frame the coordinator drops or that dies in the pipe is not
    /// recovered here. [`FedClientMsg::SessionSync`] is what makes a peer's sessions eventually
    /// visible; this is the fast path.
    SessionStart {
        machine_id: String,
        session: Box<SessionRecord>,
    },
    /// full snapshot of live sessions, resent on a timer so a missed [`FedClientMsg::SessionStart`]
    /// heals. the coordinator uses it strictly to backfill sessions it is missing; a mirrored
    /// session is left alone, because the coordinator holds authoritative state the snapshot does
    /// not know (`mark_remote_session_exited` retires a mirror on a coordinator-driven stop, and
    /// inbound `Event` frames mutate mirrors), and overwriting would revive retired mirrors. sent
    /// on a timer, not on change: the loss happens on the coordinator, so the peer's own state
    /// looks unchanged.
    SessionSync {
        machine_id: String,
        sessions: Vec<SessionRecord>,
    },
    SessionExit {
        machine_id: String,
        session_id: String,
        code: i32,
    },
    Event {
        machine_id: String,
        session_id: String,
        seq: u64,
        event: Json,
    },
    Alert {
        machine_id: String,
        alert_id: String,
        request: crate::commands::alert::AlertRequest,
    },
    /// the server-only `source_path` never crosses the federation boundary.
    ShareSync {
        machine_id: String,
        shares: Vec<crate::share::ShareItem>,
    },
    /// a plugin row this machine published. an old coordinator drops this frame.
    PluginValue {
        row: Box<crate::sync::writer::PluginRow>,
    },
    /// the coordinator stores a replica under the same `item_id`; the origin waiter still polls its
    /// local row. an old coordinator drops this frame.
    InboxItem {
        machine_id: String,
        item: Box<crate::inbox::InboxItem>,
    },
    InboxAnswerAck {
        item_id: String,
    },
    InboxReadAck {
        item_id: String,
    },
    Ping {
        ts_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        load: Option<Box<crate::machine::MachineLoad>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retention: Option<Box<crate::retention::RetentionReport>>,
    },
    /// one fully formed `/ws` frame (term.state / term.output / term.history.chunk / term.resize /
    /// notice), already redacted and machine-stamped, addressed to exactly one attached coordinator
    /// client. an old coordinator drops it, which is the correct degradation.
    TermStream {
        client_id: String,
        session_id: String,
        frame: Json,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FedServerMsg {
    /// `resume_from` is the coordinator's authoritative cursor: the participant replays everything
    /// strictly after it.
    HelloAck {
        network_id: String,
        #[serde(default = "legacy_federation_protocol")]
        protocol_version: u32,
        #[serde(default = "legacy_federation_protocol")]
        protocol_min_supported: u32,
        #[serde(default)]
        resume_from: HashMap<String, u64>,
        /// missing from a coordinator that predates LAN advertisement; the participant then keeps
        /// using `coordinator_url`.
        #[serde(default)]
        coordinator_lan: Vec<String>,
    },
    /// the participant keeps its pending file until this arrives, so a socket loss cannot silently
    /// lose the one crash-loop notification.
    AlertAck {
        alert_id: String,
        delivered: bool,
    },
    InboxItemAck {
        item_id: String,
        delivered: bool,
    },
    InboxAnswer {
        item_id: String,
        answer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer_data: Option<serde_json::Value>,
        answered_at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// an old participant drops this frame, which degrades to the old behavior (origin stays
    /// unread).
    InboxRead {
        item_id: String,
        read_at_ms: u64,
    },
    AuthorizedCommand {
        actor: crate::authorization::Actor,
        session_id: String,
        request_id: String,
        command: FedCommand,
        /// stable identity of the logical command, unlike `request_id`, which is fresh per delivery
        /// attempt. the link flaps often enough that a lost `CommandAck` is routine, so the
        /// coordinator retries; the participant remembers applied ids and replays the original ack
        /// instead of re-injecting. empty from a pre-idempotency coordinator: the participant
        /// applies every delivery (at-least-once).
        #[serde(default)]
        command_id: String,
    },
    /// the participant pre-records the attempt under the spec's launch token and refuses a token it
    /// already recorded, so a lost reply never becomes a duplicate session. the session then
    /// announces itself via `SessionStart`.
    Spawn {
        request_id: String,
        spec: Box<SpawnSpec>,
    },
    /// ask which of the participant's sessions carries a launch token, so a coordinator whose
    /// `Spawn` reply was lost can tell whether it landed. only the starting machine can answer:
    /// federated session payloads are redacted on the way up. answers: the record (`session_id`
    /// plus `live`/`exit_reason`), `{"found": false, "settled_absent": true}`, `{"pending": true}`
    /// while resolving (keep asking, never retry), or `{"found": false, "failed": reason}` (retry
    /// is safe).
    SpawnLookup {
        request_id: String,
        launch_token: String,
        /// a missing attempt stays missing; reconcile leaves this false so a lost reply can still
        /// settle an attempt the target never recorded.
        #[serde(default)]
        read_only: bool,
    },
    AuthorizedLifecycle {
        actor: crate::authorization::Actor,
        request_id: String,
        session_id: String,
        action: LifecycleAction,
    },
    AuthorizedWorktreeAdopt {
        actor: crate::authorization::Actor,
        request_id: String,
        target: String,
    },
    AuthorizedWorktreeRelease {
        actor: crate::authorization::Actor,
        request_id: String,
        target: String,
    },
    AuthorizedDataRequest {
        actor: crate::authorization::Actor,
        request_id: String,
        session_id: String,
        kind: DataRequestKind,
        #[serde(default)]
        params: Json,
    },
    MachineRequest {
        actor: crate::authorization::Actor,
        request_id: String,
        action: MachineAction,
    },
    ContextDeploy {
        actor: crate::authorization::Actor,
        request_id: String,
        bundle: Box<crate::global_context::ContextBundle>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reviews: Vec<crate::global_context::ReviewedOverwrite>,
    },
    ContextPropose {
        actor: crate::authorization::Actor,
        request_id: String,
        proposal: Box<crate::global_context::ContextProposal>,
    },
    /// rides the authenticated federation channel so peer authorization caches receive additions
    /// and revocations without trusting Cloudflare or a possibly revoked phone.
    FleetMembership {
        signed: Box<crate::cloud_fleet::SignedFleetMembershipV1>,
    },
    /// sent only after the peer advertised v3; an older coordinator never sends it and the
    /// participant keeps an empty cache.
    FleetEndpoints {
        catalog: Box<FleetEndpointsV1>,
    },
    /// the raw bearer stays on the coordinator. an older participant drops this frame, leaving
    /// attach on the coordinator relay.
    DirectPeers {
        generation: u64,
        peers: Vec<DirectPeerView>,
    },
    /// its explicit shares plus every peer share, each stamped with its owning machine (v4, sent
    /// only after the peer advertised it). the participant files each item under its owning
    /// machine, so its share list stays complete while the link is up and degrades through the same
    /// grace window when it drops.
    ShareSnapshot {
        machine_id: String,
        shares: Vec<crate::share::ShareItem>,
    },
    FleetPolicies {
        summary: crate::fleet_policies::PolicySummary,
    },
    /// a plugin row another machine published. an old participant drops this frame.
    PluginValue {
        row: Box<crate::sync::writer::PluginRow>,
    },
    /// one terminal op from one coordinator-side `/ws` client, forwarded to the owner. the
    /// participant keeps a synthetic local client per `client_id`, so remote viewers get the local
    /// terminal semantics. frames flow back as [`FedClientMsg::TermStream`]. an old participant
    /// ignores it and mobile stays on its REST snapshot floor.
    AuthorizedTermCtl {
        actor: crate::authorization::Actor,
        client_id: String,
        session_id: String,
        term_op: FedTermOp,
    },
    CommandAck {
        request_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// a 4xx is a refusal that started nothing; anything else may have started the operation.
        /// an old owner omits it, read as unclassified.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_status: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// for `Send`, the owning daemon's [`crate::delivery::SendDelivery`], so the caller
        /// surfaces the real status instead of treating a transport write as delivery.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "answered_payload"
        )]
        payload: Option<Json>,
    },
    DataAck {
        request_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// only the owner can answer whether the session exists; this carries that answer instead
        /// of leaving the boundary to guess from prose.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<DataErrorCode>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "answered_payload"
        )]
        payload: Option<Json>,
    },
    ContextDeployAck {
        request_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        applied: Option<crate::global_context::AppliedState>,
    },
    ContextProposeAck {
        request_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal_id: Option<String>,
    },
    Kick {
        reason: String,
    },
    Rotate {
        new_token: String,
    },
    Pong {
        ts_ms: u64,
    },
}

/// `Send` remains the envelope type so older peers that do not know slash commands still inject the
/// text as a normal send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FedSendKind {
    Send,
    Command,
}

fn default_fed_send_kind() -> FedSendKind {
    FedSendKind::Send
}

fn is_default_fed_send_kind(kind: &FedSendKind) -> bool {
    *kind == FedSendKind::Send
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FedCommand {
    Send {
        text: String,
        #[serde(default = "default_enter")]
        enter: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_message_id: Option<String>,
        #[serde(
            default = "default_fed_send_kind",
            skip_serializing_if = "is_default_fed_send_kind"
        )]
        control_kind: FedSendKind,
        #[serde(default)]
        priority: crate::delivery::SendPriority,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bypass_attached_human: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold: Option<crate::delivery::SendHold>,
    },
    Answer {
        text: String,
        #[serde(default = "default_enter")]
        enter: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    Slug {
        name: String,
    },
    CompactAt {
        tokens: u64,
    },
    Throttle {
        #[serde(default)]
        interval_ms: Option<u64>,
        #[serde(default)]
        off: bool,
        #[serde(default)]
        flush: bool,
    },
    Pause {
        op: crate::pause::PauseOp,
    },
    Detach,
    Withdraw {
        client_message_id: String,
    },
    #[serde(rename = "term.input")]
    TermInput {
        bytes_b64: String,
    },
}

fn default_enter() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnSpec {
    #[serde(flatten)]
    pub launch: crate::commands::spawn::LaunchSpec,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub early_receipt: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_files: Vec<crate::commands::spawn_files::CarriedFile>,
    /// the real launch carries `carried_files` with bytes and ignores this; the preview carries
    /// this and refuses `carried_files`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_paths: Vec<String>,
    pub actor: crate::authorization::Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawner_id: Option<String>,
    /// attached by the routing daemon from the authenticated actor or the spawner's record, never
    /// from client input. absent from older senders, which keep deny-unknown on the target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privilege_origin: Option<crate::policy::PrivilegeOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt_session_id: Option<String>,
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_mode: Option<crate::config_engine::RunnerMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_capture_provider_raw: Option<bool>,
    #[serde(
        default,
        alias = "summarizer_disabled",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub sidecars_off: bool,
    #[serde(default)]
    pub finish_notice_muted: bool,
    #[serde(default)]
    pub lifecycle_managed: bool,
    /// values carry the `!cmd` indirection unresolved so a secret resolves on the machine that runs
    /// the harness.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
    /// the target enforces these after resolving its local recipe, in addition to its own machine
    /// policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_blocked_models: Vec<crate::policy::BlockedModelRule>,
    /// only a human actor bypasses on the target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_tier_rules: Vec<crate::policy::TierRule>,
    /// so the target applies the same relative documented-authority cap the source applied. absent
    /// from older callers, whose rules carry no cap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_tier_sizes: Vec<crate::policy::ModelSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_tier_caller_size: Option<usize>,
    /// the target moves a cwd under it onto its own home, so a spawn from `~/project` lands in the
    /// same project on a peer whose user home differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_home: Option<String>,
    /// the target maps it onto its own checkout of the same project; wins over the home-relative
    /// mapping when it resolves. absent from older callers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::projects::ProjectIdentity>,
    /// the caller sent its own implicit cwd (no `--cwd`). the target maps it by `project`, or onto
    /// its home when the caller cwd is outside a project and the mapped path is missing. an
    /// explicit `--cwd` keeps exact semantics and a missing directory fails loudly.
    #[serde(default)]
    pub cwd_implicit: bool,
    /// names a path on the target peer: validated literally, with no home-relative or project
    /// mapping. absent from older callers.
    #[serde(default)]
    pub exec_explicit_cwd: bool,
    /// base64, capped at 1 MiB; staged to a temp file the command's shell redirects stdin from.
    /// absent from older callers, which keep the EOF behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin_b64: Option<String>,
    #[serde(default)]
    pub pty_raw_output: bool,
    /// carried so a spawn resolves a task the spawner can see before lane sync pushes it. ignored
    /// when the target lane already holds the task; validated before use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_record: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_token: Option<String>,
}

impl std::ops::Deref for SpawnSpec {
    type Target = crate::commands::spawn::LaunchSpec;

    fn deref(&self) -> &Self::Target {
        &self.launch
    }
}

impl std::ops::DerefMut for SpawnSpec {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.launch
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LifecycleAction {
    Stop,
    /// a finished `tm exec` closes this way so a worker its command launched survives. a separate
    /// variant, not a field on `Stop`: an older owner drops the unknown frame instead of reading it
    /// as a cascading stop.
    StopPreservingChildren,
    /// so the owner's guard sees what the caller approved. a separate variant for the same reason;
    /// sent only when intent is present.
    StopWithIntent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        successor: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        orphan_ok: bool,
    },
    Interrupt,
    Respawn {
        body: Box<crate::commands::respawn::RespawnDaemonRequest>,
    },
    Continue {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Finish {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grace: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataErrorCode {
    SessionNotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataRequestKind {
    Context,
    /// the coordinator's peer mirror carries only live sessions, so this is how an ended remote
    /// session still resolves to a view.
    SessionView,
    /// used instead of the live-only peer mirror when a caller targets one machine's history.
    SessionList,
    /// raw transcripts never cross the link.
    Search,
    Drift,
    Usage,
    Accounts,
    Transcript,
    Turns,
    Output,
    Changes,
    /// a value `tm app secret --show` keeps on the owner; its answer skips redaction.
    Secret,
    SessionGit,
    Handoff,
    WorkflowCatalog,
    WorkflowStart,
    WorkflowStatus,
    SessionSettings,
    AgentAdopt,
    /// the coordinator has already validated the fleet parent chain before this reaches the owner.
    #[serde(rename = "move")]
    Reparent,
    MailSend,
    /// `params` carries the original filename and base64 bytes; the returned path is local to the
    /// owner.
    AttachmentUpload,
    Timeline,
    TranscriptDetail,
    ConversationExport,
    Diff,
    TerminalSnapshot,
    /// travels the same lane as the spawn it previews, so a dry-run reaches every peer a real
    /// launch can.
    SpawnPreview,
    /// the finish backstop asks every machine this so an idle session really waiting on slow work
    /// elsewhere is never marked finished. read-only, one boolean out.
    WaitsOpen,
    ShareBrowse,
    ShareView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FedTermOp {
    Attach {
        cols: u16,
        rows: u16,
        #[serde(default)]
        history: bool,
        #[serde(default)]
        focus: bool,
    },
    History {
        until_offset: u64,
        #[serde(default)]
        max_bytes: u64,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Viewport {
        cols: u16,
        rows: u16,
        #[serde(default)]
        focus: bool,
    },
    Focus,
    Input {
        stream_id: String,
        input_seq: u64,
        bytes_b64: String,
    },
    Detach,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MachineAction {
    Version,
    RestartDaemon,
    /// installs the latest published release of the channel the machine is on, then restarts it.
    InstallRelease,
    InstallBinaryUpdate {
        transfer_id: String,
        sha256: String,
        bytes: u64,
        git_sha: String,
        runtime_sha256: String,
        runtime_bytes: u64,
    },
    /// account status is per-machine state, so a change on one box stays in force on every other
    /// until something carries it across.
    SetAccountStatus {
        provider: Option<String>,
        account: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default)]
        all: bool,
        issued_at_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disabled_agents: Option<Vec<String>>,
    },
    RecordQuotaRefusal {
        provider: String,
        account: String,
        refusal: crate::accounts::QuotaRefusal,
    },
    SyncRunnerBalance {
        #[serde(flatten)]
        quota: Box<crate::accounts::QuotaState>,
    },
    /// the coordinator runs one with every peer that connects, so a machine offline during a fleet
    /// pause still converges.
    SyncAccountPauses {
        decisions: Vec<crate::accounts::PauseDecision>,
    },
    CodexRefresh {
        request: Box<crate::codex_refresh::RefreshRequest>,
    },
    RecordAccountMeasurement {
        provider: String,
        account: String,
        // boxed so the snapshot does not make it the largest variant.
        snapshot: Box<crate::accounts::AccountStatusSnapshot>,
    },
    /// lets the coordinator mirror peer checkouts into Zero even while the peer has no live
    /// sessions.
    Inventory {
        /// digest of the agent catalogs the coordinator already holds. an owner whose catalogs
        /// still hash to it leaves them out (~700 KB pulled every 30s per peer). absent (an older
        /// coordinator) gets them always.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known_catalogs_digest: Option<String>,
    },
    /// v3 coordinators send this only to peers that advertised v3.
    Endpoints,
    ConfigStatus {
        cwd: Option<String>,
        path: Option<String>,
    },
    Runners {
        cwd: Option<String>,
    },
    Agents {
        cwd: Option<String>,
    },
    AttachmentRead {
        attachment_id: String,
    },
    TaskSlotPreview {
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        release_series: Vec<String>,
    },
    /// the coordinator's deployment record says only what it believes it sent, so a peer never
    /// deployed to, rolled back or locally edited is invisible without asking the peer.
    ContextState,
    ContextProposal {
        target: String,
    },
    SessionMove {
        action: crate::session_move::SessionMoveAction,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerUpdateArtifact {
    Binary,
    Runtime,
}

#[derive(Debug, Clone)]
pub struct PairToken {
    pub joined: tokio::sync::watch::Sender<Option<String>>,
    used: bool,
    pub token: String,
    pub label: String,
    pub expires_at_ms: u64,
}

impl PairToken {
    pub fn mint(label: String, ttl: Duration) -> PairToken {
        let now = crate::session::now_ms();
        PairToken {
            joined: tokio::sync::watch::channel(None).0,
            used: false,
            token: random_hex(24),
            label,
            expires_at_ms: now.saturating_add(ttl.as_millis().try_into().unwrap_or(u64::MAX)),
        }
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PairRequestBody {
    pub machine_id: String,
    pub label: String,
    #[serde(default)]
    pub session_prefix: String,
    #[serde(default)]
    pub session_prefix_locked: bool,
    pub pubkey: String,
    pub encryption_enrollment: EncryptionEnrollmentRequestV1,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PairResponseBody {
    pub network_id: String,
    pub machine_token: String,
    pub trust_fingerprint: String,
    pub session_prefix: String,
    pub encryption_enrollment: EncryptionEnrollmentRecordV1,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EncryptionEnrollmentState {
    Pending,
    Active,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct EncryptionEnrollmentRequestV1 {
    pub version: u8,
    pub algorithm: crate::machine::EncryptionKeyAlgorithm,
    pub network_id: String,
    pub public_key: String,
    pub pairing_challenge: String,
    pub identity_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct EncryptionEnrollmentRecordV1 {
    pub version: u8,
    pub request_id: String,
    pub algorithm: crate::machine::EncryptionKeyAlgorithm,
    pub public_key: String,
    pub current_epoch: Option<u64>,
    pub state: EncryptionEnrollmentState,
    pub pairing_challenge: String,
    pub identity_signature: String,
}

impl EncryptionEnrollmentRequestV1 {
    pub fn verify(
        &self,
        expected_network_id: &str,
        expected_machine_id: &str,
        pairing_token: &str,
        identity_public_key: &str,
    ) -> Result<()> {
        if self.version != ENCRYPTION_ENROLLMENT_VERSION {
            bail!("unsupported encryption enrollment version {}", self.version);
        }
        if self.network_id != expected_network_id {
            bail!("encryption enrollment network does not match coordinator");
        }
        validate_x25519_public_key(&self.public_key)?;
        let expected_challenge = pairing_challenge_v1(pairing_token);
        if self.pairing_challenge != expected_challenge {
            bail!("encryption enrollment pairing challenge does not match invite");
        }
        let transcript = pairing_transcript_hash_v1(
            &self.network_id,
            expected_machine_id,
            &self.public_key,
            &self.pairing_challenge,
        );
        crate::machine::verify_signature(identity_public_key, &transcript, &self.identity_signature)
            .context("verify encryption enrollment identity binding")
    }

    pub fn into_pending_record(self, request_id: String) -> EncryptionEnrollmentRecordV1 {
        EncryptionEnrollmentRecordV1 {
            version: self.version,
            request_id,
            algorithm: self.algorithm,
            public_key: self.public_key,
            current_epoch: None,
            state: EncryptionEnrollmentState::Pending,
            pairing_challenge: self.pairing_challenge,
            identity_signature: self.identity_signature,
        }
    }
}

impl EncryptionEnrollmentRecordV1 {
    pub fn matches_request(&self, request: &EncryptionEnrollmentRequestV1) -> bool {
        self.version == request.version
            && self.algorithm == request.algorithm
            && self.public_key == request.public_key
            && self.pairing_challenge == request.pairing_challenge
            && self.identity_signature == request.identity_signature
            && !self.request_id.is_empty()
    }
}

pub fn pairing_challenge_v1(pairing_token: &str) -> String {
    URL_SAFE_NO_PAD.encode(
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, pairing_token.as_bytes()).as_ref(),
    )
}

pub fn pairing_transcript_hash_v1(
    network_id: &str,
    machine_id: &str,
    encryption_public_key: &str,
    pairing_challenge: &str,
) -> [u8; 32] {
    const DOMAIN: &[u8] = b"team-machine-encryption-enrollment-v1";
    let mut transcript = Vec::new();
    for field in [
        DOMAIN,
        network_id.as_bytes(),
        machine_id.as_bytes(),
        encryption_public_key.as_bytes(),
        pairing_challenge.as_bytes(),
    ] {
        transcript.extend_from_slice(&(field.len() as u32).to_be_bytes());
        transcript.extend_from_slice(field);
    }
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &transcript)
        .as_ref()
        .try_into()
        .expect("SHA-256 digest length")
}

fn validate_x25519_public_key(public_key: &str) -> Result<()> {
    let bytes = URL_SAFE_NO_PAD
        .decode(public_key)
        .context("decode X25519 public key")?;
    if bytes.len() != 32 {
        bail!("X25519 public key must be 32 bytes");
    }
    if bytes.iter().all(|byte| *byte == 0) {
        bail!("X25519 public key must not be all zero");
    }
    if URL_SAFE_NO_PAD.encode(&bytes) != public_key {
        bail!("X25519 public key must use canonical unpadded base64url");
    }
    Ok(())
}

pub fn random_hex(bytes: usize) -> String {
    let mut out = String::with_capacity(bytes * 2);
    for _ in 0..bytes {
        let b: u8 = rand::random();
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// used to store a token hash on the coordinator (never the plaintext) and to derive the trust
/// fingerprint.
pub fn sha256_hex(input: &[u8]) -> String {
    crate::crypto::sha256_hex(input)
}

pub fn native_target_os() -> &'static str {
    std::env::consts::OS
}

pub fn native_target_arch() -> &'static str {
    std::env::consts::ARCH
}

/// an unknown format returns `None`; the target comparison refuses unknown rather than authorizing
/// it.
pub fn executable_target_os(bytes: &[u8]) -> Option<&'static str> {
    let magic = bytes.get(..4)?;
    if magic == [0x7f, b'E', b'L', b'F'] {
        return Some("linux");
    }
    if matches!(
        magic,
        [0xfe, 0xed, 0xfa, 0xce]
            | [0xfe, 0xed, 0xfa, 0xcf]
            | [0xce, 0xfa, 0xed, 0xfe]
            | [0xcf, 0xfa, 0xed, 0xfe]
            | [0xca, 0xfe, 0xba, 0xbe]
            | [0xca, 0xfe, 0xba, 0xbf]
            | [0xbe, 0xba, 0xfe, 0xca]
    ) {
        return Some("macos");
    }
    None
}

/// currently ELF only, via `e_machine`. Mach-O reports `None`: its arch stays with the receiver's
/// `lipo` check, which covers fat binaries; the comparison tolerates that one unknown.
pub fn executable_target_arch(bytes: &[u8]) -> Option<&'static str> {
    if bytes.get(..4)? != [0x7f, b'E', b'L', b'F'] {
        return None;
    }
    let machine = match bytes.get(5) {
        Some(1) => u16::from_le_bytes(bytes.get(18..20)?.try_into().ok()?),
        Some(2) => u16::from_be_bytes(bytes.get(18..20)?.try_into().ok()?),
        _ => return None,
    };
    match machine {
        62 => Some("x86_64"),
        183 => Some("aarch64"),
        _ => None,
    }
}

/// the peer must be fully known: a peer that predates target advertisement reports neither field
/// and its receiver predates the executable check too, so unknown peer identity refuses. the one
/// tolerated unknown is a Mach-O candidate's arch, which the receiver's `lipo` check verifies
/// before anything executes.
pub fn peer_target_refusal(
    peer_os: Option<&str>,
    peer_arch: Option<&str>,
    candidate_os: Option<&str>,
    candidate_arch: Option<&str>,
) -> Option<String> {
    let (Some(peer_os), Some(peer_arch), Some(candidate_os)) = (peer_os, peer_arch, candidate_os)
    else {
        return Some(unknown_target_refusal(
            peer_os,
            peer_arch,
            candidate_os,
            candidate_arch,
        ));
    };
    if peer_os != candidate_os {
        return Some(format!(
            "needs a {peer_os}/{peer_arch} artifact; the candidate was built for {candidate_os}{}",
            candidate_arch.map_or_else(String::new, |arch| format!("/{arch}")),
        ));
    }
    match candidate_arch {
        Some(arch) if arch == peer_arch => None,
        Some(arch) => Some(format!(
            "needs a {peer_os}/{peer_arch} artifact; the candidate was built for {candidate_os}/{arch}"
        )),
        None if candidate_os == "macos" => None,
        None => Some(unknown_target_refusal(
            Some(peer_os),
            Some(peer_arch),
            Some(candidate_os),
            None,
        )),
    }
}

fn unknown_target_refusal(
    peer_os: Option<&str>,
    peer_arch: Option<&str>,
    candidate_os: Option<&str>,
    candidate_arch: Option<&str>,
) -> String {
    let peer = match (peer_os, peer_arch) {
        (Some(os), Some(arch)) => format!("{os}/{arch}"),
        _ => "unknown".to_string(),
    };
    let candidate = match (candidate_os, candidate_arch) {
        (Some(os), Some(arch)) => format!("{os}/{arch}"),
        (Some(os), None) => os.to_string(),
        _ => "unknown".to_string(),
    };
    format!(
        "cannot authorize the candidate: native identity is unknown (peer target {peer}, candidate {candidate})"
    )
}

/// caps concurrent idempotent remote reads per (session, kind) to avoid starving the HTTP pool
pub(crate) const MAX_INFLIGHT_REMOTE_DATA_PER_SESSION: u32 = 4;

/// holds an outbound channel to the peer's `/federation` WS, the mirrored remote sessions, and
/// liveness. `event` frames from the peer are forwarded into the coordinator's broadcast bus.
pub struct PeerFanout {
    pub machine_id: String,
    pub session_prefix: String,
    label: String,
    pub team_machine_version: Option<String>,
    pub outbound: tokio::sync::mpsc::Sender<FedServerMsg>,
    /// a full bulk queue must not delay stop/move/spawn/command/lifecycle, or a remote stop hangs
    /// while the owner never saw it.
    pub control: tokio::sync::mpsc::Sender<FedServerMsg>,
    pub sessions: RwLock<HashMap<String, SessionRecord>>,
    pub shares: RwLock<HashMap<String, crate::share::ShareItem>>,
    pub cursors: Mutex<PeerCursors>,
    pub last_seen_ms: std::sync::atomic::AtomicU64,
    pub load: std::sync::Mutex<Option<crate::machine::MachineLoad>>,
    pub retention: std::sync::Mutex<Option<crate::retention::RetentionReport>>,
    pub event_seq_mode: FedEventSeqMode,
    protocol_version: std::sync::atomic::AtomicU32,
    pub pending: Mutex<HashMap<String, tokio::sync::oneshot::Sender<FedServerMsg>>>,
    connected: std::sync::atomic::AtomicBool,
    /// until a full `SessionSync` arrives, `sessions` holds only what came since the reconnect, so
    /// missing rows are not evidence those sessions ended.
    synced: std::sync::atomic::AtomicBool,
    /// the owner refuses reads past its per-key limit, and a refused census drops that machine's
    /// sessions from the list, so callers past the limit wait here instead.
    pub census: tokio::sync::Semaphore,
}

#[derive(Debug, Clone, Default)]
pub struct PeerHealth {
    pub load: Option<crate::machine::MachineLoad>,
    pub retention: Option<crate::retention::RetentionReport>,
}

impl PeerFanout {
    #[cfg(test)]
    pub fn new(
        machine_id: String,
        session_prefix: String,
        label: String,
        team_machine_version: Option<String>,
        health: PeerHealth,
        event_seq_mode: FedEventSeqMode,
        outbound: tokio::sync::mpsc::Sender<FedServerMsg>,
    ) -> Self {
        let (control, _) = tokio::sync::mpsc::channel(16);
        Self::with_lanes(
            machine_id,
            session_prefix,
            label,
            team_machine_version,
            health,
            event_seq_mode,
            outbound,
            control,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_lanes(
        machine_id: String,
        session_prefix: String,
        label: String,
        team_machine_version: Option<String>,
        health: PeerHealth,
        event_seq_mode: FedEventSeqMode,
        outbound: tokio::sync::mpsc::Sender<FedServerMsg>,
        control: tokio::sync::mpsc::Sender<FedServerMsg>,
    ) -> Self {
        let mut cursors = PeerCursors::load(&machine_id).unwrap_or_default();
        if event_seq_mode == FedEventSeqMode::RawEventLine
            && cursors.event_seq_mode != FedEventSeqMode::RawEventLine
        {
            cursors.sessions.clear();
            cursors.event_seq_mode = FedEventSeqMode::RawEventLine;
            cursors.rewrite = true;
        }
        PeerFanout {
            machine_id: machine_id.clone(),
            session_prefix,
            label,
            team_machine_version,
            outbound,
            control,
            sessions: RwLock::new(HashMap::new()),
            shares: RwLock::new(HashMap::new()),
            cursors: Mutex::new(cursors),
            last_seen_ms: std::sync::atomic::AtomicU64::new(crate::session::now_ms()),
            load: std::sync::Mutex::new(health.load),
            retention: std::sync::Mutex::new(health.retention),
            event_seq_mode,
            protocol_version: std::sync::atomic::AtomicU32::new(FEDERATION_PROTOCOL_LEGACY),
            pending: Mutex::new(HashMap::new()),
            connected: std::sync::atomic::AtomicBool::new(true),
            synced: std::sync::atomic::AtomicBool::new(false),
            census: tokio::sync::Semaphore::new(MAX_INFLIGHT_REMOTE_DATA_PER_SESSION as usize),
        }
    }

    pub fn mark_synced(&self) {
        self.synced.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_synced(&self) -> bool {
        self.synced.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn is_online(&self) -> bool {
        if !self.connected.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let last = self.last_seen_ms.load(std::sync::atomic::Ordering::SeqCst);
        crate::session::now_ms().saturating_sub(last) < PEER_OFFLINE_MS
    }

    pub async fn register_pending(
        &self,
        request_id: String,
        ack: tokio::sync::oneshot::Sender<FedServerMsg>,
    ) -> bool {
        let mut pending = self.pending.lock().await;
        if !self.connected.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        pending.insert(request_id, ack);
        true
    }

    pub async fn close_connection(&self) {
        self.connected
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.pending.lock().await.clear();
    }

    pub fn touch(&self) {
        self.last_seen_ms.store(
            crate::session::now_ms(),
            std::sync::atomic::Ordering::SeqCst,
        );
    }

    pub fn set_protocol_version(&self, protocol_version: u32) {
        self.protocol_version
            .store(protocol_version, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn supports_fleet_endpoints(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_FLEET_ENDPOINTS
    }

    pub fn supports_share_snapshot(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_SHARE_SNAPSHOT
    }

    pub fn supports_session_census(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_SESSION_CENSUS
    }

    pub fn supports_install_release(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_INSTALL_RELEASE
    }

    pub fn supports_task_slot_preview(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_TASK_SLOT_PREVIEW
    }

    pub fn supports_fleet_accounts(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_FLEET_ACCOUNTS
    }

    pub fn supports_paged_history(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_PAGED_HISTORY
    }

    pub fn supports_held_send(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_HELD_SEND
    }

    pub fn supports_fleet_policies(&self) -> bool {
        self.protocol_version
            .load(std::sync::atomic::Ordering::SeqCst)
            >= FEDERATION_PROTOCOL_FLEET_POLICIES
    }

    /// true when the reported window summary changed, so the coordinator invalidates its cached
    /// placement snapshot.
    pub fn set_load(&self, load: Option<crate::machine::MachineLoad>) -> bool {
        let Ok(mut latest) = self.load.lock() else {
            return false;
        };
        let windows_changed = latest.as_ref().and_then(|existing| existing.windows)
            != load.as_ref().and_then(|incoming| incoming.windows);
        *latest = load;
        windows_changed
    }

    pub fn load_snapshot(&self) -> Option<crate::machine::MachineLoad> {
        self.load.lock().ok().and_then(|latest| latest.clone())
    }

    pub fn set_retention_report(&self, report: Option<crate::retention::RetentionReport>) -> bool {
        let Ok(mut latest) = self.retention.lock() else {
            return false;
        };
        if *latest == report {
            return false;
        }
        *latest = report;
        true
    }

    pub fn retention_report(&self) -> Option<crate::retention::RetentionReport> {
        self.retention.lock().ok().and_then(|latest| latest.clone())
    }

    pub fn label(&self) -> String {
        self.label.clone()
    }

    /// in memory; [`Self::flush_cursors`] makes it durable. replay is idempotent per (session,
    /// seq), so batching costs a little re-delivery after a hard crash.
    pub async fn note_seq(&self, session_id: &str, seq: u64) {
        let mut guard = self.cursors.lock().await;
        let cursors = &mut *guard;
        if cursors.event_seq_mode != self.event_seq_mode {
            cursors.event_seq_mode = self.event_seq_mode;
            cursors.rewrite = true;
        }
        let entry = cursors.sessions.entry(session_id.to_string()).or_insert(0);
        if seq > *entry {
            *entry = seq;
            cursors.changed.insert(session_id.to_string());
        }
    }

    pub async fn flush_cursors(&self) {
        let Some(write) = self.cursors.lock().await.take_write() else {
            return;
        };
        let machine_id = self.machine_id.clone();
        let persisted = tokio::task::spawn_blocking(move || match write {
            CursorWrite::Rewrite(cursors) => cursors.persist(&machine_id),
            CursorWrite::Append(rows) => PeerCursors::append(&machine_id, &rows),
        })
        .await;
        if !matches!(persisted, Ok(Ok(()))) {
            // a lost cursor only costs re-delivery, but a busy disk is no reason to drop it: the
            // next flush rewrites the whole map.
            self.cursors.lock().await.rewrite = true;
        }
    }
}

/// a link carrying more than [`RX_REPORT_MIN_BYTES`] in a window logs one line naming its heaviest
/// ops.
pub const RX_REPORT_WINDOW: Duration = Duration::from_secs(60);
pub const RX_REPORT_MIN_BYTES: u64 = 1_000_000;

#[derive(Default)]
pub struct RxTally {
    window_started_ms: u64,
    total: u64,
    by_op: HashMap<String, (u64, u64)>,
}

impl RxTally {
    pub fn note(&mut self, frame: &str, now_ms: u64) -> Option<String> {
        self.note_sized(frame_op(frame), frame.len() as u64, now_ms)
    }

    pub fn note_sized(&mut self, key: &str, bytes: u64, now_ms: u64) -> Option<String> {
        if self.window_started_ms == 0 {
            self.window_started_ms = now_ms;
        }
        let entry = self.by_op.entry(key.to_string()).or_default();
        entry.0 += bytes;
        entry.1 += 1;
        self.total += bytes;
        let elapsed_ms = now_ms.saturating_sub(self.window_started_ms);
        if elapsed_ms < RX_REPORT_WINDOW.as_millis() as u64 {
            return None;
        }
        let finished = std::mem::take(self);
        self.window_started_ms = now_ms;
        if finished.total < RX_REPORT_MIN_BYTES {
            return None;
        }
        let mut ops: Vec<_> = finished.by_op.into_iter().collect();
        ops.sort_by_key(|a| std::cmp::Reverse(a.1.0));
        let top = ops
            .iter()
            .take(4)
            .map(|(op, (bytes, frames))| format!("{op}={bytes}B/{frames}"))
            .collect::<Vec<_>>()
            .join(" ");
        Some(format!(
            "{} bytes in {}s: {top}",
            finished.total,
            elapsed_ms / 1000
        ))
    }
}

/// serde writes the internal tag first, so this reads only the frame's head.
fn frame_op(frame: &str) -> &str {
    let head = &frame[..frame.floor_char_boundary(64)];
    head.find("\"op\":\"")
        .map(|start| &head[start + 6..])
        .and_then(|rest| rest.find('"').map(|end| &rest[..end]))
        .unwrap_or("unknown")
}

pub fn is_peer_ack(frame: &str) -> bool {
    #[derive(Deserialize)]
    struct Envelope {
        op: PeerOp,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum PeerOp {
        CommandAck,
        DataAck,
        ContextDeployAck,
        ContextProposeAck,
        #[serde(other)]
        Client,
    }

    serde_json::from_str::<Envelope>(frame)
        .is_ok_and(|envelope| !matches!(envelope.op, PeerOp::Client))
}

/// generous enough that a `ping` every 15s keeps it alive.
pub const PEER_OFFLINE_MS: u64 = 45_000;

pub(crate) const MAX_PEER_TOKEN_AGE_MS: u64 = 12 * 60 * 60 * 1_000;

pub const HELLO_SKEW_TOLERANCE_MS: u64 = 5 * 60 * 1_000;

pub const MACHINE_ID_HEADER: &str = "x-team-machine-machine-id";
pub const MACHINE_TOKEN_HEADER: &str = "x-team-machine-machine-token";
pub const MACHINE_SIGNED_AT_HEADER: &str = "x-team-machine-machine-signed-at";
pub const MACHINE_SIGNATURE_HEADER: &str = "x-team-machine-machine-signature";
/// sent on paired-machine REST responses so a participant on the same network can route direct
/// instead of through the tailnet.
pub const COORDINATOR_LAN_HEADER: &str = "x-team-machine-coordinator-lan";
/// a live LAN answers in milliseconds; anything slower is a stale cache entry and must fail fast to
/// the tailnet URL.
pub const LAN_ROUTE_PROBE_TIMEOUT: Duration = Duration::from_millis(300);
pub const LAN_DIAL_TIMEOUT: Duration = Duration::from_millis(500);

/// binding the machine id, the presented token and a timestamp means a captured signature cannot be
/// replayed against a different identity, a rotated token or a stale clock window.
pub fn hello_signing_payload(machine_id: &str, token: &str, signed_at_ms: u64) -> Vec<u8> {
    format!("team-machine-federation-hello\n{machine_id}\n{token}\n{signed_at_ms}").into_bytes()
}

pub type PeerRegistry = Arc<RwLock<HashMap<String, Arc<PeerFanout>>>>;

pub enum HelloAuth {
    Ok(PeerRecord),
    Unknown,
    BadToken,
    BadSignature,
    StaleHello,
}

impl HelloAuth {
    pub fn reject_reason(&self) -> &'static str {
        match self {
            HelloAuth::Ok(_) => "ok",
            HelloAuth::Unknown => "unknown machine — not paired or revoked",
            HelloAuth::BadToken => "invalid or rotated-out token",
            HelloAuth::BadSignature => "hello signature verification failed",
            HelloAuth::StaleHello => "hello timestamp outside the accepted window",
        }
    }
}

/// authenticate a signed `hello`. in order: the machine is a paired peer; `signed_at_ms` is within
/// [`HELLO_SKEW_TOLERANCE_MS`]; the signature verifies against the peer's stored pubkey over
/// [`hello_signing_payload`]; the bearer hashes to the stored `token_hash`. the pubkey carried
/// inside the frame is deliberately ignored, so a peer cannot re-key itself.
pub fn authenticate_hello(
    machine_id: &str,
    token: &str,
    signed_at_ms: u64,
    signature: &str,
) -> HelloAuth {
    let Some(peer) = PeerRecord::load(machine_id).ok().flatten() else {
        return HelloAuth::Unknown;
    };
    match hello_verdict(
        machine_id,
        token,
        signed_at_ms,
        signature,
        &peer.pubkey,
        &peer.token_hash,
        peer.previous_token_hash.as_deref(),
    ) {
        Ok(()) => HelloAuth::Ok(peer),
        Err(HelloCheck::BadToken) => HelloAuth::BadToken,
        Err(HelloCheck::BadSignature) => HelloAuth::BadSignature,
        Err(HelloCheck::StaleHello) => HelloAuth::StaleHello,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedEvent {
    pub seq: u64,
    pub session_id: String,
    pub event: Json,
}

/// events land here whenever the client cannot reach the coordinator and drain in session/seq order
/// on reconnect.
pub struct OfflineQueue;

impl OfflineQueue {
    fn event_path(dir: &std::path::Path, session_id: &str, seq: u64) -> std::path::PathBuf {
        let safe_session_id = session_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect::<String>();
        dir.join(format!("{safe_session_id}-{seq:020}.json"))
    }

    pub fn push(ev: &QueuedEvent) -> Result<()> {
        let dir = paths::federation_queue_dir()?;
        let path = Self::event_path(&dir, &ev.session_id, ev.seq);
        let json = serde_json::to_vec(ev).context("serialize queued event")?;
        fs::write(&path, json).with_context(|| format!("write {}", path.display()))?;
        Ok(())
    }

    pub fn drain_all() -> Result<Vec<QueuedEvent>> {
        let dir = paths::federation_queue_dir()?;
        let mut entries: Vec<_> = fs::read_dir(&dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        entries.sort();
        let mut out = Vec::new();
        for path in entries {
            if let Ok(bytes) = fs::read(&path)
                && let Ok(ev) = serde_json::from_slice::<QueuedEvent>(&bytes)
            {
                out.push(ev);
            }
        }
        Ok(out)
    }

    pub fn ack(session_id: &str, seq: u64) -> Result<()> {
        let dir = paths::federation_queue_dir()?;
        let paths = [
            Self::event_path(&dir, session_id, seq),
            dir.join(format!("{seq:020}.json")),
        ];
        for path in paths {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
            }
        }
        Ok(())
    }

    pub fn depth() -> Result<usize> {
        let dir = paths::federation_queue_dir()?;
        Ok(fs::read_dir(&dir)?
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
            .count())
    }
}

/// a coordinator restart is back within seconds, so the first half minute keeps dialing every few
/// seconds, then every 10s: a refused dial costs nothing, while a longer step leaves every peer
/// offline well after a slow coordinator boot.
pub struct Backoff {
    step: usize,
}

impl Backoff {
    pub fn new() -> Self {
        Backoff { step: 0 }
    }

    pub fn next(&mut self) -> Duration {
        const SCHEDULE: [u64; 8] = [1, 2, 2, 3, 3, 5, 5, 10];
        let secs = SCHEDULE[self.step.min(SCHEDULE.len() - 1)];
        if self.step < SCHEDULE.len() - 1 {
            self.step += 1;
        }
        Duration::from_secs(secs)
    }

    pub fn reset(&mut self) {
        self.step = 0;
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff::new()
    }
}

/// never persisted: a coordinator restart invalidates pending invites.
#[derive(Clone, Default)]
pub struct PairTokenStore {
    inner: Arc<Mutex<HashMap<String, PairToken>>>,
}

impl PairTokenStore {
    pub fn new() -> Self {
        PairTokenStore::default()
    }

    pub async fn mint(&self, label: String, ttl: Duration) -> PairToken {
        let token = PairToken::mint(label, ttl);
        let mut entries = self.inner.lock().await;
        let now = crate::session::now_ms();
        entries.retain(|_, value| !value.is_expired(now));
        entries.insert(token.token.clone(), token.clone());
        token
    }

    pub async fn invitation(&self, token: &str, cancel: bool) -> Option<PairToken> {
        let mut entries = self.inner.lock().await;
        if cancel {
            entries.remove(token)
        } else {
            entries.get(token).cloned()
        }
    }

    pub async fn consume(&self, token: &str) -> Option<PairToken> {
        let now = crate::session::now_ms();
        let mut guard = self.inner.lock().await;
        guard.retain(|_, t| !t.is_expired(now));
        let entry = guard.get_mut(token).filter(|entry| !entry.used)?;
        entry.used = true;
        Some(entry.clone())
    }
}

/// a present `null` is the owner's answer (a session with no final output), so it decodes as
/// `Some(Null)`; plain `Option<Json>` folds it into absent and read every null answer as malformed.
fn answered_payload<'de, D>(deserializer: D) -> Result<Option<Json>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Json::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {

    #[test]
    fn federation_messages_keep_scoped_proofs_and_legacy_wire_shapes() {
        {
            for (peer_os, peer_arch, candidate_os, candidate_arch) in [
                (
                    Some("linux"),
                    Some("x86_64"),
                    Some("macos"),
                    Some("aarch64"),
                ),
                (
                    Some("linux"),
                    Some("aarch64"),
                    Some("linux"),
                    Some("x86_64"),
                ),
                (None, None, Some("linux"), Some("x86_64")),
                (Some("linux"), None, Some("linux"), Some("x86_64")),
                (None, None, None, None),
                (Some("linux"), Some("x86_64"), None, None),
                (Some("linux"), Some("x86_64"), Some("linux"), None),
                (Some("linux"), Some("x86_64"), Some("macos"), None),
            ] {
                assert!(
                    super::peer_target_refusal(peer_os, peer_arch, candidate_os, candidate_arch)
                        .is_some()
                );
            }
            assert_eq!(
                super::peer_target_refusal(
                    Some("linux"),
                    Some("x86_64"),
                    Some("linux"),
                    Some("x86_64")
                ),
                None
            );
            assert_eq!(
                super::peer_target_refusal(Some("macos"), Some("x86_64"), Some("macos"), None),
                None
            );
        }

        {
            let secret = "synthetic-federation-bearer";
            let rendered = format!("{:?}", FederationBearer::from(secret.to_string()));
            assert!(!rendered.contains(secret));
        }

        {
            let alert = FedClientMsg::Alert {
                machine_id: "mc-air".into(),
                alert_id: "1700000000000-42-0".into(),
                request: crate::commands::alert::AlertRequest {
                    require_coordinator: false,
                    title: "Crash loop stopped".into(),
                    message: "cloud-writer crashed five times".into(),
                    tier: crate::commands::alert::AlertTier::Strong,
                    severity: None,
                    reference: None,
                    session_id: None,
                    session_label: None,
                    machine: Some("alpha-24".into()),
                    project: Some("team-machine".into()),
                },
            };
            let decoded: FedClientMsg =
                serde_json::from_slice(&serde_json::to_vec(&alert).unwrap()).unwrap();
            match decoded {
                FedClientMsg::Alert {
                    machine_id,
                    alert_id,
                    request,
                } => {
                    assert_eq!(machine_id, "mc-air");
                    assert_eq!(alert_id, "1700000000000-42-0");
                    assert_eq!(request.tier, crate::commands::alert::AlertTier::Strong);
                    assert_eq!(request.machine.as_deref(), Some("alpha-24"));
                }
                _ => panic!("expected alert"),
            }

            let ack = FedServerMsg::AlertAck {
                alert_id: "1700000000000-42-0".into(),
                delivered: true,
            };
            let decoded: FedServerMsg =
                serde_json::from_slice(&serde_json::to_vec(&ack).unwrap()).unwrap();
            assert!(matches!(
                decoded,
                FedServerMsg::AlertAck {
                    alert_id,
                    delivered: true,
                } if alert_id == "1700000000000-42-0"
            ));
        }

        {
            let item = crate::inbox::InboxItem {
                item_id: "i-1-2-3".into(),
                kind: crate::inbox::InboxKind::Question,
                thread_key: "r1".into(),
                thread_title: "asker (r1)".into(),
                session_id: Some("r1".into()),
                machine_id: Some("mc-air".into()),
                project_id: None,
                title: "cut the build?".into(),
                body: String::new(),
                severity: None,
                payload: None,
                created_at_ms: 1_000,
                read_at_ms: None,
                answered_at_ms: None,
                answer: None,
                answer_data: None,
                muted: false,
                repeat_count: 0,
                last_repeat_ms: 1_000,
                digest: "d".into(),
                escalated_at_ms: None,
                escalated_kind: None,
                escalated_ok: None,
                withdrawn: None,
            };
            let frame = FedClientMsg::InboxItem {
                machine_id: "mc-air".into(),
                item: Box::new(item.clone()),
            };
            let decoded: FedClientMsg =
                serde_json::from_slice(&serde_json::to_vec(&frame).unwrap()).unwrap();
            match decoded {
                FedClientMsg::InboxItem { machine_id, item } => {
                    assert_eq!(machine_id, "mc-air");
                    assert_eq!(item.item_id, "i-1-2-3");
                    assert_eq!(item.machine_id.as_deref(), Some("mc-air"));
                    assert_eq!(item.title, "cut the build?");
                }
                _ => panic!("expected inbox item"),
            }

            let ack = FedServerMsg::InboxItemAck {
                item_id: "i-1-2-3".into(),
                delivered: true,
            };
            let decoded: FedServerMsg =
                serde_json::from_slice(&serde_json::to_vec(&ack).unwrap()).unwrap();
            assert!(matches!(
                decoded,
                FedServerMsg::InboxItemAck {
                    item_id,
                    delivered: true,
                } if item_id == "i-1-2-3"
            ));

            let answer = FedServerMsg::InboxAnswer {
                item_id: "i-1-2-3".into(),
                answer: "wait".into(),
                answer_data: None,
                answered_at_ms: 2_000,
                session_id: None,
                title: None,
            };
            let decoded: FedServerMsg =
                serde_json::from_slice(&serde_json::to_vec(&answer).unwrap()).unwrap();
            match decoded {
                FedServerMsg::InboxAnswer {
                    item_id,
                    answer,
                    answered_at_ms,
                    ..
                } => {
                    assert_eq!(item_id, "i-1-2-3");
                    assert_eq!(answer, "wait");
                    assert_eq!(answered_at_ms, 2_000);
                }
                _ => panic!("expected inbox answer"),
            }

            let ack = FedClientMsg::InboxAnswerAck {
                item_id: "i-1-2-3".into(),
            };
            let decoded: FedClientMsg =
                serde_json::from_slice(&serde_json::to_vec(&ack).unwrap()).unwrap();
            assert!(matches!(
                decoded,
                FedClientMsg::InboxAnswerAck { item_id } if item_id == "i-1-2-3"
            ));

            let read = FedServerMsg::InboxRead {
                item_id: "i-1-2-3".into(),
                read_at_ms: 3_000,
            };
            let decoded: FedServerMsg =
                serde_json::from_slice(&serde_json::to_vec(&read).unwrap()).unwrap();
            match decoded {
                FedServerMsg::InboxRead {
                    item_id,
                    read_at_ms,
                } => {
                    assert_eq!(item_id, "i-1-2-3");
                    assert_eq!(read_at_ms, 3_000);
                }
                _ => panic!("expected inbox read"),
            }

            let ack = FedClientMsg::InboxReadAck {
                item_id: "i-1-2-3".into(),
            };
            let decoded: FedClientMsg =
                serde_json::from_slice(&serde_json::to_vec(&ack).unwrap()).unwrap();
            assert!(matches!(
                decoded,
                FedClientMsg::InboxReadAck { item_id } if item_id == "i-1-2-3"
            ));
        }

        {
            let old_command = serde_json::from_str::<FedServerMsg>(
                r#"{"op":"command","session_id":"ab-1","request_id":"r1",
                "command":{"type":"send","text":"hi","enter":true}}"#,
            );
            assert!(old_command.is_err());

            let old_lifecycle = serde_json::from_str::<FedServerMsg>(
                r#"{"op":"lifecycle","request_id":"r2","session_id":"ab-1",
                "action":{"type":"stop"}}"#,
            );
            assert!(old_lifecycle.is_err());

            let old_data_request = serde_json::from_str::<FedServerMsg>(
                r#"{"op":"data_request","request_id":"r4","session_id":"ab-1",
                "kind":"transcript","params":{}}"#,
            );
            assert!(old_data_request.is_err());

            let old_terminal_control = serde_json::from_str::<FedServerMsg>(
                r#"{"op":"term_ctl","client_id":"client-1","session_id":"ab-1",
                "term_op":{"op":"focus"}}"#,
            );
            assert!(old_terminal_control.is_err());

            let cmd = FedServerMsg::AuthorizedCommand {
                actor: test_actor(),
                session_id: "ab-1".into(),
                request_id: "r1".into(),
                command_id: "cid-42".into(),
                command: FedCommand::Send {
                    text: "hi".into(),
                    enter: true,
                    source_session: None,
                    client_message_id: None,
                    control_kind: FedSendKind::Send,
                    priority: crate::delivery::SendPriority::Regular,
                    bypass_attached_human: false,
                    hold: None,
                },
            };
            let json = serde_json::to_string(&cmd).unwrap();
            assert!(json.contains("\"command_id\":\"cid-42\""));

            match serde_json::from_str::<FedServerMsg>(&json).unwrap() {
                FedServerMsg::AuthorizedCommand { command_id, .. } => {
                    assert_eq!(command_id, "cid-42")
                }
                _ => panic!("expected command"),
            }
        }
    }

    use super::*;

    fn test_actor() -> crate::authorization::Actor {
        crate::authorization::Actor::unprivileged(
            crate::authorization::ActorKind::Service,
            "federation-test",
            crate::session::now_ms(),
        )
    }

    #[test]
    fn pairing_proofs_bind_enrollment_to_the_transcript() {
        {
            let base = pairing_transcript_hash_v1("net-a", "mc-a", "x25519-a", "challenge-a");
            assert_ne!(
                base,
                pairing_transcript_hash_v1("net-b", "mc-a", "x25519-a", "challenge-a")
            );
            assert_ne!(
                base,
                pairing_transcript_hash_v1("net-a", "mc-b", "x25519-a", "challenge-a")
            );
            assert_ne!(
                base,
                pairing_transcript_hash_v1("net-a", "mc-a", "x25519-b", "challenge-a")
            );
            assert_ne!(
                base,
                pairing_transcript_hash_v1("net-a", "mc-a", "x25519-a", "challenge-b")
            );
            assert_eq!(
                base,
                pairing_transcript_hash_v1("net-a", "mc-a", "x25519-a", "challenge-a")
            );
        }

        {
            let (_guard, _dir) = crate::test_env::EnvGuard::temp_state_home();

            let mut machine = crate::machine::Machine::load_or_init().expect("machine");
            let public_key = machine
                .begin_encryption_enrollment()
                .expect("begin enrollment")
                .public_key
                .clone();
            let token = "one-shot-secret";
            let challenge = pairing_challenge_v1(token);
            let transcript =
                pairing_transcript_hash_v1("net-a", machine.id(), &public_key, &challenge);
            let request = EncryptionEnrollmentRequestV1 {
                version: ENCRYPTION_ENROLLMENT_VERSION,
                algorithm: crate::machine::EncryptionKeyAlgorithm::X25519,
                network_id: "net-a".into(),
                public_key,
                pairing_challenge: challenge,
                identity_signature: machine.keypair.sign(&transcript).expect("sign"),
            };
            request
                .verify("net-a", machine.id(), token, &machine.keypair.public)
                .expect("verify enrollment binding");

            let record = request.clone().into_pending_record("enr-123".into());
            assert!(record.matches_request(&request));
            assert_eq!(record.state, EncryptionEnrollmentState::Pending);
            assert_eq!(record.current_epoch, None);
            let wire = serde_json::to_value(&record).expect("serialize record");
            assert_eq!(wire["version"], ENCRYPTION_ENROLLMENT_VERSION);
            assert_eq!(wire["algorithm"], "X25519");
            assert_eq!(wire["state"], "pending");
            assert!(wire.get("private_key").is_none());

            let mut tampered = request;
            tampered.public_key = URL_SAFE_NO_PAD.encode([7u8; 32]);
            assert!(
                tampered
                    .verify("net-a", machine.id(), token, &machine.keypair.public)
                    .is_err(),
                "the identity signature must reject a substituted X25519 key"
            );
        }
    }

    #[tokio::test]
    async fn pair_token_store_consume_is_one_shot() {
        let store = PairTokenStore::new();
        let t = store.mint("phone".into(), Duration::from_secs(600)).await;
        assert!(!t.is_expired(crate::session::now_ms()));
        assert!(t.is_expired(t.expires_at_ms + 1));
        assert!(store.consume(&t.token).await.is_some());
        assert!(store.consume(&t.token).await.is_none());
    }

    #[test]
    fn federation_authenticates_hello_and_rekeyed_connections() {
        {
            let (_guard, _dir) = crate::test_env::EnvGuard::temp_state_home();

            let machine = crate::machine::Machine::load_or_init().expect("machine");
            let token = random_hex(16);
            let now = crate::session::now_ms();
            let rec = PeerRecord {
                machine_id: machine.id().to_string(),
                label: "peer".into(),
                session_prefix: "p".into(),
                pubkey: machine.keypair.public.clone(),
                token_hash: sha256_hex(token.as_bytes()),
                token_issued_at_ms: now,
                previous_token_hash: None,
                paired_at_ms: now,
                encryption_enrollment: None,
            };
            rec.persist().expect("persist");

            let sign = |mid: &str, tok: &str, ts: u64| -> String {
                machine
                    .keypair
                    .sign(&hello_signing_payload(mid, tok, ts))
                    .expect("sign")
            };

            let sig = sign(machine.id(), &token, now);
            assert!(matches!(
                authenticate_hello(machine.id(), &token, now, &sig),
                HelloAuth::Ok(_)
            ));

            let forged = sign(machine.id(), "wrong-token", now);
            assert!(matches!(
                authenticate_hello(machine.id(), &token, now, &forged),
                HelloAuth::BadSignature
            ));

            assert!(matches!(
                authenticate_hello(machine.id(), &token, now, ""),
                HelloAuth::BadSignature
            ));

            let stale = now - HELLO_SKEW_TOLERANCE_MS - 1;
            let stale_sig = sign(machine.id(), &token, stale);
            assert!(matches!(
                authenticate_hello(machine.id(), &token, stale, &stale_sig),
                HelloAuth::StaleHello
            ));

            let bad_tok = "not-the-token";
            let bad_tok_sig = sign(machine.id(), bad_tok, now);
            assert!(matches!(
                authenticate_hello(machine.id(), bad_tok, now, &bad_tok_sig),
                HelloAuth::BadToken
            ));

            let other_sig = sign("mc-nobody", &token, now);
            assert!(matches!(
                authenticate_hello("mc-nobody", &token, now, &other_sig),
                HelloAuth::Unknown
            ));

            // a rotate lost to a disconnect: the peer returns with the bearer it held, which still
            // authenticates and re-arms the rotation.
            let mut rec2 = PeerRecord::load(machine.id()).unwrap().unwrap();
            let lost_token = random_hex(16);
            rec2.rotate_token(&lost_token).expect("rotate");
            let old_sig = sign(machine.id(), &token, now);
            let HelloAuth::Ok(mut back) = authenticate_hello(machine.id(), &token, now, &old_sig)
            else {
                panic!("the pre-rotation bearer must authenticate until the new one is presented");
            };
            back.settle_presented_token(&token).expect("settle old");
            let back = PeerRecord::load(machine.id()).unwrap().unwrap();
            assert!(
                back.token_is_stale(now, MAX_PEER_TOKEN_AGE_MS),
                "an unconfirmed rotation is re-sent"
            );

            let mut rec3 = back;
            let new_token = random_hex(16);
            rec3.rotate_token(&new_token).expect("rotate again");
            let lost_sig = sign(machine.id(), &lost_token, now);
            assert!(matches!(
                authenticate_hello(machine.id(), &lost_token, now, &lost_sig),
                HelloAuth::BadToken
            ));

            let new_sig = sign(machine.id(), &new_token, now);
            let HelloAuth::Ok(mut confirmed) =
                authenticate_hello(machine.id(), &new_token, now, &new_sig)
            else {
                panic!("the rotated-in bearer must authenticate");
            };
            confirmed
                .settle_presented_token(&new_token)
                .expect("settle new");
            assert!(matches!(
                authenticate_hello(machine.id(), &token, now, &old_sig),
                HelloAuth::BadToken
            ));
            assert!(matches!(
                authenticate_hello(machine.id(), &new_token, now, &new_sig),
                HelloAuth::Ok(_)
            ));
        }

        {
            let (_guard, _dir) = crate::test_env::EnvGuard::temp_state_home();

            let machine = crate::machine::Machine::load_or_init().expect("machine");
            let token0 = random_hex(16);
            let now = crate::session::now_ms();
            let mut rec = PeerRecord {
                machine_id: machine.id().to_string(),
                label: "peer".into(),
                session_prefix: "p".into(),
                pubkey: machine.keypair.public.clone(),
                token_hash: sha256_hex(token0.as_bytes()),
                token_issued_at_ms: now,
                previous_token_hash: None,
                paired_at_ms: now,
                encryption_enrollment: None,
            };
            rec.persist().expect("persist");

            let sign = |tok: &str| -> String {
                machine
                    .keypair
                    .sign(&hello_signing_payload(machine.id(), tok, now))
                    .expect("sign")
            };

            let token1 = random_hex(16);
            rec.rotate_token(&token1).expect("rotate 1");
            rec = PeerRecord::load(machine.id())
                .expect("load")
                .expect("exists");
            assert_eq!(rec.token_hash, sha256_hex(token1.as_bytes()));
            assert_eq!(rec.previous_token_hash, Some(sha256_hex(token0.as_bytes())));

            let token2 = random_hex(16);
            rec.rotate_token(&token2).expect("rotate 2");
            assert_eq!(rec.token_hash, sha256_hex(token2.as_bytes()));
            assert_eq!(rec.previous_token_hash, Some(sha256_hex(token1.as_bytes())));

            let sig1 = sign(&token1);
            assert!(matches!(
                authenticate_hello(machine.id(), &token1, now, &sig1),
                HelloAuth::Ok(_)
            ));

            let sig0 = sign(&token0);
            assert!(matches!(
                authenticate_hello(machine.id(), &token0, now, &sig0),
                HelloAuth::BadToken
            ));
        }
    }
}
