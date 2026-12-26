//! `tm serve` is the local HTTP and WebSocket daemon: optional, and it does not replace the per-session control socket; it fans out events.jsonl, pty.log and summaries.jsonl over WS and exposes REST for status and list.

mod access;
mod account_login;
mod auth;
mod client_api;
mod context_sync;
mod discovery;
mod federation_actions;
mod federation_client;
mod federation_server;
mod fleet_reads;
mod http;
mod ingest;
mod launch;
pub(crate) mod launch_executor;
mod machine_control;
mod machine_sample;
mod maintenance;
mod metadata;
mod network;
mod peer_requests;
mod projects;
mod screen;
mod session_control;
mod session_detail;
mod session_list;
mod session_sync;
mod session_view;
mod share_preview;
mod shares;
mod standing_agents;
mod streaming;
mod sync_mutations;
mod task_routes;
mod terminal_ws;
mod tunnel;
mod usage;
mod voice;

use auth::*;
use context_sync::*;
use discovery::*;
use federation_actions::*;
use federation_client::*;
use federation_server::*;
use fleet_reads::*;
use ingest::*;
use launch::*;
use machine_control::*;
use maintenance::*;
use metadata::*;
use network::*;
use peer_requests::*;
use projects::*;
use screen::*;
use session_control::*;
use session_detail::*;
use session_list::*;
use session_sync::*;
use session_view::*;
use shares::*;
use standing_agents::*;
use streaming::*;
use sync_mutations::*;
use task_routes::*;
use terminal_ws::*;
use tunnel::*;
use voice::*;

pub(crate) use auth::{
    ApiError, FLEET_ERROR_BODY_PREFIX, log_stop_request, matches_daemon_bearer,
    token_from_sync_subprotocol,
};
pub(crate) use federation_client::read_new_event_rows;
pub(crate) use federation_server::{
    MACHINE_LOOKUP_TIMEOUT, REMOTE_SPAWN_ANSWER_WORST_CASE, SPAWN_NEVER_REACHED,
};
pub(crate) use fleet_reads::{
    MachineInfo, build_machines, current_fleet_state, current_machine_load,
    safe_send_governor_notice,
};
pub(crate) use machine_control::{
    PEER_UPDATE_TRANSFER_INTERRUPTED, resume_moved_session, run_session_move_step,
};
#[cfg(test)]
pub(crate) use machine_control::{landing_check_cloud_result, landing_check_error};
pub use metadata::ApiDoc;
pub(crate) use metadata::{FleetAccountMachine, local_account_status};
pub(crate) use peer_requests::{CLOUD_ATTESTATION_NEEDS_CALLER, PEER_RECENT_DROP_MS};
pub(crate) use session_control::{attachment_belongs_to_session, discard_staged_attachment};
pub(crate) use session_sync::governor_remote_claim_owners;
pub(crate) use task_routes::TASK_SLOT_ADMISSION;

use crate::projects::map_spawn_cwd_onto_local_checkout;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path as FsPath, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{
    DefaultBodyLimit, Extension, MatchedPath, Multipart, OriginalUri, Path, Query, State,
    ws::{Message, WebSocket, WebSocketUpgrade},
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{Html, IntoResponse};
use axum::routing::{any, delete, get, post, put};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{SinkExt, StreamExt};
use notify::{RecursiveMode, Watcher};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{RwLock, broadcast, mpsc, watch};
use tokio::time;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tower_http::cors::CorsLayer;

use crate::activity::{QuestionOption, question_options_from_json};
use crate::answer::AnswerSelection;
use crate::chunks::{self, ChunkLog, SummaryChunk, SummaryPreview};
use crate::cli::ServeRequest;
use crate::commands::alert::AlertRoute;
use crate::config::Config;
use crate::daemon_restart::{ExecOutcome, ExecRequest, InheritedListeners, ParkedConnection};
use crate::delivery::SendPriority;
use crate::events::{self, Confidence, Event};
use crate::federation::{
    self, Backoff, DataRequestKind, FedClientMsg, FedCommand, FedEventSeqMode, FedSendKind,
    FedServerMsg, HelloAuth, MachineSummary, Network, OfflineQueue, PairRequestBody,
    PairResponseBody, PeerFanout, PeerRecord, QueuedEvent,
};
use crate::local_servers::LocalServerRecord;
use crate::paths;
use crate::projects::ProjectRecord;
use crate::session::{self, PendingQuestion, ScopeFilter, SessionKind, SessionRecord};
use crate::share::{self, ShareItem};
use crate::sites::{self, SiteRecord};
use crate::startup_progress::Phase;

const GLOBAL_FANOUT_CAPACITY: usize = 512;
const TASK_MIRROR_INTERVAL: Duration = Duration::from_secs(30);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_IMAGE_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
const ATTACHMENT_UPLOAD_BODY_LIMIT_BYTES: usize = MAX_IMAGE_ATTACHMENT_BYTES + 1024 * 1024;
const PEER_BINARY_UPLOAD_BODY_LIMIT_BYTES: usize = (128 * 1024 * 1024_usize).div_ceil(3) * 4 + 1024;
const REMOTE_SHARE_CHUNK_BYTES: usize = 2 * 1024 * 1024;
const LOCAL_RECORD_IDENTITY_CACHE_TTL: Duration = Duration::from_secs(30);
const LOCAL_RECORD_IDENTITY_CACHE_CAP: usize = 4_096;
const REFERENCE_PROJECTION_INTERVAL: Duration = Duration::from_secs(30);
const RECENT_EXITED_RECONCILE_LIMIT: usize = 4_096;

enum ProjectedTaskKey {
    /// Unchanged open task verified via `Arc`/`Weak` pointer identity.
    Full(std::sync::Weak<crate::tasks::TaskRecord>),
    /// Unchanged terminal task verified via file path + live fingerprint, so
    /// the projection map pins zero full `TaskRecord` bytes in memory.
    Terminal(PathBuf, Option<(u64, u128)>),
}

impl ProjectedTaskKey {
    fn from_entry(entry: &crate::tasks::MirrorEntry) -> Self {
        match entry.as_full() {
            Some(record) => Self::Full(Arc::downgrade(record)),
            None => Self::Terminal(entry.path.clone(), entry.fingerprint),
        }
    }

    fn matches_entry(&self, entry: &crate::tasks::MirrorEntry) -> bool {
        match (self, entry.as_full()) {
            (Self::Full(weak), Some(record)) => {
                weak.strong_count() > 0 && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(record))
            }
            (Self::Terminal(path, fingerprint), None) => {
                fingerprint.is_some() && path == &entry.path && *fingerprint == entry.fingerprint
            }
            _ => false,
        }
    }
}

struct TaskProjection {
    key: ProjectedTaskKey,
    authoritative: bool,
    flags: crate::sync::writer::TaskListFlags,
    fingerprint: u64,
}

#[derive(Clone)]
struct CachedLocalRecordIdentity {
    cached_at: Instant,
    stable: bool,
    project_id: String,
    worktree_id: String,
}

#[derive(Clone, PartialEq, Eq)]
enum SessionRecordVersion {
    File(session::FileVersion),
    Reconciled(u64),
}

#[derive(Clone, PartialEq, Eq)]
struct SessionEnrichmentSource {
    durable_record: SessionRecordVersion,
    shell_output: Option<crate::projection::EventFileFingerprint>,
    events: Option<crate::projection::EventFileFingerprint>,
    summaries: Option<crate::projection::EventFileFingerprint>,
}

#[derive(Clone)]
struct CachedSessionEnrichment {
    source: SessionEnrichmentSource,
    digest: u64,
    record: SessionRecord,
}

/// lets a local client confirm the process on the daemon port is this daemon, not a foreign server shadowing it on loopback; the CLI once read a squatter's 404 as "session not found".
pub const DAEMON_SIGNATURE_HEADER: &str = "x-team-machine-daemon";

pub fn daemon_signature() -> String {
    format!(
        "team-machine/{} pid={}",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    )
}

/// glibc gave each of ~100 runtime threads its own arena, so transient scans left freed pages that only the 60s `malloc_trim` returned. bound the arenas but scale with CPU capacity; a fixed mmap threshold keeps large buffers out of arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn bound_glibc_heap() {
    let arenas = std::thread::available_parallelism()
        .map_or(4, |cores| cores.get().div_ceil(4).clamp(4, 16));
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, arenas as libc::c_int);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 1 << 20);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 16 << 20);
    }
}

pub(crate) fn run(request: ServeRequest, inherited: Option<InheritedListeners>) -> Result<i32> {
    if request.isolated {
        let root = crate::paths::home_dir()?.join("isolated-home");
        std::fs::create_dir_all(&root)?;
        let _ = crate::accounts::ISOLATED_HOME.set(root);
        unsafe {
            std::env::remove_var("TM_MANAGED_WORKTREE_PATH");
            std::env::remove_var("TM_MANAGED_WORKTREE_ID");
        }
    }
    // a daemon started by hand (ssh during a GUI logout) has only the system dirs, and every `tm exec` child inherits that; add the login shell's entries whatever launched this process.
    unsafe { crate::headless_cli::export_login_shell_path() };
    if let Some(path) = crate::headless_cli::path_with_login_tools() {
        unsafe { std::env::set_var("PATH", path) };
    }
    if let Some(path) = path_with_direct_git(true) {
        unsafe { std::env::set_var("PATH", path) };
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    bound_glibc_heap();
    let pidfile = pidfile_path()?;
    let _pid_guard = PidfileGuard::acquire(&pidfile, inherited.is_some())?;
    if !request.isolated
        && let Err(error) = crate::commands::setup::install_principals()
    {
        eprintln!("[tm serve] could not write the local app principals: {error:#}");
    }
    let info_guard = ServeInfoGuard {
        path: paths::serve_info_path()?,
    };
    if inherited.is_some()
        && let Err(error) = crate::reaper::reap_inherited_children()
    {
        eprintln!("[tm serve] restore child reaping: {error:#}");
    }
    let (mut listeners, mut accepted, mut outcome) = inherited.map_or_else(
        || (Vec::new(), Vec::new(), None),
        |inherited| {
            (
                inherited.sockets,
                inherited.accepted,
                Some(ExecOutcome {
                    token: inherited.token,
                    error: None,
                }),
            )
        },
    );
    loop {
        // async tasks are i/o-bound while blocking work uses spawn_blocking; capping poll
        // workers avoids spawning 96-128 threads and glibc malloc arenas on large linux builders.
        let worker_threads = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .clamp(2, 16);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(worker_threads)
            .enable_all()
            .build()
            .context("build tokio runtime")?;
        let result = runtime.block_on(run_async(
            &request,
            &pidfile,
            &info_guard.path,
            &mut listeners,
            &mut accepted,
            outcome.take(),
        ));
        runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
        let resumed = match result? {
            ServeExit::Stop => return Ok(0),
            ServeExit::Exec(exec) => {
                let bound = listeners[0].local_addr()?;
                exec.replace(bound, request.isolated, &listeners, &accepted)
            }
            ServeExit::Resume(outcome) => outcome,
        };
        if let Some(error) = &resumed.error {
            eprintln!("[tm serve] daemon restart failed: {error}");
        }
        outcome = Some(resumed);
    }
}

/// skip the xcrun hop for system git. the launcher pairs helpers at invocation
/// because sessions can inherit PATH alone and xcode-select can change after boot.
pub(crate) fn path_with_direct_git(prepare: bool) -> Option<std::ffi::OsString> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let dir = crate::paths::state_dir().ok()?.join("direct-git");
    let git = dir.join("git");
    if prepare {
        // replace the old symlink even when the daemon inherited it on restart.
        crate::paths::atomic_write_with_mode(&git, include_bytes!("direct_git.sh"), 0o755).ok()?;
    }
    if std::env::var_os("DEVELOPER_DIR").is_some() || !git.is_file() || git.is_symlink() {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    let mut entries: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let resolving = entries.iter().position(|entry| {
        entry.file_name().and_then(|name| name.to_str()) != Some("git-guard")
            && entry.join("git").is_file()
    })?;
    if entries[resolving] != FsPath::new("/usr/bin") {
        return None;
    }
    entries.insert(resolving, dir);
    std::env::join_paths(entries).ok()
}

pub fn require_serve_build(request: &ServeRequest) -> Result<()> {
    if !request.isolated {
        crate::build_info::require_daemon_build()?;
        require_serve_runtime(request)?;
        return Ok(());
    }
    let home =
        std::env::var_os("TM_HOME").context("--isolated requires an explicit temporary TM_HOME")?;
    validate_isolated_serve(request, FsPath::new(&home))
}

fn require_serve_runtime(request: &ServeRequest) -> Result<()> {
    if !request.isolated {
        crate::commands::cloud_writer::require_runtime_if_configured()?;
    }
    Ok(())
}

fn validate_isolated_serve(request: &ServeRequest, home: &FsPath) -> Result<()> {
    let addr = parse_bind(&request.bind, request.port)?;
    if !addr.ip().is_loopback() {
        bail!("--isolated requires a loopback --bind address");
    }
    require_disposable_state_home(home, "--isolated")
}

pub(crate) fn temporary_state_root(home: &FsPath) -> Option<PathBuf> {
    let resolved = crate::paths::canonical_or_ancestor(home);
    std::iter::once(std::env::temp_dir())
        .chain(cfg!(unix).then(|| PathBuf::from("/tmp")))
        .filter_map(|root| root.canonicalize().ok())
        .find(|root| resolved.starts_with(root))
}

pub(crate) fn require_disposable_state_home(home: &FsPath, flag: &str) -> Result<()> {
    let home = home
        .canonicalize()
        .with_context(|| format!("canonicalize isolated TM_HOME {}", home.display()))?;
    if !temporary_state_root(&home).is_some_and(|root| root != home) {
        bail!(
            "{flag} requires TM_HOME beneath the system temporary directory; got {}",
            home.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod serve_token_tests {
    use super::{read_serve_token, write_serve_token};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn security_token_file_is_private_even_when_replacing_an_unchanged_legacy_token() {
        let _home = crate::machine::TempStateHome::new();
        assert_eq!(read_serve_token().expect("absent token"), None);
        write_serve_token("first").expect("store token");
        write_serve_token("second").expect("replace token");
        assert_eq!(
            read_serve_token().expect("stored token").as_deref(),
            Some("second")
        );
        let path = crate::paths::serve_token_path().expect("token path");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_serve_token("second").expect("repair legacy permissions");
        let mode = std::fs::metadata(&path)
            .expect("token file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[cfg(test)]
mod isolated_serve_tests {
    use super::validate_isolated_serve;
    use crate::cli::ServeRequest;

    fn request(bind: &str) -> ServeRequest {
        ServeRequest {
            bind: bind.to_string(),
            port: 0,
            token: None,
            isolated: true,
        }
    }

    #[test]
    fn isolated_serve_requires_loopback_and_a_child_of_temp() {
        let home = tempfile::tempdir().expect("temporary team-machine home");
        assert!(validate_isolated_serve(&request("127.0.0.1"), home.path()).is_ok());

        let bind_error = validate_isolated_serve(&request("0.0.0.0"), home.path())
            .expect_err("non-loopback isolated serve must be rejected")
            .to_string();
        assert!(bind_error.contains("loopback"));

        let root_error = validate_isolated_serve(&request("127.0.0.1"), &std::env::temp_dir())
            .expect_err("the shared temp root itself must not be a Team Machine home")
            .to_string();
        assert!(root_error.contains("beneath the system temporary directory"));
    }
}

#[derive(Clone)]
pub(crate) struct AppState {
    token: Option<Arc<str>>,
    sync_engine: Arc<crate::sync::SyncEngine>,
    pub(crate) sync_writer: Arc<crate::sync::writer::SyncWriter>,
    fanouts: Arc<RwLock<HashMap<String, Arc<SessionFanout>>>>,
    machine_id: Arc<str>,
    pub(crate) machine: Arc<crate::machine::Machine>,
    pub(crate) coordinator: bool,
    shutdown_rx: watch::Receiver<bool>,
    /// a graceful snapshot from an earlier daemon is spent after this boot's first full session repair, never the snapshot for this boot's exit.
    boot_started_at_ms: u64,
    peer_reconnect_started_at_ms: Arc<std::sync::atomic::AtomicU64>,
    live_ledger: Arc<session::LiveLedger>,
    pub(crate) participant: bool,
    coordinator_link: watch::Sender<(bool, u64)>,
    participant_alert_notify: Arc<tokio::sync::Notify>,
    participant_identity_notify: Arc<tokio::sync::Notify>,
    peer_drops: Arc<StdMutex<HashMap<String, (String, u64)>>>,
    peer_registered: Arc<tokio::sync::Notify>,
    participant_alert_results: Arc<StdMutex<HashMap<String, tokio::sync::oneshot::Sender<bool>>>>,
    /// a participant retries until acked, so dedupe before broadcasting.
    seen_federated_alerts: Arc<tokio::sync::Mutex<HashSet<String>>>,
    /// keyed by content, not alert id: a probe failing every 95 seconds mints a fresh id for identical text.
    recent_alerts: Arc<tokio::sync::Mutex<HashMap<String, AlertRepeat>>>,
    standing_mail_alerted: Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
    peers: federation::PeerRegistry,
    /// survives disconnects and restarts (`peers/*.shares.json`) so the share list does not flap with the link; a participant files the coordinator's pushed rows here too.
    retained_peer_shares: Arc<RwLock<HashMap<String, RetainedPeerShares>>>,
    share_generation: Arc<std::sync::atomic::AtomicU64>,
    share_snapshot_pending: Arc<tokio::sync::Mutex<HashMap<String, ShareDigests>>>,
    share_uplink_machine: Arc<StdMutex<Option<String>>>,
    peer_update_sources: Arc<StdMutex<HashMap<String, PeerUpdateSource>>>,
    /// serializes durable record changes per peer without holding the live-peer registry across filesystem I/O.
    peer_record_locks: Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    remote_fanouts: Arc<RwLock<HashMap<String, Arc<RemoteFanout>>>>,
    /// `TermStream` frames from the owning peer route to that client's queue; a stale entry after a peer reconnect goes silent and the client's watchdog re-attaches.
    remote_term_clients: Arc<RwLock<HashMap<String, tokio::sync::mpsc::Sender<Arc<WsEvent>>>>>,
    /// a peer streaming frames for a detached client would otherwise cost a config refresh plus a `Detach` on every frame; repeats inside [`TERM_DETACH_RESEND_GAP`] drop silently.
    term_detach_sent: Arc<StdMutex<HashMap<String, Instant>>>,
    /// one slow remote session lets ~1/s poll storms stack unbounded requests on the peer link and hold the shared HTTP pool; beyond a small cap we shed the redundant (idempotent) read. keyed `"{session}\u{1}{kind:?}"`.
    remote_data_inflight: Arc<std::sync::Mutex<HashMap<String, u32>>>,
    /// the coordinator is the single writer for parent-edge moves; holding this across validation and the owner write stops two machines accepting opposite edges.
    session_organization_lock: Arc<tokio::sync::Mutex<()>>,
    launch_gate: Arc<LaunchGate>,
    pair_tokens: federation::PairTokenStore,
    applied_commands: Arc<tokio::sync::Mutex<AppliedCommands>>,
    send_resumes: session_control::SendResumes,
    /// memory-only: a restart clears it, and an empty list means no tracked active spawns, never universal absence.
    spawn_inventory: crate::spawn_inventory::SharedSpawnInventory,
    terminal_input_streams:
        Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<TerminalInputStreamState>>>>>,
    /// scanning shells out to `lsof` and HTTP probes, so it stays off the request path.
    local_servers: Arc<RwLock<Vec<LocalServerRecord>>>,
    sites: Arc<RwLock<Vec<SiteRecord>>>,
    /// single-flight TTL caches for the git-heavy reads the GUI polls in bursts; without them each poll spawned its own `git diff`/`git status`. `diff_cache` keys are `wt:<id>` and `sess:<id>:<scope>:<turn>`; `worktrees_cache` is keyed by project id; `remote_git_cache` by checkout path and commit limit.
    diff_cache: Arc<GitReadCache<crate::turns::ChangeSet>>,
    session_git_cache: Arc<GitReadCache<crate::attribution::SessionGitActivity>>,
    remote_git_cache: Arc<GitReadCache<crate::worktrees::WorktreeGitOverview>>,
    worktrees_cache: Arc<GitReadCache<Vec<crate::worktrees::WorktreeRecord>>>,
    global_tx: broadcast::Sender<Arc<WsEvent>>,
    global_seq: Arc<std::sync::atomic::AtomicU64>,
    /// every full-scope socket projects each broadcast and each lookup reads the session record from disk, so a burst reuses one result for a second.
    event_resources: Arc<StdMutex<HashMap<String, (Instant, crate::authorization::Resource)>>>,
    self_port: Arc<std::sync::atomic::AtomicU16>,
    /// a scan spawns up to 32 probe threads plus an `lsof`; without this a request loop amplifies into N x 32 threads.
    scan_lock: Arc<tokio::sync::Mutex<()>>,
    local_server_scanner: Arc<StdMutex<crate::local_servers::Scanner>>,
    agent_lifecycle_last_attempts: Arc<tokio::sync::Mutex<HashMap<String, AgentLifecycleAttempt>>>,
    agent_lifecycle_next_reconcile: Arc<tokio::sync::Mutex<Instant>>,
    agent_demand: Arc<tokio::sync::Mutex<std::collections::HashSet<String>>>,
    session_projection_fingerprints: Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
    task_projection_fingerprints: Arc<tokio::sync::Mutex<HashMap<String, TaskProjection>>>,
    task_counts: Arc<StdMutex<Option<crate::sync::writer::TaskCounts>>>,
    session_enrichment_cache: Arc<StdMutex<HashMap<String, CachedSessionEnrichment>>>,
    reference_projection_next_reconcile: Arc<tokio::sync::Mutex<Instant>>,
    session_reconcile_fingerprint: Arc<tokio::sync::Mutex<Option<u64>>>,
    local_record_identity_cache: Arc<StdMutex<HashMap<String, CachedLocalRecordIdentity>>>,
    /// this machine's project ids when the identity cache was last checked against them.
    local_project_ids: Arc<StdMutex<Vec<String>>>,
    live_sessions_seeded: Arc<std::sync::atomic::AtomicBool>,
    /// sessions can finish while serve is down, so this also catches up inbox delivery on machines without a cloud outbox.
    exited_history_reconciled: Arc<std::sync::atomic::AtomicBool>,
    /// a failed refresh keeps the last good data: stale checkouts beat vanishing ones.
    peer_inventories: Arc<RwLock<HashMap<String, PeerInventory>>>,
    peer_endpoints: Arc<RwLock<HashMap<String, PeerEndpointCache>>>,
    fleet_endpoints: Arc<RwLock<Option<federation::FleetEndpointsV1>>>,
    fleet_endpoint_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    own_endpoints: Arc<RwLock<Option<PeerEndpointCache>>>,
    fleet_registry: crate::fleet::Registry,
    fleet_session_authorization: Arc<RwLock<HashMap<String, FleetSessionAuthorizationContext>>>,
    /// a participant owns no peer sockets, so without this its Zero mirror holds only its own sessions. readers never fetch: they serve the cache or fall back to local.
    fleet_mirror: Arc<RwLock<Option<FleetMirrorCache>>>,
    coordinator_placement: Arc<RwLock<Option<CoordinatorPlacementCache>>>,
    local_machine_samples: Arc<machine_sample::LocalMachineSamples>,
    local_window_samples: Arc<machine_sample::LocalWindowSamples>,
    fleet_samples: Arc<machine_sample::FleetSamples>,
    pub(crate) load_governor: Arc<crate::governor::LoadGovernor>,
    #[cfg(debug_assertions)]
    pub(crate) isolated: bool,
}

impl AppState {
    /// a participant joined someone else's coordinator, so it owns no peer sockets and `build_machines` sees only itself; its cloud projection is the only complete answer. this does not ask `coordinator`: every daemon sets it true, so `!coordinator` is a constant false.
    fn reads_fleet_from_cloud(&self) -> bool {
        self.participant && crate::cloud_outbox::reads_fleet_projection()
    }
}

#[derive(Clone)]
struct PeerUpdateSource {
    machine_id: String,
    binary: Arc<[u8]>,
    runtime: Arc<[u8]>,
}

struct PeerUpdateSourceGuard {
    transfer_id: String,
    sources: Arc<StdMutex<HashMap<String, PeerUpdateSource>>>,
}

impl Drop for PeerUpdateSourceGuard {
    fn drop(&mut self) {
        self.sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.transfer_id);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FleetSessionAuthorizationContext {
    machine_id: String,
    project_id: Option<String>,
    parent_id: Option<String>,
    team_run_id: Option<String>,
    human_launched: bool,
}

impl FleetSessionAuthorizationContext {
    fn owner(machine_id: impl Into<String>) -> Self {
        Self {
            machine_id: machine_id.into(),
            project_id: None,
            parent_id: None,
            team_run_id: None,
            human_launched: false,
        }
    }

    fn from_record(machine_id: impl Into<String>, record: &SessionRecord) -> Self {
        Self {
            machine_id: machine_id.into(),
            project_id: record.project_id.clone(),
            parent_id: record.parent_id.clone(),
            team_run_id: record.team_run_id.clone(),
            human_launched: crate::authorization::human_launched(record),
        }
    }

    fn resource(&self, session_id: &str) -> crate::authorization::Resource {
        crate::authorization::Resource::session_context(
            session_id,
            Some(self.machine_id.clone()),
            self.project_id.clone(),
            self.parent_id.clone(),
            self.team_run_id.clone(),
            self.human_launched,
        )
    }
}

struct PeerInventory {
    projects: Vec<ProjectRecord>,
    worktrees: Vec<crate::worktrees::WorktreeRecord>,
    agent_catalogs: Option<Vec<crate::agents::AgentCatalogContext>>,
    fleet_configuration: Option<crate::fleet_policies::FleetConfiguration>,
    catalogs_digest: Option<String>,
    /// a failed first request gets an empty placeholder, which must not read as "no checkouts" when pruning mirrored rows.
    reported: bool,
    read_error: Option<String>,
    refreshed_at: Instant,
}

impl PeerInventory {
    fn placement_error(&self) -> Option<String> {
        if let Some(error) = &self.read_error {
            Some(format!("peer inventory read failed: {error}"))
        } else if !self.reported {
            Some("peer inventory has not been read".into())
        } else if self.refreshed_at.elapsed() > Duration::from_secs(90) {
            Some(format!(
                "peer inventory is expired (refreshed {}s ago)",
                self.refreshed_at.elapsed().as_secs()
            ))
        } else {
            None
        }
    }
}

#[derive(Clone)]
struct PeerEndpointCache {
    machine: Option<federation::FleetMachineEndpointsV1>,
    attempted_at: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MachineInventoryPayload {
    machine_id: String,
    projects: Vec<ProjectRecord>,
    worktrees: Vec<crate::worktrees::WorktreeRecord>,
    /// `None` when this machine's agent configuration could not be resolved; checkouts are the payload's reason to exist, so an unbuildable catalog reports itself missing instead of taking the inventory with it.
    #[serde(default)]
    agent_catalogs: Option<Vec<crate::agents::AgentCatalogContext>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fleet_configuration: Option<crate::fleet_policies::FleetConfiguration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_catalogs_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    catalogs_digest: Option<String>,
    /// projects and worktrees always travel: they are small and a worktree's `last_active_ms` moves with every active session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    catalogs_unchanged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MachineAgentProjection {
    machine_agent_id: String,
    machine_id: String,
    project_id: Option<String>,
    agent_key: String,
    label: String,
    adapter: String,
    runners: Vec<String>,
    available: bool,
    config_revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MachineConfigCatalogProjection {
    machine_config_catalog_id: String,
    machine_id: String,
    project_id: Option<String>,
    agent_catalog: crate::agents::AgentCatalog,
    workflow_catalog: crate::config_engine::WorkflowCatalog,
    plugin_catalog: Vec<serde_json::Value>,
    fleet_configuration: Option<crate::fleet_policies::FleetConfiguration>,
}

const PEER_INVENTORY_TTL: Duration = Duration::from_secs(30);
const PEER_INVENTORY_POLL: Duration = Duration::from_secs(5);
const FLEET_ENDPOINT_TTL: Duration = Duration::from_secs(30);
const FLEET_MIRROR_TTL: Duration = Duration::from_secs(30);
/// stale fleet rows beat a flapping overview, but a dead cloud must not pin phantom sessions forever.
const FLEET_MIRROR_STALE_MAX: Duration = Duration::from_secs(10 * 60);

/// the local machine's own rows never land here: the local reconcile path is authoritative for self.
struct FleetMirrorCache {
    data: FleetMirrorData,
    /// failures advance only this clock, so a down cloud costs one bounded request per TTL while the last good data keeps serving.
    attempted_at: Instant,
    fetched_at: Instant,
}

struct CoordinatorPlacementCache {
    attempted_at: Instant,
    ranking: Option<tm_machine::machine::CachedPlacementRanking>,
}

const COORDINATOR_PLACEMENT_TTL: Duration = Duration::from_secs(10);

#[derive(Default)]
struct FleetMirrorData {
    sessions: Vec<SessionRecord>,
    projected_machines: Vec<crate::fleet::ProjectedMachine>,
    projects: Vec<ProjectRecord>,
    worktrees: Vec<crate::worktrees::WorktreeRecord>,
}

/// the GUI polls in bursts (4-7 identical requests within a second); a short window collapses each burst onto one scan.
const GIT_READ_CACHE_TTL: Duration = Duration::from_millis(1500);

const GIT_DIFF_CACHE_TTL: Duration = Duration::from_secs(10);

/// every open Code view polls each minute and each read is an ssh `ls-remote` plus a fetch when origin moved; this bounds a repository to two origin probes a minute.
const REMOTE_GIT_CACHE_TTL: Duration = Duration::from_secs(30);

const GIT_READ_WAIT: Duration = Duration::from_secs(5);

const REMOTE_GIT_READ_WAIT: Duration = Duration::from_secs(30);

const GIT_READ_RETAIN: Duration = Duration::from_secs(300);

/// fresh returns immediately; stale also returns immediately while one background task refreshes; only a key with no value waits, at most [`GIT_READ_WAIT`]. the refresh runs detached so a client that gives up never wastes the git work.
struct GitReadSlot<V> {
    value: Option<(Instant, Arc<V>)>,
    refreshing: Option<tokio::sync::watch::Receiver<()>>,
    error: Option<(Instant, ApiError)>,
}

impl<V> Default for GitReadSlot<V> {
    fn default() -> Self {
        GitReadSlot {
            value: None,
            refreshing: None,
            error: None,
        }
    }
}

struct GitReadCache<V> {
    slots: StdMutex<HashMap<String, Arc<StdMutex<GitReadSlot<V>>>>>,
    ttl: Duration,
    wait: Duration,
}

impl<V: Send + Sync + 'static> GitReadCache<V> {
    fn new(ttl: Duration) -> Self {
        Self::with_wait(ttl, GIT_READ_WAIT)
    }

    fn with_wait(ttl: Duration, wait: Duration) -> Self {
        GitReadCache {
            slots: StdMutex::new(HashMap::new()),
            ttl,
            wait,
        }
    }

    async fn get_or_try<F, Fut>(&self, key: &str, compute: F) -> Result<Arc<V>, ApiError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<V, ApiError>> + Send + 'static,
    {
        let slot = {
            let mut slots = self.slots.lock().expect("GitReadCache slots poisoned");
            if !slots.contains_key(key) {
                slots.retain(|_, slot| {
                    if Arc::strong_count(slot) > 1 {
                        return true;
                    }
                    let Ok(slot) = slot.try_lock() else {
                        return true;
                    };
                    if slot.refreshing.is_some() {
                        return true;
                    }
                    match (&slot.value, &slot.error) {
                        (Some((at, _)), _) => at.elapsed() < GIT_READ_RETAIN,
                        (None, Some((at, _))) => at.elapsed() < self.ttl,
                        (None, None) => true,
                    }
                });
            }
            Arc::clone(slots.entry(key.to_string()).or_default())
        };
        let mut done = {
            let mut guard = slot.lock().expect("GitReadCache slot poisoned");
            if let Some((at, v)) = guard.value.as_ref()
                && at.elapsed() < self.ttl
            {
                return Ok(Arc::clone(v));
            }
            if guard.refreshing.is_none()
                && let Some((at, error)) = guard.error.as_ref()
                && at.elapsed() < self.ttl
            {
                return Err(error.clone());
            }
            let done = match guard.refreshing.as_ref() {
                Some(done) => done.clone(),
                None => {
                    let (finished, done) = tokio::sync::watch::channel(());
                    guard.refreshing = Some(done.clone());
                    let slot = Arc::clone(&slot);
                    tokio::spawn(async move {
                        let result = match tokio::spawn(async move { compute().await }).await {
                            Ok(result) => result,
                            Err(error) => {
                                Err(ApiError::internal(format!("git read failed: {error}")))
                            }
                        };
                        let mut guard = slot.lock().expect("GitReadCache slot poisoned");
                        match result {
                            Ok(v) => {
                                guard.value = Some((Instant::now(), Arc::new(v)));
                                guard.error = None;
                            }
                            // drop the stale value so a deleted session or worktree reports its error.
                            Err(error) => {
                                guard.value = None;
                                guard.error = Some((Instant::now(), error));
                            }
                        }
                        guard.refreshing = None;
                        drop(finished);
                    });
                    done
                }
            };
            if let Some((_, v)) = guard.value.as_ref() {
                return Ok(Arc::clone(v));
            }
            done
        };
        let _ = tokio::time::timeout(self.wait, done.changed()).await;
        let guard = slot.lock().expect("GitReadCache slot poisoned");
        if let Some((_, v)) = guard.value.as_ref() {
            return Ok(Arc::clone(v));
        }
        if guard.refreshing.is_none()
            && let Some((_, error)) = guard.error.as_ref()
        {
            return Err(error.clone());
        }
        Err(ApiError::gateway_timeout(format!(
            "still computing after {}s; retry shortly",
            self.wait.as_secs()
        )))
    }

    fn invalidate(&self, prefix: &str) {
        self.slots
            .lock()
            .expect("GitReadCache slots poisoned")
            .retain(|key, _| !key.starts_with(prefix));
    }
}

struct RemoteFanout {
    tx: broadcast::Sender<Arc<WsEvent>>,
    recent: std::sync::Mutex<std::collections::VecDeque<Arc<WsEvent>>>,
}

impl RemoteFanout {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(FANOUT_CAPACITY);
        RemoteFanout {
            tx,
            recent: std::sync::Mutex::new(std::collections::VecDeque::new()),
        }
    }

    fn publish(&self, event: Arc<WsEvent>) {
        let mut recent = self.recent.lock().expect("remote fanout lock poisoned");
        if recent.len() == FANOUT_CAPACITY {
            recent.pop_front();
        }
        recent.push_back(Arc::clone(&event));
        let _ = self.tx.send(event);
    }

    fn subscribe(&self) -> (broadcast::Receiver<Arc<WsEvent>>, Vec<Arc<WsEvent>>) {
        // hold the history lock while creating the receiver, so no federation frame falls through the subscribe seam.
        let recent = self.recent.lock().expect("remote fanout lock poisoned");
        let rx = self.tx.subscribe();
        (rx, recent.iter().cloned().collect())
    }
}

const AGENT_RESPAWN_COOLDOWN: Duration = Duration::from_secs(60);

/// axum does not expose a built router's paths, and `auth_middleware` treats a path missing from the authorization inventory as a static asset; that is fail-closed only while every route is in the inventory, which `every_registered_route_is_in_the_authorization_inventory` checks.
struct RoutedApp {
    router: Router<AppState>,
    paths: Vec<&'static str>,
    mounts: Vec<&'static str>,
}

impl RoutedApp {
    fn new() -> Self {
        Self {
            router: Router::new(),
            paths: Vec::new(),
            mounts: Vec::new(),
        }
    }

    fn route(
        mut self,
        path: &'static str,
        method_router: axum::routing::MethodRouter<AppState>,
    ) -> Self {
        self.paths.push(path);
        self.router = self.router.route(path, method_router);
        self
    }

    fn nest_service<S>(mut self, path: &'static str, service: S) -> Self
    where
        S: tower::Service<axum::extract::Request, Error = std::convert::Infallible>
            + Clone
            + Send
            + Sync
            + 'static,
        S::Response: axum::response::IntoResponse,
        S::Future: Send + 'static,
    {
        self.mounts.push(path);
        self.router = self.router.nest_service(path, service);
        self
    }
}

fn routed_app(state: &AppState) -> RoutedApp {
    let mut app = RoutedApp::new()
        .route(
            "/api/machines/{id}/landing-check",
            post(machine_landing_check_handler),
        )
        .route("/api/access", post(access::edit))
        .route(
            "/api/access/member",
            post(access::member).get(access::stream),
        )
        .route(
            "/api/access/request",
            post(access::request).get(access::subscribe),
        )
        .route("/health", get(health))
        .route("/doc", get(doc_handler))
        .route("/api/version", get(version))
        .route("/api/endpoints", get(endpoints_handler))
        .route("/api/fleet/endpoints", get(fleet_endpoints_handler))
        .route(
            "/api/connect-profile",
            get(connect_profile_handler).post(phone_pairing_handler),
        )
        .route("/api/tunnel", post(tunnel_start_handler))
        .route(
            "/api/cloud/connect-profile",
            post(connect_profile_refresh_handler).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route(
            "/api/context/deploy",
            post(context_deploy_handler).layer(DefaultBodyLimit::max(FEDERATION_WS_MAX_BYTES)),
        )
        .route(
            "/api/machines/{id}/context-proposal",
            post(machine_context_proposal_handler),
        )
        .route(
            "/api/context/propose",
            post(context_propose_handler).layer(DefaultBodyLimit::max(FEDERATION_WS_MAX_BYTES)),
        )
        .route("/api/config", get(config_status_handler))
        .route(
            "/api/fleet/policies",
            get(fleet_policy_list_handler)
                .post(fleet_policy_append_handler)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/config/speech", put(speech_config_save_handler))
        .route(
            "/api/config/{folder}/{name}",
            put(tree_enabled_save_handler),
        )
        .route(
            "/api/local-health/refresh",
            post(local_health_refresh_handler),
        )
        .route(
            "/api/messenger/telegram/setups",
            post(messenger_telegram_setup_handler).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/messenger/telegram/setups/{id}",
            get(messenger_telegram_setup_status_handler)
                .delete(messenger_telegram_setup_cancel_handler),
        )
        .route(
            "/api/messenger/accounts/{id}",
            delete(messenger_account_remove_handler),
        )
        .route(
            "/api/messenger/accounts/{id}/binding",
            get(messenger_account_binding_handler),
        )
        .route(
            "/api/messenger/accounts/{id}/inbound",
            post(messenger_account_inbound_handler),
        )
        .route(
            "/api/messenger/accounts/{id}/inbox",
            get(messenger_private_inbox_handler),
        )
        .route(
            "/api/messenger/accounts/{id}/inbox-file/{item}",
            get(messenger_private_file_handler),
        )
        .route(
            "/api/messenger/accounts/{id}/post",
            post(messenger_account_post_handler),
        )
        .route(
            "/api/messenger/accounts/{id}/react",
            post(messenger_account_react_handler),
        )
        .route("/api/schedules/run", post(messenger_schedule_run_handler))
        .route("/api/runners", get(runners_handler))
        .route("/api/fleet-loops", get(fleet_loops_handler))
        .route("/api/fleet-loops/{op}", post(fleet_loop_transition_handler))
        .route("/api/agents", get(agents_handler))
        .route("/api/cloud/rows", get(cloud_rows_handler))
        .route("/api/cloud/ack", post(cloud_ack_handler))
        .route("/api/cloud/ack/rewind", post(cloud_ack_rewind_handler))
        .route("/api/cloud/refused", post(cloud_refused_handler))
        .route(
            "/api/cloud/route-candidates",
            get(cloud_route_candidates_handler),
        )
        .route("/api/cloud/identity", get(cloud_identity_handler))
        .route(
            "/api/cloud/commands/{command_id}",
            get(cloud_command_receipt_handler),
        )
        .route(
            "/api/cloud/fleet-interface/register",
            post(cloud_fleet_interface_register_handler),
        )
        .route(
            "/api/cloud/sites/{site_id}/proxy",
            post(cloud_site_proxy_handler).layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route(
            "/api/cloud/trusted-devices",
            get(cloud_trusted_devices_handler)
                .post(cloud_register_trusted_device_handler)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/cloud/encryption-recipients",
            get(cloud_encryption_recipients_handler),
        )
        .route(
            "/api/cloud/trusted-devices/requests/{request_id}",
            get(cloud_trusted_device_status_handler).post(cloud_approve_trusted_device_handler),
        )
        .route(
            "/api/cloud/fleet-membership",
            get(cloud_fleet_membership_handler)
                .post(cloud_fleet_membership_install_handler)
                .layer(DefaultBodyLimit::max(512 * 1024)),
        )
        .route("/api/accounts", get(accounts_handler))
        .route(
            "/api/accounts/login",
            post(account_login::handle)
                .layer::<_, std::convert::Infallible>(Extension(account_login::Attempts::default()))
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/plugins",
            get(plugin_rows_handler).post(plugin_publish_handler),
        )
        .route("/api/plugins/actions", post(plugin_action_handler))
        .route("/api/alerts", post(alert_handler))
        .route("/api/permissions", get(permissions_status_handler))
        .route("/api/permissions/grant", post(permissions_grant_handler))
        .route("/api/alerts/route", get(alert_route_handler))
        .route("/api/inbox", get(client_api::inbox_list))
        .route("/api/inbox/{id}", get(client_api::inbox_item_get))
        .route("/api/inbox/notify", post(inbox_notify_handler))
        .route("/api/inbox/federate", post(inbox_federate_handler))
        .route("/api/inbox/answer", post(inbox_answer_http_handler))
        .route("/api/scopes", get(scopes_handler))
        .route("/api/fleet/drift", get(owner_drift_handler))
        .route(
            "/api/fleet/coordinator-reconnect",
            get(coordinator_reconnect_handler),
        )
        .route("/api/fleet/search", post(owner_search_handler))
        .route("/api/fleet/snapshot", get(fleet_snapshot_handler))
        .route("/api/fleet/usage", get(usage::owner_handler))
        .route("/api/usage", get(usage::fleet_handler))
        .route(
            "/api/fleet/spawn-preview",
            post(spawn_preview_target_handler),
        )
        .route("/api/sessions", get(sessions_handler))
        .route("/api/search", post(search_handler))
        .route("/api/drift", post(drift_handler))
        .route("/api/summaries", post(fleet_summaries_handler))
        .route("/api/sessions/{id}", get(session_handler))
        .route("/api/sessions/{id}/context", get(context_handler))
        .route(
            "/api/sessions/{id}/workflow-runs",
            post(workflow_start_handler),
        )
        .route(
            "/api/sessions/{id}/workflow-runs/{run_id}",
            get(workflow_run_handler),
        )
        .route(
            "/api/sessions/{id}/terminal/diag",
            get(terminal_diag_handler),
        )
        .route("/api/sessions/{id}/terminal", get(terminal_handler))
        .route(
            "/api/sessions/{id}/capability/terminal",
            get(terminal_capability_handler),
        )
        .route("/api/sessions/{id}/transcript", get(transcript_handler))
        .route(
            "/api/sessions/{id}/transcript-detail",
            get(transcript_detail_handler),
        )
        .route(
            "/api/sessions/{id}/export",
            get(conversation_export_handler),
        )
        .route("/api/sessions/{id}/turns", get(turns_handler))
        .route("/api/sessions/{id}/output", get(output_handler))
        .route("/api/sessions/{id}/timeline", get(timeline_handler))
        .route("/api/sessions/{id}/changes", get(changes_handler))
        .route(
            "/api/sessions/{id}/secrets/{secret_id}",
            get(shown_secret_handler),
        )
        .route("/api/sessions/{id}/diff", get(diff_handler))
        .route("/api/sessions/{id}/git", get(session_git_handler))
        .route("/api/sessions/{id}/commits", get(session_commits_handler))
        .route("/api/commits/{sha}", get(commits_handler))
        .route("/api/commits/{sha}/diff", get(commit_diff_handler))
        .route(
            "/api/sessions/{id}/chunks",
            get(chunks_handler).post(chunks_write_handler),
        )
        .route("/api/sessions/{id}/source", get(source_handler))
        .route("/api/sessions/{id}/servers", get(session_servers_handler))
        .route("/api/sessions/{id}/mail/send", post(mail_send_handler))
        .route(
            "/api/sessions/{id}/mail/withdraw",
            post(mail_withdraw_handler),
        )
        .route("/api/projects", get(projects_handler))
        .route("/api/projects/{id}", get(project_handler))
        .route("/api/projects/{id}/sessions", get(project_sessions_handler))
        .route(
            "/api/projects/{id}/worktrees",
            get(project_worktrees_handler).post(project_worktree_create_handler),
        )
        .route("/api/projects/{id}/servers", get(project_servers_handler))
        .route("/api/worktrees/{id}", get(worktree_handler))
        .route("/api/worktrees/adopt", post(worktree_adopt_handler))
        .route(
            "/api/worktrees/attachment-relay",
            post(worktree_attachment_relay_handler),
        )
        .route(
            "/api/worktrees/adopt-remote",
            post(worktree_adopt_remote_handler),
        )
        .route("/api/worktrees/release", post(worktree_release_handler))
        .route("/api/worktrees/remove", post(worktree_remove_handler))
        .route(
            "/api/worktrees/remove-remote",
            post(worktree_remove_remote_handler),
        )
        .route(
            "/api/worktrees/release-remote",
            post(worktree_release_remote_handler),
        )
        .route(
            "/api/sessions/{id}/worktree-authority",
            post(worktree_authority_handler),
        )
        .route(
            "/api/worktrees/{id}/sessions",
            get(worktree_sessions_handler),
        )
        .route(
            "/api/spawn",
            post(local_spawn_handler).layer(DefaultBodyLimit::max(
                crate::commands::spawn_files::SPAWN_BODY_BYTES,
            )),
        )
        .route("/api/spawn/inventory", get(spawn_inventory_handler))
        .route("/api/spawn-preview", post(spawn_preview_handler))
        .route("/api/sessions/{id}/respawn", post(respawn_session_handler))
        .route(
            "/api/sessions/{id}/respawn-relay",
            post(respawn_relay_handler),
        )
        .route(
            "/api/sessions/{id}/respawn-abandon",
            post(respawn_abandon_handler),
        )
        .route("/api/sessions/{id}/resume", post(respawn_session_handler))
        .route(
            "/api/sessions/{id}/resume-relay",
            post(respawn_relay_handler),
        )
        .route(
            "/api/sessions/{id}/respawn-settle",
            post(respawn_settle_handler),
        )
        .route("/api/sessions/{id}/agent", post(agent_adoption_handler))
        .route(
            "/api/sessions/{id}/settings",
            post(session_settings_handler),
        )
        .route("/api/worktrees/{id}/git", get(worktree_git_handler))
        .route(
            "/api/worktrees/{id}/git/review",
            get(worktree_review_handler).post(worktree_review_action_handler),
        )
        .route("/api/worktrees/{id}/diff", get(worktree_diff_handler))
        .route("/api/worktrees/{id}/spawn", post(worktree_spawn_handler))
        .route("/api/local-servers", get(local_servers_handler))
        .route("/api/local-servers/scan", post(local_servers_scan_handler))
        .route(
            "/api/tasks",
            get(tasks_list_handler).post(task_create_handler),
        )
        .route(
            "/api/tasks/{id}",
            get(task_get_handler).post(task_update_handler),
        )
        .route("/api/task-updates", post(task_batch_update_handler))
        .route("/api/task-notes", post(task_batch_update_handler))
        .route(
            "/api/tasks/{id}/slot-preview",
            get(task_slot_preview_handler),
        )
        .route("/api/tasks/{id}/wait", get(client_api::task_wait))
        .route("/api/tasks/{id}/link", post(task_link_handler))
        .route("/api/tasks/{id}/publish", post(task_publish_handler))
        .route("/api/task-lane-sync", post(task_lane_sync_handler))
        .route("/api/task-store/get", post(task_store_get_handler))
        .route("/api/task-store/list", post(task_store_list_handler))
        .route(
            "/api/task-store/custody-paths",
            post(task_store_custody_paths_handler),
        )
        .route("/api/task-store/put", post(task_store_put_handler))
        .route("/api/task-store/relay/{op}", post(local_task_store_relay))
        .route("/api/sites", get(sites_handler))
        .route("/api/sites/{site_id}/proxy", any(site_proxy_handler))
        .route("/api/sites/{site_id}/proxy/", any(site_proxy_handler))
        .route(
            "/api/sites/{site_id}/proxy/{*path}",
            any(site_proxy_handler),
        )
        .route("/api/share", get(share_handler).post(client_api::share_url))
        .route(
            "/api/share/workspace/{project_id}",
            get(share_workspace_handler),
        )
        .route(
            "/api/share/item/{share_id}/browse",
            get(share_item_browse_handler),
        )
        .route(
            "/api/share/item/{share_id}/view",
            get(share_item_view_root_handler),
        )
        .route(
            "/api/share/item/{share_id}/view/{*path}",
            get(share_item_view_child_handler),
        )
        .route(
            "/api/share/item/{share_id}/preview",
            get(share_preview::handler),
        )
        .route("/api/share/view/{*path}", get(share_view_handler))
        .route("/api/sessions/{id}/send", post(send_handler))
        .route("/api/services/send", post(service_send_handler))
        .route("/api/standing-mail/replay", post(standing_replay_handler))
        .route("/api/sessions/{id}/slug", post(slug_handler))
        .route("/api/sessions/{id}/throttle", post(throttle_handler))
        .route("/api/sessions/{id}/pause", post(pause_handler))
        .route("/api/sessions/{id}/compact-at", post(compact_at_handler))
        .route("/api/sessions/{id}/command", post(command_handler))
        .route("/api/sessions/{id}/answer", post(answer_handler))
        .route("/api/sessions/{id}/input", post(input_handler))
        .route("/api/sessions/{id}/interrupt", post(interrupt_handler))
        .route("/api/sessions/{id}/continue", post(continue_handler))
        .route("/api/sessions/{id}/handoff", post(handoff_prompt_handler))
        .route("/api/sessions/{id}/stop", post(stop_handler))
        .route("/api/sessions/{id}/finish", post(finish_handler))
        .route("/api/sessions/{id}/organize", post(organize_handler))
        .route(
            "/api/sessions/{id}/move-to-machine",
            post(move_to_machine_handler),
        )
        .route(
            "/api/sessions/{id}/placement-relay",
            post(session_placement_relay_handler),
        )
        .route("/api/sessions/{id}/detach", post(detach_handler))
        // the embedded sync engine is a read model over the same sessions and messages, so it gets the same gate: `auth_middleware` is the only thing authenticating `/zero`, since the engine's own auth callbacks accept every request. exempting this path would make the replica readable with no credential.
        .nest_service(
            "/zero",
            state
                .sync_engine
                .router()
                .layer(axum::middleware::from_fn(sync_authorization_middleware)),
        )
        .route("/api/zero/health", get(zero_health_handler))
        .route(
            "/api/attachments",
            post(upload_attachment_handler)
                .layer(DefaultBodyLimit::max(ATTACHMENT_UPLOAD_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/attachments/image",
            post(upload_attachment_handler)
                .layer(DefaultBodyLimit::max(ATTACHMENT_UPLOAD_BODY_LIMIT_BYTES)),
        )
        .route("/api/attachments/{id}", get(attachment_handler))
        .route("/api/voice/transcribe", post(voice_transcribe_handler))
        .route(
            "/api/app-feedback",
            post(app_feedback_ingest_handler).layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route(
            "/api/device-logs",
            post(device_logs_ingest_handler)
                .layer(DefaultBodyLimit::max(DEVICE_LOG_BODY_LIMIT_BYTES)),
        )
        .route("/api/machines", get(machines_handler))
        .route("/api/placement", post(placement_handler))
        .route("/api/placement/ranking", get(placement_ranking_handler))
        .route("/api/load", get(load_status_handler))
        .route("/api/machines/{id}/sessions", get(machine_sessions_handler))
        .route(
            "/api/machines/{id}/sessions-complete",
            get(machine_complete_sessions_handler),
        )
        .route(
            "/api/machines/{id}/history-page",
            get(machine_history_page_handler),
        )
        .route("/api/fleet/waits-open", get(fleet_waits_open_handler))
        .route("/server-tunnel", get(server_tunnel_handler))
        .route("/ws/attach", get(ws_handler))
        .route("/ws/screen", get(screen_ws_handler))
        .route("/ws/voice", get(voice_ws_handler))
        .route("/ws", get(ws_handler));

    #[cfg(debug_assertions)]
    {
        app = app.route("/api/test/mock-load", post(test_mock_load_handler));
    }

    app = app
        .route(
            "/api/service-credentials",
            post(service_credential_mint_handler),
        )
        .route(
            "/api/service-credentials/{id}/revoke",
            post(service_credential_revoke_handler),
        )
        .route("/federation", get(federation_ws_handler))
        .route("/federation/terminal", get(federation_terminal_ws_handler))
        .route("/pair/{token}", post(pair_handler))
        .route("/api/network/invite", post(network_invite_handler))
        .route(
            "/api/network/invite/status",
            post(invitation_status_handler),
        )
        .route("/api/network/join", post(network_join_handler))
        .route("/api/network/update", post(network_update_handler))
        .route("/api/network/kick", post(network_kick_handler))
        .route("/api/network/rename", post(network_rename_handler))
        .route(
            "/api/machines/{id}/spawn",
            post(machine_spawn_handler).layer(DefaultBodyLimit::max(
                crate::commands::spawn_files::SPAWN_BODY_BYTES,
            )),
        )
        .route("/api/fleet/launch-lookup", get(local_launch_lookup_handler))
        .route(
            "/api/fleet/launch-settle",
            post(local_launch_settle_handler),
        )
        .route(
            "/api/machines/{id}/launch-lookup",
            post(machine_launch_lookup_handler),
        )
        .route("/api/machines/{id}/version", post(machine_version_handler))
        .route(
            "/api/machines/{id}/context-state",
            get(machine_context_state_handler),
        )
        .route(
            "/api/machines/{id}/restart-daemon",
            post(machine_restart_daemon_handler),
        )
        .route(
            "/api/machines/{id}/account-status",
            post(machine_account_status_handler),
        )
        .route(
            "/api/machines/{id}/account-credential",
            post(machine_account_credential_handler),
        )
        .route(
            "/api/machines/{id}/agent-stop",
            post(machine_agent_stop_handler),
        )
        .route(
            "/api/machines/{id}/agent-start",
            post(machine_agent_start_handler),
        )
        .route(
            "/api/machines/{id}/quota-refusal",
            post(machine_quota_refusal_handler),
        )
        .route(
            "/api/machines/{id}/runner-balance",
            post(machine_runner_balance_handler),
        )
        .route(
            "/api/machines/{id}/account-measurement",
            post(machine_account_measurement_handler),
        )
        .route(
            "/api/machines/{id}/codex-refresh",
            post(machine_codex_refresh_handler),
        )
        .route(
            "/codex-auth/{account}/oauth/token",
            post(codex_refresh_token_handler).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/codex-auth/{account}/oauth/revoke",
            post(codex_refresh_revoke_handler).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/machines/{id}/session-move",
            post(machine_session_move_handler)
                .layer(DefaultBodyLimit::max(FEDERATION_WS_MAX_BYTES)),
        )
        .route(
            "/api/machines/{id}/session-move-relay",
            post(session_move_relay_handler).layer(DefaultBodyLimit::max(FEDERATION_WS_MAX_BYTES)),
        )
        .route(
            "/api/machines/{id}/update-binary",
            post(machine_update_binary_handler)
                .layer(DefaultBodyLimit::max(PEER_BINARY_UPLOAD_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/machines/{id}/update-artifact/{transfer_id}/{artifact}",
            get(machine_update_artifact_handler),
        );
    app
}

async fn initialize_cloud_projection<T>(
    isolated: bool,
    ensure_writer: impl FnOnce() -> Result<bool> + Send + 'static,
    initialize: impl FnOnce() -> T,
) -> Result<T> {
    if !isolated {
        tokio::task::spawn_blocking(ensure_writer)
            .await
            .context("join cloud writer replacement")??;
    }
    Ok(initialize())
}

#[cfg(test)]
mod cloud_projection_startup_tests {
    use super::initialize_cloud_projection;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[tokio::test]
    async fn replaces_writer_before_constructing_outbox_producer() {
        let produced = Arc::new(AtomicBool::new(false));
        let checked = Arc::clone(&produced);
        initialize_cloud_projection(
            false,
            move || {
                assert!(
                    !checked.load(Ordering::SeqCst),
                    "outdated writer saw new producer"
                );
                Ok(true)
            },
            || {
                produced.store(true, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();
        assert!(produced.load(Ordering::SeqCst));
    }
}

enum ServeExit {
    Stop,
    Exec(ExecRequest),
    Resume(ExecOutcome),
}

async fn run_async(
    request: &ServeRequest,
    pidfile: &FsPath,
    info_path: &FsPath,
    listeners: &mut Vec<std::net::TcpListener>,
    accepted: &mut Vec<ParkedConnection>,
    outcome: Option<ExecOutcome>,
) -> Result<ServeExit> {
    init_tracing();
    crate::windows::release_inherited_maintenance_grants();

    let (queue_tx, queue_rx) = mpsc::channel(1024);
    let mut acceptors = tokio::task::JoinSet::new();
    let mut accept = |listener: &std::net::TcpListener| -> std::io::Result<()> {
        let listener = TcpListener::from_std(listener.try_clone()?)?;
        acceptors.spawn(http::accept(listener, queue_tx.clone()));
        Ok(())
    };
    for listener in listeners.iter() {
        accept(listener)?;
    }

    let addr = parse_bind(&request.bind, request.port)?;
    // a definition written before the token file existed still passes --token; storing it lets the next re-registration drop it from argv.
    let token = match request.token.clone() {
        Some(token) => {
            write_serve_token(&token)?;
            scrub_argv_token(&token);
            Some(token)
        }
        None => match read_serve_token()? {
            Some(token) => Some(token),
            // a loopback daemon is reachable by every local process, including sandboxed code, so it always has a user-only token.
            None => {
                let token = federation::random_hex(32);
                write_serve_token(&token)?;
                Some(token)
            }
        },
    };
    enforce_token_policy(&addr, token.as_deref())?;

    if !request.isolated {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        if let Err(error) =
            crate::commands::setup_shell::refresh_installed_setup(FsPath::new(&home))
        {
            eprintln!("[tm serve] shell setup refresh failed: {error:#}");
        }
    }
    let boot_started_at_ms = crate::session::now_ms();

    // the stretch before the listener is published can take minutes on a machine with a lot of history; publish what this boot is doing so a deployment waits on observed work (`src/startup_progress.rs`).
    crate::startup_progress::publish(Phase::Starting, Some("loading machine identity".into()));

    let machine = crate::machine::Machine::load_or_init().context("load machine identity")?;
    federation::PeerRecord::ensure_configured_labels()
        .context("migrate peer labels into config")?;

    // every daemon is coordinator-capable; `bind` (loopback vs 0.0.0.0/tailnet) is the only reach knob, and a machine that also joined a network is additionally a participant.
    let network = federation::Network::load().context("load network.json")?;

    crate::startup_progress::publish(Phase::Starting, Some("opening embedded sync store".into()));
    let (global_tx, _) = broadcast::channel(GLOBAL_FANOUT_CAPACITY);
    let (mutation_wake_tx, mutation_wake_rx) = mpsc::channel(1);
    let (account_wake_tx, account_wake_rx) = mpsc::channel(1);
    let (spawn_wake_tx, spawn_wake_rx) = mpsc::channel(1);
    let sync_engine = Arc::new(
        crate::sync::SyncEngine::open_with_trigger(
            crate::home_layout::SYNC_STORE.path()?,
            Arc::new(move |_actor, mutation| {
                if matches!(
                    mutation,
                    crate::sync::mutation::DaemonMutation::MachineAccountStatus(_)
                ) {
                    return match account_wake_tx.try_send(()) {
                        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            Err("account action journal worker stopped".into())
                        }
                    };
                }
                if matches!(
                    mutation,
                    crate::sync::mutation::DaemonMutation::WorktreeSpawn(_)
                ) {
                    return match spawn_wake_tx.try_send(()) {
                        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            Err("worktree action journal worker stopped".into())
                        }
                    };
                }
                match mutation_wake_tx.try_send(()) {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        Err("action journal worker stopped".into())
                    }
                }
            }),
        )
        .context("open embedded sync engine")?,
    );
    crate::startup_progress::publish(Phase::Starting, Some("opening search index".into()));
    let search_index =
        crate::search_index::SearchIndex::open_default().context("open persistent search index")?;
    // replace the prior build's supervisor before bootstrap or reconciliation can queue rows only this build understands; a failed replacement refuses startup.
    if !request.isolated && crate::commands::cloud_writer::RELEASE_RUNTIME.is_some() {
        let executable = paths::running_binary()?;
        crate::commands::cloud_writer::prepare_installed_runtime(&executable, &executable)?;
    }
    crate::startup_progress::publish(Phase::Starting, Some("preparing cloud writer".into()));
    let sync_writer = initialize_cloud_projection(
        request.isolated,
        || {
            let started = crate::commands::cloud_writer::ensure_running()?;
            if started {
                eprintln!("[tm serve] cloud writer supervisor started");
            } else if crate::cloud_outbox::is_disabled()? {
                eprintln!(
                    "[tm serve] cloud writer is DISABLED: this machine publishes nothing to the fleet until `tm app relay writer start`"
                );
            }
            Ok(started)
        },
        || Arc::new(crate::sync::writer::SyncWriter::new_with_search_index(
            Arc::clone(&sync_engine),
            search_index.clone(),
        )),
    ).await.context("prepare cloud writer before outbox production")?;
    crate::startup_progress::publish(Phase::Starting, Some("loading retained peer shares".into()));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let state = AppState {
        token: token.as_deref().map(Arc::from),
        sync_engine,
        sync_writer,
        fanouts: Arc::new(RwLock::new(HashMap::new())),
        machine_id: Arc::from(machine.id()),
        machine: Arc::new(machine.clone()),
        coordinator: true,
        shutdown_rx: shutdown_rx.clone(),
        boot_started_at_ms,
        peer_reconnect_started_at_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        live_ledger: Arc::new(session::LiveLedger::new(boot_started_at_ms)),
        participant: network.is_some(),
        coordinator_link: watch::channel((
            false,
            crate::commands::federated::coordinator_link_now(),
        ))
        .0,
        participant_alert_notify: Arc::new(tokio::sync::Notify::new()),
        participant_identity_notify: Arc::new(tokio::sync::Notify::new()),
        peer_drops: Arc::new(StdMutex::new(HashMap::new())),
        peer_registered: Arc::new(tokio::sync::Notify::new()),
        participant_alert_results: Arc::new(std::sync::Mutex::new(HashMap::new())),
        seen_federated_alerts: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
        recent_alerts: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        standing_mail_alerted: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        peers: Arc::new(RwLock::new(HashMap::new())),
        retained_peer_shares: Arc::new(RwLock::new(load_retained_peer_shares(
            crate::session::now_ms(),
        ))),
        share_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        share_snapshot_pending: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        share_uplink_machine: Arc::new(StdMutex::new(None)),
        peer_update_sources: Arc::new(StdMutex::new(HashMap::new())),
        peer_record_locks: Arc::new(StdMutex::new(HashMap::new())),
        applied_commands: Arc::new(tokio::sync::Mutex::new(AppliedCommands::default())),
        send_resumes: Default::default(),
        spawn_inventory: crate::spawn_inventory::SpawnInventory::shared(),
        terminal_input_streams: Arc::new(StdMutex::new(HashMap::new())),
        remote_fanouts: Arc::new(RwLock::new(HashMap::new())),
        remote_term_clients: Arc::new(RwLock::new(HashMap::new())),
        term_detach_sent: Arc::new(StdMutex::new(HashMap::new())),
        remote_data_inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
        session_organization_lock: Arc::new(tokio::sync::Mutex::new(())),
        launch_gate: Arc::default(),
        pair_tokens: federation::PairTokenStore::new(),
        local_servers: Arc::new(RwLock::new(Vec::new())),
        sites: Arc::new(RwLock::new(Vec::new())),
        diff_cache: Arc::new(GitReadCache::new(GIT_DIFF_CACHE_TTL)),
        session_git_cache: Arc::new(GitReadCache::new(GIT_DIFF_CACHE_TTL)),
        remote_git_cache: Arc::new(GitReadCache::with_wait(
            REMOTE_GIT_CACHE_TTL,
            REMOTE_GIT_READ_WAIT,
        )),
        worktrees_cache: Arc::new(GitReadCache::new(GIT_READ_CACHE_TTL)),
        global_tx,
        global_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        event_resources: Arc::new(StdMutex::new(HashMap::new())),
        self_port: Arc::new(std::sync::atomic::AtomicU16::new(0)),
        scan_lock: Arc::new(tokio::sync::Mutex::new(())),
        local_server_scanner: Arc::new(StdMutex::new(crate::local_servers::Scanner::default())),
        agent_lifecycle_last_attempts: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        agent_lifecycle_next_reconcile: Arc::new(tokio::sync::Mutex::new(Instant::now())),
        agent_demand: Arc::new(tokio::sync::Mutex::new(std::collections::HashSet::new())),
        session_projection_fingerprints: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        task_projection_fingerprints: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        task_counts: Arc::new(StdMutex::new(None)),
        session_enrichment_cache: Arc::new(StdMutex::new(HashMap::new())),
        reference_projection_next_reconcile: Arc::new(tokio::sync::Mutex::new(Instant::now())),
        session_reconcile_fingerprint: Arc::new(tokio::sync::Mutex::new(None)),
        local_record_identity_cache: Arc::new(StdMutex::new(HashMap::new())),
        local_project_ids: Arc::new(StdMutex::new(Vec::new())),
        live_sessions_seeded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        exited_history_reconciled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        peer_inventories: Arc::new(RwLock::new(HashMap::new())),
        peer_endpoints: Arc::new(RwLock::new(HashMap::new())),
        fleet_endpoints: Arc::new(RwLock::new(None)),
        fleet_endpoint_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
        own_endpoints: Arc::new(RwLock::new(None)),
        fleet_registry: crate::fleet::Registry::default(),
        fleet_session_authorization: Arc::new(RwLock::new(HashMap::new())),
        fleet_mirror: Arc::new(RwLock::new(None)),
        coordinator_placement: Arc::new(RwLock::new(None)),
        local_machine_samples: Arc::default(),
        local_window_samples: Arc::default(),
        fleet_samples: Arc::default(),
        load_governor: Arc::new(crate::governor::LoadGovernor::new()),
        #[cfg(debug_assertions)]
        isolated: request.isolated,
    };
    tokio::spawn(sync_account_mutation_loop(state.clone(), account_wake_rx));
    tokio::spawn(sync_worktree_spawn_loop(state.clone(), spawn_wake_rx));
    tokio::spawn(sync_mutation_loop(state.clone(), mutation_wake_rx));

    crate::startup_progress::publish(
        Phase::Starting,
        Some("checking persistent derived store".into()),
    );
    match crate::sync::bootstrap::rebuild_if_empty(&state.sync_writer, state.machine.id())
        .await
        .context("inspect embedded sync store for cold bootstrap")?
    {
        Some(rebuild) => {
            state
                .sync_writer
                .set_search_index_complete(rebuild.search_complete);
            crate::startup_progress::publish(
                Phase::Binding,
                Some(format!(
                    "rehydrated {} sessions, {} timelines",
                    rebuild.sessions, rebuild.timelines
                )),
            );
            if !rebuild.complete {
                tracing::error!(
                    "embedded sync bootstrap is incomplete; durable inputs remain intact and the daemon will retry them through reconciliation"
                );
            }
        }
        None => crate::startup_progress::publish(
            Phase::Binding,
            Some("reusing persistent derived store".into()),
        ),
    }

    session::history::prepare_in_background();

    let has_peers = !federation::PeerRecord::load_all()?.is_empty();
    let role = if network.is_some() {
        "coordinator + participant"
    } else if has_peers {
        "coordinator"
    } else {
        "standalone"
    };
    eprintln!("[tm serve] federation role: {role}");

    // take the dispatch-time reboot-recovery selection: `run()` selected before any reader could archive the dead records. select fresh only when none exists (tests, embeddings).
    crate::startup_progress::publish(Phase::Starting, Some("selecting reboot recovery".into()));
    let boot_recovery = match crate::startup_recovery::take_boot_preselection() {
        Some(candidates) => candidates,
        None => tokio::task::spawn_blocking(move || {
            crate::startup_recovery::select_boot_candidates(boot_started_at_ms)
        })
        .await
        .map_err(|error| {
            tracing::warn!("startup recovery selection failed: {error}");
            anyhow::anyhow!("startup recovery selection join: {error}")
        })
        .unwrap_or_default(),
    };

    let session_manager = tokio::spawn(session_manager_loop(state.clone()));

    // reads the on-disk caches only and REST mutations write through to Zero, so this slower sweep exists for CLI writes, dead claims and pruning rather than adding Git work to the two-second hot loop.
    let (task_slots_tx, task_slots_rx) = watch::channel(Vec::new());
    tokio::spawn(task_mirror_loop(state.clone(), task_slots_tx));
    if !request.isolated {
        tokio::spawn(task_slots_loop(state.clone(), task_slots_rx));
    }

    tokio::spawn(pty_log_reaper_loop());
    tokio::spawn(log_rotation_loop());
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    tokio::spawn(allocator_trim_loop());
    tokio::spawn(search_index_team_machine_repair(search_index.clone()));
    tokio::spawn(search_index_external_loop(search_index));

    // a killed session (closed lid, SIGKILL, crash) never runs its teardown and leaks its `*.sock` and `*.hk.sock`; this backstop removes any socket with no live owning record.
    tokio::spawn(orphan_socket_reaper_loop());

    let (script_transitions, _) = broadcast::channel(1024);
    tokio::spawn(process_hygiene_loop(
        script_transitions.clone(),
        state.machine.current_label(),
    ));
    tokio::spawn(crate::hooks::dispatch(
        state.machine.clone(),
        state.boot_started_at_ms,
        script_transitions.clone(),
    ));

    tokio::spawn(scheduled_workflow_loop());

    // the watcher lives with the daemon so native edits and context checkout edits share one debounced reconciliation.
    tokio::spawn(global_context_watch_loop(state.clone()));

    if let Some(net) = network.clone() {
        tokio::spawn(participant_client_loop(
            state.clone(),
            net,
            Arc::new(machine.clone()),
        ));
    }

    // keep the direct carrier, then the Cloudflare Tunnel if configured, alive, in their own detached processes.
    // the carrier is not gated on `auto_start` or on cloudflared: it serves the LAN/tailnet route every cross-machine attach depends on, and gating them together cut machines out of the fleet while their tailnet link was healthy. it repeats because a carrier that dies while the daemon stays up was otherwise never replaced; the Cloudflare supervisor is asked only at startup. an isolated daemon never starts one: the port is fixed and would collide with the real carrier.
    if !request.isolated {
        let joined = network.is_some() || has_peers;
        tokio::spawn(async move {
            let mut first = true;
            loop {
                let startup = std::mem::take(&mut first);
                let _ = tokio::task::spawn_blocking(move || {
                    let Ok(config) = Config::load() else { return };
                    if joined
                        || config.tunnel.is_some()
                        || crate::cloud_outbox::is_configured()
                        || federation::PeerRecord::load_all().is_ok_and(|peers| !peers.is_empty())
                    {
                        match crate::commands::daemon_tunnel::ensure_direct_carrier() {
                            Ok(true) => eprintln!("[tm serve] direct carrier started"),
                            Ok(false) => {}
                            Err(e) => eprintln!("[tm serve] direct carrier: {e:#}"),
                        }
                    }
                    if !startup {
                        return;
                    }
                    let Some(ref tunnel_cfg) = config.tunnel else {
                        return;
                    };
                    if tunnel_cfg.pin.is_empty() || !tunnel_cfg.auto_start {
                        return;
                    }
                    match crate::commands::daemon_tunnel::ensure_running() {
                        Ok(true) => eprintln!("[tm serve] cloudflare tunnel supervisor started"),
                        Ok(false) => {}
                        Err(e) => eprintln!("[tm serve] tunnel auto-start: {e:#}"),
                    }
                })
                .await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
    }

    let routed = routed_app(&state);

    let app = routed
        .router
        .fallback(crate::web_assets::serve)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .layer(CorsLayer::permissive())
        .with_state(state.clone());

    if listeners.is_empty() {
        let listener = bind_listener(addr).await?;
        let bound = listener.local_addr().context("read bound addr")?;
        listeners.push(listener.into_std()?);
        if cfg!(target_os = "macos") && addr.ip().is_unspecified() {
            let loopback = loopback_reachable_addr(bound);
            let listener = bind_listener(loopback).await.with_context(|| {
                format!("cannot secure loopback {loopback} against shadowing; free it and restart")
            })?;
            eprintln!("[tm serve] also holding loopback {loopback} (anti-shadow)");
            listeners.push(listener.into_std()?);
        }
        for listener in listeners.iter() {
            accept(listener)?;
        }
    }
    drop(queue_tx);
    let bound = listeners[0].local_addr().context("read bound addr")?;
    // publish the bound port before serving: `/api/endpoints` renders reachable URLs from it.
    state
        .self_port
        .store(bound.port(), std::sync::atomic::Ordering::SeqCst);
    eprintln!(
        "[tm serve] listening on http://{bound} (pidfile {}) started_at={}",
        pidfile.display(),
        chrono::Utc::now().to_rfc3339()
    );

    state.peer_reconnect_started_at_ms.store(
        crate::session::now_ms(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let mut sigint = signal(SignalKind::interrupt()).context("install SIGINT handler")?;
    let mut sigterm = signal(SignalKind::terminate()).context("install SIGTERM handler")?;
    let mut sigrestart = signal(SignalKind::user_defined2()).context("install restart handler")?;
    write_serve_info(info_path, bound, token.as_deref(), request.isolated)?;
    tokio::spawn(crate::scheduled_commands::scheduled_commands_loop(
        request.isolated,
        crate::scripts::standing::Runtime {
            address: bound,
            token: state.token.clone(),
            transitions: script_transitions,
        },
        shutdown_rx.clone(),
    ));
    tokio::spawn(crate::commands::wait::recovery_loop());
    crate::startup_progress::publish(Phase::Serving, Some(format!("listening on {bound}")));
    tokio::spawn({
        let writer = state.sync_writer.clone();
        let machine = state.machine_id.clone();
        async move {
            if let Err(error) = writer.retire_projection_caches().await {
                tracing::error!("projection cache retirement failed: {error:#}");
            }
            writer.exited_history_prune_loop(&machine).await;
        }
    });
    tokio::task::spawn_blocking(|| {
        if let Err(error) = crate::commands::respawn::recover_published_launches() {
            tracing::warn!("respawn startup recovery failed: {error:#}");
        }
    });
    // fire-and-forget past readiness so provider startups never gate `/health`.
    tokio::spawn(async move {
        let report = tokio::task::spawn_blocking(move || {
            crate::startup_recovery::resume_candidates(boot_recovery)
        })
        .await;
        match report {
            Ok(report) => {
                if !report.resumed.is_empty() || !report.failed.is_empty() {
                    tracing::info!(
                        resumed = report.resumed.len(),
                        failed = report.failed.len(),
                        "startup recovery complete"
                    );
                }
            }
            Err(error) => {
                tracing::warn!("startup recovery task failed: {error}");
            }
        }
    });

    if !request.isolated {
        tokio::spawn(cloud_writer_watchdog_loop());
    }

    let (mut messenger_shutdown, messenger_runtime) = if request.isolated {
        (None, None)
    } else {
        let (shutdown, receiver) = tokio::sync::oneshot::channel();
        (
            Some(shutdown),
            Some(tokio::spawn(
                crate::commands::messenger::supervise_daemon_runtime(receiver),
            )),
        )
    };

    tokio::spawn(local_server_scan_loop(state.clone(), bound.port()));
    tokio::spawn(crate::access::host::keep_reachable(
        if bound.ip().is_unspecified() {
            (std::net::Ipv4Addr::LOCALHOST, bound.port()).into()
        } else {
            bound
        },
    ));

    let (sites_mirror_tx, sites_mirror_rx) = watch::channel(Vec::new());
    tokio::spawn(sites_reconcile_loop(state.clone(), sites_mirror_tx));
    tokio::spawn(sites_sync_mirror_loop(state.clone(), sites_mirror_rx));

    tokio::spawn(share_reconcile_loop(state.clone()));
    tokio::spawn(inbox_reconcile_loop(state.clone()));
    tokio::spawn(inbox_auto_open_aging_loop(state.participant));
    let governor_loop = tokio::spawn(load_governor_loop(state.clone()));
    tokio::spawn(peer_inventory_loop(state.clone()));
    tokio::spawn(project_git_overview_loop(state.clone()));

    let (http_phase, http_phase_rx) = watch::channel(http::Phase::Serving);
    let (parked_tx, mut parked_rx) = mpsc::unbounded_channel();
    let (return_queue, returned) = tokio::sync::oneshot::channel();
    let mut serve_task = tokio::spawn(http::serve(
        queue_rx,
        app,
        http_phase_rx,
        std::mem::take(accepted),
        parked_tx,
        return_queue,
    ));

    if let Some(outcome) = outcome {
        outcome.publish()?;
    }

    let exec = loop {
        tokio::select! {
            _ = sigint.recv() => {
                eprintln!("[tm serve] SIGINT received");
                break None;
            }
            _ = sigterm.recv() => {
                eprintln!("[tm serve] SIGTERM received (restart requester: {:?})", crate::daemon_restart::requester_pid());
                break None;
            }
            _ = sigrestart.recv() => {
                if let Some(exec) = crate::daemon_restart::requested_exec() {
                    eprintln!("[tm serve] draining for in-place restart");
                    break Some(exec);
                }
            }
        }
    };
    state.launch_gate.close();
    if exec.is_some() {
        http_phase.send_replace(http::Phase::Draining);
    }
    let drain_started = Instant::now();
    let mut phases: Vec<(&str, u128)> = Vec::new();
    let mark = |phases: &mut Vec<(&str, u128)>, name: &'static str| {
        phases.push((name, drain_started.elapsed().as_millis()));
    };
    // the OS may have TERMed every wrapper already; stop the repair passes rewriting the ledger before the drain runs.
    {
        let ledger = state.live_ledger.clone();
        let _ = tokio::task::spawn_blocking(move || ledger.freeze()).await;
    }
    mark(&mut phases, "ledger");
    let mut launch_drained = false;
    loop {
        match state.launch_gate.try_drain() {
            Ok(true) => {
                launch_drained = true;
                break;
            }
            Ok(false) => {}
            Err(error) => tracing::warn!("daemon restart admission: {error:#}"),
        }
        if exec.is_some()
            && drain_started.elapsed()
                >= Duration::from_secs(crate::daemon_restart::SHUTDOWN_GRACE_SECS.into())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    mark(&mut phases, "launches");
    session_manager.abort();
    let _ = session_manager.await;
    // leave the ids still listed live so the next boot can tell a session that died while the daemon was down; liveness is probed in parallel so an unrepaired dead record stays out of this snapshot.
    {
        let live = tokio::task::spawn_blocking(crate::session::shutdown_live_sessions)
            .await
            .unwrap_or_else(|_| Ok(Vec::new()))
            .unwrap_or_default();
        crate::session::write_shutdown_snapshot_with_ledger(state.boot_started_at_ms, live);
    }
    mark(&mut phases, "sessions");
    http_phase.send_replace(http::Phase::Stopping {
        carry: exec.is_some(),
    });
    if !exec.as_ref().is_some_and(ExecRequest::carries_accepted) {
        acceptors.shutdown().await;
    }
    mark(&mut phases, "acceptors");
    let _ = shutdown_tx.send(true);
    let _ = governor_loop.await;
    mark(&mut phases, "governor");
    if let Some(shutdown) = messenger_shutdown.take() {
        let _ = shutdown.send(());
    }

    match time::timeout(Duration::from_secs(5), &mut serve_task).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!("daemon HTTP task: {error}"),
        Err(_) => {
            eprintln!("[tm serve] HTTP drain timed out after 5s; aborting serve task");
            serve_task.abort();
            let _ = serve_task.await;
        }
    }
    mark(&mut phases, "http");
    parked_rx.close();
    while let Ok(stream) = parked_rx.try_recv() {
        accepted.push(stream);
    }

    if let Some(runtime) = messenger_runtime {
        let _ = tokio::time::timeout(Duration::from_secs(5), runtime).await;
    }

    acceptors.shutdown().await;
    if exec.is_some()
        && let Ok(mut queued) = returned.await
    {
        while let Ok((stream, _)) = queued.try_recv() {
            if let Ok(stream) = stream.into_std() {
                accepted.push(ParkedConnection {
                    stream,
                    prefix: Bytes::new(),
                });
            }
        }
    }
    mark(&mut phases, "messenger");
    let phases: Vec<_> = phases
        .iter()
        .map(|(name, ms)| format!("{name}@{ms}ms"))
        .collect();
    eprintln!("[tm serve] shutdown complete: {}", phases.join(" "));

    Ok(match exec {
        Some(exec) if launch_drained => ServeExit::Exec(exec),
        Some(exec) => ServeExit::Resume(exec.failed("accepted launches did not drain".to_owned())),
        None => ServeExit::Stop,
    })
}

const GENERIC_JOURNAL_FILTER: &str = "name NOT IN ('machine|setAccountStatus', 'worktree|spawn')";

#[derive(Serialize, Deserialize)]
pub(crate) struct ServeInfo {
    pub pid: u32,
    pub addr: String,
    pub token: Option<String>,
    /// true when the publisher runs `--isolated`: its maintenance loop returns immediately, so it never owns scheduled maintenance. defaults false so older records read as a real scheduler.
    #[serde(default)]
    pub isolated: bool,
}

impl ServeInfo {
    pub fn load() -> Result<ServeInfo> {
        let path = paths::serve_info_path()?;
        let raw = std::fs::read(&path).with_context(|| {
            format!(
                "no running daemon found ({} absent). Start it with `tm daemon install`.",
                path.display()
            )
        })?;
        serde_json::from_slice(&raw).with_context(|| format!("parse {}", path.display()))
    }

    /// a crash leaves this file behind, so the bare pid may belong to an unrelated process; any other daemon's signature proves nothing about it.
    pub fn verified_pid(&self) -> Option<u32> {
        let addr = self.addr.parse().ok()?;
        (crate::session::pid_is_live(self.pid)
            && matches!(
                probe_port_holder(addr, Duration::from_millis(700)),
                PortHolder::TeamMachine { pid: Some(pid) } if pid == self.pid
            ))
        .then_some(self.pid)
    }
}

pub(crate) fn read_serve_token() -> Result<Option<String>> {
    let path = crate::paths::serve_token_path()?;
    match fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text.trim().to_string()).filter(|token| !token.is_empty())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

#[cfg(target_os = "macos")]
fn scrub_argv_token(token: &str) {
    unsafe extern "C" {
        fn _NSGetArgc() -> *mut libc::c_int;
        fn _NSGetArgv() -> *mut *mut *mut libc::c_char;
    }
    unsafe {
        let argc = usize::try_from(*_NSGetArgc()).unwrap_or(0);
        let argv = *_NSGetArgv();
        for index in 0..argc {
            let argument = *argv.add(index);
            if !argument.is_null()
                && std::ffi::CStr::from_ptr(argument).to_bytes() == token.as_bytes()
            {
                std::ptr::write_bytes(argument.cast::<u8>(), b'x', token.len());
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn scrub_argv_token(_token: &str) {}

pub(crate) fn write_serve_token(token: &str) -> Result<()> {
    let path = crate::paths::serve_token_path()?;
    crate::paths::atomic_write_private(&path, token.as_bytes())
}

fn write_serve_info(
    path: &FsPath,
    addr: SocketAddr,
    token: Option<&str>,
    isolated: bool,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let info = ServeInfo {
        pid: std::process::id(),
        addr: addr.to_string(),
        token: token.map(|s| s.to_string()),
        isolated,
    };
    let json = serde_json::to_vec_pretty(&info)?;
    crate::paths::atomic_write_private(path, &json)
}

struct ServeInfoGuard {
    path: PathBuf,
}

impl Drop for ServeInfoGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn init_tracing() {
    let filter = crate::diag::tracing_filter("info,tower_http=warn,hyper=warn");
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

/// names whatever holds the canonical port (7777), since a foreign squatter silently breaks the whole GUI.
async fn bind_listener(addr: SocketAddr) -> Result<TcpListener> {
    match TcpListener::bind(addr).await {
        Ok(listener) => Ok(listener),
        Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
            let port = addr.port();
            let holder = describe_port_holder(port);
            let detail = match &holder {
                Some(h) => format!(" — currently held by {h}"),
                None => String::new(),
            };
            let hint = if holder
                .as_deref()
                .is_some_and(|h| h.contains("team-machine"))
            {
                "\n  that looks like another Team Machine daemon. Stop it first; it may be a stale instance."
            } else {
                "\n  free the port (`lsof -ti:PORT` then kill the pid) or start with `--port <other>`."
            };
            let team_machine_hint = hint.replace("PORT", &port.to_string());
            bail!("port {port} is already in use{detail}.{team_machine_hint}");
        }
        Err(err) => Err(err).with_context(|| format!("bind {addr}")),
    }
}

fn describe_port_holder(port: u16) -> Option<String> {
    let mut cmd = std::process::Command::new("lsof");
    cmd.args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpcn"]);
    cmd.current_dir("/");
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    let output =
        crate::session_resources::run_command_with_timeout(cmd, std::time::Duration::from_secs(2))
            .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut pid: Option<&str> = None;
    let mut command: Option<&str> = None;
    for line in text.lines() {
        let (tag, value) = line.split_at(1);
        match tag {
            "p" => pid = Some(value),
            "c" => command = Some(value),
            _ => {}
        }
        if pid.is_some() && command.is_some() {
            break;
        }
    }
    let pid = pid?;
    Some(match command {
        Some(cmd) => format!("pid {pid} ({cmd})"),
        None => format!("pid {pid}"),
    })
}

/// classified by the `/health` signature over raw blocking TCP, safe from the PTY hot path.
pub enum PortHolder {
    TeamMachine { pid: Option<u32> },
    Foreign,
    Unreachable,
}

/// `0.0.0.0`/`::` are bind-only wildcards; the reachable local address is loopback of the same family.
pub fn loopback_reachable_addr(addr: SocketAddr) -> SocketAddr {
    if addr.ip().is_unspecified() {
        let ip = if addr.is_ipv6() {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        } else {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        };
        SocketAddr::new(ip, addr.port())
    } else {
        addr
    }
}

pub fn probe_port_holder(addr: SocketAddr, timeout: Duration) -> PortHolder {
    use std::io::{Read, Write as _};
    let addr = loopback_reachable_addr(addr);
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(&addr, timeout) else {
        return PortHolder::Unreachable;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    if stream
        .write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return PortHolder::Unreachable;
    }
    let mut buf = Vec::with_capacity(512);
    let _ = stream.read_to_end(&mut buf);
    if buf.is_empty() {
        return PortHolder::Unreachable;
    }
    let head = String::from_utf8_lossy(&buf);
    let headers = head.split("\r\n\r\n").next().unwrap_or(&head);
    let signature = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        (name.eq_ignore_ascii_case(DAEMON_SIGNATURE_HEADER) && value.starts_with("team-machine/"))
            .then_some(value)
    });
    match signature {
        Some(line) => PortHolder::TeamMachine {
            pid: line
                .split_whitespace()
                .find_map(|word| word.strip_prefix("pid=")?.parse().ok()),
        },
        None => PortHolder::Foreign,
    }
}

/// `None` if a genuine daemon answers or the probe got no answer (the caller's own error stands); `Some(err)` names the squatter so callers surface the real cause instead of the foreign 404. a busy daemon that misses the probe deadline is unreachable, not foreign.
pub fn shadow_diagnosis(addr: SocketAddr) -> Option<anyhow::Error> {
    match probe_port_holder(addr, Duration::from_millis(700)) {
        PortHolder::TeamMachine { .. } | PortHolder::Unreachable => None,
        PortHolder::Foreign => {
            let port = addr.port();
            let holder =
                describe_port_holder(port).unwrap_or_else(|| "an unidentified process".to_string());
            let expected = ServeInfo::load()
                .ok()
                .map(|i| {
                    format!(
                        "the Team Machine daemon (pid {}) is running per serve.info, but",
                        i.pid
                    )
                })
                .unwrap_or_else(|| "the Team Machine daemon".to_string());
            Some(anyhow::anyhow!(
                "port {port} is being served by a DIFFERENT process, not the Team Machine daemon.\n  \
                 holder: {holder}\n  \
                 {expected} it is shadowed on 127.0.0.1:{port}; every local `tm` call hits the wrong server.\n  \
                 fix: stop the squatter (`lsof -ti:{port}` then kill the pid), then `tm daemon restart`.\n  \
                 (a current daemon also holds 127.0.0.1:{port} to prevent this; restart yours to reclaim it.)"
            ))
        }
    }
}

#[cfg(test)]
mod port_holder_tests {
    use std::io::Write;
    use std::net::{SocketAddr, TcpListener};

    fn one_shot_responder(response: impl AsRef<str> + Send + 'static) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) =
                crate::test_loopback::accept_http_request(&listener, "GET /health ");
            let _ = stream.write_all(response.as_ref().as_bytes());
        });
        addr
    }

    #[test]
    fn serve_info_pid_is_trusted_only_for_a_signed_live_daemon() {
        let record = |addr: String| super::ServeInfo {
            pid: std::process::id(),
            addr,
            token: None,
            isolated: false,
        };
        let signature = |pid: u32| {
            format!(
                "HTTP/1.0 200 OK\r\nx-team-machine-daemon: team-machine/0.1.0 pid={pid}\r\nContent-Length: 3\r\n\r\nok\n"
            )
        };
        let signed = one_shot_responder(signature(std::process::id()));
        assert_eq!(
            record(signed.to_string()).verified_pid(),
            Some(std::process::id())
        );
        let other = one_shot_responder(signature(std::process::id() + 1));
        assert_eq!(record(other.to_string()).verified_pid(), None);
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let gone_addr = gone.local_addr().unwrap();
        drop(gone);
        assert_eq!(record(gone_addr.to_string()).verified_pid(), None);
        let foreign =
            one_shot_responder("HTTP/1.0 404 Not Found\r\nContent-Length: 9\r\n\r\nnot found");
        assert_eq!(record(foreign.to_string()).verified_pid(), None);
    }
}

pub(crate) fn parse_bind(bind: &str, port: u16) -> Result<SocketAddr> {
    if let Ok(ip) = bind.parse::<std::net::IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    if let Some(ip) = crate::netif::interface_addr(bind)? {
        return Ok(SocketAddr::new(ip, port));
    }
    bail!(
        "could not resolve --bind `{bind}` to an IP. Pass an IP literal (e.g. 127.0.0.1, 0.0.0.0) or a known interface name."
    )
}

fn enforce_token_policy(addr: &SocketAddr, token: Option<&str>) -> Result<()> {
    let loopback = addr.ip().is_loopback();
    match (loopback, token) {
        (true, _) => Ok(()),
        (false, Some(t)) if !t.trim().is_empty() => Ok(()),
        (false, _) => bail!(
            "non-loopback bind `{addr}` requires --token <hex>. Refusing to serve unauthenticated on a non-loopback address."
        ),
    }
}

fn pidfile_path() -> Result<PathBuf> {
    paths::daemon_runtime_path("serve.pid")
}

pub(crate) fn acquire_serve_gate() -> Result<crate::session_id::FileLock> {
    crate::session_id::FileLock::try_acquire(
        &paths::require_state_dir()?.join("runtime/daemon/serve.lock"),
    )?
    .context("another `tm daemon serve` is starting or running")
}

pub(crate) fn ensure_serve_pidfile_available() -> Result<()> {
    ensure_pidfile_available(&pidfile_path()?)
}

/// the live daemon that wrote this pidfile. a pid that began after the file was written belongs to
/// another process: a crash or reboot leaves the file behind and the pid gets reused.
pub(crate) fn pidfile_owner(path: &FsPath) -> Option<i32> {
    let pid = fs::read_to_string(path).ok()?.trim().parse::<i32>().ok()?;
    if pid <= 0 || !pid_is_live(pid) {
        return None;
    }
    let written = fs::metadata(path).and_then(|file| file.modified()).ok();
    let reused = written
        .zip(crate::windows::process_began(pid as u32))
        .is_some_and(|(written, began)| began > written + std::time::Duration::from_secs(60));
    (!reused).then_some(pid)
}

fn ensure_pidfile_available(path: &FsPath) -> Result<()> {
    if let Some(pid) = pidfile_owner(path) {
        bail!(
            "another `tm daemon serve` appears to be running (pid {pid}). Stop it or remove {} to retry.",
            path.display()
        );
    }
    Ok(())
}

struct PidfileGuard {
    path: PathBuf,
}

impl PidfileGuard {
    fn acquire(path: &PathBuf, inherited: bool) -> Result<Self> {
        if inherited {
            let pid: u32 = fs::read_to_string(path)?.trim().parse()?;
            anyhow::ensure!(pid == std::process::id(), "daemon handoff pidfile mismatch");
            return Ok(PidfileGuard { path: path.clone() });
        }
        ensure_pidfile_available(path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        let mut f = fs::File::create(path).with_context(|| format!("write {}", path.display()))?;
        write!(f, "{}", std::process::id())?;
        Ok(PidfileGuard { path: path.clone() })
    }
}

impl Drop for PidfileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn pid_is_live(pid: i32) -> bool {
    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests;
