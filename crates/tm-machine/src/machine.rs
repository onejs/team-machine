//! Stable per-machine identity.
//!
//! Every host running Team Machine gets one identity, stored at
//! `~/.team-machine/machine.json`. It is generated lazily the first time
//! anything needs it (first `tm run`, first daemon start, first
//! `tm machine show`). Its id and keys are immutable; its user-editable
//! label may change, while its session prefix may only accept a coordinator
//! assignment before the first compact id is minted. The ed25519 keypair is the
//! federation trust root (`plans/remote.md` §7, §8) — the file is written mode 0600 so
//! the private key never leaks via group/other read.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use rand::{TryRngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::paths;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn mach_host_self() -> libc::mach_port_t;
    static mut mach_task_self_: libc::mach_port_t;
    fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;
}

/// An ed25519 keypair, both halves base64-encoded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Keypair {
    /// base64 of the 32-byte ed25519 public key.
    pub public: String,
    /// base64 of the 32-byte ed25519 signing (private) key.
    pub private: String,
}

impl Keypair {
    /// Generate a fresh ed25519 keypair from the OS CSPRNG.
    fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(seed.as_mut())
            .expect("operating-system CSPRNG failed");
        let signing =
            Ed25519KeyPair::from_seed_unchecked(seed.as_ref()).expect("32-byte ed25519 seed");
        Keypair {
            public: BASE64.encode(signing.public_key().as_ref()),
            private: BASE64.encode(seed.as_ref()),
        }
    }

    /// Reconstruct the ed25519 signing key from the stored base64 private
    /// half.
    fn signing_key(&self) -> Result<Ed25519KeyPair> {
        let bytes = Zeroizing::new(
            BASE64
                .decode(&self.private)
                .context("decode ed25519 private key")?,
        );
        if bytes.len() != 32 {
            bail!("ed25519 private key must be 32 bytes");
        }
        Ed25519KeyPair::from_seed_unchecked(&bytes)
            .map_err(|e| anyhow!("invalid ed25519 private key: {e}"))
    }

    /// Sign `message` with this keypair's private key. The signature is
    /// returned base64-encoded — the wire form used in federation `hello`.
    pub fn sign(&self, message: &[u8]) -> Result<String> {
        let signing = self.signing_key()?;
        let sig = signing.sign(message);
        Ok(BASE64.encode(sig.as_ref()))
    }
}

pub const ENCRYPTION_KEYPAIR_VERSION: u8 = 1;

/// The encryption key algorithm persisted in [`EncryptionKeypair`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub enum EncryptionKeyAlgorithm {
    #[serde(rename = "X25519")]
    X25519,
}

/// This machine's device-encryption keypair. It is deliberately independent
/// from [`Keypair`], which remains the Ed25519 federation identity.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptionKeypair {
    pub version: u8,
    pub algorithm: EncryptionKeyAlgorithm,
    /// Unpadded base64url of the 32-byte X25519 public key.
    pub public_key: String,
    /// Unpadded base64url of the 32-byte X25519 private key.
    pub private_key: String,
}

impl EncryptionKeypair {
    /// Generate a dedicated X25519 keypair directly from the operating-system
    /// CSPRNG. The Ed25519 identity is never an input to this operation.
    fn generate() -> Result<Self> {
        let mut private = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut private)
            .map_err(|error| anyhow!("operating-system CSPRNG failed: {error}"))?;
        let public = crate::crypto::x25519_public(&private)?;
        Ok(Self {
            version: ENCRYPTION_KEYPAIR_VERSION,
            algorithm: EncryptionKeyAlgorithm::X25519,
            public_key: URL_SAFE_NO_PAD.encode(public),
            private_key: URL_SAFE_NO_PAD.encode(private),
        })
    }

    fn validate(&self) -> Result<()> {
        if self.version != ENCRYPTION_KEYPAIR_VERSION {
            bail!(
                "unsupported machine encryption keypair version {}",
                self.version
            );
        }
        let private: [u8; 32] = URL_SAFE_NO_PAD
            .decode(&self.private_key)
            .context("decode X25519 private key")?
            .try_into()
            .map_err(|_| anyhow!("X25519 private key must be 32 bytes"))?;
        let public: [u8; 32] = URL_SAFE_NO_PAD
            .decode(&self.public_key)
            .context("decode X25519 public key")?
            .try_into()
            .map_err(|_| anyhow!("X25519 public key must be 32 bytes"))?;
        if crate::crypto::x25519_public(&private)? != public {
            bail!("stored X25519 public key does not match its private key");
        }
        Ok(())
    }
}

impl Machine {
    /// The 32-byte X25519 private half of this machine's enrollment key, when it
    /// has one. `None` means the machine has never enrolled, which is different
    /// from an unreadable key and must not be collapsed into one answer.
    ///
    /// This is a decode of already-persisted material and never generates: only
    /// `begin_encryption_enrollment` may install a keypair, so no read path can
    /// rotate the key a paired phone has pinned.
    pub fn encryption_private_key(&self) -> Result<Option<[u8; 32]>> {
        let Some(keypair) = self.encryption_keypair.as_ref() else {
            return Ok(None);
        };
        keypair.validate()?;
        let private: [u8; 32] = URL_SAFE_NO_PAD
            .decode(&keypair.private_key)
            .context("decode X25519 private key")?
            .try_into()
            .map_err(|_| anyhow!("X25519 private key must be 32 bytes"))?;
        Ok(Some(private))
    }
}

impl std::fmt::Debug for EncryptionKeypair {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EncryptionKeypair")
            .field("version", &self.version)
            .field("algorithm", &self.algorithm)
            .field("public_key", &self.public_key)
            .field("private_key", &"<redacted>")
            .finish()
    }
}

/// Verify that `signature_b64` is a valid ed25519 signature of `message`
/// under the base64-encoded `pubkey_b64`. Used coordinator-side to prove a
/// federation `hello` really came from the machine that owns that pubkey
/// (`plans/remote.md` §8, phase R6).
pub fn verify_signature(pubkey_b64: &str, message: &[u8], signature_b64: &str) -> Result<()> {
    let pub_bytes = BASE64
        .decode(pubkey_b64)
        .context("decode ed25519 public key")?;
    let pub_arr: [u8; 32] = pub_bytes
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("ed25519 public key must be 32 bytes"))?;

    let sig_bytes = BASE64
        .decode(signature_b64)
        .context("decode ed25519 signature")?;
    let sig_arr: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("ed25519 signature must be 64 bytes"))?;
    UnparsedPublicKey::new(&ED25519, pub_arr)
        .verify(message, &sig_arr)
        .map_err(|e| anyhow!("ed25519 signature verification failed: {e}"))
}

/// This machine's stable identity. Serialized verbatim to
/// `~/.team-machine/machine.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Machine {
    /// Stable id, `mc-<base36-rand>`. Generated once, never regenerated.
    pub id: String,
    /// User-editable label; defaults to the hostname at first init.
    pub label: String,
    /// immutable human session-id namespace assigned to this stable machine.
    /// lowercase letters only; the decimal serial begins at the first digit.
    #[serde(default)]
    pub session_prefix: String,
    /// Hostname resolved at write time — a hint, not authoritative.
    pub hostname: String,
    /// Unix-ms timestamp of first init.
    pub created_at_ms: u64,
    /// ed25519 keypair for federation auth.
    pub keypair: Keypair,
    /// Dedicated X25519 keypair, created only when encryption enrollment
    /// starts. Existing machine records deserialize with no keypair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_keypair: Option<EncryptionKeypair>,
}

/// Lightweight machine load signal for federation and `/api/machines`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
pub struct MachineLoad {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operating_system: Option<String>,
    /// OS product version (e.g. `27.2.1` on macOS) for minimum-OS placement checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    /// 1-minute load average from `getloadavg(3)`.
    pub load_1m: f64,
    /// 5-minute load average from `getloadavg(3)`.
    pub load_5m: f64,
    /// 15-minute load average from `getloadavg(3)`.
    pub load_15m: f64,
    /// Logical core count from the standard library's parallelism probe.
    pub cores: u64,
    /// Internal battery charge percentage when macOS reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
    /// Categorical memory pressure from the kernel (plus an active macOS
    /// out-of-application-memory modal when one remains onscreen).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_pressure: Option<MemoryPressureLevel>,
    /// idle cpu share over the interval since the previous sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_idle_percent: Option<f64>,
    /// idle cpu share across five minutes of kernel tick history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_idle_5m_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_busy_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_available_bytes: Option<u64>,
    /// free bytes on the configured job volume, or HOME when unconfigured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes: Option<u64>,
    /// free bytes on HOME, where provider state, logs and simulator data live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_disk_free_bytes: Option<u64>,
    /// whether the console user owns a live Aqua session that can draw.
    /// `false` after WindowServer falls back to the login window while a
    /// detached gui session still has Dock and Finder. linux omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_aqua: Option<bool>,
    /// Screen Recording approval for the installed tm-agent executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_screen_recording: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_disk_is_home: Option<bool>,
    /// mounted local user storage, independent of job-volume admission policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_volumes: Option<Vec<crate::storage::StorageVolume>>,
    /// configured storage paths that do not answer a create within seconds. empty
    /// when all answer; an older binary omits it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stalled_volumes: Vec<crate::storage::StalledVolume>,
    /// processes stuck in uninterruptible wait (ps `U` on macOS, `D` on
    /// linux), almost always blocked on a saturated disk. cpu idle reads high
    /// while a checkout volume stalls, so placement weighs this beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_stalled_processes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_sessions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_remote_sessions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulator_claims: Option<u32>,
    /// Live agent sessions that are working or changed state in the last ten
    /// minutes; shells and hours-idle agents are left out. Placement weighs
    /// these, since an idle session costs no CPU. `None` is an older binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_sessions: Option<u32>,
    /// The part of `active_sessions` launched with an execution target, whose
    /// shell runs on another host. `None` is an older binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_remote_sessions: Option<u32>,
    /// Active remote sessions on this machine, grouped by their shell host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_sessions_by_host: Option<std::collections::BTreeMap<String, u32>>,
    /// When this load snapshot was measured, independent of connection health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_at_ms: Option<u64>,
    /// Cumulative count of heavy command refusals by the policy hook on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_command_refusals: Option<u64>,
    /// Resource windows held and waiting here; `None` is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<WindowSummary>,
    /// Which transports this machine can currently be reached over; `None` is
    /// an older binary or a sample that has not read them yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routes: Option<RouteReport>,
}

/// State of this machine's Tailscale node, from its own daemon.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TailnetState {
    /// connected: the node holds a tailnet address and peers can dial it.
    Up,
    /// logged in but switched off (`WantRunning=false`); `tailscale up` revives it.
    Stopped,
    /// the node needs an interactive login or admin approval.
    NeedsLogin,
    /// no Tailscale on this machine, so no tailnet route is expected.
    Absent,
    /// Tailscale answered with a state this build does not classify.
    Unknown,
}

/// Per-transport reachability a machine reports about itself. The coordinator
/// carries it beside the load so every reader sees the same facts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct RouteReport {
    pub tailnet: TailnetState,
    /// private IPv4 addresses on this machine's LAN interfaces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lan: Vec<String>,
}

impl RouteReport {
    /// What is wrong while the machine is still connected, for a reader that
    /// must not call a half-reachable machine healthy.
    pub fn degraded(&self) -> Option<&'static str> {
        match self.tailnet {
            TailnetState::Stopped => Some("tailnet stopped"),
            TailnetState::NeedsLogin => Some("tailnet needs login"),
            TailnetState::Up | TailnetState::Absent | TailnetState::Unknown => None,
        }
    }

    /// A machine whose tailnet is installed but down is reachable only over
    /// the LAN, which is not what the rest of the fleet dials.
    pub fn tailnet_lost(&self) -> bool {
        matches!(
            self.tailnet,
            TailnetState::Stopped | TailnetState::NeedsLogin
        )
    }

    /// Whether two addresses on the same /24 exist in both reports. Two Macs
    /// can hold the identical address on a VM bridge; identical addresses do
    /// not make a shared network.
    fn shares_lan(&self, other: &RouteReport) -> bool {
        let subnet = |ip: &str| ip.rsplit_once('.').map(|(net, _)| net.to_string());
        self.lan.iter().any(|mine| {
            other
                .lan
                .iter()
                .any(|theirs| mine != theirs && subnet(mine) == subnet(theirs))
        })
    }

    /// The reason `from` cannot reach `to` directly, or `None` when a route
    /// exists or the reports prove nothing. Only a proven loss refuses: one
    /// side holds a live tailnet, the other's tailnet is down, and they share
    /// no LAN.
    pub fn route_loss(from: &RouteReport, to: &RouteReport) -> Option<String> {
        let (up, down, which) = match (from.tailnet, to.tailnet) {
            (TailnetState::Up, _) if to.tailnet_lost() => (from, to, "target"),
            (_, TailnetState::Up) if from.tailnet_lost() => (to, from, "caller"),
            _ => return None,
        };
        if up.shares_lan(down) {
            return None;
        }
        let state = match down.tailnet {
            TailnetState::NeedsLogin => "needs login",
            _ => "is stopped",
        };
        Some(format!(
            "no route from the caller: the {which}'s tailnet {state} and they share no LAN"
        ))
    }
}

/// zero leaves quiet holds unbounded until engine configuration sets a limit.
pub const QUIET_MAX_MS: u64 = 0;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct HeavyAdmissionCounts {
    pub live_agents: u32,
    pub held_jobs: u32,
}

/// Resource windows on a machine (plans/fleet-policy.md §3), carried in its
/// load sample so placement and fleet status see them. Absent means unknown
/// (an older binary), never "no windows held".
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct WindowSummary {
    /// jobs whose governor pause intent has not yet been recovered.
    #[serde(default)]
    pub governor_paused_jobs: u32,
    pub heavy_held: u32,
    /// cores promised to held windows, also seen by fleet placement.
    #[serde(default)]
    pub heavy_reserved_cores: u32,
    pub heavy_waiting: u32,
    /// cores the queued heavy requests ask for. a new request waits behind
    /// them, so placement charges them like held cores.
    #[serde(default)]
    pub heavy_waiting_cores: u32,
    /// the highest aged priority among queued heavy requests: a new request
    /// at or below it waits behind them. `None` when none waits, or from an
    /// older binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_waiting_priority: Option<i64>,
    /// a quiet window is running: the machine yields placement.
    pub quiet: bool,
    /// a quiet window is waiting to start.
    #[serde(default)]
    pub quiet_waiting: bool,
    /// whether the first live quiet waiter blocks a new ordinary heavy request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_blocks_heavy: Option<bool>,
    /// legacy heavy policy value: zero disables; positive enables core-sized
    /// admission. `None` from older binaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_slots: Option<u32>,
    /// current counts on hosts with explicit heavy job and agent limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_admission_counts: Option<HeavyAdmissionCounts>,
    /// held grants reserve memory an unsized heavy request needs all of.
    #[serde(default)]
    pub heavy_memory_full: bool,
    /// when the running quiet window was actually granted, distinct from the
    /// request's arrival time; `None` when no quiet window runs or when the
    /// record predates grant timestamps (legacy: age unknown, never invented).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_granted_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_lease_ms: Option<u64>,
    /// maximum heavy lease currently available while the quiet queue is idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_lend_max_ms: Option<u64>,
}

impl WindowSummary {
    pub fn recovery_blocker(paused_jobs: u32) -> Option<String> {
        (paused_jobs > 0).then(|| {
            format!(
                "{paused_jobs} governor-paused jobs await recovery; the governor resumes jobs that fit spare CPU capacity above its floor (`tm machine load` names each job and its session)"
            )
        })
    }

    /// a proven overlong quiet hold: the grant's own age, not its queue age,
    /// is past the lease stored when it was admitted.
    pub fn quiet_defect_at(&self, now_ms: u64) -> Option<String> {
        if !self.quiet {
            return None;
        }
        let quiet_max_ms = self.quiet_lease_ms?;
        let held_ms = now_ms.saturating_sub(self.quiet_granted_ms?);
        if held_ms <= quiet_max_ms {
            return None;
        }
        Some(format!(
            "quiet window held {} past the {} limit (defect: report the holder via `tm machine windows`, do not silently steer load elsewhere)",
            Self::age(held_ms),
            Self::limit_label(quiet_max_ms),
        ))
    }

    /// [`Self::heavy_blocker`], but a proven overlong quiet hold reports the
    /// defect diagnostic instead of the generic quiet reason.
    pub fn heavy_blocker_at(&self, now_ms: u64) -> Option<String> {
        if let Some(defect) = self.quiet_defect_at(now_ms) {
            return Some(defect);
        }
        self.heavy_blocker()
    }

    fn limit_label(quiet_max_ms: u64) -> String {
        if quiet_max_ms.is_multiple_of(60_000) {
            format!("{}m", quiet_max_ms / 60_000)
        } else if quiet_max_ms.is_multiple_of(1_000) {
            format!("{}s", quiet_max_ms / 1_000)
        } else {
            format!("{quiet_max_ms}ms")
        }
    }

    fn age(held_ms: u64) -> String {
        let secs = held_ms / 1000;
        if secs >= 60 {
            format!("{}m", secs / 60)
        } else {
            format!("{secs}s")
        }
    }

    /// why a heavy request made here now would not be granted, in the order
    /// `windows::decide` checks; `None` admits it. the CPU floor is left to
    /// placement, which reads the idle sample itself. waiting heavy requests
    /// are not a blocker: the caller judges core capacity from the same
    /// sample with `heavy_waiting_cores` charged, and local admission grants a
    /// later request when the idle host fits it beside the waiter, so a queue
    /// alone must not hold idle cores out of the pool.
    pub fn heavy_blocker(&self) -> Option<String> {
        if let Some(reason) = Self::recovery_blocker(self.governor_paused_jobs) {
            return Some(reason);
        }
        if self.quiet {
            return Some("a quiet window is running".into());
        }
        if self.quiet_blocks_heavy.unwrap_or(self.quiet_waiting) {
            return Some("an earlier quiet request goes first".into());
        }
        // positive legacy slot counts enable heavy work; capacity is checked
        // against the load sample and reserved cores by the caller.
        if self.heavy_slots == Some(0) {
            return Some("this machine takes no heavy windows".into());
        }
        None
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressureLevel {
    Normal,
    Warning,
    Critical,
}

/// Current load snapshot. Returns `None` only when the platform cannot provide
/// all three `getloadavg` samples.
pub fn current_load() -> Option<MachineLoad> {
    let mut load = current_admission_load()?;
    load.io_stalled_processes = current_io_stalled_processes();
    Some(load)
}

/// online cpus of the whole host. `available_parallelism` shrinks to the cpu
/// quota or affinity of the caller's cgroup scope, so a nested check inside a
/// 6-core build scope paired the host-wide idle sample and host-wide window
/// reservations with 6 cores and read a 128-core host as full.
pub fn host_cores() -> u64 {
    // safety: sysconf only reads a system constant.
    let online = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if online > 0 { online as u64 } else { 0 }
}

/// the load a one-shot admission or placement check reads: everything but the
/// disk-wait census, whose two `ps` reads a second apart held every short
/// `tm window run` for a second it never consulted.
/// Parse a dot-separated numeric OS version such as `27.0` or `27.2.1`.
pub fn parse_os_version(raw: &str) -> Option<Vec<u32>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .split('.')
        .map(|part| part.parse::<u32>().ok())
        .collect()
}

/// Returns true when numeric OS version `actual` is greater than or equal to `min`.
pub fn os_version_meets(actual: &str, min: &str) -> bool {
    let (Some(actual), Some(min)) = (parse_os_version(actual), parse_os_version(min)) else {
        return false;
    };
    let len = actual.len().max(min.len());
    for i in 0..len {
        let a = actual.get(i).copied().unwrap_or(0);
        let b = min.get(i).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    true
}

/// Cached OS product version for this host (`sw_vers -productVersion` on macOS).
pub fn current_os_version() -> Option<String> {
    static OS_VERSION: OnceLock<Option<String>> = OnceLock::new();
    OS_VERSION
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                let output = std::process::Command::new("/usr/bin/sw_vers")
                    .arg("-productVersion")
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    .ok()?;
                if !output.status.success() {
                    return None;
                }
                let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
                parse_os_version(&version).map(|_| version)
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        })
        .clone()
}

pub fn current_admission_load() -> Option<MachineLoad> {
    let [load_1m, load_5m, load_15m] = current_loadavg()?;
    let home_disk_free_bytes = current_disk_free_bytes();
    let (cpu_idle_percent, cpu_idle_5m_percent) = sampled_cpu_idle().unwrap_or_default();
    Some(MachineLoad {
        operating_system: Some(std::env::consts::OS.into()),
        os_version: current_os_version(),
        load_1m,
        load_5m,
        load_15m,
        cores: host_cores(),
        battery_percent: current_battery_percent(),
        memory_pressure: current_memory_pressure(),
        cpu_idle_percent,
        cpu_idle_5m_percent,
        gpu_busy_percent: current_gpu_busy_percent(),
        memory_available_bytes: current_memory_available_bytes(),
        disk_free_bytes: home_disk_free_bytes,
        home_disk_free_bytes,
        console_aqua: console_aqua_session(),
        agent_screen_recording: None,
        work_disk_is_home: Some(true),
        storage_volumes: crate::storage::current_storage_volumes(),
        stalled_volumes: Vec::new(),
        io_stalled_processes: None,
        live_sessions: None,
        live_remote_sessions: None,
        simulator_claims: None,
        active_sessions: None,
        active_remote_sessions: None,
        remote_sessions_by_host: None,
        sampled_at_ms: Some(now_ms()),
        heavy_command_refusals: None,
        windows: None,
        routes: None,
    })
}

/// processes that stayed in uninterruptible wait across two samples. one
/// snapshot counted every git status or file read that happened to be on the
/// disk at that instant, so a busy but healthy volume read as stalled and
/// refused launches. `None` when `ps` will not answer: unknown, never zero.
fn current_io_stalled_processes() -> Option<u32> {
    struct Sample {
        at: Instant,
        pids: Vec<u32>,
        stalled: u32,
    }
    static PREVIOUS: OnceLock<Mutex<Option<Sample>>> = OnceLock::new();
    let mut previous = PREVIOUS.get_or_init(|| Mutex::new(None)).lock().ok()?;
    // a pair closer than the interval would count a short read as a stall, and
    // each `ps` costs about 20ms of cpu, so the daemon's two-second load samples
    // reuse one pair for `IO_STALL_REUSE`.
    if let Some(sample) = previous
        .as_ref()
        .filter(|sample| sample.at.elapsed() < IO_STALL_REUSE)
    {
        return Some(sample.stalled);
    }
    let before = match previous
        .take()
        .filter(|sample| sample.at.elapsed() <= IO_STALL_PAIR_MAX_AGE)
    {
        Some(sample) => sample.pids,
        None => {
            let pids = read_io_stalled_pids()?;
            std::thread::sleep(IO_STALL_PAIR_INTERVAL);
            pids
        }
    };
    let pids = read_io_stalled_pids()?;
    let stalled = pids.iter().filter(|pid| before.contains(pid)).count() as u32;
    *previous = Some(Sample {
        at: Instant::now(),
        pids,
        stalled,
    });
    Some(stalled)
}

const IO_STALL_PAIR_INTERVAL: Duration = Duration::from_secs(1);
const IO_STALL_REUSE: Duration = Duration::from_secs(10);
const IO_STALL_PAIR_MAX_AGE: Duration = Duration::from_secs(30);

fn read_io_stalled_pids() -> Option<Vec<u32>> {
    let output = std::process::Command::new("ps")
        .args(["-Ao", "pid=,stat="])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(io_stalled_pids(&String::from_utf8_lossy(&output.stdout)))
}

/// a niced process (`N`) runs at background io priority, which the kernel
/// throttles on purpose, so its long waits say nothing about the disk.
fn io_stalled_pids(ps_pid_stat: &str) -> Vec<u32> {
    let stalled = if cfg!(target_os = "macos") { 'U' } else { 'D' };
    ps_pid_stat
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            fields
                .next()
                .filter(|stat| stat.starts_with(stalled) && !stat.contains('N'))
                .map(|_| pid)
        })
        .collect()
}

/// Cached placement ranking published by the local daemon for the policy hook
/// to read fast without network round trips.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CachedPlacementRanking {
    pub updated_at_ms: u64,
    pub local_machine_id: String,
    pub local_machine_label: String,
    pub local_cpu_idle_percent: Option<f64>,
    /// this machine's heavy CPU idle floor from the admission policy command.
    #[serde(default)]
    pub local_heavy_minimum_idle_percent: Option<f64>,
    pub candidates: Vec<CachedCandidate>,
}

/// a ranking older than this no longer describes the machine.
pub const PLACEMENT_CACHE_FRESH_MS: u64 = 90_000;

static PLACEMENT_CACHE_MEM: std::sync::LazyLock<
    std::sync::RwLock<
        std::collections::HashMap<
            std::path::PathBuf,
            (std::time::SystemTime, CachedPlacementRanking),
        >,
    >,
> = std::sync::LazyLock::new(|| std::sync::RwLock::new(std::collections::HashMap::new()));

/// The daemon's placement ranking when it is fresh; otherwise why it cannot
/// be used, for a caller to print.
pub fn read_fresh_placement_cache(now_ms: u64) -> Result<CachedPlacementRanking, &'static str> {
    let path =
        crate::paths::placement_cache_path().map_err(|_| "local placement cache is missing")?;
    read_fresh_placement_cache_from_path(&path, now_ms)
}

pub fn read_fresh_placement_cache_from_path(
    path: &std::path::Path,
    now_ms: u64,
) -> Result<CachedPlacementRanking, &'static str> {
    let meta = std::fs::metadata(path).map_err(|_| "local placement cache is missing")?;
    let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);

    if let Ok(guard) = PLACEMENT_CACHE_MEM.read()
        && let Some((cached_mtime, cached)) = guard.get(path)
        && *cached_mtime == mtime
    {
        if now_ms.saturating_sub(cached.updated_at_ms) > PLACEMENT_CACHE_FRESH_MS {
            return Err("placement cache is stale");
        }
        return Ok(cached.clone());
    }

    let raw = std::fs::read(path).map_err(|_| "local placement cache is missing")?;
    let cache: CachedPlacementRanking =
        serde_json::from_slice(&raw).map_err(|_| "local placement cache is corrupted")?;
    if now_ms.saturating_sub(cache.updated_at_ms) > PLACEMENT_CACHE_FRESH_MS {
        return Err("placement cache is stale");
    }
    if let Ok(mut guard) = PLACEMENT_CACHE_MEM.write() {
        guard.insert(path.to_path_buf(), (mtime, cache.clone()));
    }
    Ok(cache)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CachedCandidate {
    pub machine_id: String,
    pub label: String,
    pub online: bool,
    pub cpu_idle_percent: Option<f64>,
    pub cores: u64,
    pub live_sessions: u32,
    pub eligible: bool,
    pub score: Option<f64>,
    pub reason: String,
    /// placed only when no pool machine is eligible (machine policy).
    #[serde(default)]
    pub last_resort: bool,
    /// why heavy work sent here would queue ([`WindowSummary::heavy_blocker`]);
    /// `None` admits it now or the machine's windows are unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_blocker: Option<String>,
    #[serde(default)]
    pub project_paths: Vec<String>,
    #[serde(default)]
    pub projects: Vec<CachedProject>,
}

impl CachedCandidate {
    /// the name a person or `tm exec` uses for this machine.
    pub fn host(&self) -> &str {
        if self.label.is_empty() {
            &self.machine_id
        } else {
            &self.label
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CachedProject {
    pub name: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_commit: Option<String>,
}

/// minimum gap between kernel tick readings. faster callers reuse the last
/// value instead of dividing sub-tick noise (or a zero-length interval,
/// which the kernel occasionally hands back as an unchanged snapshot) into
/// a 0% or 100% spike that would fail or skew a placement decision.
const CPU_SAMPLE_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// seed re-reads are this far apart, up to this many of them: the kernel
/// holds host tick counters still for hundreds of ms at a time, and a fixed
/// two-read seed landed in a still window a quarter of its calls, failing
/// heavy admission with no sample at all.
const CPU_SEED_INTERVAL: Duration = Duration::from_millis(100);
const CPU_SEED_READS: u32 = 20;

/// the seed's second reading lands at least this far after the first. the
/// first advancing counters (~100ms) are a burst sample, the way top's first
/// row is a since-boot average: neither describes the machine. a full window
/// later matches top's second sample.
const CPU_SEED_MIN_WINDOW: Duration = Duration::from_secs(1);

/// the longest gap a previous reading may span. a long-lived daemon called
/// sparsely would otherwise divide minutes of old load into "current" idle, so
/// a host that just went busy read healthy (and the reverse). an older
/// reading is discarded and the sample re-seeds over a fresh window.
const CPU_SAMPLE_MAX_AGE: Duration = Duration::from_secs(10);

const CPU_IDLE_WINDOW: Duration = Duration::from_secs(300);
const CPU_IDLE_HISTORY_STEP: Duration = Duration::from_secs(5);
const CPU_IDLE_WINDOW_TOLERANCE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct CpuIdleState {
    latest: Option<(Instant, CpuTicks)>,
    recent_idle: Option<f64>,
    history: VecDeque<(Instant, CpuTicks)>,
}

impl CpuIdleState {
    fn record(&mut self, now: Instant, ticks: CpuTicks, previous: CpuTicks) {
        self.latest = Some((now, ticks));
        self.recent_idle = ticks.idle_percent_since(previous).or(self.recent_idle);
        if self
            .history
            .back()
            .is_none_or(|(at, _)| now.duration_since(*at) >= CPU_IDLE_HISTORY_STEP)
        {
            self.history.push_back((now, ticks));
        }
        while self
            .history
            .get(1)
            .is_some_and(|(at, _)| now.duration_since(*at) >= CPU_IDLE_WINDOW)
        {
            self.history.pop_front();
        }
    }

    fn idle(&self) -> (Option<f64>, Option<f64>) {
        let window_idle =
            self.latest
                .zip(self.history.front())
                .and_then(|((now, ticks), &(at, previous))| {
                    let age = now.duration_since(at);
                    (CPU_IDLE_WINDOW..=CPU_IDLE_WINDOW + CPU_IDLE_WINDOW_TOLERANCE)
                        .contains(&age)
                        .then(|| ticks.idle_percent_since(previous))
                        .flatten()
                });
        (self.recent_idle, window_idle)
    }
}

/// one reading of the kernel's per-state cpu tick counters. macOS keeps each
/// state in a u32 that wraps (a mostly idle 16-core Mac's idle counter passes
/// 2^32 in about a month); linux counters are u64.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuTicks {
    states: [u64; 8],
    idle: usize,
    bits: u32,
}

impl CpuTicks {
    /// total and idle ticks from `before` to this reading. each state is
    /// differenced in its own width before summing, so a wrapped counter
    /// reads as the ticks it advanced, never as a near-2^64 jump.
    fn since(self, before: CpuTicks) -> (u64, u64) {
        let mask = u64::MAX >> (64 - self.bits);
        let delta = |state: usize| self.states[state].wrapping_sub(before.states[state]) & mask;
        ((0..self.states.len()).map(delta).sum(), delta(self.idle))
    }

    fn idle_percent_since(self, before: CpuTicks) -> Option<f64> {
        let (total, idle) = self.since(before);
        (total > 0 && idle <= total).then(|| idle as f64 * 100.0 / total as f64)
    }
}

/// one tick reading, retrying transient kernel-read failures. `None` is a
/// kernel that will not answer, distinct from one whose counters hold still.
fn read_cpu_ticks() -> Option<CpuTicks> {
    for _ in 0..3 {
        if let Some(ticks) = cpu_ticks() {
            return Some(ticks);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// re-read until the total counters advance past `first` and `elapsed`
/// covers `min_window`, or `attempts` runs out. an early advance is a burst
/// sample, not a reading: the returned counters always span the window. `None`
/// is a kernel that will not answer or whose counters never moved: unknown,
/// never a fabricated interval.
fn await_advancing_ticks<T: Copy + PartialEq>(
    first: T,
    attempts: u32,
    min_window: Duration,
    mut read: impl FnMut() -> Option<T>,
    mut sleep: impl FnMut(),
    elapsed: impl Fn() -> Duration,
) -> Option<T> {
    for _ in 0..attempts {
        sleep();
        let latest = read()?;
        if latest != first && elapsed() >= min_window {
            return Some(latest);
        }
    }
    None
}

/// idle cpu share over the interval since the previous sample. transient
/// kernel-read failures are retried, the first-ever call seeds from readings
/// at least a second apart (up to ~2s) so a burst never stands as the sample
/// and a still-counters window measures instead of failing, and a zero-tick
/// interval reuses the last good value instead of reporting the machine as
/// sample-less and failing its placement decision.
pub fn sampled_cpu_idle_percent() -> Option<f64> {
    sampled_cpu_idle()?.0
}

fn sampled_cpu_idle() -> Option<(Option<f64>, Option<f64>)> {
    static STATE: OnceLock<Mutex<CpuIdleState>> = OnceLock::new();
    let mut state = STATE.get_or_init(Mutex::default).lock().ok()?;
    if state
        .latest
        .is_some_and(|(at, _)| at.elapsed() < CPU_SAMPLE_MIN_INTERVAL)
    {
        return Some(state.idle());
    }
    let current = read_cpu_ticks()?;
    // the first pair stays unpublished until the seed window completes, so a
    // failed seed read restarts the full window instead of using a burst pair.
    let (latest, before) = match state
        .latest
        .filter(|(at, _)| at.elapsed() <= CPU_SAMPLE_MAX_AGE)
    {
        Some((_, before)) => (current, before),
        None => {
            let started = Instant::now();
            let latest = await_advancing_ticks(
                current,
                CPU_SEED_READS,
                CPU_SEED_MIN_WINDOW,
                read_cpu_ticks,
                || {
                    std::thread::sleep(CPU_SEED_INTERVAL);
                },
                || started.elapsed(),
            )?;
            (latest, current)
        }
    };
    state.record(Instant::now(), latest, before);
    Some(state.idle())
}

/// idle cpu share across `window`, read from two kernel tick readings that
/// far apart. a point sample can land in a short burst; a refusal that rests
/// on cpu idle confirms it over this window first.
pub fn cpu_idle_percent_over(window: Duration) -> Option<f64> {
    let before = read_cpu_ticks()?;
    std::thread::sleep(window);
    let after = read_cpu_ticks()?;
    after.idle_percent_since(before)
}

#[cfg(target_os = "macos")]
fn cpu_ticks() -> Option<CpuTicks> {
    let mut info: libc::host_cpu_load_info = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    let host = unsafe { mach_host_self() };
    let status = unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            (&mut info as *mut libc::host_cpu_load_info).cast(),
            &mut count,
        )
    };
    unsafe { mach_port_deallocate(mach_task_self_, host) };
    if status != libc::KERN_SUCCESS || count != libc::HOST_CPU_LOAD_INFO_COUNT {
        return None;
    }
    let mut states = [0; 8];
    for (state, &tick) in states.iter_mut().zip(&info.cpu_ticks) {
        *state = u64::from(tick);
    }
    Some(CpuTicks {
        states,
        idle: libc::CPU_STATE_IDLE as usize,
        bits: u32::BITS,
    })
}

#[cfg(target_os = "linux")]
fn cpu_ticks() -> Option<CpuTicks> {
    let contents = fs::read_to_string("/proc/stat").ok()?;
    let mut fields = contents.lines().next()?.split_whitespace();
    (fields.next()? == "cpu").then_some(())?;
    let ticks: Vec<u64> = fields
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    if ticks.len() < 4 {
        return None;
    }
    let mut states = [0; 8];
    for (state, &tick) in states.iter_mut().zip(&ticks) {
        *state = tick;
    }
    Some(CpuTicks {
        states,
        idle: 3,
        bits: u64::BITS,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn cpu_ticks() -> Option<CpuTicks> {
    None
}

#[cfg(target_os = "macos")]
pub fn current_memory_available_bytes() -> Option<u64> {
    let mut info: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    let host = unsafe { mach_host_self() };
    let status = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            (&mut info as *mut libc::vm_statistics64).cast(),
            &mut count,
        )
    };
    unsafe { mach_port_deallocate(mach_task_self_, host) };
    if status != libc::KERN_SUCCESS || count != libc::HOST_VM_INFO64_COUNT {
        return None;
    }
    let pages = u64::from(info.free_count)
        + u64::from(info.inactive_count)
        + u64::from(info.purgeable_count);
    Some(pages * u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?)
}

#[cfg(target_os = "linux")]
pub fn current_memory_available_bytes() -> Option<u64> {
    fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find_map(|line| {
            line.strip_prefix("MemAvailable:")?
                .split_whitespace()
                .next()
        })?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn current_memory_available_bytes() -> Option<u64> {
    None
}

pub fn current_disk_free_bytes() -> Option<u64> {
    disk_free_bytes_at(Path::new(&std::env::var_os("HOME")?))
}

/// free bytes on the volume holding `path`.
pub fn disk_free_bytes_at(path: &Path) -> Option<u64> {
    crate::storage::free_bytes_at(path)
}

/// mount path of the filesystem that `disk_free_bytes_at` samples for `path`.
pub fn disk_mount_at(path: &Path) -> Option<std::path::PathBuf> {
    crate::storage::volume_mount_at(path)
}

/// whether the console user owns a live Aqua session that can draw.
/// `None` off macOS or when the console cannot be read.
pub fn console_aqua_session() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        macos_console_aqua()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_console_aqua() -> Option<bool> {
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;

    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::stat(c"/dev/console".as_ptr(), &mut st) } != 0 {
        return None;
    }
    let window_server = unsafe {
        let pw = libc::getpwnam(c"_windowserver".as_ptr());
        (!pw.is_null()).then_some((*pw).pw_uid)
    };
    if window_server == Some(st.st_uid) {
        return Some(false);
    }

    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCopyConsoleUser(
            store: *const libc::c_void,
            uid: *mut libc::uid_t,
            gid: *mut libc::gid_t,
        ) -> core_foundation::string::CFStringRef;
    }

    let mut uid: libc::uid_t = 0;
    let name =
        unsafe { SCDynamicStoreCopyConsoleUser(std::ptr::null(), &mut uid, std::ptr::null_mut()) };
    if name.is_null() {
        return Some(false);
    }
    let name = unsafe { CFString::wrap_under_create_rule(name) };
    if name.to_string().is_empty() || uid != st.st_uid {
        return Some(false);
    }
    Some(true)
}

#[cfg(target_os = "macos")]
fn current_gpu_busy_percent() -> Option<f64> {
    use core_foundation::{
        base::{CFType, CFTypeRef, TCFType},
        dictionary::{CFDictionary, CFDictionaryRef},
        number::CFNumber,
        string::CFString,
    };

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const libc::c_char) -> CFDictionaryRef;
        fn IOServiceGetMatchingServices(
            port: libc::mach_port_t,
            matching: CFDictionaryRef,
            iterator: *mut libc::mach_port_t,
        ) -> libc::kern_return_t;
        fn IOIteratorNext(iterator: libc::mach_port_t) -> libc::mach_port_t;
        fn IOObjectRelease(object: libc::mach_port_t) -> libc::kern_return_t;
        fn IORegistryEntryCreateCFProperty(
            entry: libc::mach_port_t,
            key: core_foundation::string::CFStringRef,
            allocator: core_foundation::base::CFAllocatorRef,
            options: u32,
        ) -> CFTypeRef;
    }

    let matching = unsafe { IOServiceMatching(c"IOAccelerator".as_ptr()) };
    if matching.is_null() {
        return None;
    }
    let mut iterator = 0;
    if unsafe { IOServiceGetMatchingServices(0, matching, &mut iterator) } != libc::KERN_SUCCESS {
        return None;
    }
    if iterator == 0 {
        return None;
    }
    let key = CFString::new("PerformanceStatistics");
    let utilization = CFString::new("Device Utilization %");
    let mut busiest: Option<f64> = None;
    loop {
        let service = unsafe { IOIteratorNext(iterator) };
        if service == 0 {
            break;
        }
        let property = unsafe {
            IORegistryEntryCreateCFProperty(service, key.as_concrete_TypeRef(), std::ptr::null(), 0)
        };
        unsafe { IOObjectRelease(service) };
        if property.is_null() {
            continue;
        }
        let property = unsafe { CFType::wrap_under_create_rule(property) };
        let busy = property.downcast::<CFDictionary>().and_then(|stats| {
            let stats = unsafe {
                CFDictionary::<CFString, CFType>::wrap_under_get_rule(stats.as_concrete_TypeRef())
            };
            stats
                .find(&utilization)
                .and_then(|value| value.downcast::<CFNumber>())
                .and_then(|value| value.to_i64())
                .map(|value| value.clamp(0, 100) as f64)
        });
        if let Some(busy) = busy {
            busiest = Some(busiest.map_or(busy, |previous| previous.max(busy)));
        }
    }
    unsafe { IOObjectRelease(iterator) };
    busiest
}

#[cfg(not(target_os = "macos"))]
fn current_gpu_busy_percent() -> Option<f64> {
    None
}

/// The internal battery charge, probed on its own thread at most once a
/// minute. powerd can stop answering for hours, and a probe on the caller's
/// thread then parked every load reader, daemon requests included, behind it.
/// Only a first read waits, briefly, for an answer.
#[cfg(target_os = "macos")]
fn current_battery_percent() -> Option<u8> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(Instant, Option<u8>)>> = Mutex::new(None);
    static PROBING: AtomicBool = AtomicBool::new(false);
    let last = *LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(60))
        || PROBING.swap(true, Ordering::AcqRel)
    {
        return last.and_then(|(_, percent)| percent);
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("battery-probe".into())
        .spawn(move || {
            let percent = probe_battery_percent();
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), percent));
            PROBING.store(false, Ordering::Release);
            let _ = sender.send(percent);
        });
    if spawned.is_err() {
        PROBING.store(false, Ordering::Release);
    }
    match last {
        Some((_, percent)) => percent,
        None => receiver
            .recv_timeout(Duration::from_millis(250))
            .ok()
            .flatten(),
    }
}

#[cfg(target_os = "macos")]
fn probe_battery_percent() -> Option<u8> {
    use core_foundation::{
        array::CFArray,
        base::{CFType, CFTypeRef, TCFType},
        dictionary::{CFDictionary, CFDictionaryRef},
        number::CFNumber,
        string::CFString,
    };

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
        fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> core_foundation::array::CFArrayRef;
        fn IOPSGetPowerSourceDescription(
            blob: CFTypeRef,
            power_source: CFTypeRef,
        ) -> CFDictionaryRef;
    }

    let blob_ref = unsafe { IOPSCopyPowerSourcesInfo() };
    if blob_ref.is_null() {
        return None;
    }
    let blob = unsafe { CFType::wrap_under_create_rule(blob_ref) };
    let sources_ref = unsafe { IOPSCopyPowerSourcesList(blob.as_CFTypeRef()) };
    if sources_ref.is_null() {
        return None;
    }
    let sources = unsafe { CFArray::<CFType>::wrap_under_create_rule(sources_ref) };
    let type_key = CFString::new("Type");
    let battery_type = CFString::new("InternalBattery");
    let current_key = CFString::new("Current Capacity");
    let maximum_key = CFString::new("Max Capacity");

    for source in sources.iter() {
        let description_ref =
            unsafe { IOPSGetPowerSourceDescription(blob.as_CFTypeRef(), source.as_CFTypeRef()) };
        if description_ref.is_null() {
            continue;
        }
        let description =
            unsafe { CFDictionary::<CFString, CFType>::wrap_under_get_rule(description_ref) };
        let is_internal_battery = description
            .find(&type_key)
            .and_then(|value| value.downcast::<CFString>())
            .is_some_and(|value| value == battery_type);
        if !is_internal_battery {
            continue;
        }
        let current = description
            .find(&current_key)
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|value| value.to_i64())?;
        let maximum = description
            .find(&maximum_key)
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|value| value.to_i64())?;
        if maximum <= 0 {
            return None;
        }
        return Some(((current.clamp(0, maximum) * 100 + maximum / 2) / maximum) as u8);
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn current_battery_percent() -> Option<u8> {
    None
}

#[cfg(target_os = "macos")]
pub fn current_memory_pressure() -> Option<MemoryPressureLevel> {
    let kernel = current_vm_memory_pressure()?;
    if kernel != MemoryPressureLevel::Critical && low_memory_panel_active() {
        return Some(MemoryPressureLevel::Critical);
    }
    Some(kernel)
}

/// VM pressure without UI probes or persistent-state reads.
#[cfg(target_os = "macos")]
pub fn current_vm_memory_pressure() -> Option<MemoryPressureLevel> {
    let name = c"kern.memorystatus_vm_pressure_level";
    let mut level = 0_i32;
    let mut size = std::mem::size_of_val(&level);
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut level as *mut i32).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 || size != std::mem::size_of_val(&level) {
        return None;
    }
    Some(match level {
        1 => MemoryPressureLevel::Normal,
        2 => MemoryPressureLevel::Warning,
        4 => MemoryPressureLevel::Critical,
        _ => return None,
    })
}

#[cfg(not(target_os = "macos"))]
pub fn current_vm_memory_pressure() -> Option<MemoryPressureLevel> {
    current_memory_pressure()
}

const LOW_MEMORY_PANEL_MAX_AGE_SECS: u64 = 600;

// loginwindow keeps LowMemoryPanel open on modal layer 8 after kernel pressure
// drops back to 1 while apps stay suspended; checking memory.tsv first avoids
// WindowServer calls when healthy and distinguishes LowMemoryPanel from Cmd+Opt+Esc.
#[cfg(target_os = "macos")]
fn low_memory_panel_active() -> bool {
    const REUSE: Duration = Duration::from_secs(2);
    static CACHE: OnceLock<Mutex<Option<(std::path::PathBuf, Instant, bool)>>> = OnceLock::new();

    let Some(path) = paths::state_dir()
        .ok()
        .map(|dir| dir.join("capacity/memory.tsv"))
    else {
        return false;
    };
    let Ok(mut cached) = CACHE.get_or_init(|| Mutex::new(None)).lock() else {
        return false;
    };
    if let Some((cached_path, sampled_at, active)) = cached.as_ref()
        && *cached_path == path
        && sampled_at.elapsed() < REUSE
    {
        return *active;
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let active = read_file_tail(&path, 256)
        .is_some_and(|tail| memory_tsv_reports_panel(&tail, now_secs))
        && loginwindow_modal_panel_onscreen();
    *cached = Some((path, Instant::now(), active));
    active
}

#[cfg(target_os = "macos")]
fn read_file_tail(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max_bytes {
        file.seek(SeekFrom::End(-(max_bytes as i64))).ok()?;
    }
    let mut bytes = Vec::with_capacity(len.min(max_bytes) as usize);
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn memory_tsv_reports_panel(contents: &str, now_secs: u64) -> bool {
    let Some(line) = contents.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let mut fields = line.split('\t');
    let Some(epoch) = fields
        .next()
        .and_then(|value| value.trim().parse::<u64>().ok())
    else {
        return false;
    };
    let Some(panel) = fields.nth(3) else {
        return false;
    };
    panel.trim() == "1"
        && epoch <= now_secs.saturating_add(5)
        && now_secs.saturating_sub(epoch) <= LOW_MEMORY_PANEL_MAX_AGE_SECS
}

#[cfg(target_os = "macos")]
fn loginwindow_modal_panel_onscreen() -> bool {
    use core_foundation::{
        array::{CFArray, CFArrayRef},
        base::{CFType, TCFType},
        dictionary::CFDictionary,
        number::CFNumber,
        string::CFString,
    };

    const OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const MODAL_PANEL_LAYER: i64 = 8;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
    }

    let windows_ref = unsafe { CGWindowListCopyWindowInfo(OPTION_ON_SCREEN_ONLY, 0) };
    if windows_ref.is_null() {
        return false;
    }
    let windows = unsafe { CFArray::<CFType>::wrap_under_create_rule(windows_ref) };
    let owner_key = CFString::new("kCGWindowOwnerName");
    let loginwindow = CFString::new("loginwindow");
    let layer_key = CFString::new("kCGWindowLayer");

    for entry in windows.iter() {
        let Some(dict) = entry.downcast::<CFDictionary>() else {
            continue;
        };
        let dict = unsafe {
            CFDictionary::<CFString, CFType>::wrap_under_get_rule(dict.as_concrete_TypeRef())
        };
        let is_loginwindow = dict
            .find(&owner_key)
            .and_then(|value| value.downcast::<CFString>())
            .is_some_and(|value| value == loginwindow);
        if !is_loginwindow {
            continue;
        }
        let is_modal = dict
            .find(&layer_key)
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|value| value.to_i64())
            .is_some_and(|layer| layer == MODAL_PANEL_LAYER);
        if is_modal {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
pub fn current_memory_pressure() -> Option<MemoryPressureLevel> {
    linux_memory_pressure(
        &fs::read_to_string("/proc/meminfo").ok()?,
        fs::read_to_string("/proc/pressure/memory").ok().as_deref(),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn current_memory_pressure() -> Option<MemoryPressureLevel> {
    None
}

/// linux has no kernel pressure level like darwin's, so one is derived from
/// the stall the kernel measures (PSI `full`: every task waited on memory)
/// and the headroom left. full swap alone is not pressure: cold pages can sit
/// there for days beside plenty of free RAM. full swap with little RAM left
/// is, because the next allocation has nowhere to go but the OOM killer.
/// exhausted swap with measured stalls is also critical: reclaim can report
/// available RAM while tasks are still waiting for pages to be swapped in.
/// host psi also counts a cgroup stalling on its own memory.max as a host
/// shortage, so the host stall alone refuses only at the 20% backstop
/// linux-build-capacity.sh uses; that script judges the units themselves.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_memory_pressure(meminfo: &str, psi: Option<&str>) -> Option<MemoryPressureLevel> {
    let kib = |field: &str| {
        meminfo.lines().find_map(|line| {
            line.strip_prefix(field)?
                .strip_prefix(':')?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    };
    let total = kib("MemTotal").filter(|&total| total > 0)? as f64;
    let available = kib("MemAvailable")? as f64 / total;
    let swap_total = kib("SwapTotal").unwrap_or(0);
    let swap_full = swap_total > 0
        && kib("SwapFree").is_some_and(|free| (free as f64) < swap_total as f64 * 0.1);
    let full_stall = psi
        .and_then(|psi| {
            psi.lines()
                .find_map(|line| line.strip_prefix("full "))?
                .split_whitespace()
                .find_map(|field| field.strip_prefix("avg10="))?
                .parse::<f64>()
                .ok()
        })
        .unwrap_or(0.0);
    // root psi also counts reclaim inside capped cgroups; with half the host
    // free those stalls are one job's limit, not host pressure.
    let host_stall = if available < 0.5 { full_stall } else { 0.0 };
    Some(
        if host_stall >= 20.0
            || available < 0.05
            || (swap_full && (available < 0.25 || host_stall >= 1.0))
        {
            MemoryPressureLevel::Critical
        } else if host_stall >= 1.0 || available < 0.10 || swap_full {
            MemoryPressureLevel::Warning
        } else {
            MemoryPressureLevel::Normal
        },
    )
}

#[cfg(unix)]
fn current_loadavg() -> Option<[f64; 3]> {
    let mut loads = [0.0_f64; 3];
    let samples = unsafe { libc::getloadavg(loads.as_mut_ptr(), loads.len() as libc::c_int) };
    if samples == loads.len() as libc::c_int && loads.iter().all(|load| load.is_finite()) {
        Some(loads)
    } else {
        None
    }
}

#[cfg(not(unix))]
fn current_loadavg() -> Option<[f64; 3]> {
    None
}

/// `machine.json` reads, validated by path and mtime. Policy checks call
/// `Machine::load_or_init` plus `current_label` — two full file reads — per
/// account per agent per runner on every catalog build and every launch, so
/// an uncached identity is thousands of redundant reads a minute. Writes
/// rename, which moves the mtime; in-process writes also evict directly, so
/// a rename never answers stale even if the clock did not advance.
static MACHINE_CACHE: std::sync::LazyLock<
    std::sync::RwLock<std::collections::HashMap<std::path::PathBuf, (SystemTime, Machine)>>,
> = std::sync::LazyLock::new(|| std::sync::RwLock::new(std::collections::HashMap::new()));

/// Bumped under the cache write lock by every eviction. A load publishes only
/// if the value it saw before reading is still current, so an invalidation
/// that completes while an older read is in flight is never undone, even when
/// the replacement kept the same mtime.
static MACHINE_CACHE_EVICTIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The cached identity when the file at `path` has not moved since it was
/// read. A poisoned or unreadable cache is a miss, never an error: the
/// caller falls through to the disk read below.
fn cached_machine_if_fresh(path: &Path) -> Option<Machine> {
    let mtime = fs::metadata(path).ok()?.modified().unwrap_or(UNIX_EPOCH);
    MACHINE_CACHE
        .read()
        .ok()?
        .get(path)
        .filter(|(cached_mtime, _)| *cached_mtime == mtime)
        .map(|(_, machine)| machine.clone())
}

/// Publish `machine` under the mtime observed *before* its bytes were read,
/// so a rename landing between read and publish leaves the entry keyed to the
/// old version and the next lookup misses instead of serving old bytes. An
/// eviction since `evictions` was sampled drops the publication instead: the
/// mtime cannot tell two same-time versions apart, the eviction can.
fn store_cached_machine(path: &Path, mtime: SystemTime, evictions: u64, machine: &Machine) {
    if let Ok(mut guard) = MACHINE_CACHE.write()
        && MACHINE_CACHE_EVICTIONS.load(std::sync::atomic::Ordering::SeqCst) == evictions
    {
        guard.insert(path.to_path_buf(), (mtime, machine.clone()));
    }
}

fn invalidate_cached_machine(path: &Path) {
    if let Ok(mut guard) = MACHINE_CACHE.write() {
        MACHINE_CACHE_EVICTIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        guard.remove(path);
    }
}

/// [`Machine::load_existing`] without the `reading` context, so
/// [`Machine::load_or_init`] can tell first-run absence from real failures.
fn load_cached(path: &Path) -> Result<Machine> {
    if let Some(machine) = cached_machine_if_fresh(path) {
        return Ok(machine);
    }
    let evictions = MACHINE_CACHE_EVICTIONS.load(std::sync::atomic::Ordering::SeqCst);
    let mtime = fs::metadata(path)?.modified().unwrap_or(UNIX_EPOCH);
    let bytes = fs::read(path)?;
    let machine: Machine =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    store_cached_machine(path, mtime, evictions, &machine);
    Ok(machine)
}

/// Attach the `reading` context to raw I/O failures. Parse failures already
/// carry their `parsing` context from [`load_cached`] and pass through.
fn reading_context(path: &Path, error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<std::io::Error>().is_some() {
        error.context(format!("reading {}", path.display()))
    } else {
        error
    }
}

impl Machine {
    /// Load the machine identity, creating it on first access. Idempotent:
    /// if `machine.json` already exists it is loaded and returned
    /// unchanged — the id and keypair are never regenerated.
    pub fn load_or_init() -> Result<Machine> {
        let path = paths::machine_path()?;
        match load_cached(&path) {
            Ok(machine) => return Self::migrate_session_prefix(machine),
            // Genuinely first run — fall through and mint a new identity.
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) => {}
            // A transient/permission read error must NOT silently regenerate
            // the identity. Overwriting `machine.json` here would orphan every
            // machine-keyed record at once — project ids (hashed on machine id)
            // churn, sessions split across two machine groups, and federation
            // trust resets. Surface the error so the caller falls back to
            // "this machine" rather than destroying a recoverable identity.
            Err(error) => return Err(reading_context(&path, error)),
        }

        // minting is a first-run bootstrap, and a first run has a state
        // directory: `create_state_dir` made it. Reaching this with no state
        // directory means the machine's state moved or was deleted underneath a
        // running system, and inventing an identity there is what splits a
        // machine in two.
        paths::require_state_dir()?;

        let host = resolve_hostname();
        let label = host.clone();
        let machine = Machine {
            id: generate_id(),
            session_prefix: crate::session_id::mnemonic_prefix(&label),
            label,
            hostname: host,
            created_at_ms: now_ms(),
            keypair: Keypair::generate(),
            encryption_keypair: None,
        };
        // create-exclusive: when machine.json disappears on a busy machine,
        // MANY concurrent processes hit first-init together. Each minting and
        // overwriting produced id churn plus a torn file (real incident
        // 2026-07-09: interleaved writes left trailing `}}` and the daemon
        // crash-looped). Exactly one process may win; the rest adopt the
        // winner's identity.
        if machine.persist_new()? {
            Ok(machine)
        } else {
            Self::load_existing().and_then(Self::migrate_session_prefix)
        }
    }

    fn migrate_session_prefix(machine: Machine) -> Result<Machine> {
        if crate::session_id::valid_machine_prefix(&machine.session_prefix) {
            return Ok(machine);
        }
        if !machine.session_prefix.is_empty() {
            bail!(
                "machine session_prefix `{}` must contain only lowercase ASCII letters",
                machine.session_prefix
            );
        }
        let _lock = MachineUpdateLock::acquire()?;
        let mut current = Self::load_existing()?;
        if current.id != machine.id || current.keypair != machine.keypair {
            bail!("machine identity changed while assigning its session prefix");
        }
        if current.session_prefix.is_empty() {
            current.session_prefix = crate::session_id::mnemonic_prefix(&current.label);
            current.persist()?;
        } else if !crate::session_id::valid_machine_prefix(&current.session_prefix) {
            bail!(
                "machine session_prefix `{}` must contain only lowercase ASCII letters",
                current.session_prefix
            );
        }
        Ok(current)
    }

    /// Load the persisted machine identity without initializing or migrating it.
    pub fn load_existing() -> Result<Machine> {
        let path = paths::machine_path()?;
        load_cached(&path).map_err(|error| reading_context(&path, error))
    }

    /// This machine's stable id (`mc-...`).
    pub fn id(&self) -> &str {
        &self.id
    }

    /// This machine's user-facing label.
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn session_prefix(&self) -> &str {
        &self.session_prefix
    }

    /// mint under the latest persisted prefix while holding the same lock used
    /// by pairing to adopt an assignment. Pairing and spawning therefore have
    /// one order: either this allocation starts the old prefix permanently, or
    /// the assignment lands first and this allocation reloads it.
    pub fn allocate_session_id(&self) -> Result<String> {
        self.allocate_session_id_with_progress(&|_| {})
    }

    /// [`Self::allocate_session_id`] reporting each completed step to
    /// `progress` (machine lock held, machine reloaded, then the sequence
    /// stages). Ordering, locking and durability are unchanged; only the
    /// reports are new.
    pub fn allocate_session_id_with_progress(&self, progress: &dyn Fn(&str)) -> Result<String> {
        let lease = crate::session_id::Lease::acquire()?;
        progress("lease_lock_held");
        let current = Self::load_existing()?;
        if current.id != self.id || current.keypair != self.keypair {
            bail!("machine identity changed while allocating a session id");
        }
        if let Some(id) = lease.issue(&current.session_prefix)? {
            progress("lease_issued");
            return Ok(id);
        }
        let _lock = MachineUpdateLock::acquire()?;
        progress("machine_lock_held");
        let current = Self::load_existing()?;
        if current.id != self.id || current.keypair != self.keypair {
            bail!("machine identity changed while allocating a session id");
        }
        progress("machine_reloaded");
        lease.reserve(&current.session_prefix, progress)
    }

    /// this machine's latest persisted label, falling back to the startup
    /// label if the identity file is unavailable or no longer matches.
    pub fn current_label(&self) -> String {
        match Machine::load_existing() {
            Ok(machine) if machine.id == self.id => machine.label,
            _ => self.label.clone(),
        }
    }

    /// Rename the machine and persist the change. The id, hostname,
    /// keypair, and `created_at_ms` are left untouched.
    pub fn set_label(&mut self, label: &str) -> Result<()> {
        let label = label.trim();
        if label.is_empty() {
            bail!("machine label must not be empty");
        }
        let _lock = MachineUpdateLock::acquire()?;
        let mut current = Self::load_existing()?;
        if current.id != self.id || current.keypair != self.keypair {
            bail!("machine identity changed while setting its label");
        }
        current.label = label.to_string();
        current.persist()?;
        *self = current;
        Ok(())
    }

    /// adopt the coordinator's permanent prefix assignment while this machine
    /// has no compact-id history. Once a serial has been allocated, changing
    /// the prefix would make existing references lie and is rejected.
    pub fn set_session_prefix(&mut self, prefix: &str) -> Result<()> {
        if !crate::session_id::valid_machine_prefix(prefix) {
            bail!("session prefix must contain only lowercase ASCII letters");
        }
        let _lock = MachineUpdateLock::acquire()?;
        let mut current = Self::load_existing()?;
        if current.id != self.id || current.keypair != self.keypair {
            bail!("machine identity changed while assigning its session prefix");
        }
        if current.session_prefix != prefix {
            if crate::session_id::sequence_started(&current.session_prefix)? {
                bail!(
                    "machine already minted compact ids with prefix `{}` and cannot adopt `{prefix}`; compact namespaces cannot be merged without making existing ids ambiguous",
                    current.session_prefix,
                );
            }
            current.session_prefix = prefix.to_string();
            current.persist()?;
        }
        *self = current;
        Ok(())
    }

    /// Start encryption enrollment, creating and atomically persisting this
    /// machine's independent X25519 keypair if it does not already exist.
    ///
    /// The stable lock file serializes separate `tm machine network join`
    /// processes. After taking it, reload `machine.json` so a losing process
    /// adopts the keypair already persisted by the winner.
    pub fn begin_encryption_enrollment(&mut self) -> Result<&EncryptionKeypair> {
        if let Some(keypair) = self.encryption_keypair.as_ref() {
            keypair.validate()?;
            return Ok(self.encryption_keypair.as_ref().expect("checked above"));
        }

        let _lock = MachineUpdateLock::acquire()?;
        let mut current = Self::load_existing()?;
        if current.id != self.id || current.keypair != self.keypair {
            bail!("machine identity changed while beginning encryption enrollment");
        }
        if let Some(keypair) = current.encryption_keypair.as_ref() {
            keypair.validate()?;
        } else {
            current.encryption_keypair = Some(EncryptionKeypair::generate()?);
            current.persist()?;
        }
        *self = current;
        Ok(self
            .encryption_keypair
            .as_ref()
            .expect("enrollment always installs a keypair"))
    }

    /// Replace this machine's X25519 keypair with a fresh one. The fleet never
    /// reactivates a revoked key, so a machine the coordinator kicked rejoins
    /// only under a new key, which the signed membership records as a
    /// rotation. Paired phones and the cloud writer pinned the old key and
    /// must re-enroll; only `tm machine network join --new-key` calls this.
    pub fn rotate_encryption_keypair(&mut self) -> Result<&EncryptionKeypair> {
        let _lock = MachineUpdateLock::acquire()?;
        let mut current = Self::load_existing()?;
        if current.id != self.id || current.keypair != self.keypair {
            bail!("machine identity changed while rotating its encryption key");
        }
        current.encryption_keypair = Some(EncryptionKeypair::generate()?);
        current.persist()?;
        *self = current;
        Ok(self
            .encryption_keypair
            .as_ref()
            .expect("rotation always installs a keypair"))
    }

    /// Write the record to `~/.team-machine/machine.json` with mode 0600 —
    /// the private key must never be group/other readable. Atomic
    /// (temp + rename): a torn or interleaved write of this file takes the
    /// whole daemon down and risks identity churn.
    fn persist(&self) -> Result<()> {
        let path = paths::machine_path()?;
        let temp = self.write_temp(&path)?;
        fs::rename(&temp, &path)
            .with_context(|| format!("failed to replace {}", path.display()))?;
        invalidate_cached_machine(&path);
        let parent = path.parent().context("machine record path has no parent")?;
        fs::File::open(parent)
            .with_context(|| {
                format!(
                    "failed to open machine record directory {}",
                    parent.display()
                )
            })?
            .sync_all()
            .with_context(|| {
                format!(
                    "failed to sync machine record directory {}",
                    parent.display()
                )
            })
    }

    /// Persist only if `machine.json` does not exist yet. Returns `true`
    /// when this process won the creation race, `false` when another
    /// process created the file first (the caller should load that one).
    fn persist_new(&self) -> Result<bool> {
        let path = paths::machine_path()?;
        let temp = self.write_temp(&path)?;
        // hard_link fails with AlreadyExists when someone else won.
        let result =
            match fs::hard_link(&temp, &path) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(error) => Err(anyhow::Error::new(error)
                    .context(format!("failed to create {}", path.display()))),
            };
        let _ = fs::remove_file(&temp);
        if result.is_ok() {
            invalidate_cached_machine(&path);
        }
        result
    }

    /// Serialize into an attempt-unique temp file (mode 0600) next to
    /// `path`. Unique per write, not just per process — threads share a pid
    /// and must never clobber each other's temp mid-link.
    fn write_temp(&self, path: &std::path::Path) -> Result<std::path::PathBuf> {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        // deliberately does NOT create the parent: `machine.json` lives directly
        // in the state directory, so creating it here would rebuild a state
        // directory that moved away and write a fresh identity into it.
        paths::require_state_dir()?;
        let temp = path.with_extension(format!(
            "json.tmp-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let json = serde_json::to_vec_pretty(self).context("failed to serialize machine record")?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .with_context(|| format!("failed to create {}", temp.display()))?;
        set_owner_only(&temp)?;
        file.write_all(&json)
            .with_context(|| format!("failed to write {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync {}", temp.display()))?;
        Ok(temp)
    }
}

struct MachineUpdateLock {
    file: fs::File,
}

impl MachineUpdateLock {
    fn acquire() -> Result<Self> {
        let path = paths::machine_path()?.with_extension("json.lock");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        set_owner_only(&path)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("lock {}", path.display()));
            }
        }
        Ok(Self { file })
    }
}

impl Drop for MachineUpdateLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

/// Cached lookup of this machine's id without exposing the keypair to
/// callers that only need to stamp a record. Generates the identity on
/// first call.
pub fn this_machine_id() -> Option<String> {
    match Machine::load_or_init() {
        Ok(machine) => Some(machine.id),
        Err(error) => {
            // Identity is best-effort for record stamping — a failure
            // here must never abort a session. `None` cleanly means
            // "this machine" for consumers (back-compat with old rows).
            eprintln!("[team-machine] machine identity unavailable: {error:#}");
            None
        }
    }
}

#[cfg(unix)]
fn set_owner_only(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let perms = fs::Permissions::from_mode(0o600);
    fs::set_permissions(path, perms)
        .with_context(|| format!("failed to chmod 0600 {}", path.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

/// read the kernel hostname without losing non-UTF-8 bytes.
// adapted from hostname 0.4.2; MIT notice retained in licenses/hostname.txt.
pub fn hostname() -> std::io::Result<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;

    // sysconf may report an indeterminate limit; POSIX hostnames fit in 255 bytes.
    let limit = unsafe { libc::sysconf(libc::_SC_HOST_NAME_MAX) }.max(255) as usize;
    let mut bytes = vec![0; limit + 1];
    // reserve a terminating byte even if the kernel returns a full buffer.
    if unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    bytes.truncate(bytes.iter().position(|byte| *byte == 0).unwrap_or(limit));
    Ok(std::ffi::OsString::from_vec(bytes))
}

fn resolve_hostname() -> String {
    hostname()
        .ok()
        .and_then(|os| os.into_string().ok())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown-host".to_string())
}

fn generate_id() -> String {
    // 64 bits of randomness, base36-encoded — collision-free in practice
    // for the handful of machines one user owns.
    let rand: u64 = rand::random();
    format!("mc-{}", crate::session_id::base36(rand))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before unix epoch")
        .as_millis() as u64
}

/// Serializes every test that mutates the `TM_HOME` env var.
/// Cargo runs tests in parallel; `set_var` is process-global, so any two
/// such tests would clobber each other's temp home without this lock.
#[cfg(any(test, feature = "test-support"))]
pub static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// fixture boundaries discard all ambient launch settings, including new ones.
#[cfg(any(test, feature = "test-support"))]
pub fn tm_environment_keys() -> Vec<std::ffi::OsString> {
    std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| key.to_string_lossy().starts_with("TM_"))
        .collect()
}

/// Points `TM_HOME` at a fresh temporary directory for as long as it is
/// held, holding [`ENV_LOCK`] so no parallel test sees the swap.
///
/// Any test whose code path can reach `paths::state_dir` needs one of these.
/// Taking `ENV_LOCK` alone is not enough: without `TM_HOME` the resolved
/// directory is the developer's real one.
#[cfg(any(test, feature = "test-support"))]
pub struct TempStateHome {
    _dir: tempfile::TempDir,
    state: std::path::PathBuf,
    prior_tm: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    prior_home: Option<std::ffi::OsString>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(any(test, feature = "test-support"))]
impl Default for TempStateHome {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TempStateHome {
    /// A disposable `TM_HOME` and `HOME`, both restored when this drops.
    ///
    /// `HOME` is part of the isolation because paths derive from it: managed
    /// worktrees land in `~/.worktrees`, so a test that leaves the real `HOME`
    /// in place creates trees in the developer's home. It is also why the
    /// restore is not optional. A `HOME` left pointing at a deleted temp
    /// directory breaks every later PTY spawn in the same process, because
    /// `portable-pty` uses `HOME` as the child's working directory and the
    /// spawn then fails with `ENOENT` on a shell that plainly exists.
    pub fn new() -> Self {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::tempdir().expect("temp state home");
        let state = dir.path().join("state");
        let home = dir.path().join("home");
        std::fs::create_dir_all(state.join("config")).expect("temp state dir");
        std::fs::create_dir_all(&home).expect("temp home dir");
        let prior_tm = tm_environment_keys()
            .into_iter()
            .filter_map(|key| std::env::var_os(&key).map(|value| (key, value)))
            .collect::<Vec<_>>();
        let prior_home = std::env::var_os("HOME");
        // safety: ENV_LOCK serializes process-wide env mutation.
        unsafe {
            for (key, _) in &prior_tm {
                std::env::remove_var(key);
            }
            std::env::set_var("TM_HOME", &state);
            std::env::set_var("HOME", &home);
        }
        Self {
            _dir: dir,
            state,
            prior_tm,
            prior_home,
            _guard,
        }
    }

    /// The disposable state directory, which is what `TM_HOME` points at.
    pub fn path(&self) -> &std::path::Path {
        &self.state
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TempStateHome {
    fn drop(&mut self) {
        // safety: ENV_LOCK is still held by this guard.
        unsafe {
            for key in tm_environment_keys() {
                std::env::remove_var(key);
            }
            for (key, value) in self.prior_tm.drain(..) {
                std::env::set_var(key, value);
            }
            match self.prior_home.take() {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

    /// Each test gets an isolated `TM_HOME` so init never touches a
    /// real state directory.
    fn with_temp_home<T>(body: impl FnOnce() -> T) -> T {
        let _home = super::TempStateHome::new();
        body()
    }

    #[test]
    fn machine_identity_initializes_once_across_enrollment_and_allocation() {
        // A missing state directory must stop the process instead of minting a
        // brand-new machine identity and keypair.
        {
            let home = super::TempStateHome::new();
            let moved_away = home.path().join("state-moved-away");
            // safety: the guard holds ENV_LOCK for this whole test, and restores
            // the prior value when it drops.
            unsafe { std::env::set_var("TM_HOME", &moved_away) };

            let error = Machine::load_or_init()
                .expect_err("a missing state directory must not mint an identity")
                .to_string();
            assert!(error.contains("state directory"), "{error}");
            assert!(
                !moved_away.exists(),
                "a missing state directory must not be recreated"
            );

            // a genuine first run creates the directory deliberately, and minting
            // then works and stays stable.
            paths::create_state_dir().expect("bootstrap the state directory");
            let minted = Machine::load_or_init().expect("first run");
            assert!(minted.id.starts_with("mc-"));
            assert_eq!(Machine::load_or_init().expect("reload").id, minted.id);
        }

        {
            with_temp_home(|| {
                let first = Machine::load_or_init().expect("first init");
                let second = Machine::load_or_init().expect("second init");
                // id, keypair, created_at all stable across calls.
                assert_eq!(first.id, second.id);
                assert_eq!(first.keypair, second.keypair);
                assert_eq!(first.created_at_ms, second.created_at_ms);
                assert_eq!(first.session_prefix, second.session_prefix);
                assert!(crate::session_id::valid_machine_prefix(
                    &first.session_prefix
                ));
                assert!(first.id.starts_with("mc-"));
                assert!(
                    first.encryption_keypair.is_none(),
                    "ordinary startup must not begin encryption enrollment"
                );
                let stored: serde_json::Value = serde_json::from_slice(
                    &fs::read(paths::machine_path().expect("path")).expect("read machine.json"),
                )
                .expect("parse machine.json");
                assert!(
                    stored.get("encryption_keypair").is_none(),
                    "legacy-compatible records omit an unenrolled keypair"
                );
            });
        }

        {
            with_temp_home(|| {
                let machine = Machine::load_or_init().expect("init");
                let path = paths::machine_path().expect("path");
                let mut stored: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).expect("read")).expect("parse");
                stored
                    .as_object_mut()
                    .expect("machine object")
                    .remove("session_prefix");
                fs::write(&path, serde_json::to_vec_pretty(&stored).unwrap()).expect("downgrade");

                let mut migrated = Machine::load_or_init().expect("migrate");
                let prefix = migrated.session_prefix.clone();
                assert!(crate::session_id::valid_machine_prefix(&prefix));
                migrated.set_label("renamed-machine").expect("rename");
                assert_eq!(migrated.session_prefix, prefix, "labels do not own ids");
                assert_eq!(
                    Machine::load_or_init().expect("reload").session_prefix,
                    prefix
                );
                assert_eq!(migrated.id, machine.id);
            });
        }

        {
            with_temp_home(|| {
                let mut machine = Machine::load_or_init().expect("init");
                machine.set_session_prefix("z").expect("assign prefix");
                assert_eq!(machine.allocate_session_id().expect("allocate"), "z000");
                assert!(machine.set_session_prefix("y").is_err());
            });
        }

        {
            with_temp_home(|| {
                let mut machine = Machine::load_or_init().expect("init");
                let identity_private = BASE64
                    .decode(&machine.keypair.private)
                    .expect("decode identity private key");
                let generated = machine
                    .begin_encryption_enrollment()
                    .expect("begin enrollment")
                    .clone();

                assert_eq!(generated.version, ENCRYPTION_KEYPAIR_VERSION);
                assert_eq!(generated.algorithm, EncryptionKeyAlgorithm::X25519);
                let private: [u8; 32] = URL_SAFE_NO_PAD
                    .decode(&generated.private_key)
                    .expect("decode encryption private key")
                    .try_into()
                    .expect("32-byte encryption private key");
                let public: [u8; 32] = URL_SAFE_NO_PAD
                    .decode(&generated.public_key)
                    .expect("decode encryption public key")
                    .try_into()
                    .expect("32-byte encryption public key");
                assert_eq!(x25519(private, X25519_BASEPOINT_BYTES), public);
                assert_ne!(identity_private, private, "keypairs must be independent");
                assert!(!generated.public_key.contains('='));
                assert!(!generated.private_key.contains('='));
                let debug = format!("{generated:?}");
                assert!(!debug.contains(&generated.private_key));
                assert!(debug.contains("<redacted>"));

                let mut reloaded = Machine::load_or_init().expect("reload");
                let same = reloaded
                    .begin_encryption_enrollment()
                    .expect("resume enrollment");
                assert_eq!(same, &generated, "enrollment must never rotate the key");

                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(paths::machine_path().expect("path"))
                        .expect("metadata")
                        .permissions()
                        .mode();
                    assert_eq!(mode & 0o777, 0o600);
                }
            });
        }

        {
            with_temp_home(|| {
                let ids: Vec<String> = std::thread::scope(|scope| {
                    let handles: Vec<_> = (0..16)
                        .map(|_| scope.spawn(|| Machine::load_or_init().expect("init").id))
                        .collect();
                    handles
                        .into_iter()
                        .map(|handle| handle.join().expect("thread"))
                        .collect()
                });
                assert!(
                    ids.iter().all(|id| id == &ids[0]),
                    "every racer must adopt the one winning identity: {ids:?}"
                );
                let on_disk = Machine::load_existing().expect("file parses as valid JSON");
                assert_eq!(on_disk.id, ids[0]);
            });
        }
    }

    #[cfg(unix)]
    #[test]
    fn enrollment_requires_parent_directory_sync() {
        use std::os::unix::fs::PermissionsExt;

        with_temp_home(|| {
            let mut machine = Machine::load_or_init().expect("init");
            let path = paths::machine_path().expect("path");
            let parent = path.parent().expect("machine path parent");
            let original_permissions = fs::metadata(parent).expect("metadata").permissions();

            // keep write + traversal permission so the temp-file rename succeeds,
            // but remove read permission so opening the directory for fsync fails.
            fs::set_permissions(parent, fs::Permissions::from_mode(0o300))
                .expect("restrict parent permissions");
            let result = machine.begin_encryption_enrollment();
            fs::set_permissions(parent, original_permissions).expect("restore parent permissions");

            let error = result.expect_err("enrollment must fail when its directory cannot sync");
            assert!(
                format!("{error:#}").contains("failed to open machine record directory"),
                "unexpected enrollment error: {error:#}"
            );
            assert!(
                Machine::load_existing()
                    .expect("renamed record")
                    .encryption_keypair
                    .is_some(),
                "the rename must happen before the directory sync attempt"
            );
        });
    }

    // real incident 2026-07-09: machine.json was removed during a manual
    // recovery, and the storm of concurrent Team Machine processes hitting
    // first-init together minted several different ids while their racing
    // whole-file writes interleaved into invalid JSON (trailing `}}`) — the
    // daemon then crash-looped and machine-keyed projects orphaned. First
    // init must be create-exclusive: one winner, everyone else adopts it,
    // and the file is always valid JSON.
    #[test]
    fn machine_identity_survives_updates_and_rejects_unreadable_state() {
        {
            with_temp_home(|| {
                let path = paths::machine_path().expect("path");
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).expect("mkdir parent");
                }
                // Put a directory where machine.json should be: `fs::read` then
                // fails with a non-NotFound error. load_or_init must surface that
                // rather than clobbering a (potentially recoverable) identity.
                fs::create_dir_all(&path).expect("mkdir at machine path");
                let result = Machine::load_or_init();
                assert!(
                    result.is_err(),
                    "a non-NotFound read error must not regenerate"
                );
                assert!(
                    path.is_dir(),
                    "the path must be left untouched, not overwritten"
                );
            });
        }

        {
            with_temp_home(|| {
                Machine::load_or_init().expect("init");
                let path = paths::machine_path().expect("path");
                assert!(path.exists());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&path).expect("metadata").permissions().mode();
                    assert_eq!(mode & 0o777, 0o600, "machine.json must be chmod 0600");
                }
            });
        }

        {
            with_temp_home(|| {
                let mut machine = Machine::load_or_init().expect("init");
                let original_id = machine.id.clone();
                let original_keys = machine.keypair.clone();
                let original_encryption = machine
                    .begin_encryption_enrollment()
                    .expect("begin enrollment")
                    .clone();
                machine.set_label("  n8-laptop  ").expect("set label");

                let reloaded = Machine::load_or_init().expect("reload");
                assert_eq!(reloaded.label, "n8-laptop");
                assert_eq!(machine.current_label(), "n8-laptop");
                assert_eq!(reloaded.id, original_id);
                assert_eq!(reloaded.keypair, original_keys);
                assert_eq!(reloaded.encryption_keypair, Some(original_encryption));
            });
        }

        {
            with_temp_home(|| {
                let machine = Machine::load_or_init().expect("init");
                let path = paths::machine_path().expect("path");
                assert_eq!(
                    Machine::load_existing().expect("prime the cache").id,
                    machine.id
                );
                let mtime = fs::metadata(&path)
                    .expect("metadata")
                    .modified()
                    .expect("mtime");
                // rewrite under a pinned mtime: the cache answers, not the file.
                let mut stored: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).expect("read")).expect("parse");
                stored["label"] = serde_json::Value::String("relabeled-elsewhere".to_string());
                fs::write(
                    &path,
                    serde_json::to_vec_pretty(&stored).expect("serialize"),
                )
                .expect("rewrite");
                pin_mtime(&path, mtime);
                assert_eq!(
                    Machine::load_existing().expect("cached").label,
                    machine.label
                );
                // a moved mtime re-reads.
                pin_mtime(&path, mtime + std::time::Duration::from_secs(60));
                assert_eq!(
                    Machine::load_existing().expect("fresh").label,
                    "relabeled-elsewhere"
                );
            });
        }

        {
            with_temp_home(|| {
                let mut machine = Machine::load_or_init().expect("init");
                let path = paths::machine_path().expect("path");
                Machine::load_existing().expect("prime the cache");
                let mtime = fs::metadata(&path)
                    .expect("metadata")
                    .modified()
                    .expect("mtime");
                machine.set_label("renamed-here").expect("rename");
                // even if the clock did not advance, the in-process write wins.
                pin_mtime(&path, mtime);
                assert_eq!(
                    Machine::load_existing().expect("reloaded").label,
                    "renamed-here"
                );
            });
        }

        {
            with_temp_home(|| {
                let machine = Machine::load_or_init().expect("init");
                let path = paths::machine_path().expect("path");
                let mtime = fs::metadata(&path)
                    .expect("metadata")
                    .modified()
                    .expect("mtime");
                // an older read sampled the counter, then a write evicted before
                // it published; the replacement kept the same mtime.
                let sampled = MACHINE_CACHE_EVICTIONS.load(std::sync::atomic::Ordering::SeqCst);
                invalidate_cached_machine(&path);
                store_cached_machine(&path, mtime, sampled, &machine);
                assert!(cached_machine_if_fresh(&path).is_none());
            });
        }
    }

    fn pin_mtime(path: &std::path::Path, mtime: std::time::SystemTime) {
        let times = std::fs::FileTimes::new().set_modified(mtime);
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open for times")
            .set_times(times)
            .expect("pin mtime");
    }

    #[test]
    fn persisted_ed25519_identity_matches_the_vector_and_rejects_tampering() {
        {
            let keypair = Keypair {
                private: "nWGxne/9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A=".into(),
                public: "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=".into(),
            };
            let signature = "5VZDAMNgrHKQhuLMgG6CioSHfx645dl02HPgZSJJAVVfuIIVkKM7rMYeOXAc+bRr0lv18FlbviRlUUFDjnoQCw==";
            assert_eq!(keypair.sign(b"").unwrap(), signature);
            verify_signature(&keypair.public, b"", signature).unwrap();
        }

        {
            let kp = Keypair::generate();
            let sig = kp.sign(b"mc-abc:t0ken:1").expect("sign");
            // a different message must not verify against the same signature.
            assert!(
                verify_signature(&kp.public, b"mc-abc:t0ken:2", &sig).is_err(),
                "tampered message must fail verification"
            );
        }
    }

    #[test]
    fn route_loss_needs_a_live_tailnet_against_a_down_one_with_no_shared_lan() {
        let report = |tailnet, lan: &str| RouteReport {
            tailnet,
            lan: vec![lan.into()],
        };
        let up = report(TailnetState::Up, "10.1.0.5");
        let stopped = report(TailnetState::Stopped, "192.168.0.33");
        assert!(RouteReport::route_loss(&up, &stopped).is_some());
        assert!(RouteReport::route_loss(&stopped, &up).is_some());
        // a shared /24 is a route; the same address on a VM bridge is not.
        assert!(
            RouteReport::route_loss(&report(TailnetState::Up, "192.168.0.5"), &stopped).is_none()
        );
        let bridge = report(TailnetState::Stopped, "192.168.139.3");
        assert!(
            RouteReport::route_loss(&report(TailnetState::Up, "192.168.139.3"), &bridge).is_some()
        );
        // no Tailscale, or an unreadable state, proves nothing.
        let absent = report(TailnetState::Absent, "10.9.0.1");
        assert!(RouteReport::route_loss(&absent, &stopped).is_none());
        assert!(RouteReport::route_loss(&up, &report(TailnetState::Unknown, "10.9.0.2")).is_none());
        assert_eq!(stopped.degraded(), Some("tailnet stopped"));
        assert_eq!(up.degraded(), None);
    }

    #[test]
    fn machine_reports_canonical_runtime_state() {
        {
            #[derive(Debug, Serialize, Deserialize, PartialEq)]
            struct OldMachineLoad {
                load_1m: f64,
                load_5m: f64,
                load_15m: f64,
                cores: u64,
                battery_percent: Option<u8>,
                memory_pressure: Option<MemoryPressureLevel>,
            }

            let old = OldMachineLoad {
                load_1m: 1.0,
                load_5m: 2.0,
                load_15m: 3.0,
                cores: 8,
                battery_percent: None,
                memory_pressure: None,
            };
            let parsed: MachineLoad =
                serde_json::from_value(serde_json::to_value(&old).expect("encode old load"))
                    .expect("new reader accepts old load");
            assert_eq!(parsed.cpu_idle_percent, None);
            assert_eq!(parsed.cpu_idle_5m_percent, None);
            assert_eq!(parsed.sampled_at_ms, None);

            let new = MachineLoad {
                operating_system: None,
                os_version: Some("27.2.1".into()),
                cpu_idle_percent: Some(75.0),
                cpu_idle_5m_percent: Some(65.0),
                gpu_busy_percent: Some(10.0),
                memory_available_bytes: Some(4_000_000_000),
                disk_free_bytes: Some(100_000_000_000),
                home_disk_free_bytes: None,
                work_disk_is_home: None,
                live_sessions: Some(3),
                sampled_at_ms: Some(1_700_000_000_000),
                ..parsed
            };
            let decoded: OldMachineLoad =
                serde_json::from_value(serde_json::to_value(new).expect("encode new load"))
                    .expect("old reader ignores new fields");
            assert_eq!(decoded, old);
        }

        {
            let ticks = |busy, idle| CpuTicks {
                states: [busy, idle, 0, 0, 0, 0, 0, 0],
                idle: 1,
                bits: u64::BITS,
            };
            let start = Instant::now();
            let mut state = CpuIdleState::default();
            state.record(start, ticks(20, 80), ticks(0, 0));
            let before = ticks(20, 80);
            let latest = ticks(20, 980);
            state.record(start + Duration::from_secs(285), latest, before);
            assert_eq!(state.idle(), (Some(100.0), None));

            let busy = ticks(120, 980);
            state.record(start + CPU_IDLE_WINDOW, busy, latest);
            assert_eq!(state.idle(), (Some(0.0), Some(90.0)));

            state.record(start + Duration::from_secs(360), ticks(180, 980), busy);
            assert_eq!(state.idle(), (Some(0.0), None));
        }

        {
            assert!(os_version_meets("27.2.1", "27.0"));
            assert!(os_version_meets("27.0", "27.0.0"));
            assert!(!os_version_meets("26.7.3", "27.0"));
            assert!(!os_version_meets("27.1.9", "27.2"));
            assert!(!os_version_meets("27.2.1", "bad"));
            assert_eq!(parse_os_version(""), None);
        }

        {
            let root_a = tempfile::tempdir().unwrap();
            let root_b = tempfile::tempdir().unwrap();
            let cache_a = root_a.path().join("placement_cache.json");
            let cache_b = root_b.path().join("placement_cache.json");

            let ranking_a = CachedPlacementRanking {
                updated_at_ms: 1_000_000,
                local_machine_id: "coord".into(),
                local_machine_label: "coord-label".into(),
                local_cpu_idle_percent: Some(50.0),
                local_heavy_minimum_idle_percent: Some(20.0),
                candidates: vec![CachedCandidate {
                    machine_id: "mc-a".into(),
                    label: "air-a".into(),
                    online: true,
                    cpu_idle_percent: Some(80.0),
                    cores: 8,
                    live_sessions: 0,
                    eligible: true,
                    score: Some(80.0),
                    reason: "eligible".into(),
                    last_resort: false,
                    heavy_blocker: None,
                    project_paths: vec![],
                    projects: vec![],
                }],
            };

            let ranking_b = CachedPlacementRanking {
                updated_at_ms: 1_000_000,
                local_machine_id: "coord".into(),
                local_machine_label: "coord-label".into(),
                local_cpu_idle_percent: Some(50.0),
                local_heavy_minimum_idle_percent: Some(20.0),
                candidates: vec![CachedCandidate {
                    machine_id: "mc-b".into(),
                    label: "air-b".into(),
                    online: true,
                    cpu_idle_percent: Some(60.0),
                    cores: 8,
                    live_sessions: 0,
                    eligible: true,
                    score: Some(60.0),
                    reason: "eligible".into(),
                    last_resort: false,
                    heavy_blocker: None,
                    project_paths: vec![],
                    projects: vec![],
                }],
            };

            std::fs::write(&cache_a, serde_json::to_vec(&ranking_a).unwrap()).unwrap();
            std::fs::write(&cache_b, serde_json::to_vec(&ranking_b).unwrap()).unwrap();

            // Pin both files to the exact same mtime
            let fixed_mtime =
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
            let times = std::fs::FileTimes::new().set_modified(fixed_mtime);
            std::fs::File::options()
                .write(true)
                .open(&cache_a)
                .unwrap()
                .set_times(times)
                .unwrap();
            let times = std::fs::FileTimes::new().set_modified(fixed_mtime);
            std::fs::File::options()
                .write(true)
                .open(&cache_b)
                .unwrap()
                .set_times(times)
                .unwrap();

            // Reading root_a returns mc-a
            let read_a = read_fresh_placement_cache_from_path(&cache_a, 1_010_000).expect("read a");
            assert_eq!(read_a.candidates[0].machine_id, "mc-a");

            // Reading root_b with identical mtime must return mc-b, not the cached mc-a from root_a
            let read_b = read_fresh_placement_cache_from_path(&cache_b, 1_010_000).expect("read b");
            assert_eq!(read_b.candidates[0].machine_id, "mc-b");

            // Test cache invalidation: rewrite cache_a with new mtime and updated machine
            let mut ranking_a2 = ranking_a.clone();
            ranking_a2.candidates[0].machine_id = "mc-a-updated".into();
            std::fs::write(&cache_a, serde_json::to_vec(&ranking_a2).unwrap()).unwrap();
            let new_mtime = fixed_mtime + std::time::Duration::from_secs(60);
            let times = std::fs::FileTimes::new().set_modified(new_mtime);
            std::fs::File::options()
                .write(true)
                .open(&cache_a)
                .unwrap()
                .set_times(times)
                .unwrap();

            let read_a2 =
                read_fresh_placement_cache_from_path(&cache_a, 1_010_000).expect("read a2");
            assert_eq!(read_a2.candidates[0].machine_id, "mc-a-updated");

            // Stale check
            let stale = read_fresh_placement_cache_from_path(
                &cache_a,
                1_000_000 + PLACEMENT_CACHE_FRESH_MS + 1,
            );
            assert_eq!(stale, Err("placement cache is stale"));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn disk_mount_at_names_the_volume_statfs_sampled() {
        let home = std::env::var_os("HOME").expect("HOME");
        let home = Path::new(&home);
        let (bytes, mount) = crate::storage::free_space_at(home).expect("home volume");
        assert!(bytes > 0, "home has free space");
        assert_eq!(disk_mount_at(home).as_ref(), Some(&mount));
        assert!(disk_free_bytes_at(home).is_some_and(|n| n > 0));
    }
}
