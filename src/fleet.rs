//! Typed daemon ↔ supervised Bun fleet-reader contract.
//!
//! Cloud enrollment, Zero, encryption, and route verification stay in Bun.
//! Rust owns only loopback registration, bounded/deadlined requests, error
//! mapping, and the merge that overlays local socket truth on projected rows.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, RwLock};

pub const VERSION: u8 = 1;
pub const MAX_MACHINES: usize = 128;
pub const MAX_SESSIONS_PER_MACHINE: usize = 1_000;
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FETCH_BODY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidecarPhase {
    Starting,
    Enrolled,
    Connected,
    Serving,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub version: u8,
    pub instance_id: String,
    pub pid: u32,
    pub port: u16,
    pub phase: SidecarPhase,
    pub started_at_ms: u64,
}

impl Registration {
    pub fn validate(&self, now_ms: u64) -> Result<(), FleetError> {
        if self.version != VERSION
            || self.instance_id.len() < 16
            || self.instance_id.len() > 128
            || !self
                .instance_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || self.pid == 0
            || self.port == 0
            || self.started_at_ms == 0
            || self.started_at_ms > now_ms.saturating_add(60_000)
        {
            return Err(FleetError::new(
                FleetErrorCode::BadRequest,
                "invalid fleet interface registration",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Registry {
    inner: Arc<RwLock<Option<Registration>>>,
    registered: Arc<Notify>,
}

/// how long a fleet request waits for a ready cloud writer to register its
/// sidecar: a daemon restart (every deploy) leaves seconds between the two.
const REGISTRATION_WAIT: Duration = Duration::from_secs(15);

impl Registry {
    pub async fn register(&self, registration: Registration) {
        *self.inner.write().await = Some(registration);
        self.registered.notify_waiters();
    }

    pub async fn current(&self) -> Option<Registration> {
        self.inner.read().await.clone()
    }

    /// the registration, waiting up to `wait` for one to arrive.
    pub async fn wait_current(&self, wait: Duration) -> Option<Registration> {
        self.wait_phase(wait, None).await
    }

    async fn wait_phase(
        &self,
        wait: Duration,
        phase: Option<SidecarPhase>,
    ) -> Option<Registration> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.registered.notified();
            tokio::pin!(notified);
            // registered before the check, so a registration in between wakes it.
            notified.as_mut().enable();
            if let Some(registration) = self
                .current()
                .await
                .filter(|registration| phase.is_none_or(|phase| registration.phase == phase))
            {
                return Some(registration);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self
                    .current()
                    .await
                    .filter(|registration| phase.is_none_or(|phase| registration.phase == phase));
            }
        }
    }

    pub async fn invalidate(&self, instance_id: &str) {
        let mut current = self.inner.write().await;
        if current
            .as_ref()
            .is_some_and(|registration| registration.instance_id == instance_id)
        {
            *current = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetErrorCode {
    CloudUnconfigured,
    SidecarUnavailable,
    EnrollmentUnavailable,
    WriterUnavailable,
    ZeroDisconnected,
    DeadlineExceeded,
    UnknownTarget,
    AmbiguousTarget,
    RouteUnavailable,
    BoundsExceeded,
    BadRequest,
    Internal,
    EnqueuedUnacknowledged,
    CommandFailed,
    CommandExpired,
}

impl FleetErrorCode {
    pub fn cli_exit(self) -> i32 {
        match self {
            Self::CloudUnconfigured => 30,
            Self::SidecarUnavailable => 31,
            Self::EnrollmentUnavailable => 32,
            Self::WriterUnavailable => 33,
            Self::ZeroDisconnected => 34,
            Self::DeadlineExceeded => 35,
            Self::UnknownTarget => 20,
            Self::AmbiguousTarget => 21,
            Self::RouteUnavailable => 40,
            Self::BoundsExceeded => 44,
            Self::BadRequest | Self::Internal => 1,
            Self::EnqueuedUnacknowledged => 10,
            Self::CommandFailed => 11,
            Self::CommandExpired => 12,
        }
    }
}

/// `FleetError::data` key marking a failure that precedes any dispatch.
pub const NOT_DISPATCHED_KEY: &str = "not_dispatched";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetError {
    pub code: FleetErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl FleetError {
    pub fn new(code: FleetErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn not_dispatched(&self) -> bool {
        self.data
            .as_ref()
            .and_then(|data| data.get(NOT_DISPATCHED_KEY))
            .and_then(Value::as_bool)
            == Some(true)
    }
}

impl std::fmt::Display for FleetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FleetError {}

#[derive(Debug, Serialize)]
pub struct ErrorEnvelope<'a> {
    pub version: u8,
    pub error: &'a FleetError,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnedErrorEnvelope {
    version: u8,
    error: FleetError,
}

pub fn decode_error_envelope(bytes: &[u8]) -> Option<FleetError> {
    let envelope: OwnedErrorEnvelope = serde_json::from_slice(bytes).ok()?;
    (envelope.version == VERSION).then_some(envelope.error)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionCursor {
    pub present: bool,
    pub acked_seq: Option<u64>,
    pub observed_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionRoute {
    pub present: bool,
    pub observed_at_ms: Option<u64>,
    pub age_ms: Option<u64>,
    pub interval_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionState {
    Complete,
    Stale,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineCompleteness {
    pub machine_id: String,
    pub expected: bool,
    pub state: ProjectionState,
    pub cursor: ProjectionCursor,
    pub route: ProjectionRoute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LivenessSource {
    LocalSocket,
    CloudLease,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LivenessState {
    Live,
    Dead,
    Fresh,
    Stale,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Liveness {
    pub source: LivenessSource,
    pub state: LivenessState,
    pub observed_at_ms: Option<u64>,
    pub age_ms: Option<u64>,
    pub interval_ms: Option<u64>,
    pub projection_complete: bool,
}

impl Liveness {
    pub fn local(live: bool, now_ms: u64) -> Self {
        Self {
            source: LivenessSource::LocalSocket,
            state: if live {
                LivenessState::Live
            } else {
                LivenessState::Dead
            },
            observed_at_ms: Some(now_ms),
            age_ms: Some(0),
            interval_ms: None,
            projection_complete: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectedSession {
    pub row: Value,
    pub liveness: Liveness,
    pub messages: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectedMachine {
    pub completeness: MachineCompleteness,
    pub machine: Option<Value>,
    pub sessions: Vec<ProjectedSession>,
    pub projects: Vec<Value>,
    pub worktrees: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotResponse {
    pub version: u8,
    pub instance_id: String,
    pub complete: bool,
    pub membership_source: String,
    pub truncated: bool,
    pub next_cursor: Option<String>,
    pub machines: Vec<ProjectedMachine>,
}

impl SnapshotResponse {
    /// Replace every projected row for self with daemon-local rows. Callers
    /// supply already-projected JSON plus socket-probed liveness so this merge
    /// cannot accidentally weaken local truth to a cloud lease.
    pub fn overlay_self(
        &mut self,
        self_machine_id: &str,
        machine: Value,
        sessions: Vec<ProjectedSession>,
    ) {
        if let Some(projected) = self
            .machines
            .iter_mut()
            .find(|entry| entry.completeness.machine_id == self_machine_id)
        {
            projected.machine = Some(machine);
            projected.sessions = sessions;
            projected.projects.clear();
            projected.worktrees.clear();
            return;
        }
        self.machines.push(ProjectedMachine {
            completeness: MachineCompleteness {
                machine_id: self_machine_id.to_string(),
                expected: true,
                state: ProjectionState::Complete,
                cursor: ProjectionCursor {
                    present: true,
                    acked_seq: None,
                    observed_at_ms: None,
                },
                route: ProjectionRoute {
                    present: true,
                    observed_at_ms: None,
                    age_ms: Some(0),
                    interval_ms: None,
                },
            },
            machine: Some(machine),
            sessions,
            projects: Vec::new(),
            worktrees: Vec::new(),
        });
    }

    pub fn missing_machine_ids(&self) -> Vec<String> {
        self.machines
            .iter()
            .filter(|entry| entry.completeness.state != ProjectionState::Complete)
            .map(|entry| entry.completeness.machine_id.clone())
            .collect()
    }

    /// suffix for a "machine not found" error: a host whose writer is not
    /// replicating has no machine row, so its label cannot match even though
    /// it is a member.
    pub fn unresolved_machines_note(&self) -> String {
        let ids = self.missing_machine_ids();
        if ids.is_empty() {
            String::new()
        } else {
            format!(
                " (fleet view incomplete: {} have no replicated machine row, so labels cannot match; use the machine id)",
                ids.join(", ")
            )
        }
    }
}

const LEARNED_MEMBER_LABELS_FILE: &str = "fleet-member-labels.json";
const LEARNED_MEMBER_LABELS_LOCK: &str = "fleet-member-labels.lock";

#[derive(Default)]
struct LearnedLabelsCache {
    path: PathBuf,
    stamp: Option<(u64, u128)>,
    labels: BTreeMap<String, String>,
}

fn learned_labels_cache() -> &'static Mutex<LearnedLabelsCache> {
    static CACHE: OnceLock<Mutex<LearnedLabelsCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(LearnedLabelsCache::default()))
}

fn file_stamp(path: &std::path::Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), modified))
}

fn read_learned_labels_file(path: &std::path::Path) -> BTreeMap<String, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => BTreeMap::new(),
    }
}

/// Runtime-discovered fleet member labels persisted outside context-managed
/// `engine.yaml` so snapshots never trigger `target-drift` on peers.
pub fn learned_member_labels() -> BTreeMap<String, String> {
    let Ok(root) = crate::paths::state_dir() else {
        return BTreeMap::new();
    };
    let path = root.join(LEARNED_MEMBER_LABELS_FILE);
    let stamp = file_stamp(&path);
    let mut cache = learned_labels_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.path == path && cache.stamp == stamp {
        return cache.labels.clone();
    }
    let labels = if stamp.is_some() {
        read_learned_labels_file(&path)
    } else {
        BTreeMap::new()
    };
    cache.path = path;
    cache.stamp = stamp;
    cache.labels = labels.clone();
    labels
}

/// Persist newly observed member labels into `~/.team-machine/fleet-member-labels.json`.
/// Existing learned entries are preserved; configured `network.peer_labels` always take
/// precedence when resolving labels.
pub fn record_learned_member_labels(
    entries: impl IntoIterator<Item = (String, String)>,
) -> anyhow::Result<()> {
    let incoming: Vec<(String, String)> = entries
        .into_iter()
        .filter(|(id, label)| !id.trim().is_empty() && !label.trim().is_empty())
        .collect();
    if incoming.is_empty() {
        return Ok(());
    }
    let root = crate::paths::state_dir()?;
    std::fs::create_dir_all(&root)?;
    let lock_path = root.join(LEARNED_MEMBER_LABELS_LOCK);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(anyhow::Error::from(std::io::Error::last_os_error()));
        }
        let _ = std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600));
    }
    let path = root.join(LEARNED_MEMBER_LABELS_FILE);
    let mut current = read_learned_labels_file(&path);
    let mut changed = false;
    for (machine_id, label) in incoming {
        if let std::collections::btree_map::Entry::Vacant(entry) = current.entry(machine_id) {
            entry.insert(label);
            changed = true;
        }
    }
    if !changed {
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(&current)?;
    let temporary = root.join(format!(
        "{LEARNED_MEMBER_LABELS_FILE}.{}.tmp",
        std::process::id()
    ));
    std::fs::write(&temporary, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&temporary, &path)?;
    let stamp = file_stamp(&path);
    let mut cache = learned_labels_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.path = path;
    cache.stamp = stamp;
    cache.labels = current;
    Ok(())
}

/// a member's display name. the replicated machine row carries the label, but a
/// host whose writer only holds a route lease replicates no row; configured
/// `network.peer_labels` and the runtime learned cache (`remember_member_labels`)
/// still name it, so a reference such as `compute-64` resolves while the host is
/// not replicating.
pub fn machine_label(row: Option<&Value>, machine_id: &str) -> String {
    row.and_then(|row| row.get("label"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| durable_member_labels().get(machine_id).cloned())
        .unwrap_or_else(|| machine_id.to_string())
}

/// id → label from configured `network.peer_labels` and the learned cache.
/// configured names win. this is local durable state, not a live projection.
pub fn durable_member_labels() -> BTreeMap<String, String> {
    let mut labels = learned_member_labels();
    if let Ok(snapshot) = crate::config_engine::runtime_global_snapshot()
        && let Some(engine) = snapshot.engine.as_ref()
    {
        for (id, label) in &engine.value.network.peer_labels {
            if !id.trim().is_empty() && !label.trim().is_empty() {
                labels.insert(id.clone(), label.clone());
            }
        }
    }
    labels
}

/// only the coordinator records a member's label, at join, so a peer knows the
/// label only from the member's replicated row and loses it whenever that row
/// is missing. recording each label a snapshot shows into the unmanaged runtime
/// cache keeps the name resolvable through `machine_label` without mutating
/// context-managed `engine.yaml`; configured labels always win.
fn remember_member_labels(snapshot: &SnapshotResponse) {
    let configured = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|config| {
            config
                .engine
                .as_ref()
                .map(|engine| engine.value.network.peer_labels.clone())
        });
    let learned = learned_member_labels();
    let unknown: Vec<(String, String)> = snapshot
        .machines
        .iter()
        .filter(|machine| {
            let id = &machine.completeness.machine_id;
            configured
                .as_ref()
                .is_none_or(|labels| !labels.contains_key(id))
                && !learned.contains_key(id)
        })
        .filter_map(|machine| {
            let label = machine.machine.as_ref()?.get("label")?.as_str()?.trim();
            (!label.is_empty())
                .then(|| (machine.completeness.machine_id.clone(), label.to_string()))
        })
        .collect();
    if unknown.is_empty() {
        return;
    }
    if let Err(error) = record_learned_member_labels(unknown) {
        tracing::warn!("could not record fleet member labels: {error:#}");
    }
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct StatusRequest {
    version: u8,
    deadline_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusResponse {
    pub version: u8,
    pub instance_id: String,
    pub phase: SidecarPhase,
    pub enrollment: EnrollmentStatus,
    pub zero: ZeroStatus,
    pub outbox: OutboxStatus,
    pub membership: MembershipStatus,
    pub projection: ProjectionStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentStatus {
    pub state: String,
    pub machine_id: Option<String>,
    pub current_epoch: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZeroStatus {
    pub connected: bool,
    pub last_server_contact_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboxStatus {
    pub acked_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembershipStatus {
    pub source: String,
    pub expected_machine_ids: Vec<String>,
    pub observed_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionStatus {
    pub complete: bool,
    pub machines: Vec<MachineCompleteness>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRequest {
    pub version: u8,
    pub deadline_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machines: Option<Vec<String>>,
    pub sessions: SessionBounds,
    pub include_self: bool,
    pub allow_truncated: bool,
    pub metadata: MetadataBounds,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBounds {
    pub limit_per_machine: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataBounds {
    pub messages_per_session: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub accounts: bool,
}

#[derive(Deserialize)]
pub(crate) struct SharedGitOverview {
    pub checked_at_ms: u64,
    pub branch: String,
    pub head: String,
    pub commits: Vec<crate::worktrees::GitCommitSummary>,
    pub pace: Vec<crate::worktrees::GitPacePoint>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    pub version: u8,
    pub deadline_ms: u64,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResolveMatch {
    pub machine_id: String,
    pub session_id: String,
    pub slug: Option<String>,
    pub matched_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveProjection {
    pub complete: bool,
    pub missing_machine_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveResponse {
    pub version: u8,
    pub instance_id: String,
    pub matches: Vec<ResolveMatch>,
    pub projection: ResolveProjection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CommandKind {
    CompactAt,
    Throttle,
    SessionSettings,
    Pause,
    Send,
    Answer,
    Command,
    Spawn,
    Stop,
    Respawn,
    Handoff,
    SessionView,
    WorkflowCatalog,
    WorkflowStart,
    WorkflowStatus,
    Interrupt,
    Continue,
    WorktreeAdopt,
    WorktreeRelease,
    WorktreeRemove,
    WorktreeAuthority,
    AccountCredentialSave,
    AgentStop,
    AgentStart,
    LandingCheck,
}

impl CommandKind {
    pub fn default_expiry_ms(self) -> u64 {
        match self {
            Self::CompactAt
            | Self::Throttle
            | Self::SessionSettings
            | Self::Pause
            | Self::AgentStop
            | Self::AgentStart
            | Self::Interrupt
            | Self::Continue
            | Self::SessionView
            | Self::WorkflowCatalog
            | Self::WorkflowStart
            | Self::WorkflowStatus => 120_000,
            Self::Spawn
            | Self::WorktreeAuthority
            | Self::AccountCredentialSave
            | Self::LandingCheck => 30_000,
            Self::WorktreeAdopt | Self::WorktreeRelease | Self::WorktreeRemove => 120_000,
            _ => 24 * 60 * 60 * 1_000,
        }
    }

    pub fn wait_timeout_ms(self) -> u64 {
        match self {
            Self::SessionView
            | Self::SessionSettings
            | Self::WorkflowCatalog
            | Self::WorkflowStart
            | Self::WorkflowStatus
            | Self::Spawn
            | Self::AgentStart
            | Self::LandingCheck
            | Self::WorktreeAuthority => 30_000,
            Self::WorktreeAdopt | Self::WorktreeRelease | Self::WorktreeRemove => 120_000,
            Self::Respawn => 220_000,
            _ => 10_000,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommandEnqueueRequest {
    pub version: u8,
    pub deadline_ms: u64,
    pub command_id: String,
    pub machine_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub kind: CommandKind,
    pub payload: Value,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommandWaitRequest {
    pub version: u8,
    pub deadline_ms: u64,
    pub command_id: String,
}

/// one fleet task row as the sidecar decrypts it; `record` is the canonical task file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetTask {
    pub id: String,
    pub project: String,
    pub version: u64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    pub updated_at: u64,
    pub record: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskGetResponse {
    pub version: u8,
    pub instance_id: String,
    pub task: Option<FleetTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskGetQuery {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_version: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskListQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub since: u64,
    pub open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskListResponse {
    pub version: u8,
    pub instance_id: String,
    pub tasks: Vec<FleetTask>,
    pub more: bool,
}

/// a compare-and-set write: it commits only when the stored version is `base_version`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPutRequest {
    pub id: String,
    pub project: String,
    pub base_version: u64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    pub updated_at: u64,
    pub record: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum TaskPutOutcome {
    Committed { task_version: u64 },
    Conflict { current: Option<FleetTask> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandState {
    #[serde(rename = "pending")]
    Pending,
    #[serde(rename = "acked-applied")]
    AckedApplied,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "expired")]
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandResponse {
    pub version: u8,
    pub instance_id: String,
    pub command_id: String,
    pub state: CommandState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at_ms: Option<u64>,
}

impl CommandResponse {
    pub fn require_applied(self) -> Result<Option<Value>, FleetError> {
        match self.state {
            CommandState::AckedApplied => Ok(self.result),
            CommandState::Pending => Err(FleetError::new(
                FleetErrorCode::EnqueuedUnacknowledged,
                format!(
                    "enqueued-unacknowledged cloud command {}; {}",
                    self.command_id,
                    command_recovery_guidance(&self.command_id)
                ),
            )
            .with_data(serde_json::json!({
                "command_id": self.command_id,
                "outcome": "enqueued-unacknowledged",
            }))),
            CommandState::Failed => Err(FleetError::new(
                FleetErrorCode::CommandFailed,
                format!(
                    "cloud command {} failed: {}",
                    self.command_id,
                    self.error
                        .as_deref()
                        .unwrap_or("owner rejected the command")
                ),
            )
            .with_data(serde_json::json!({
                "command_id": self.command_id,
                "outcome": "failed",
                "error": self.error,
            }))),
            CommandState::Expired => {
                // the sidecar returns a timestamp only for the owner's stale-delivery rejection.
                // without it, application may still be running before its acknowledgement.
                let owner_acknowledged = self.acknowledged_at_ms.is_some();
                let message = if owner_acknowledged {
                    format!(
                        "cloud command {} delivery expired; owner rejected it before execution",
                        self.command_id
                    )
                } else {
                    format!(
                        "cloud command {} delivery expired before owner acknowledgement; \
                         execution is unconfirmed; {}",
                        self.command_id,
                        command_recovery_guidance(&self.command_id)
                    )
                };
                Err(
                    FleetError::new(FleetErrorCode::CommandExpired, message).with_data(
                        serde_json::json!({
                            "command_id": self.command_id,
                            "outcome": "expired",
                            "owner_acknowledged": owner_acknowledged,
                        }),
                    ),
                )
            }
        }
    }
}

pub fn command_recovery_guidance(command_id: &str) -> String {
    format!(
        "inspect the existing receipt with `tm app relay command {command_id}` on the requesting \
         machine; do not repeat the original operation while execution is unconfirmed"
    )
}

pub fn new_command_id(now_ms: u64) -> String {
    let mut bytes = [0_u8; 16];
    bytes[..6].copy_from_slice(&now_ms.to_be_bytes()[2..]);
    rand::rng().fill_bytes(&mut bytes[6..]);
    let mut value = u128::from_be_bytes(bytes);
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut encoded = [b'0'; 26];
    for index in (0..26).rev() {
        encoded[index] = ALPHABET[(value & 31) as usize];
        value >>= 5;
    }
    String::from_utf8(encoded.to_vec()).expect("ULID alphabet is UTF-8")
}

impl ResolveResponse {
    pub fn require_one(self, reference: &str) -> Result<ResolveMatch, FleetError> {
        match self.matches.as_slice() {
            [one] => Ok(one.clone()),
            [] => {
                let data = serde_json::json!({
                    "projection_complete": self.projection.complete,
                    "missing_machine_ids": self.projection.missing_machine_ids,
                });
                Err(FleetError::new(
                    FleetErrorCode::UnknownTarget,
                    unknown_target_message(
                        reference,
                        self.projection.complete,
                        data["missing_machine_ids"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str),
                    ),
                )
                .with_data(data))
            }
            many => Err(FleetError::new(
                FleetErrorCode::AmbiguousTarget,
                format!("session reference `{reference}` is ambiguous"),
            )
            .with_data(serde_json::json!({ "candidates": many }))),
        }
    }
}

fn unknown_target_message<'a>(
    reference: &str,
    complete: bool,
    missing: impl Iterator<Item = &'a str>,
) -> String {
    let missing = missing.collect::<Vec<_>>();
    if complete || missing.is_empty() {
        format!("session not found: {reference}")
    } else {
        format!(
            "session not found: {reference} (fleet view incomplete: {} have no projection rows)",
            missing.join(", ")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityTarget {
    pub machine_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityOpenKind {
    Terminal,
    Conversation,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityOpenRequest {
    pub version: u8,
    pub deadline_ms: u64,
    pub target: CapabilityTarget,
    pub kind: CapabilityOpenKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityBridge {
    pub url: String,
    pub expires_at_ms: u64,
    pub stream_expires_at_ms: u64,
    pub idle_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityRemote {
    pub machine_id: String,
    pub key_verified: bool,
    pub carrier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityOpenResponse {
    pub version: u8,
    pub instance_id: String,
    pub target: CapabilityTarget,
    pub bridge: CapabilityBridge,
    pub remote: CapabilityRemote,
}

impl CapabilityOpenResponse {
    pub fn terminal_session_id(&self) -> Result<&str, FleetError> {
        self.target.session_id.as_deref().ok_or_else(|| {
            FleetError::new(
                FleetErrorCode::RouteUnavailable,
                "terminal capability response is missing its canonical session id",
            )
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum CapabilityFetchKind {
    /// Stage a composer attachment on the session's owner. `args` holds the
    /// session id and the bytes.
    AttachmentUpload,
    CommitDiff,
    Drift,
    MachineUsage,
    MachineSearch,
    LaunchLookup,
    /// Settle a launch token on its target: like `LaunchLookup`, but a
    /// missing attempt is fenced as abandoned so a late spawn refuses,
    /// matching the legacy peer `SpawnLookup` with `read_only: false`.
    /// Carries a JSON body and posts, like the other mutating fetches.
    LaunchSettle,
    ProjectShare,
    SessionContext,
    SessionDiff,
    SessionGit,
    SessionSource,
    SessionTerminal,
    SessionTimeline,
    SessionTurns,
    SessionOutput,
    SessionChanges,
    SessionTranscriptDetail,
    SessionTranscript,
    SessionConversationExport,
    Share,
    /// Resolve a caller's spawn selectors on the target machine — cwd mapping
    /// plus the actor-aware launch plan and account — without launching or
    /// writing task/worktree/round-robin state. See `/api/fleet/spawn-preview`.
    SpawnPreview,
    WorkspaceFile,
    WorktreeDiff,
    WorktreeGit,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityFetchRequest {
    pub version: u8,
    pub deadline_ms: u64,
    pub target: CapabilityTarget,
    pub kind: CapabilityFetchKind,
    pub args: Value,
    pub max_bytes: usize,
    pub allow_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_authority: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CapabilityFetchResponse {
    pub status: u16,
    pub content_type: String,
    /// the owner's redirect target, present on a 3xx answer.
    pub location: Option<String>,
    pub body: Vec<u8>,
    pub truncated: bool,
    pub dropped_bytes: usize,
    pub remote: CapabilityRemote,
}

#[derive(Clone)]
pub struct Client {
    registry: Registry,
    http: reqwest::Client,
}

fn shared_http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

impl Client {
    pub fn new(registry: Registry) -> Self {
        // Building a client loads native TLS roots from the OS trust store
        // (Security.framework + plist parsing on macOS) on every call.
        // Clone the process-wide client instead: one trust-store walk and
        // one shared connection pool. (`Client` is an `Arc` handle, so the
        // clone is cheap.)
        Self {
            registry,
            http: shared_http_client(),
        }
    }

    pub async fn status(&self, deadline_ms: u64) -> Result<StatusResponse, FleetError> {
        self.post(
            "/v1/status",
            &StatusRequest {
                version: VERSION,
                deadline_ms,
            },
            deadline_ms,
        )
        .await
    }

    pub(crate) async fn project_git_overviews(
        &self,
        repo_ids: &[&str],
        deadline_ms: u64,
    ) -> Result<std::collections::HashMap<String, SharedGitOverview>, FleetError> {
        #[derive(Deserialize)]
        struct Response {
            project_git_overviews: std::collections::HashMap<String, SharedGitOverview>,
        }
        let response: Response = self
            .post(
                "/v1/fleet.snapshot",
                &serde_json::json!({
                    "version": VERSION,
                    "deadline_ms": deadline_ms,
                    "include_self": false,
                    "sessions": { "limit_per_machine": 0 },
                    "metadata": {
                        "messages_per_session": 0,
                        "project_git_overview_repo_ids": repo_ids,
                    },
                }),
                deadline_ms,
            )
            .await?;
        Ok(response.project_git_overviews)
    }

    pub async fn snapshot(
        &self,
        request: &SnapshotRequest,
    ) -> Result<SnapshotResponse, FleetError> {
        if request
            .machines
            .as_ref()
            .is_some_and(|machines| machines.len() > MAX_MACHINES)
            || request.sessions.limit_per_machine > MAX_SESSIONS_PER_MACHINE
        {
            return Err(FleetError::new(
                FleetErrorCode::BoundsExceeded,
                "fleet snapshot request exceeds its machine or session bound",
            ));
        }
        let mut wire = serde_json::to_value(request).map_err(|error| {
            FleetError::new(
                FleetErrorCode::Internal,
                format!("encode fleet snapshot: {error}"),
            )
        })?;
        let mut assembled: Option<SnapshotResponse> = None;
        let mut tokens = HashSet::new();
        let mut rows = HashSet::new();
        loop {
            let mut value: Value = self
                .post("/v1/fleet.snapshot", &wire, request.deadline_ms)
                .await?;
            let continuation = match value
                .as_object_mut()
                .and_then(|value| value.remove("continuation"))
            {
                Some(Value::Null) => None,
                Some(Value::String(token))
                    if token.len() == 32
                        && token
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) =>
                {
                    Some(token)
                }
                _ => return Err(snapshot_page_error("invalid fleet snapshot continuation")),
            };
            let page: SnapshotResponse = serde_json::from_value(value).map_err(|error| {
                snapshot_page_error(&format!("decode fleet snapshot page: {error}"))
            })?;
            if page.version != VERSION
                || page.machines.len() > MAX_MACHINES
                || (page.truncated && !request.allow_truncated)
            {
                return Err(snapshot_page_error("invalid fleet snapshot page bounds"));
            }
            let mut machine_ids = HashSet::new();
            let mut added = 0;
            for (index, machine) in page.machines.iter().enumerate() {
                if !machine_ids.insert(&machine.completeness.machine_id) {
                    return Err(snapshot_page_error("duplicate fleet snapshot machine"));
                }
                for (kind, key, values) in [
                    (
                        "session",
                        "id",
                        machine
                            .sessions
                            .iter()
                            .map(|session| &session.row)
                            .collect::<Vec<_>>(),
                    ),
                    ("project", "project_id", machine.projects.iter().collect()),
                    (
                        "worktree",
                        "worktree_id",
                        machine.worktrees.iter().collect(),
                    ),
                ] {
                    for value in values {
                        if value.get("machine_id").is_some_and(|owner| {
                            owner.as_str() != Some(machine.completeness.machine_id.as_str())
                        }) {
                            return Err(snapshot_page_error("fleet snapshot row machine changed"));
                        }
                        let id = value
                            .get(key)
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                            .ok_or_else(|| {
                                snapshot_page_error("fleet snapshot row has no identity")
                            })?;
                        if !rows.insert((index, kind, id.to_string())) {
                            return Err(snapshot_page_error("duplicate fleet snapshot row"));
                        }
                        added += 1;
                    }
                }
            }
            if continuation.is_some() && added == 0 {
                return Err(snapshot_page_error("fleet snapshot page made no progress"));
            }
            if let Some(snapshot) = assembled.as_mut() {
                if snapshot.version != page.version
                    || snapshot.instance_id != page.instance_id
                    || snapshot.complete != page.complete
                    || snapshot.membership_source != page.membership_source
                    || snapshot.truncated != page.truncated
                    || snapshot.next_cursor != page.next_cursor
                    || snapshot.machines.len() != page.machines.len()
                {
                    return Err(snapshot_page_error(
                        "fleet snapshot headers changed between pages",
                    ));
                }
                for (target, source) in snapshot.machines.iter_mut().zip(page.machines) {
                    if target.completeness != source.completeness
                        || target.machine != source.machine
                    {
                        return Err(snapshot_page_error(
                            "fleet snapshot machine changed between pages",
                        ));
                    }
                    target.sessions.extend(source.sessions);
                    target.projects.extend(source.projects);
                    target.worktrees.extend(source.worktrees);
                }
            } else {
                assembled = Some(page);
            }
            let snapshot = assembled.as_ref().expect("a snapshot page was received");
            if snapshot
                .machines
                .iter()
                .any(|machine| machine.sessions.len() > request.sessions.limit_per_machine)
            {
                return Err(snapshot_page_error(
                    "assembled fleet snapshot exceeds its session bound",
                ));
            }
            let Some(token) = continuation else {
                let snapshot = assembled.expect("a complete snapshot was assembled");
                remember_member_labels(&snapshot);
                return Ok(snapshot);
            };
            if !tokens.insert(token.clone()) {
                return Err(snapshot_page_error("fleet snapshot continuation repeated"));
            }
            wire.as_object_mut()
                .expect("snapshot request is an object")
                .insert("continuation".to_string(), Value::String(token));
        }
    }

    pub async fn resolve(&self, request: &ResolveRequest) -> Result<ResolveResponse, FleetError> {
        self.post("/v1/fleet.resolve", request, request.deadline_ms)
            .await
    }

    pub async fn command_enqueue(
        &self,
        request: &CommandEnqueueRequest,
    ) -> Result<CommandResponse, FleetError> {
        self.post("/v1/command.enqueue", request, request.deadline_ms)
            .await
    }

    pub async fn task_get(
        &self,
        query: &TaskGetQuery,
        deadline_ms: u64,
    ) -> Result<Option<FleetTask>, FleetError> {
        let mut body = serde_json::json!(query);
        body["version"] = Value::from(VERSION);
        body["deadline_ms"] = Value::from(deadline_ms);
        let response: TaskGetResponse = self.post("/v1/task.get", &body, deadline_ms).await?;
        Ok(response.task)
    }

    pub async fn task_list(
        &self,
        query: &TaskListQuery,
        deadline_ms: u64,
    ) -> Result<TaskListResponse, FleetError> {
        let mut body = serde_json::json!(query);
        body["version"] = Value::from(VERSION);
        body["deadline_ms"] = Value::from(deadline_ms);
        self.post("/v1/task.list", &body, deadline_ms).await
    }

    pub async fn task_put(
        &self,
        request: &TaskPutRequest,
        deadline_ms: u64,
    ) -> Result<TaskPutOutcome, FleetError> {
        let mut body = serde_json::to_value(request).map_err(|error| {
            FleetError::new(
                FleetErrorCode::Internal,
                format!("encode task put: {error}"),
            )
        })?;
        body["version"] = Value::from(VERSION);
        body["deadline_ms"] = Value::from(deadline_ms);
        #[derive(Deserialize)]
        struct Wire {
            #[serde(rename = "version")]
            _version: u8,
            #[serde(flatten)]
            outcome: TaskPutOutcome,
        }
        let wire: Wire = self.post("/v1/task.put", &body, deadline_ms).await?;
        Ok(wire.outcome)
    }

    pub async fn command_wait(
        &self,
        request: &CommandWaitRequest,
    ) -> Result<CommandResponse, FleetError> {
        self.post("/v1/command.wait", request, request.deadline_ms)
            .await
    }

    pub async fn open(
        &self,
        request: &CapabilityOpenRequest,
    ) -> Result<CapabilityOpenResponse, FleetError> {
        let response: CapabilityOpenResponse = self
            .post("/v1/capability.open", request, request.deadline_ms)
            .await?;
        if response.version != VERSION
            || response.target != request.target
            || !response.remote.key_verified
            || response.remote.machine_id != request.target.machine_id
            || !valid_bridge_url(&response.bridge.url)
        {
            return Err(FleetError::new(
                FleetErrorCode::RouteUnavailable,
                "fleet sidecar returned an invalid capability bridge",
            ));
        }
        Ok(response)
    }

    pub async fn fetch(
        &self,
        request: &CapabilityFetchRequest,
    ) -> Result<CapabilityFetchResponse, FleetError> {
        if request.max_bytes == 0 || request.max_bytes > MAX_FETCH_BODY_BYTES {
            return Err(FleetError::new(
                FleetErrorCode::BoundsExceeded,
                "capability fetch exceeds the 32 MiB body bound",
            ));
        }
        let context = SidecarRequestContext::new("/v1/capability.fetch", request.deadline_ms);
        let registration = self.registration(&context).await?;
        let now = crate::session::now_ms();
        if request.deadline_ms <= now {
            return Err(context.deadline_error(RequestDeadlinePhase::BeforeDispatch));
        }
        let token = crate::cloud_outbox::sidecar_token().map_err(|error| {
            FleetError::new(
                FleetErrorCode::Internal,
                format!("load cloud writer credential: {error:#}"),
            )
        })?;
        let (registration, response) = self
            .send_to_sidecar(
                &context,
                registration,
                "/v1/capability.fetch",
                request.deadline_ms,
                &token,
                request,
            )
            .await?;
        let response = response.map_err(|error| {
            if error.is_timeout() {
                context.deadline_error(RequestDeadlinePhase::ResponseHeaders)
            } else {
                FleetError::new(
                    FleetErrorCode::SidecarUnavailable,
                    "registered fleet sidecar is unavailable",
                )
            }
        })?;
        let status = response.status();
        let content_length = response.content_length();
        if status.is_success()
            && content_length.is_some_and(|length| length > request.max_bytes as u64)
        {
            return Err(FleetError::new(
                FleetErrorCode::BoundsExceeded,
                "capability fetch response exceeds its requested bound",
            ));
        }
        let headers = response.headers().clone();
        let bytes = response.bytes().await.map_err(|error| {
            FleetError::new(
                FleetErrorCode::Internal,
                format!("read capability fetch response: {error}"),
            )
        })?;
        if !status.is_success() {
            if bytes.len() > MAX_RESPONSE_BYTES {
                return Err(FleetError::new(
                    FleetErrorCode::BoundsExceeded,
                    "fleet sidecar error exceeds 4 MiB",
                ));
            }
            return Err(decode_error_envelope(&bytes).unwrap_or_else(|| {
                FleetError::new(
                    FleetErrorCode::Internal,
                    format!("fleet sidecar returned malformed error ({status})"),
                )
            }));
        }
        if bytes.len() > request.max_bytes {
            return Err(FleetError::new(
                FleetErrorCode::BoundsExceeded,
                "capability fetch response exceeds its requested bound",
            ));
        }
        let instance_id = required_header(&headers, "x-team-machine-instance-id")?;
        if instance_id != registration.instance_id {
            self.registry.invalidate(&registration.instance_id).await;
            return Err(FleetError::new(
                FleetErrorCode::SidecarUnavailable,
                "fleet sidecar instance changed",
            ));
        }
        if required_header(&headers, "x-team-machine-key-verified")? != "true" {
            return Err(FleetError::new(
                FleetErrorCode::RouteUnavailable,
                "capability route identity was not verified",
            ));
        }
        let remote = CapabilityRemote {
            machine_id: required_header(&headers, "x-team-machine-remote-machine-id")?,
            key_verified: true,
            carrier: required_header(&headers, "x-team-machine-carrier")?,
        };
        if remote.machine_id != request.target.machine_id {
            return Err(FleetError::new(
                FleetErrorCode::RouteUnavailable,
                "capability fetch owner does not match its target",
            ));
        }
        let truncated = match required_header(&headers, "x-team-machine-truncated")?.as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(FleetError::new(
                    FleetErrorCode::Internal,
                    "invalid capability truncation header",
                ));
            }
        };
        if truncated && !request.allow_truncated {
            return Err(FleetError::new(
                FleetErrorCode::BoundsExceeded,
                "capability fetch was truncated without permission",
            ));
        }
        Ok(CapabilityFetchResponse {
            status: required_header(&headers, "x-team-machine-remote-status")?
                .parse()
                .map_err(|_| {
                    FleetError::new(FleetErrorCode::Internal, "invalid capability remote status")
                })?,
            content_type: headers
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string(),
            location: headers
                .get("x-team-machine-remote-location")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string),
            body: bytes.to_vec(),
            truncated,
            dropped_bytes: required_header(&headers, "x-team-machine-dropped-bytes")?
                .parse()
                .map_err(|_| {
                    FleetError::new(
                        FleetErrorCode::Internal,
                        "invalid capability dropped-byte count",
                    )
                })?,
            remote,
        })
    }

    async fn post<B, R>(
        &self,
        path: &'static str,
        body: &B,
        deadline_ms: u64,
    ) -> Result<R, FleetError>
    where
        B: Serialize + ?Sized,
        R: serde::de::DeserializeOwned,
    {
        let context = SidecarRequestContext::new(path, deadline_ms);
        let registration = self.registration(&context).await?;
        let now = crate::session::now_ms();
        if deadline_ms <= now {
            return Err(context.deadline_error(RequestDeadlinePhase::BeforeDispatch));
        }
        let token = crate::cloud_outbox::sidecar_token().map_err(|error| {
            FleetError::new(
                FleetErrorCode::Internal,
                format!("load cloud writer credential: {error:#}"),
            )
        })?;
        let (registration, response) = self
            .send_to_sidecar(&context, registration, path, deadline_ms, &token, body)
            .await?;
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                if error.is_timeout() {
                    // A deadline says this request was slow, not that the sidecar
                    // is gone. Dropping the registration here broke the *next*,
                    // unrelated fleet call, which then failed with "no fleet
                    // interface registration" until the sidecar's 5s re-register
                    // landed. That is what made cross-machine failures look like
                    // they rotated between two unrelated causes.
                    return Err(context.deadline_error(RequestDeadlinePhase::ResponseHeaders));
                }
                self.registry.invalidate(&registration.instance_id).await;
                return Err(FleetError::new(
                    FleetErrorCode::SidecarUnavailable,
                    "registered fleet sidecar is unavailable",
                ));
            }
        };
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(FleetError::new(
                FleetErrorCode::BoundsExceeded,
                "fleet sidecar response exceeds 4 MiB",
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            if error.is_timeout() {
                // the absolute deadline also covers the response body, so a
                // stalled stream must degrade just like a stalled header read.
                context.deadline_error(RequestDeadlinePhase::ResponseBody)
            } else {
                FleetError::new(
                    FleetErrorCode::Internal,
                    format!("read fleet sidecar response: {error}"),
                )
            }
        })? {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(FleetError::new(
                    FleetErrorCode::BoundsExceeded,
                    "fleet sidecar response exceeds 4 MiB",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let envelope: OwnedErrorEnvelope = serde_json::from_slice(&bytes).map_err(|_| {
                FleetError::new(
                    FleetErrorCode::Internal,
                    format!("fleet sidecar returned malformed error ({status})"),
                )
            })?;
            if envelope.version != VERSION {
                return Err(FleetError::new(
                    FleetErrorCode::Internal,
                    "fleet sidecar error version mismatch",
                ));
            }
            return Err(envelope.error);
        }
        let decoded: R = serde_json::from_slice(&bytes).map_err(|error| {
            FleetError::new(
                FleetErrorCode::Internal,
                format!("decode fleet sidecar response: {error}"),
            )
        })?;
        // Every successful response in this contract carries instance_id.
        let value = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        if value.get("instance_id").and_then(Value::as_str)
            != Some(registration.instance_id.as_str())
        {
            self.registry.invalidate(&registration.instance_id).await;
            return Err(FleetError::new(
                FleetErrorCode::SidecarUnavailable,
                "fleet sidecar instance changed",
            ));
        }
        Ok(decoded)
    }

    /// post one request to the registered sidecar. A refused connection means
    /// the sidecar is restarting (every deploy restarts it with the daemon) and
    /// nothing was sent, so wait for its replacement registration within the
    /// request's own deadline and send once more instead of failing the caller.
    async fn send_to_sidecar<B>(
        &self,
        context: &SidecarRequestContext,
        mut registration: Registration,
        path: &str,
        deadline_ms: u64,
        token: &str,
        body: &B,
    ) -> Result<(Registration, Result<reqwest::Response, reqwest::Error>), FleetError>
    where
        B: Serialize + ?Sized,
    {
        let mut resent = false;
        loop {
            let now = crate::session::now_ms();
            if deadline_ms <= now {
                return Err(context.deadline_error(RequestDeadlinePhase::BeforeDispatch));
            }
            let response = self
                .http
                .post(format!("http://127.0.0.1:{}{path}", registration.port))
                .timeout(Duration::from_millis(
                    deadline_ms.saturating_sub(now).saturating_add(100),
                ))
                .header("x-team-machine-cloud-writer", token)
                .json(body)
                .send()
                .await;
            match &response {
                Err(error) if error.is_connect() && !resent => {
                    resent = true;
                    self.registry.invalidate(&registration.instance_id).await;
                    registration = self.registration(context).await?;
                }
                _ => return Ok((registration, response)),
            }
        }
    }

    async fn registration(
        &self,
        context: &SidecarRequestContext,
    ) -> Result<Registration, FleetError> {
        if !crate::commands::cloud_writer::command_transport_available() {
            return Err(FleetError::new(
                FleetErrorCode::CloudUnconfigured,
                "cloud writer is not configured",
            ));
        }
        let writer_ready =
            crate::commands::cloud_writer::supervisor_is_ready().map_err(|error| {
                FleetError::new(
                    FleetErrorCode::Internal,
                    format!("inspect cloud writer supervisor: {error:#}"),
                )
            })?;
        if !writer_ready {
            return Err(FleetError::new(
                FleetErrorCode::WriterUnavailable,
                "cloud writer is stopped or failed",
            ));
        }
        let remaining =
            Duration::from_millis(context.deadline_ms.saturating_sub(crate::session::now_ms()));
        if remaining.is_zero() {
            return Err(context.deadline_error(RequestDeadlinePhase::Registration));
        }
        // enrollment registers before the command transport exists. use the
        // same notification and budget to await its serving registration;
        // reads may still inspect an enrolled sidecar during startup.
        let command = matches!(
            context.operation,
            "/v1/command.enqueue"
                | "/v1/command.wait"
                | "/v1/task.get"
                | "/v1/task.list"
                | "/v1/task.put"
        );
        let wait = REGISTRATION_WAIT.min(remaining);
        let registration = if command {
            self.registry
                .wait_phase(wait, Some(SidecarPhase::Serving))
                .await
        } else {
            self.registry.wait_current(wait).await
        };
        registration.ok_or_else(|| {
            FleetError::new(
                FleetErrorCode::SidecarUnavailable,
                if command {
                    "local cloud command service has no serving registration"
                } else {
                    "cloud writer has no fleet interface registration"
                },
            )
        })
    }
}

fn snapshot_page_error(message: &str) -> FleetError {
    FleetError::new(FleetErrorCode::Internal, message)
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum RequestDeadlinePhase {
    Registration,
    BeforeDispatch,
    ResponseHeaders,
    ResponseBody,
}

impl RequestDeadlinePhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Registration => "registration",
            Self::BeforeDispatch => "before_dispatch",
            Self::ResponseHeaders => "response_headers",
            Self::ResponseBody => "response_body",
        }
    }
}

struct SidecarRequestContext {
    operation: &'static str,
    request_id: String,
    deadline_ms: u64,
}

impl SidecarRequestContext {
    fn new(operation: &'static str, deadline_ms: u64) -> Self {
        Self {
            operation,
            request_id: crate::federation::random_hex(8),
            deadline_ms,
        }
    }

    fn deadline_error(&self, phase: RequestDeadlinePhase) -> FleetError {
        // only locally generated identity and fixed paths enter diagnostics.
        // a timed-out request may still have been applied by the remote owner.
        FleetError::new(
            FleetErrorCode::DeadlineExceeded,
            format!(
                "fleet sidecar request deadline exceeded (operation={} phase={} request_id={})",
                self.operation,
                phase.as_str(),
                self.request_id,
            ),
        )
        .with_data(serde_json::json!({
            "operation": self.operation,
            "phase": phase,
            "request_id": self.request_id,
            "deadline_ms": self.deadline_ms,
        }))
    }
}

/// Refuse a cloud command addressed to a machine whose policy keeps its
/// cloud writer off: it publishes nothing, so the command could never be
/// acknowledged. Returns `None` when the target may be enqueued to (writer
/// on, or an unknown target with no configured policy).
pub(crate) fn writer_off_target_refusal(
    placement: &crate::config_engine::PlacementSettings,
    pools: &crate::config_engine::MachinesSettings,
    machines: &crate::config_engine::MachinesSettings,
    machine_id: &str,
    label: &str,
) -> Option<FleetError> {
    let policy = crate::config_engine::machine_policy_with_pools(
        placement, pools, machines, machine_id, label,
    );
    // a route-only machine runs no replication but still acknowledges commands.
    if policy.cloud_writer || policy.cloud_route {
        return None;
    }
    let target = if label.is_empty() || label.eq_ignore_ascii_case(machine_id) {
        machine_id.to_string()
    } else {
        format!("{label} ({machine_id})")
    };
    Some(
        FleetError::new(
            FleetErrorCode::RouteUnavailable,
            format!(
                "cloud command to {target} refused: machine policy turns the cloud writer off there (cloud_writer: false); it is watched through federation alone"
            ),
        )
        .with_data(serde_json::json!({ "machine_id": machine_id, "refused_before_dispatch": true })),
    )
}

fn required_header(
    headers: &reqwest::header::HeaderMap,
    name: &'static str,
) -> Result<String, FleetError> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            FleetError::new(
                FleetErrorCode::Internal,
                format!("capability fetch response is missing {name}"),
            )
        })
}

fn valid_bridge_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "ws"
        || url.port().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if host != "127.0.0.1" && host != "::1" {
        return false;
    }
    let Some(token) = url.path().strip_prefix("/bridge/") else {
        return false;
    };
    token.len() == 32
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
fn projection_is_valid_empty(expected_machine_ids: &[String], self_machine_id: &str) -> bool {
    expected_machine_ids
        .iter()
        .filter(|machine_id| machine_id.as_str() != self_machine_id)
        .next()
        .is_none()
}

#[cfg(test)]
fn validate_completeness(expected_machine_ids: &[String], rows: &[MachineCompleteness]) -> bool {
    let expected = expected_machine_ids
        .iter()
        .collect::<std::collections::HashSet<_>>();
    expected.len() == rows.len()
        && rows
            .iter()
            .all(|row| expected.contains(&row.machine_id) && row.state == ProjectionState::Complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completeness(machine: &str, state: ProjectionState) -> MachineCompleteness {
        MachineCompleteness {
            machine_id: machine.to_string(),
            expected: true,
            state,
            cursor: ProjectionCursor {
                present: state != ProjectionState::Missing,
                acked_seq: Some(1),
                observed_at_ms: Some(10),
            },
            route: ProjectionRoute {
                present: state != ProjectionState::Missing,
                observed_at_ms: Some(10),
                age_ms: Some(0),
                interval_ms: Some(15_000),
            },
        }
    }

    #[test]
    fn fleet_view_preserves_owner_truth_and_explicit_unavailability() {
        {
            let self_only = vec!["mc-self".to_string()];
            assert!(projection_is_valid_empty(&self_only, "mc-self"));
            assert!(validate_completeness(
                &self_only,
                &[completeness("mc-self", ProjectionState::Complete)]
            ));

            let fleet = vec!["mc-self".to_string(), "mc-missing".to_string()];
            assert!(!projection_is_valid_empty(&fleet, "mc-self"));
            assert!(!validate_completeness(
                &fleet,
                &[
                    completeness("mc-self", ProjectionState::Complete),
                    completeness("mc-missing", ProjectionState::Missing),
                ]
            ));
        }

        {
            let response = ResolveResponse {
                version: 1,
                instance_id: "instance-01234567".to_string(),
                matches: Vec::new(),
                projection: ResolveProjection {
                    complete: false,
                    missing_machine_ids: vec!["mini".to_string(), "macbookpro".to_string()],
                },
            };
            let error = response.require_one("fix-auth").unwrap_err();
            assert_eq!(error.code, FleetErrorCode::UnknownTarget);
            assert!(error.message.contains("mini, macbookpro"));
            assert_eq!(
                error
                    .data
                    .as_ref()
                    .and_then(|data| data["projection_complete"].as_bool()),
                Some(false)
            );
        }

        {
            let remote = ProjectedSession {
                row: serde_json::json!({"id": "remote"}),
                liveness: Liveness {
                    source: LivenessSource::CloudLease,
                    state: LivenessState::Fresh,
                    observed_at_ms: Some(90),
                    age_ms: Some(10),
                    interval_ms: Some(15),
                    projection_complete: true,
                },
                messages: Vec::new(),
            };
            let mut snapshot = SnapshotResponse {
                version: 1,
                instance_id: "instance-01234567".to_string(),
                complete: true,
                membership_source: "signed_fleet_membership".to_string(),
                truncated: false,
                next_cursor: None,
                machines: vec![
                    ProjectedMachine {
                        completeness: completeness("mc-self", ProjectionState::Complete),
                        machine: Some(serde_json::json!({"machine_id": "mc-self"})),
                        sessions: vec![remote.clone()],
                        projects: Vec::new(),
                        worktrees: Vec::new(),
                    },
                    ProjectedMachine {
                        completeness: completeness("mc-remote", ProjectionState::Complete),
                        machine: Some(serde_json::json!({"machine_id": "mc-remote"})),
                        sessions: vec![remote],
                        projects: Vec::new(),
                        worktrees: Vec::new(),
                    },
                ],
            };
            snapshot.overlay_self(
                "mc-self",
                serde_json::json!({"machine_id": "mc-self"}),
                vec![ProjectedSession {
                    row: serde_json::json!({"id": "self"}),
                    liveness: Liveness::local(false, 100),
                    messages: Vec::new(),
                }],
            );
            let self_liveness = &snapshot.machines[0].sessions[0].liveness;
            assert_eq!(self_liveness.source, LivenessSource::LocalSocket);
            assert_eq!(self_liveness.state, LivenessState::Dead);
            let remote_liveness = &snapshot.machines[1].sessions[0].liveness;
            assert_eq!(remote_liveness.source, LivenessSource::CloudLease);
            assert_eq!(remote_liveness.state, LivenessState::Fresh);
        }

        {
            let engine = writer_policy_engine();
            // label-keyed entry, resolved through the target label.
            let refused = writer_off_target_refusal(
                &engine.placement,
                &engine.machine_pools,
                &engine.machines,
                "mc-1",
                "builder",
            )
            .expect("a writer-off target must be refused");
            assert_eq!(refused.code, FleetErrorCode::RouteUnavailable);
            assert_eq!(
                refused
                    .data
                    .as_ref()
                    .and_then(|data| data["machine_id"].as_str()),
                Some("mc-1")
            );
            assert_eq!(
                refused
                    .data
                    .as_ref()
                    .and_then(|data| data["refused_before_dispatch"].as_bool()),
                Some(true),
                "a pre-dispatch refusal marks that nothing was sent"
            );
            // id-keyed entry matches with no label resolved.
            let refused = writer_off_target_refusal(
                &engine.placement,
                &engine.machine_pools,
                &engine.machines,
                "mc-writer-off",
                "",
            )
            .expect("an id-keyed writer-off target must be refused");
            assert_eq!(refused.code, FleetErrorCode::RouteUnavailable);
            assert!(
                writer_off_target_refusal(
                    &engine.placement,
                    &engine.machine_pools,
                    &engine.machines,
                    "mc-2",
                    "publisher",
                )
                .is_none(),
                "an explicitly writer-on target stays enqueueable"
            );
            assert!(
                writer_off_target_refusal(
                    &engine.placement,
                    &engine.machine_pools,
                    &engine.machines,
                    "mc-3",
                    "unlisted",
                )
                .is_none(),
                "a target with no policy entry stays enqueueable"
            );
            assert!(
                writer_off_target_refusal(
                    &engine.placement,
                    &engine.machine_pools,
                    &engine.machines,
                    "mc-4",
                    "router",
                )
                .is_none(),
                "a route-only target acknowledges commands without a writer"
            );
        }
    }

    fn writer_policy_engine() -> crate::config_engine::EngineFile {
        serde_yaml::from_str(
            "schema: 1\n\
             machines:\n\
             \x20 builder: {cloud_writer: false}\n\
             \x20 mc-writer-off: {cloud_writer: false}\n\
             \x20 publisher: {cloud_writer: true}\n\
             \x20 router: {cloud_writer: false, cloud_route: true}\n",
        )
        .expect("writer policy engine")
    }
}
