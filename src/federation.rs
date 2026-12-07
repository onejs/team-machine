//! Multi-machine federation — `plans/remote.md` §7.
//!
//! Federation turns N Team Machine daemons into one unified view. One daemon
//! is the **coordinator**; the others are **participants** that dial out
//! to it. A participant is still fully usable locally — the federation
//! client is just an extra task inside `serve`.
//!
//! This module owns:
//!   - the `/federation` wire envelope (`FedClientMsg` / `FedServerMsg`)
//!   - on-disk state (`network.json`, `peers/`, `federation/queue/`)
//!   - pairing (`PairToken`, `PairRequest`, `PairResponse`)
//!   - the participant federation client (`run_participant_client`)
//!   - the coordinator-side `PeerFanout` + the inbound `/federation` loop
//!
//! R6 scope: federation `hello` is **always signed**. The participant
//! signs a canonical challenge (`machine_id:token:signed_at_ms`) with its
//! ed25519 private key; the coordinator verifies it against the peer's
//! stored pubkey. The bearer is no longer long-lived — the coordinator
//! periodically issues a fresh token via the `rotate` frame, the
//! participant adopts it on the next reconnect, and stale tokens stop
//! matching the stored hash. Revocation (`kick`) drops the peer's record +
//! token + pubkey server-side and tears down its federation client.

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
/// Federation protocol 1 is the unstamped legacy wire shape. Protocol 2 adds
/// explicit range negotiation while retaining every v1 frame shape. Protocol
/// 3 adds the fleet endpoint request and coordinator-pushed endpoint catalog.
/// Protocol 4 adds the coordinator-pushed fleet share snapshot.
pub const FEDERATION_PROTOCOL_LEGACY: u32 = 1;
pub const FEDERATION_PROTOCOL_FLEET_ENDPOINTS: u32 = 3;
pub const FEDERATION_PROTOCOL_SHARE_SNAPSHOT: u32 = 4;
pub const FEDERATION_PROTOCOL_SESSION_CENSUS: u32 = 5;
pub const FEDERATION_PROTOCOL_PAGED_HISTORY: u32 = 6;
/// `send.hold` and `withdraw`: an older peer drops a hold and delivers at once.
pub const FEDERATION_PROTOCOL_HELD_SEND: u32 = 7;
/// Protocol 8 adds coordinator-pushed fleet policy snapshots.
pub const FEDERATION_PROTOCOL_FLEET_POLICIES: u32 = 8;
pub const FEDERATION_PROTOCOL_TASK_SLOT_PREVIEW: u32 = 9;
pub const FEDERATION_PROTOCOL_FLEET_ACCOUNTS: u32 = 10;
pub const FEDERATION_PROTOCOL_CURRENT: u32 = FEDERATION_PROTOCOL_FLEET_ACCOUNTS;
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

// ===========================================================================
// on-disk records
// ===========================================================================

/// The network this machine joined as a participant. Lives at
/// `~/.team-machine/network.json`, mode 0600 (holds the bearer).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Network {
    pub network_id: String,
    pub name: String,
    pub coordinator_url: String,
    /// The plaintext bearer this participant presents on `/federation`
    /// and `/pair`-derived calls. R6 makes this a short-lived token.
    pub machine_token: FederationBearer,
    pub joined_at_ms: u64,
    /// sha256 of the coordinator's ed25519 pubkey — a trust anchor the
    /// participant can pin (R6 verifies it; R5 just records it).
    pub trust_fingerprint: String,
    /// Public enrollment metadata returned by pairing. Private and content
    /// keys remain exclusively in their device key stores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_enrollment: Option<EncryptionEnrollmentRecordV1>,
    /// Full base URLs for the coordinator over the LAN, learned from its
    /// advertisements (REST header / HelloAck) or seeded at join. Tried
    /// before `coordinator_url`, which stays the roaming-safe fallback.
    /// Absent on machines that joined before LAN advertisement.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordinator_lan_urls: Vec<String>,
}

/// A federation credential that can be read from the private on-disk config
/// but cannot be serialized or rendered through `Debug` by accident.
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
    /// Load the participant network config, or `None` if this machine is
    /// not a participant (no `network.json`).
    pub fn load() -> Result<Option<Network>> {
        let path = paths::network_path()?;
        match fs::read(&path) {
            Ok(bytes) => {
                let net: Network = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parsing {}", path.display()))?;
                Ok(Some(net))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Persist the network config mode 0600 — the bearer must never leak.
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

    /// Remove `network.json`, used by `tm machine network leave`.
    pub fn remove() -> Result<bool> {
        let path = paths::network_path()?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }

    /// Load, mutate, and persist `network.json` under an exclusive lock.
    ///
    /// Two writers share this file: the daemon adopts rotated bearer tokens
    /// and both the daemon and short-lived CLIs learn LAN URLs. A plain
    /// load-modify-persist lets one writer's persist silently drop the
    /// other's field — a dropped rotation revokes the daemon on its next
    /// restart. The lock spans the whole read-modify-write so the loser
    /// re-reads the winner's state instead.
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

/// This machine's LAN IPv4s, for advertising to participants that may
/// share the network. Tailnet addresses are excluded: the participant
/// already reaches the coordinator over the tailnet via `coordinator_url`.
pub fn current_lan_ips() -> Vec<std::net::Ipv4Addr> {
    crate::netif::reachable_ipv4s()
        .into_iter()
        .filter(|addr| addr.kind == crate::netif::AddrKind::Lan)
        .map(|addr| addr.ip)
        .collect()
}

/// The `COORDINATOR_LAN_HEADER` value for this machine, or `None` when it
/// has no LAN address to advertise.
pub fn lan_header_value() -> Option<String> {
    let ips = current_lan_ips();
    if ips.is_empty() {
        return None;
    }
    Some(
        ips.iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// Parse advertised LAN IPs, dropping anything that is not a plain IPv4
/// address. At most 8 survive; a coordinator has at most a few interfaces
/// and a corrupt advertisement must not become a long probe list.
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

/// Cache advertised coordinator LAN URLs when they carry news.
/// Shared by the CLI (REST header) and the daemon (HelloAck). An empty
/// advertisement never clears the cache: a stale route that might work
/// beats no route, and the next successful contact refreshes it anyway.
/// Returns `Ok(true)` when the cache changed.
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

/// The cached coordinator LAN routes worth dialing: every cached URL except
/// one whose host this machine holds itself. VM and container bridges hand
/// every Mac the same private address (OrbStack's 192.168.139.3 exists on
/// primary-64 and primary-128 alike), so such a route reaches this machine's own
/// daemon, which answers /health and then rejects the paired credential with a
/// 401. Filtered at dial time, so a cache poisoned before this, or a join seed,
/// can never be dialed; the cache itself is only a hint.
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
    /// [`dialable_lan_urls`] for this machine's own addresses.
    pub fn coordinator_lan_routes(&self) -> Vec<String> {
        dialable_lan_urls(&self.coordinator_lan_urls, &current_lan_ips())
    }
}

/// Seed LAN URLs at join: when the invite URL itself is a LAN address,
/// the participant provably shares the coordinator's network, so that URL
/// doubles as the first cached LAN route. Anything else starts empty and
/// learns from the first advertisement.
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

/// Full coordinator base URLs for `ips`, reusing `coordinator_url`'s
/// scheme and port: the daemon serves one port on every interface, so the
/// only thing that varies per route is the host.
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

/// A coordinator-side record of a paired peer. Lives at
/// `peers/<machine-id>.json`. Holds only the pubkey + a hash of the
/// current short-lived bearer — never the bearer plaintext, never the
/// private key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerRecord {
    pub machine_id: String,
    pub label: String,
    /// Permanent lowercase namespace for this machine's compact session ids.
    #[serde(default)]
    pub session_prefix: String,
    /// base64 of the peer's ed25519 public key. R6 verifies the signed
    /// `hello` against this — it is the cryptographic identity anchor.
    pub pubkey: String,
    /// sha256 hex of the *current* short-lived bearer issued to this peer.
    /// The `/federation` handshake hashes the presented bearer and
    /// compares; a `rotate` updates this, and the prior token keeps working
    /// only until the peer presents the new one (`previous_token_hash`).
    pub token_hash: String,
    /// Unix-ms when `token_hash`'s token was issued. The coordinator
    /// rotates a token once it is older than [`MAX_PEER_TOKEN_AGE_MS`].
    #[serde(default)]
    pub token_issued_at_ms: u64,
    /// sha256 hex of the bearer the peer held before the last `rotate`. It
    /// keeps authenticating until the peer presents the new one: a `rotate`
    /// frame lost to a disconnect must not lock the peer out for good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_token_hash: Option<String>,
    pub paired_at_ms: u64,
    /// Public X25519 enrollment metadata. Legacy peer records omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_enrollment: Option<Box<EncryptionEnrollmentRecordV1>>,
}

impl PeerRecord {
    /// Replace this peer's bearer: store the new token's hash + issue time
    /// and persist. The bearer the peer is known to hold stays valid as
    /// `previous_token_hash` until [`Self::settle_presented_token`] sees the
    /// new one; an unconfirmed earlier rotation is simply replaced.
    pub fn rotate_token(&mut self, new_token: &str) -> Result<()> {
        if self.token_issued_at_ms != 0 || self.previous_token_hash.is_none() {
            self.previous_token_hash = Some(std::mem::take(&mut self.token_hash));
        }
        self.token_hash = sha256_hex(new_token.as_bytes());
        self.token_issued_at_ms = crate::session::now_ms();
        self.persist()
    }

    /// After an authenticated `hello`, record which bearer the peer
    /// presented. The current one confirms the rotation and retires the
    /// previous bearer. The previous one means the `rotate` never landed, so
    /// the token is marked stale and the rotation loop re-sends a fresh one.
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

    /// Whether this peer's bearer is old enough that the coordinator
    /// should rotate it.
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

    /// The record as persisted, without the configured label. Enough for
    /// decisions about the bearer, and it skips the configuration refresh.
    fn load_stored(machine_id: &str) -> Result<Option<PeerRecord>> {
        let path = paths::peer_record_path(machine_id)?;
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Whether the persisted bearer is due for rotation; `None` when the
    /// peer has no record.
    pub fn stored_token_is_stale(
        machine_id: &str,
        now_ms: u64,
        rotate_after_ms: u64,
    ) -> Result<Option<bool>> {
        Ok(Self::load_stored(machine_id)?
            .map(|record| record.token_is_stale(now_ms, rotate_after_ms)))
    }

    /// Every paired peer on this coordinator.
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
            // only `<id>.json` is a peer record; siblings such as
            // `<id>.cursor.json` and `<id>.shares.json` (megabytes on a hub)
            // would be read and parsed on every call just to be rejected.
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

    /// Seed config-backed labels from peer records created before labels moved
    /// into config. Existing config always wins; this is an idempotent startup
    /// migration for operator labels that already survived on disk.
    pub fn ensure_configured_labels() -> Result<()> {
        let peers = Self::load_all()?;
        if peers.is_empty() {
            return Ok(());
        }
        let configured = crate::config_engine::runtime_global_engine()?
            .network
            .peer_labels;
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

    /// Revoke a peer: drop its record + cursor + retained shares. Returns
    /// whether anything was removed.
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

/// federation event sequence mode. old peers omit this field and use a
/// machine-wide counter; new peers use the raw 1-based `events.jsonl` line seq
/// for each session.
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

/// Per-peer resume cursors on the coordinator (`peers/<id>.cursor.json`):
/// `{ session_id -> last_seq_seen }`. Sent back to the participant in
/// `hello`'s `resume_from`. Moved cursors append to `peers/<id>.cursor.log`
/// between rewrites: the map holds every session the peer ever ran, and
/// rewriting it each flush cost a busy coordinator ~11 MB of writes a minute.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeerCursors {
    #[serde(default)]
    pub event_seq_mode: FedEventSeqMode,
    #[serde(default)]
    pub sessions: HashMap<String, u64>,
    /// Sessions whose cursor moved since the last flush.
    #[serde(skip)]
    changed: std::collections::HashSet<String>,
    /// The file no longer describes memory, so the next flush rewrites it.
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
                    // a torn final line parses short or not at all; either
                    // costs re-delivery only.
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

    /// What the next flush writes: the moved cursors, or the whole map once
    /// the journal has grown as large as the map or memory diverged from it.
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
        // the journal goes first: a crash before the map lands costs
        // re-delivery, while a journal outliving a cleared map would skip events.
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

// ===========================================================================
// the /federation wire envelope (remote.md §7 "federation channel")
// ===========================================================================

/// A machine's public identity, shipped in `hello`. The keypair private
/// half is never sent — only the id, label, hostname, and pubkey.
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
    /// Public, owner-computed PTY retention health. No paths or corpus bytes
    /// cross the federation boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<crate::retention::RetentionReport>,
}

/// This machine's currently answering routes. The same payload is returned by
/// `/api/endpoints` and `MachineAction::Endpoints`, so the participant cannot
/// accidentally advertise a broader set to the coordinator than to a paired
/// phone.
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
    /// Compact session-id prefix for this machine. Missing on a catalog
    /// pushed by an older coordinator; attach then keeps the relay.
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

/// One sibling's public identity, pushed so a participant can authenticate
/// a direct terminal socket. Never contains the bearer itself.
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

/// Local negative cache for a direct terminal upgrade that returned 401.
/// A newer snapshot generation drops every skip.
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

/// True when `direct-peers.json` holds this machine and the presented hello
/// matches its stored pubkey and bearer hash. A miss stays a miss: this does
/// not promote the sibling into `peers/`.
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

/// participant -> coordinator frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FedClientMsg {
    /// First frame on every (re)connect. `resume_from` carries the
    /// participant's view of per-session last-seq; the coordinator may
    /// override it with its own cursors.
    ///
    /// R6: the frame is signed. `signature` is the base64 ed25519
    /// signature of [`hello_signing_payload`] over `machine.id`, `token`,
    /// and `signed_at_ms`. The coordinator verifies it against the peer's
    /// stored pubkey before trusting the bearer.
    Hello {
        machine: Box<MachineSummary>,
        token: String,
        /// The sender's newest wire generation. Missing means the v1 shape
        /// from before negotiation existed.
        #[serde(default = "legacy_federation_protocol")]
        protocol_version: u32,
        /// Oldest generation this sender can still receive.
        #[serde(default = "legacy_federation_protocol")]
        protocol_min_supported: u32,
        /// Unix-ms the participant produced this `hello` — bound into the
        /// signed payload, checked against the coordinator clock for skew.
        signed_at_ms: u64,
        /// base64 ed25519 signature of [`hello_signing_payload`].
        signature: String,
        #[serde(default, skip_serializing_if = "is_default_event_seq_mode")]
        event_seq_mode: FedEventSeqMode,
        #[serde(default)]
        resume_from: HashMap<String, u64>,
    },
    /// Mirrors one new session up to the coordinator, and carries its refreshed
    /// runtime identity (model, retention) as it resolves.
    ///
    /// This frame is announce-once per connection: the participant records the
    /// session in its `announced` set and does not re-offer it, so a frame the
    /// coordinator drops (an id-availability rejection) or that dies in the pipe
    /// is not recovered by this path. [`FedClientMsg::SessionSync`] is what makes
    /// a peer's sessions eventually visible; this frame is the fast path.
    SessionStart {
        machine_id: String,
        session: Box<SessionRecord>,
    },
    /// Full snapshot of the participant's live sessions, resent on a timer so a
    /// missed [`FedClientMsg::SessionStart`] eventually heals.
    ///
    /// The coordinator uses this strictly to BACKFILL sessions it is missing
    /// entirely; a session it already mirrors is left alone. That asymmetry is
    /// deliberate. The coordinator holds authoritative state the peer's snapshot
    /// does not know about — `mark_remote_session_exited` retires a mirror on a
    /// coordinator-driven stop even when the peer never sends its own
    /// `SessionExit`, and inbound `Event` frames mutate mirrored records in
    /// place. Letting a snapshot overwrite live records would revive those
    /// retired mirrors and regress event-applied state, trading one bug for two.
    ///
    /// Sent unconditionally on its timer rather than only when the peer's
    /// session set changes: the loss this repairs happens on the coordinator, so
    /// the peer's own state looks unchanged and a change-gated resend would never
    /// fire. (`ShareSync` gates on change and therefore does not self-heal a
    /// dropped frame the same way.)
    SessionSync {
        machine_id: String,
        sessions: Vec<SessionRecord>,
    },
    SessionExit {
        machine_id: String,
        session_id: String,
        code: i32,
    },
    /// An existing JSONL event row lifted onto the wire, envelope added.
    Event {
        machine_id: String,
        session_id: String,
        seq: u64,
        event: Json,
    },
    /// durable owner alert forwarded to the coordinator's connected apps.
    Alert {
        machine_id: String,
        alert_id: String,
        request: crate::commands::alert::AlertRequest,
    },
    /// Full snapshot of the participant's live explicit-share metadata.
    /// The server-only canonical `source_path` never crosses the federation
    /// boundary; the coordinator uses the authenticated data-request lane for
    /// on-demand browse/view payloads.
    ShareSync {
        machine_id: String,
        shares: Vec<crate::share::ShareItem>,
    },
    /// One question from a participant's inbox. The coordinator stores a
    /// replica under the same `item_id` so `tm session inbox list` on the coordinator
    /// and the reader's app see it; the origin waiter still polls its local
    /// row. An old coordinator fails to parse this frame and drops it.
    InboxItem {
        machine_id: String,
        item: Box<crate::inbox::InboxItem>,
    },
    /// The participant recorded the reader's answer. The coordinator drops its
    /// pending copy the same way it drops a confirmed alert.
    InboxAnswerAck { item_id: String },
    /// The participant recorded the reader's read mark. The coordinator drops
    /// its pending read receipt the same way it drops a confirmed answer.
    InboxReadAck { item_id: String },
    Ping {
        ts_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        load: Option<Box<crate::machine::MachineLoad>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retention: Option<Box<crate::retention::RetentionReport>>,
    },
    /// federated terminal lens returns one fully formed `/ws` frame (term.state /
    /// term.output / term.history.chunk / term.resize / notice), already redacted and
    /// machine-stamped by the participant, addressed to exactly one attached
    /// coordinator client (`client_id` from the `TermCtl` attach). An old
    /// coordinator fails to parse this frame and drops it, which is the
    /// correct degradation: its clients can never have attached remotely.
    TermStream {
        client_id: String,
        session_id: String,
        frame: Json,
    },
}

/// coordinator -> participant frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FedServerMsg {
    /// The coordinator accepted the `hello`. `resume_from` is the
    /// coordinator's authoritative per-session cursor — the participant
    /// replays everything strictly after these.
    HelloAck {
        network_id: String,
        /// The coordinator's newest wire generation. Missing means a legacy
        /// v1 coordinator.
        #[serde(default = "legacy_federation_protocol")]
        protocol_version: u32,
        /// Oldest generation the coordinator still accepts.
        #[serde(default = "legacy_federation_protocol")]
        protocol_min_supported: u32,
        #[serde(default)]
        resume_from: HashMap<String, u64>,
        /// The coordinator's current LAN IPv4s, for direct routing on a
        /// shared network. Missing/empty from a coordinator that predates
        /// LAN advertisement; the participant then keeps using
        /// `coordinator_url` exactly as before.
        #[serde(default)]
        coordinator_lan: Vec<String>,
    },
    /// the coordinator accepted a durable participant alert. the participant
    /// keeps its pending file until this frame arrives, so a socket loss cannot
    /// turn the one crash-loop notification into a silent loss.
    AlertAck {
        alert_id: String,
        delivered: bool,
    },
    /// The coordinator stored the participant's question (or rejected it).
    /// The participant keeps its pending file until `delivered` is true.
    InboxItemAck {
        item_id: String,
        delivered: bool,
    },
    /// The reader answered a question that originated on this participant, or
    /// belongs to a session hosted on this participant (remote execution target).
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
    /// The reader opened an item that originated on this participant. The
    /// participant records the read mark locally so `tm session inbox list` on the
    /// origin agrees with the reader's inbox. An old participant fails to
    /// parse this frame and drops it, which degrades to the old behavior
    /// (origin stays unread) rather than a new failure.
    InboxRead {
        item_id: String,
        read_at_ms: u64,
    },
    /// A UI command targeting one of this participant's sessions.
    AuthorizedCommand {
        actor: crate::authorization::Actor,
        session_id: String,
        request_id: String,
        command: FedCommand,
        /// Stable identity of the *logical* command, unlike `request_id` which
        /// is fresh per delivery attempt. Every command here is a side effect
        /// (inject text, answer a question, type a key), and the link to a peer
        /// flaps often enough that a lost `CommandAck` is routine — so the
        /// coordinator retries, and without this the peer would apply the same
        /// injection two or three times. The participant remembers recently
        /// applied ids and replays the original ack instead of re-injecting,
        /// which makes a retry safe and turns a merely-late ack back into the
        /// success it always was.
        ///
        /// Empty from a pre-idempotency coordinator: the participant then falls
        /// back to applying every delivery, which is the old at-least-once
        /// behavior rather than a new failure.
        #[serde(default)]
        command_id: String,
    },
    /// Ask the participant to spawn a new local agent (roles.md §7). The
    /// participant runs `tm run` and returns the new session id in
    /// the ack's `session_id`; the session then announces itself via the
    /// normal `SessionStart` frame, so it mirrors up like any other. The
    /// participant pre-records the attempt under the spec's launch token
    /// before resolving, and refuses a token it already recorded, so a lost
    /// reply never becomes a duplicate session.
    Spawn {
        request_id: String,
        spec: Box<SpawnSpec>,
    },
    /// Ask the participant which of its sessions carries a launch token, so a
    /// coordinator whose `Spawn` reply was lost can tell whether that spawn
    /// landed without asking it to run again. Only the machine that started the
    /// session can answer: a mirrored record cannot carry the token, because
    /// federated session payloads are redacted on their way up. Besides the
    /// record answer (`session_id` plus `live`/`exit_reason`) and
    /// `{"found": false, "settled_absent": true}` for a settled absence,
    /// the target answers
    /// `{"pending": true}` while the attempt is still resolving (keep asking,
    /// never retry) and `{"found": false, "failed": reason}` when the attempt
    /// ran and failed (a fresh retry is safe, but the failure is the verdict).
    SpawnLookup {
        request_id: String,
        launch_token: String,
        /// answer from the record and any attempt already on disk. a missing
        /// attempt stays missing. reconcile leaves this false so a lost reply
        /// can still settle an attempt the target never recorded.
        #[serde(default)]
        read_only: bool,
    },
    /// Drive the lifecycle of one of the participant's sessions: stop
    /// (PTY hangup), interrupt (ESC), or continue (resume typing) — roles.md §7.
    AuthorizedLifecycle {
        actor: crate::authorization::Actor,
        request_id: String,
        session_id: String,
        action: LifecycleAction,
    },
    /// Adopt a worktree on the participant for `actor`, a session the
    /// coordinator verified itself or took from its paired machine. The ack
    /// payload is the `ManagedWorktree`.
    AuthorizedWorktreeAdopt {
        actor: crate::authorization::Actor,
        request_id: String,
        target: String,
    },
    /// Release `actor`'s own attachment to a worktree on the participant,
    /// authenticated like [`FedServerMsg::AuthorizedWorktreeAdopt`].
    AuthorizedWorktreeRelease {
        actor: crate::authorization::Actor,
        request_id: String,
        target: String,
    },
    /// Ask a participant for one bounded session data operation. Reads and the
    /// few structured writes share this authenticated request/ack lane without
    /// pretending remote sessions are local files.
    AuthorizedDataRequest {
        actor: crate::authorization::Actor,
        request_id: String,
        session_id: String,
        kind: DataRequestKind,
        #[serde(default)]
        params: Json,
    },
    /// Ask a participant daemon to perform a machine-level management action.
    /// This still rides the authenticated coordinator<->peer federation
    /// channel; the CLI only talks to the local coordinator daemon.
    MachineRequest {
        actor: crate::authorization::Actor,
        request_id: String,
        action: MachineAction,
    },
    /// Deliver one authenticated global-context snapshot to a participant.
    /// The participant validates the signature and performs its normal local
    /// ownership preflight before changing any managed file.
    ContextDeploy {
        actor: crate::authorization::Actor,
        request_id: String,
        bundle: Box<crate::global_context::ContextBundle>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reviews: Vec<crate::global_context::ReviewedOverwrite>,
    },
    /// Deliver one context proposal to the context writer.
    ContextPropose {
        actor: crate::authorization::Actor,
        request_id: String,
        proposal: Box<crate::global_context::ContextProposal>,
    },
    /// Complete coordinator-signed fleet membership. It rides the already
    /// authenticated federation channel so peer authorization caches receive
    /// additions and revocations without trusting Cloudflare or the phone that
    /// may itself have been revoked.
    FleetMembership {
        signed: Box<crate::cloud_fleet::SignedFleetMembershipV1>,
    },
    /// The coordinator's last-known answering routes for every machine. This
    /// is protocol v3 and is sent only after the peer advertised v3 support.
    /// A new participant connected to an older coordinator never receives the
    /// frame and keeps an empty cache, preserving the old single-machine
    /// behavior instead of making federation connectivity fail.
    FleetEndpoints {
        catalog: Box<FleetEndpointsV1>,
    },
    /// Sibling pubkey and bearer hashes so a participant can open
    /// `/federation/terminal` on the session owner. The raw bearer stays on
    /// the coordinator. An older participant fails to parse this frame and
    /// drops it, which leaves attach on the coordinator relay.
    DirectPeers {
        generation: u64,
        peers: Vec<DirectPeerView>,
    },
    /// The coordinator's fleet share view: its explicit shares plus every
    /// peer share it knows, each stamped with its owning machine. This is
    /// protocol v4 and is sent only after the peer advertised v4 support. An
    /// older participant fails to parse this frame and ignores it, keeping
    /// the old coordinator-only share list. The participant files each item
    /// under its owning machine (same retained store as `ShareSync` rows) so
    /// its local share list stays complete while the link is up and degrades
    /// through the same grace window when it drops.
    ShareSnapshot {
        machine_id: String,
        shares: Vec<crate::share::ShareItem>,
    },
    /// The coordinator's active fleet policies summary, pushed on connect and
    /// after policy updates so participants can inject standing owner status
    /// notes and serve policy views locally.
    FleetPolicies {
        summary: crate::fleet_policies::PolicySummary,
    },
    /// Federated terminal lens — one terminal op from one coordinator-side
    /// `/ws` client, forwarded to the owning participant. `client_id` names
    /// the coordinator-side attachment; the participant maintains a synthetic
    /// local client per id (own viewport slot, own stream baseline) so remote
    /// viewers get exactly the local `/ws` terminal semantics. Frames flow
    /// back as [`FedClientMsg::TermStream`]. An old participant fails to
    /// parse this frame and ignores it; the mobile client then stays on its
    /// REST snapshot floor — same behavior as before this frame existed.
    AuthorizedTermCtl {
        actor: crate::authorization::Actor,
        client_id: String,
        session_id: String,
        // `op` is taken by the enum's internal tag.
        term_op: FedTermOp,
    },
    CommandAck {
        request_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// The HTTP status the owner's handler answered a failed lifecycle
        /// request with. A 4xx is a refusal that started nothing; anything else
        /// may have started the operation. An old owner omits it, which the
        /// coordinator reads as an unclassified, possibly started outcome.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_status: Option<u16>,
        /// For a `Spawn` request, the new session id the participant created.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// Structured command result. For `Send`, it carries the owning
        /// daemon's [`crate::delivery::SendDelivery`] so the
        /// caller surfaces the real status instead of treating a successful
        /// transport write as delivery.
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
        /// The owner's structured reason for refusing, when it has one. The
        /// coordinator routes by session-id ownership, so only the owner can
        /// answer whether the session exists; this carries that answer instead
        /// of leaving the boundary to guess a status from prose.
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
    /// The peer was revoked. The participant should stop dialing.
    Kick {
        reason: String,
    },
    /// R6 token rotation. R5 just logs it.
    Rotate {
        new_token: String,
    },
    Pong {
        ts_ms: u64,
    },
}

/// The semantic flavor of a federation `send` control. `Send` remains the
/// envelope type so older peers that do not know slash commands still
/// deserialize the frame and inject the text as a normal send.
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

/// The control half of a `command` frame — what a UI `send` /
/// slash-command / `answer` / `term.input` looks like once routed
/// coordinator -> participant.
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
        /// Mail delivery priority, preserved across the peer hop.
        #[serde(default)]
        priority: crate::delivery::SendPriority,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bypass_attached_human: bool,
        /// The sender passed `--wake-cold`, so the owning peer delivers to a
        /// session idle past the prompt-cache window. Older peers omit it and
        /// read as no override.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wake_cold: bool,
        /// A person's mailbox hold, carried to the owning peer. Older peers
        /// omit it.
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
    /// Remove a session from its parent so it becomes a root (the federated
    /// twin of `tm session parent --root`, routed by the detach HTTP handler).
    Detach,
    /// Take a person's still-waiting send back out of the session's mailbox.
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

/// What `tm run` needs, marshalled for federation. Runner and agent
/// resolution happens on the machine that launches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnSpec {
    #[serde(flatten)]
    pub launch: crate::commands::spawn::LaunchSpec,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub early_receipt: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_files: Vec<crate::commands::spawn_files::CarriedFile>,
    /// Home-relative prompt reference paths (never bytes) for preview-only
    /// checkout preflight. The real launch carries `carried_files` with bytes
    /// and ignores this; the preview carries this and refuses `carried_files`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_paths: Vec<String>,
    pub actor: crate::authorization::Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Session whose worker tree owns this launch. Preserved across federation
    /// so remote spawns and resumed sessions remain in the original tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// launching session for finish notices, independent of stop ownership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawner_id: Option<String>,
    /// Daemon-attested privilege facts about the originating session, for the
    /// target's root gate. Attached by the routing daemon from the
    /// authenticated actor or the spawner's daemon-owned record, never from
    /// client input, and preserved across hops. Absent from older senders,
    /// which keep today's deny-unknown behavior on the target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privilege_origin: Option<crate::policy::PrivilegeOrigin>,
    /// Re-adopt an ended Team Machine session id when the harness is relaunched
    /// through its native resume command.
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
    /// suppress the automatic child completion message requested by its parent.
    #[serde(default)]
    pub finish_notice_muted: bool,
    #[serde(default)]
    pub lifecycle_managed: bool,
    /// Extra env injected into the harness at launch (custom-harness spawns).
    /// Values carry the `!cmd` indirection unresolved so a secret resolves on
    /// the machine that runs the harness, not on the coordinator.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
    /// Machine-level model rules inherited from the daemon that originated
    /// this request. The target enforces these after resolving its local
    /// recipe, in addition to its own machine policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_blocked_models: Vec<crate::policy::BlockedModelRule>,
    /// Machine-level tier rules inherited from the originating daemon, like
    /// `source_blocked_models`. The target enforces these after resolving its
    /// local recipe; only a human actor bypasses on the target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_tier_rules: Vec<crate::policy::TierRule>,
    /// The originating daemon's configured size ladder and the caller agent
    /// session's rung on it, so the target applies the same relative
    /// documented-authority cap the source applied. Absent from older
    /// callers, whose rules carry no cap to apply here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_tier_sizes: Vec<crate::policy::ModelSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_tier_caller_size: Option<usize>,
    /// Home directory of the daemon that originated this request. The target
    /// moves a cwd under it onto its own home, so a spawn from `~/project`
    /// lands in the same project on a peer whose user home differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_home: Option<String>,
    /// Caller-derived cross-machine project identity (root commit + path
    /// inside the repo). The target maps it onto its own checkout of the
    /// same project, so a spawn lands in the same project even when the
    /// caller path exists nowhere on the target. Wins over the home-relative
    /// mapping when it resolves; absent from older callers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::projects::ProjectIdentity>,
    /// The caller sent its own implicit cwd (no `--cwd`) rather than an
    /// explicitly requested peer path. The target maps an implicit cwd onto
    /// its own checkout by `project`, or onto its home when the caller cwd
    /// is outside a project and the mapped path is missing here. An
    /// explicit `--cwd` keeps exact semantics and a missing directory fails
    /// loudly. Absent from older callers, which keep the strict behavior.
    #[serde(default)]
    pub cwd_implicit: bool,
    /// The cwd came from `exec --cwd` and names a path on the target peer:
    /// the target validates it literally, with no home-relative or project
    /// mapping, and the sender carries no project identity for it. Absent
    /// from older callers, which keep the previous mapping behavior.
    #[serde(default)]
    pub exec_explicit_cwd: bool,
    /// Piped caller stdin for an explicit exec command, base64-encoded and
    /// capped at 1 MiB. The launching machine stages it to a temp file the
    /// command's shell redirects its stdin from. Absent from older callers,
    /// which keep the EOF behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin_b64: Option<String>,
    /// The pty captures output bytes verbatim (no ONLCR translation) for a
    /// waited inline command. Absent from older callers, which keep cooked
    /// captures.
    #[serde(default)]
    pub pty_raw_output: bool,
    /// The spawner's copy of the task record (its on-disk file form), carried
    /// so a spawn resolves a task the spawner can see even before lane sync
    /// pushes the ref to the peer. Ignored when the target lane already holds
    /// the task, and validated (parsed, id-matched) before use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_record: Option<String>,
    /// Unique launch token for correlating lost spawn replies across network drops.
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

/// A remote lifecycle action over federation (roles.md §7) — the federation
/// twin of the local `interrupt`/`continue`/`stop`/`finish` control verbs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LifecycleAction {
    Stop,
    /// Stop the session and leave its descendants running as roots: a
    /// finished `tm exec` closes this way so a worker its command launched
    /// survives. a separate variant, not a field on `Stop`: an older owner
    /// drops the unknown frame instead of reading it as a cascading stop.
    StopPreservingChildren,
    /// Stop with the caller's explicit orphaning intent (`--successor` or
    /// `--orphan-ok`), so the owner's guard sees what the caller approved
    /// instead of refusing it. a separate variant for the same reason as
    /// `StopPreservingChildren`; sent only when intent is present.
    StopWithIntent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        successor: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        orphan_ok: bool,
    },
    Interrupt,
    /// Respawn the session on its owner; the ack payload is the `RespawnResult`.
    Respawn {
        body: Box<crate::commands::respawn::RespawnDaemonRequest>,
    },
    Continue {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// Run `tm finish` on the session's owner. `caller` is the invoking
    /// session when the coordinator could not derive it from a forwarded
    /// session actor (a machine-authenticated CLI), so the owner records and
    /// notifies exactly as the caller's own local finish would.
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

/// A structured refusal on the federated data lane, distinguishable from a
/// transport failure without parsing the owner's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataErrorCode {
    /// The owner holds no session with this id, live or archived.
    SessionNotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataRequestKind {
    Context,
    /// One session's metadata view, rendered by the daemon that owns it. The
    /// coordinator's peer mirror carries only live sessions, so this is how an
    /// ended remote session still resolves to a view.
    SessionView,
    /// Machine-local live + archived session projection. The coordinator uses
    /// this instead of its intentionally-live-only peer mirror when a caller
    /// explicitly targets one machine's history.
    SessionList,
    /// Machine-local full-text projection. The owner reads its own session
    /// stores and returns only bounded [`SearchHit`](crate::commands::search::SearchHit)
    /// snippets; raw transcripts never cross the link.
    Search,
    /// Machine-local Git drift projection. The owner executes bounded Git
    /// metadata commands and returns no diffs, file bodies, or repository data.
    Drift,
    Usage,
    Accounts,
    Transcript,
    Turns,
    /// Owner-side final assistant output. The owner extracts [`crate::turns::FinalOutput`]
    /// locally so full turn histories never cross the federation link.
    Output,
    Changes,
    /// One session tree's uncommitted files and attributed commits, built by
    /// the owner from its own descendant projection.
    SessionGit,
    Handoff,
    WorkflowCatalog,
    WorkflowStart,
    WorkflowStatus,
    /// Change a live session's configured runner settings without replacing
    /// the harness process.
    SessionSettings,
    /// bind an existing live worker after coordinator-serialized fleet checks.
    AgentAdopt,
    /// apply a coordinator-serialized parent change to a session record owned
    /// by this machine. the coordinator has already validated the complete
    /// fleet parent chain before this reaches the owner.
    #[serde(rename = "move")]
    Reparent,
    /// Internal durable-write into a peer's mailbox store — `handoff`'s remote
    /// path recording the canonical handoff copy. Not a public mail surface.
    MailSend,
    /// Store one mobile image attachment on the daemon that owns the target
    /// session. `params` carries the original filename and base64 bytes. This
    /// is a write on the authenticated data lane, and the returned path is
    /// local to the session owner.
    AttachmentUpload,
    Timeline,
    /// Resolve one compact transcript-part source range against the owner's
    /// durable event log. The default projection carries only references.
    TranscriptDetail,
    /// Render the owner's complete recognized conversation as deterministic,
    /// redacted Markdown or JSON.
    ConversationExport,
    Diff,
    /// a read-only terminal-grid snapshot for explicit snapshot requests.
    /// live terminal streams use [`FedServerMsg::AuthorizedTermCtl`] and
    /// [`FedClientMsg::TermStream`].
    TerminalSnapshot,
    /// Resolve a selector-only spawn plan on the machine that would run it,
    /// without launching. `params` is the target's `SpawnPreviewBody`. This
    /// travels the same lane as the spawn it previews, so a dry-run reaches
    /// every peer a real launch can.
    SpawnPreview,
    /// Whether the answering machine holds an open `tm wait` addressed to
    /// `session_id`: a Running job whose supervisor is alive. The finish
    /// backstop asks every machine this (fanned out by the coordinator) so
    /// an idle session that is really waiting on slow work elsewhere is
    /// never marked finished. Read-only, one boolean out.
    WaitsOpen,
    /// List one explicit folder share on its owning participant. `params`
    /// carries the durable `share_id` and an optional relative `path`.
    ShareBrowse,
    /// Read one explicit file share (or a file below a folder share) on its
    /// owning participant. `params` may bound the read with `offset` and
    /// `max_bytes`; the payload is MIME metadata plus one base64 chunk.
    ShareView,
}

/// One federated terminal-lens op (`FedServerMsg::AuthorizedTermCtl`). Mirrors the
/// local `/ws` terminal ops one-to-one so the participant can drive the same
/// handlers a local client does.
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
    InstallBinaryUpdate {
        transfer_id: String,
        sha256: String,
        bytes: u64,
        git_sha: String,
        runtime_sha256: String,
        runtime_bytes: u64,
    },
    /// Set one account's status or per-agent disables on this machine, or clear
    /// every paused account when `all` is set. Account status is per-machine
    /// state, so a change cleared on one box stays in force on every other one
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
    /// Store a quota refusal another machine's session just hit, so routing
    /// here skips the account until its reset too. Stored, never re-shared.
    RecordQuotaRefusal {
        provider: String,
        account: String,
        refusal: crate::accounts::QuotaRefusal,
    },
    /// Exchange paid-runner balance holds and account quota clears, including
    /// updates a peer missed while disconnected.
    SyncRunnerBalance {
        #[serde(flatten)]
        quota: Box<crate::accounts::QuotaState>,
    },
    /// Merge a peer's operator pause and unpause decisions, newest per account
    /// winning, and answer with this machine's. The coordinator runs one with
    /// every peer that connects, so a machine offline during a fleet pause
    /// still converges.
    SyncAccountPauses {
        decisions: Vec<crate::accounts::PauseDecision>,
    },
    /// Answer a codex refresh for a vault-synced login on the context writer,
    /// the one machine that refreshes it upstream (`crate::codex_refresh`).
    CodexRefresh {
        request: Box<crate::codex_refresh::RefreshRequest>,
    },
    /// Store an account measurement another machine's refresh just took, so
    /// routing here sees the same provider quota. Stored, never re-shared.
    RecordAccountMeasurement {
        provider: String,
        account: String,
        // boxed: the snapshot would make it the largest variant of every
        // machine request. serde writes a box as its contents.
        snapshot: Box<crate::accounts::AccountStatusSnapshot>,
    },
    /// Report this machine's project + worktree inventory so the coordinator
    /// can mirror peer checkouts into Zero (machine picker, trees sidebar)
    /// even while the peer has no live sessions.
    Inventory {
        /// digest of the agent catalogs the coordinator already holds. an
        /// owner whose catalogs still hash to it leaves them out: they are
        /// ~700 KB of the answer, pulled every 30s per peer, and change only
        /// with configuration. absent (an older coordinator) gets them always.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known_catalogs_digest: Option<String>,
    },
    /// Report only the routes this machine has just verified answer. Protocol
    /// v3 coordinators send this only to peers that advertised v3 support, so
    /// a pre-v3 participant never has to parse the unknown action.
    Endpoints,
    /// Resolve the active revision, candidate errors, and optional origin
    /// explanation from one snapshot on this machine.
    ConfigStatus {
        cwd: Option<String>,
        path: Option<String>,
    },
    /// resolve this machine's public runner catalog for one cwd.
    Runners {
        cwd: Option<String>,
    },
    /// resolve this machine's canonical agent catalog for one cwd.
    Agents {
        cwd: Option<String>,
    },
    /// Read one attachment from its owning machine. The participant resolves
    /// the persisted owner metadata and authorizes the forwarded actor against
    /// that session before returning any bytes.
    AttachmentRead {
        attachment_id: String,
    },
    TaskSlotPreview {
        lane: String,
        /// an unsaved rule to preview instead of the lane's saved one
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        release_series: Vec<String>,
    },
    /// Report this machine's own view of its managed context: which commit it
    /// actually applied and whether its managed files still match. The
    /// coordinator's deployment record says only what it believes it sent, so
    /// a peer that was never deployed to, rolled back, or locally edited is
    /// invisible without asking the peer itself.
    ContextState,
    ContextProposal {
        target: String,
    },
    /// Deliver an encrypted account credential save to the context writer,
    /// which validates and stores it. Any machine reaches the writer this way,
    /// whether or not the cloud writer is on.
    AccountCredentialSave {
        change: Box<crate::account_credentials::CredentialChange>,
    },
    /// One step of carrying a session to another machine (`tm session respawn --resume --machine`, `crate::session_move`).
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

// ===========================================================================
// pairing (remote.md §7 "pairing flow")
// ===========================================================================

/// A one-shot pairing token minted by `tm machine network invite`. The
/// coordinator holds these in memory; `POST /pair/<token>` consumes one.
#[derive(Debug, Clone)]
pub struct PairToken {
    pub token: String,
    pub label: String,
    pub expires_at_ms: u64,
}

impl PairToken {
    /// Mint a one-shot token valid for `ttl`.
    pub fn mint(label: String, ttl: Duration) -> PairToken {
        let now = crate::session::now_ms();
        PairToken {
            token: random_hex(24),
            label,
            expires_at_ms: now + ttl.as_millis() as u64,
        }
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

/// The body a joining machine POSTs to `/pair/<token>`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PairRequestBody {
    pub machine_id: String,
    pub label: String,
    /// The machine's mnemonic preference. The coordinator may replace it when
    /// no compact ids exist yet and another machine permanently owns it.
    #[serde(default)]
    pub session_prefix: String,
    #[serde(default)]
    pub session_prefix_locked: bool,
    /// base64 of the joiner's ed25519 public key.
    pub pubkey: String,
    /// Versioned X25519 public-key request, bound to this pairing transcript
    /// by the joiner's Ed25519 identity.
    pub encryption_enrollment: EncryptionEnrollmentRequestV1,
}

/// What the coordinator returns on a successful `/pair/<token>`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PairResponseBody {
    pub network_id: String,
    pub machine_token: String,
    pub trust_fingerprint: String,
    pub session_prefix: String,
    /// Public pending/active enrollment state. This never contains a private
    /// device key, plaintext content key, or wrapped content key.
    pub encryption_enrollment: EncryptionEnrollmentRecordV1,
}

/// The lifecycle state of one device's public encryption enrollment record.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EncryptionEnrollmentState {
    Pending,
    Active,
}

/// The signed encryption portion of a pairing request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct EncryptionEnrollmentRequestV1 {
    pub version: u8,
    pub algorithm: crate::machine::EncryptionKeyAlgorithm,
    pub network_id: String,
    /// Unpadded base64url of the device's 32-byte X25519 public key.
    pub public_key: String,
    /// Unpadded base64url SHA-256 of the one-shot pairing token. This can be
    /// retained as transcript evidence without retaining the bearer itself.
    pub pairing_challenge: String,
    /// Base64 Ed25519 signature over [`pairing_transcript_hash_v1`].
    pub identity_signature: String,
}

/// Stable public record shared by pair responses, participant network state,
/// coordinator peer state, and the future client enrollment lane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct EncryptionEnrollmentRecordV1 {
    pub version: u8,
    pub request_id: String,
    pub algorithm: crate::machine::EncryptionKeyAlgorithm,
    /// Unpadded base64url of the device's 32-byte X25519 public key.
    pub public_key: String,
    /// No current epoch exists until a content key has been created and
    /// wrapped by an already-active client.
    pub current_epoch: Option<u64>,
    pub state: EncryptionEnrollmentState,
    pub pairing_challenge: String,
    pub identity_signature: String,
}

impl EncryptionEnrollmentRequestV1 {
    /// Verify protocol shape, pairing challenge, X25519 public key, and the
    /// Ed25519 identity signature binding every transcript field.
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
    /// Confirm that a pairing response describes the same signed device key
    /// that the participant submitted.
    pub fn matches_request(&self, request: &EncryptionEnrollmentRequestV1) -> bool {
        self.version == request.version
            && self.algorithm == request.algorithm
            && self.public_key == request.public_key
            && self.pairing_challenge == request.pairing_challenge
            && self.identity_signature == request.identity_signature
            && !self.request_id.is_empty()
    }
}

/// The non-secret pairing challenge retained in enrollment records.
pub fn pairing_challenge_v1(pairing_token: &str) -> String {
    URL_SAFE_NO_PAD.encode(
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, pairing_token.as_bytes()).as_ref(),
    )
}

/// Domain-separated, length-prefixed pairing transcript digest signed by the
/// joining machine's existing Ed25519 identity.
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

// ===========================================================================
// crypto-lite helpers
// ===========================================================================

/// A lowercase-hex random string of `bytes` bytes of entropy.
pub fn random_hex(bytes: usize) -> String {
    let mut out = String::with_capacity(bytes * 2);
    for _ in 0..bytes {
        let b: u8 = rand::random();
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// sha256 of `input`, lowercase hex. Used to store a token *hash* on the
/// coordinator (never the bearer plaintext) and to derive the coordinator
/// pubkey trust fingerprint.
pub fn sha256_hex(input: &[u8]) -> String {
    crate::crypto::sha256_hex(input)
}

/// native os this binary was built for, e.g. `macos` or `linux`.
pub fn native_target_os() -> &'static str {
    std::env::consts::OS
}

/// native cpu architecture this binary was built for, e.g. `aarch64` or `x86_64`.
pub fn native_target_arch() -> &'static str {
    std::env::consts::ARCH
}

/// os family a compiled executable runs on, read from its magic bytes: ELF is
/// `linux`, thin or fat Mach-O is `macos`. `None` for anything shorter than a
/// header or in an unrecognized format; the target comparison refuses unknown
/// rather than authorizing it.
pub fn executable_target_os(bytes: &[u8]) -> Option<&'static str> {
    let magic = bytes.get(..4)?;
    if magic == [0x7f, b'E', b'L', b'F'] {
        return Some("linux");
    }
    // thin Mach-O (32/64-bit, either endianness) and fat binaries.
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

/// cpu architecture a compiled executable runs on, currently recognized for
/// ELF only via its `e_machine` field. Mach-O reports `None`: its arch stays
/// with the receiver's `lipo` check, which also covers fat binaries carrying
/// several architectures. the target comparison tolerates that one unknown
/// and refuses every other.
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

/// compare a peer's advertised os/arch against a candidate binary's os/arch.
/// the peer must be fully known: a peer that predates target advertisement
/// reports neither field, and its receiver predates the executable check too,
/// so unknown peer identity refuses rather than passing through. the peer
/// bootstraps natively once, then rejoins fleet updates with an advertised
/// target. the one tolerated unknown is a Mach-O candidate's arch, which the
/// receiver's `lipo` check verifies before anything executes; an ELF
/// candidate with an unrecognized architecture still refuses.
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
        // Mach-O only: the receiver's lipo check owns this architecture.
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

// ===========================================================================
// coordinator-side: PeerFanout
// ===========================================================================

/// The coordinator's in-memory mirror of one connected peer.
///
/// Holds an outbound channel to that peer's `/federation` WS (for routing
/// UI commands back), the set of mirrored remote sessions, and liveness.
/// `event` frames received from the peer are forwarded into the
/// coordinator's broadcast bus.
pub struct PeerFanout {
    pub machine_id: String,
    pub session_prefix: String,
    /// Display label, coordinator-authoritative. Mutable so a live rename
    /// shows up without waiting for a reconnect.
    label: std::sync::Mutex<String>,
    pub team_machine_version: Option<String>,
    /// Bulk outbound: data reads, snapshots, and other large frames.
    pub outbound: tokio::sync::mpsc::Sender<FedServerMsg>,
    /// Control outbound: stop/move/spawn/command/lifecycle. A full bulk
    /// queue must not delay these, or a remote stop hangs until the bulk
    /// drain finishes and the CLI times out while the owner never saw it.
    pub control: tokio::sync::mpsc::Sender<FedServerMsg>,
    /// Remote sessions mirrored from this peer, keyed by session id.
    pub sessions: RwLock<HashMap<String, SessionRecord>>,
    /// Explicit share metadata mirrored from this peer. Bodies remain on the
    /// peer and are fetched only through `DataRequestKind::Share*`.
    pub shares: RwLock<HashMap<String, crate::share::ShareItem>>,
    /// Last-seq seen per remote session — persisted as the resume cursor.
    pub cursors: Mutex<PeerCursors>,
    /// Last frame received from the peer; staleness marks it offline.
    pub last_seen_ms: std::sync::atomic::AtomicU64,
    /// Latest peer load snapshot, seeded by hello and refreshed by ping.
    pub load: std::sync::Mutex<Option<crate::machine::MachineLoad>>,
    /// Latest small owner-computed PTY retention report.
    pub retention: std::sync::Mutex<Option<crate::retention::RetentionReport>>,
    /// sequence mode declared by this peer's hello frame.
    pub event_seq_mode: FedEventSeqMode,
    /// Newest federation generation advertised by this connection. It starts
    /// at legacy for constructors outside the handshake and is set from the
    /// authenticated hello before the peer is registered.
    protocol_version: std::sync::atomic::AtomicU32,
    /// Pending `command` request_ids -> a oneshot the REST handler awaits.
    pub pending: Mutex<HashMap<String, tokio::sync::oneshot::Sender<FedServerMsg>>>,
    connected: std::sync::atomic::AtomicBool,
    /// Whether this connection has delivered a full `SessionSync`. Until it
    /// has, `sessions` holds only what arrived since the reconnect, so rows
    /// missing from it are not evidence those sessions ended.
    synced: std::sync::atomic::AtomicBool,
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
            label: std::sync::Mutex::new(label),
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
        }
    }

    pub fn mark_synced(&self) {
        self.synced.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_synced(&self) -> bool {
        self.synced.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A peer is considered offline if no frame has arrived recently.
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

    /// returns true when the peer's reported window summary changed so the
    /// coordinator invalidates its cached fleet placement snapshot at once.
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
        self.label
            .lock()
            .map(|label| label.clone())
            .unwrap_or_default()
    }

    pub fn set_label(&self, label: String) {
        if let Ok(mut current) = self.label.lock() {
            *current = label;
        }
    }

    /// Record the latest seq for a remote session. The update is in memory;
    /// [`Self::flush_cursors`] makes it durable. The cursor is a resume hint
    /// whose replay is idempotent per (session, seq), so batching the write
    /// costs a little re-delivery after a hard crash and nothing otherwise.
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

    /// Persist the cursors that moved since the last flush. The write runs on
    /// the blocking pool: it is file I/O, and callers are async.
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
            // a lost cursor only costs re-delivery, but a busy disk is no
            // reason to drop it: the next flush rewrites the whole map.
            self.cursors.lock().await.rewrite = true;
        }
    }
}

/// Bytes one peer sent per frame op, reported once a window. A link that
/// carries more than [`RX_REPORT_MIN_BYTES`] in a window logs one line naming
/// its heaviest ops; a quiet link logs nothing.
pub const RX_REPORT_WINDOW: Duration = Duration::from_secs(60);
pub const RX_REPORT_MIN_BYTES: u64 = 1_000_000;

#[derive(Default)]
pub struct RxTally {
    window_started_ms: u64,
    total: u64,
    by_op: HashMap<String, (u64, u64)>,
}

impl RxTally {
    /// Count one frame. Returns the finished window's summary when the window
    /// has elapsed and it carried enough to be worth a line.
    pub fn note(&mut self, frame: &str, now_ms: u64) -> Option<String> {
        self.note_sized(frame_op(frame), frame.len() as u64, now_ms)
    }

    /// Count `bytes` under `key`, for a caller that already knows what it sent.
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

/// The `op` tag of a federation frame. serde writes the internal tag first,
/// so this reads only the frame's head instead of parsing the whole body.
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

/// A peer with no frame within this window is treated as offline (greyed
/// out in the UI). Generous enough that a `ping` every 15s keeps it alive.
pub const PEER_OFFLINE_MS: u64 = 45_000;

pub(crate) const MAX_PEER_TOKEN_AGE_MS: u64 = 12 * 60 * 60 * 1_000;

/// The signed-`hello` challenge is rejected if its `signed_at_ms` is more
/// than this far from the coordinator's clock — a replay/skew guard.
pub const HELLO_SKEW_TOLERANCE_MS: u64 = 5 * 60 * 1_000;

pub const MACHINE_ID_HEADER: &str = "x-team-machine-machine-id";
pub const MACHINE_TOKEN_HEADER: &str = "x-team-machine-machine-token";
pub const MACHINE_SIGNED_AT_HEADER: &str = "x-team-machine-machine-signed-at";
pub const MACHINE_SIGNATURE_HEADER: &str = "x-team-machine-machine-signature";
/// Comma-separated LAN IPv4s of the coordinator, sent on paired-machine
/// REST responses so a participant on the same network can route direct
/// instead of through the tailnet. Same contents as `HelloAck`'s
/// `coordinator_lan`, which serves the daemon's peer socket.
pub const COORDINATOR_LAN_HEADER: &str = "x-team-machine-coordinator-lan";
/// Budget per cached LAN URL when selecting a coordinator route. A live
/// LAN answers in milliseconds; anything slower is a stale cache entry
/// (DHCP move, left the network) and must fail fast to the tailnet URL.
pub const LAN_ROUTE_PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// Budget per cached LAN URL when dialing the coordinator WebSocket: TCP
/// connect plus the HTTP upgrade on a live LAN is milliseconds.
pub const LAN_DIAL_TIMEOUT: Duration = Duration::from_millis(500);

/// The canonical byte string a participant signs in its `hello` and the
/// coordinator verifies. Binding the machine id, the presented token, and
/// a timestamp means a captured signature cannot be replayed against a
/// different identity, a rotated token, or a stale clock window.
pub fn hello_signing_payload(machine_id: &str, token: &str, signed_at_ms: u64) -> Vec<u8> {
    format!("team-machine-federation-hello\n{machine_id}\n{token}\n{signed_at_ms}").into_bytes()
}

/// The coordinator's registry of connected peers, keyed by machine id.
pub type PeerRegistry = Arc<RwLock<HashMap<String, Arc<PeerFanout>>>>;

// ===========================================================================
// coordinator-side: handle one inbound /federation connection
// ===========================================================================

/// Outcome of authenticating a `hello` frame against the peers directory.
pub enum HelloAuth {
    /// Identity proven, bearer matched, timestamp fresh — the peer record.
    Ok(PeerRecord),
    /// No `peers/<id>.json` — the machine was never paired, or was kicked.
    Unknown,
    /// The presented bearer does not hash to the stored `token_hash`
    /// (stale after a rotation, or simply wrong).
    BadToken,
    /// The ed25519 signature did not verify against the peer's stored
    /// pubkey — the `hello` was forged or tampered with.
    BadSignature,
    /// `signed_at_ms` is too far from the coordinator clock (replay/skew).
    StaleHello,
}

impl HelloAuth {
    /// Why the peer was rejected — a one-line reason for the `kick` frame.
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

/// Authenticate a signed `hello` (`plans/remote.md` §8, phase R6).
///
/// All four must hold, in order:
///   1. the machine is a paired peer (`peers/<id>.json` exists),
///   2. `signed_at_ms` is within [`HELLO_SKEW_TOLERANCE_MS`] of now,
///   3. the ed25519 `signature` verifies against the peer's *stored*
///      pubkey over [`hello_signing_payload`] — proving machine identity,
///   4. the presented bearer hashes to the stored `token_hash`.
///
/// The pubkey carried inside the `hello` frame is deliberately ignored —
/// only the pubkey recorded at pairing time is trusted, so a peer cannot
/// re-key itself behind the operator's back.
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

// ===========================================================================
// participant-side: the offline event queue
// ===========================================================================

/// A single queued, not-yet-sent event (`federation/queue/<session-id>-<seq>.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedEvent {
    pub seq: u64,
    pub session_id: String,
    pub event: Json,
}

/// the participant's on-disk offline queue. events land here whenever the
/// federation client cannot reach the coordinator; on reconnect they are
/// drained in a deterministic session/seq order.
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

    /// append an event to the queue.
    pub fn push(ev: &QueuedEvent) -> Result<()> {
        let dir = paths::federation_queue_dir()?;
        let path = Self::event_path(&dir, &ev.session_id, ev.seq);
        let json = serde_json::to_vec(ev).context("serialize queued event")?;
        fs::write(&path, json).with_context(|| format!("write {}", path.display()))?;
        Ok(())
    }

    /// read every queued event in deterministic filename order.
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

    /// remove a queued event once it has been confirmed sent.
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

    /// How many events are currently queued.
    pub fn depth() -> Result<usize> {
        let dir = paths::federation_queue_dir()?;
        Ok(fs::read_dir(&dir)?
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
            .count())
    }
}

// ===========================================================================
// reconnect backoff (remote.md §7 "offline semantics")
// ===========================================================================

/// Backoff schedule for the participant federation client. a coordinator
/// restart (every runtime deploy) is back within seconds, so the first half
/// minute keeps dialing every few seconds, then every 10s: a refused dial
/// costs nothing, while a 30s or 60s step leaves every peer offline up to a
/// minute after a coordinator whose boot ran long.
pub struct Backoff {
    step: usize,
}

impl Backoff {
    pub fn new() -> Self {
        Backoff { step: 0 }
    }

    /// The next delay; advances the schedule. Saturates at 10s.
    pub fn next(&mut self) -> Duration {
        const SCHEDULE: [u64; 8] = [1, 2, 2, 3, 3, 5, 5, 10];
        let secs = SCHEDULE[self.step.min(SCHEDULE.len() - 1)];
        if self.step < SCHEDULE.len() - 1 {
            self.step += 1;
        }
        Duration::from_secs(secs)
    }

    /// Reset after a successful connect.
    pub fn reset(&mut self) {
        self.step = 0;
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff::new()
    }
}

// ===========================================================================
// pairing: coordinator-side token store
// ===========================================================================

/// In-memory store of live one-shot pairing tokens on the coordinator.
/// Tokens are never persisted — a coordinator restart invalidates pending
/// invites, which is the safe default.
#[derive(Clone, Default)]
pub struct PairTokenStore {
    inner: Arc<Mutex<HashMap<String, PairToken>>>,
}

impl PairTokenStore {
    pub fn new() -> Self {
        PairTokenStore::default()
    }

    /// Mint and store a one-shot token.
    pub async fn mint(&self, label: String, ttl: Duration) -> PairToken {
        let token = PairToken::mint(label, ttl);
        self.inner
            .lock()
            .await
            .insert(token.token.clone(), token.clone());
        token
    }

    /// Consume a token: returns it (and removes it) iff it exists and is
    /// not expired. One-shot — a second consume of the same token fails.
    pub async fn consume(&self, token: &str) -> Option<PairToken> {
        let now = crate::session::now_ms();
        let mut guard = self.inner.lock().await;
        // sweep expired entries opportunistically.
        guard.retain(|_, t| !t.is_expired(now));
        match guard.remove(token) {
            Some(t) if !t.is_expired(now) => Some(t),
            _ => None,
        }
    }
}

/// An ack's payload as sent: a present `null` is the owner's answer (a
/// session with no final output), so it decodes as `Some(Null)`; only an
/// absent field is `None`. Plain `Option<Json>` folds the two together, which
/// read every null answer as a malformed ack.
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
                    // the origin has to survive the hop, or the coordinator renders
                    // a participant's alert with no idea which machine raised it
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

            // Read receipts ride the same lane: the reader's mark must reach the
            // origin verbatim so `tm session inbox list` agrees on both machines.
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

        // Old mutation frames carry no actor proof, so an updated owner must
        // reject them while read-only fleet connections continue to reconnect.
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
                    wake_cold: false,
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
        // second consume fails — one-shot.
        assert!(store.consume(&t.token).await.is_none());
    }

    #[test]
    fn federation_authenticates_hello_and_rekeyed_connections() {
        {
            let (_guard, _dir) = crate::test_env::EnvGuard::temp_state_home();

            // a paired peer with a known keypair + token.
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

            // a correctly signed, fresh, well-tokened hello authenticates.
            let sig = sign(machine.id(), &token, now);
            assert!(matches!(
                authenticate_hello(machine.id(), &token, now, &sig),
                HelloAuth::Ok(_)
            ));

            // a tampered signature (signed payload != presented) is rejected.
            let forged = sign(machine.id(), "wrong-token", now);
            assert!(matches!(
                authenticate_hello(machine.id(), &token, now, &forged),
                HelloAuth::BadSignature
            ));

            // an empty/garbage signature is rejected.
            assert!(matches!(
                authenticate_hello(machine.id(), &token, now, ""),
                HelloAuth::BadSignature
            ));

            // a stale timestamp is rejected even with a valid signature.
            let stale = now - HELLO_SKEW_TOLERANCE_MS - 1;
            let stale_sig = sign(machine.id(), &token, stale);
            assert!(matches!(
                authenticate_hello(machine.id(), &token, stale, &stale_sig),
                HelloAuth::StaleHello
            ));

            // a properly signed hello with the wrong bearer is BadToken.
            let bad_tok = "not-the-token";
            let bad_tok_sig = sign(machine.id(), bad_tok, now);
            assert!(matches!(
                authenticate_hello(machine.id(), bad_tok, now, &bad_tok_sig),
                HelloAuth::BadToken
            ));

            // an unknown machine (no peer record) is rejected outright.
            let other_sig = sign("mc-nobody", &token, now);
            assert!(matches!(
                authenticate_hello("mc-nobody", &token, now, &other_sig),
                HelloAuth::Unknown
            ));

            // a rotate lost to a disconnect: the peer comes back with the bearer
            // it held, which still authenticates and re-arms the rotation.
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

            // the re-sent bearer replaces the lost one; the held bearer stays valid.
            let mut rec3 = back;
            let new_token = random_hex(16);
            rec3.rotate_token(&new_token).expect("rotate again");
            let lost_sig = sign(machine.id(), &lost_token, now);
            assert!(matches!(
                authenticate_hello(machine.id(), &lost_token, now, &lost_sig),
                HelloAuth::BadToken
            ));

            // presenting the rotated-in bearer confirms it and retires the old one.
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

            // First rotation: token0 becomes previous, token1 becomes current.
            let token1 = random_hex(16);
            rec.rotate_token(&token1).expect("rotate 1");
            rec = PeerRecord::load(machine.id())
                .expect("load")
                .expect("exists");
            assert_eq!(rec.token_hash, sha256_hex(token1.as_bytes()));
            assert_eq!(rec.previous_token_hash, Some(sha256_hex(token0.as_bytes())));

            // Peer stays connected. Second rotation after token1 ages out normally:
            let token2 = random_hex(16);
            rec.rotate_token(&token2).expect("rotate 2");
            assert_eq!(rec.token_hash, sha256_hex(token2.as_bytes()));
            // token1 MUST become previous_token_hash so a peer holding token1
            // can authenticate if the connection drops!
            assert_eq!(rec.previous_token_hash, Some(sha256_hex(token1.as_bytes())));

            // Authenticate with token1: must succeed!
            let sig1 = sign(&token1);
            assert!(matches!(
                authenticate_hello(machine.id(), &token1, now, &sig1),
                HelloAuth::Ok(_)
            ));

            // The older token0 from 2 rotations ago is retired.
            let sig0 = sign(&token0);
            assert!(matches!(
                authenticate_hello(machine.id(), &token0, now, &sig0),
                HelloAuth::BadToken
            ));
        }
    }
}
