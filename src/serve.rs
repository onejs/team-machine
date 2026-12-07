//! `tm serve` is the local HTTP and WebSocket daemon.
//!
//! The daemon is optional. It does NOT replace the per-session control
//! socket; it just fans out the events.jsonl + pty.log + summaries.jsonl
//! streams over WS and exposes REST for status/list.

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

pub(crate) use auth::{ApiError, FLEET_ERROR_BODY_PREFIX, log_stop_request, matches_daemon_bearer};
pub(crate) use federation_client::read_new_event_rows;
pub(crate) use federation_server::{
    MACHINE_LOOKUP_TIMEOUT, REMOTE_SPAWN_ANSWER_WORST_CASE, SPAWN_NEVER_REACHED,
};
pub(crate) use fleet_reads::{
    MachineInfo, build_machines, current_machine_load, safe_send_governor_notice,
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
// two independently base64-encoded artifacts plus their JSON envelope.
const PEER_BINARY_UPLOAD_BODY_LIMIT_BYTES: usize = (128 * 1024 * 1024_usize).div_ceil(3) * 4 + 1024;
const REMOTE_SHARE_CHUNK_BYTES: usize = 2 * 1024 * 1024;
const LOCAL_RECORD_IDENTITY_CACHE_TTL: Duration = Duration::from_secs(30);
const LOCAL_RECORD_IDENTITY_CACHE_CAP: usize = 4_096;
const REFERENCE_PROJECTION_INTERVAL: Duration = Duration::from_secs(30);
/// A daemon only needs the exited tail that clients can still render. Keep a
/// hard cap as well as the 24-hour cutoff so a factory burst cannot turn one
/// restart into unbounded archive work.
const RECENT_EXITED_RECONCILE_LIMIT: usize = 4_096;

/// the task row the mirror last landed for an id: the record it came from, for
/// a pointer check on unchanged ticks, and its serialized fingerprint for a
/// reparsed copy of the same content.
struct TaskProjection {
    record: Arc<crate::tasks::TaskRecord>,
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

/// Response header a genuine Team Machine daemon stamps on `GET /health`. It carries
/// `team-machine/<version> pid=<pid>` so a *local* client can confirm the process it
/// reached on the daemon port is really this daemon — not a foreign dev server
/// that bound `127.0.0.1:7777` and now shadows the daemon's `0.0.0.0:7777` for
/// every loopback connection (the exact failure that hobbled the whole bus for an
/// hour: the CLI hit the squatter's 404 and read it as "session not found").
pub const DAEMON_SIGNATURE_HEADER: &str = "x-team-machine-daemon";

/// The signature value this build advertises on `/health`.
pub fn daemon_signature() -> String {
    format!(
        "team-machine/{} pid={}",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    )
}

/// one Linux daemon swung 1 to 4 GB inside seconds with no steady growth: glibc
/// gave each of ~100 runtime and blocking threads its own arena, so every
/// transient scan left freed pages in a different arena that only the 60s
/// `malloc_trim` pass returned. bound the arenas but scale with CPU capacity
/// so many worker threads do not contend on the same few allocator locks.
/// a fixed mmap threshold keeps large task and event buffers out of arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn bound_glibc_heap() {
    let arenas = std::thread::available_parallelism()
        .map_or(4, |cores| cores.get().div_ceil(4).clamp(4, 16));
    // safety: mallopt only sets allocator parameters and is called before the
    // runtime starts its threads.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, arenas as libc::c_int);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 1 << 20);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 16 << 20);
    }
}

pub(crate) fn run(request: ServeRequest, inherited: Option<InheritedListeners>) -> Result<i32> {
    if request.isolated {
        // safety: startup is single-threaded; isolated daemons must not inherit real worktree custody.
        unsafe {
            std::env::remove_var("TM_MANAGED_WORKTREE_PATH");
            std::env::remove_var("TM_MANAGED_WORKTREE_ID");
        }
    }
    // launchd hands the daemon the login PATH its plist bakes in, but a daemon
    // started by hand (ssh during a GUI logout, when no gui domain exists) has
    // only the system dirs, and every `tm exec` child inherits that: Homebrew's
    // `timeout` went missing on a builder (t-mv91a8ww-bm30). Add the login
    // shell's entries whatever launched this process.
    // safety: the process is single-threaded until the runtime below starts.
    unsafe { crate::headless_cli::export_login_shell_path() };
    if let Some(path) = crate::headless_cli::path_with_login_tools() {
        // safety: the process is single-threaded until the runtime below
        // starts its workers, so no concurrent env access can race this.
        unsafe { std::env::set_var("PATH", path) };
    }
    for (name, value) in path_with_direct_git().into_iter().flatten() {
        // safety: still single-threaded, as above.
        unsafe { std::env::set_var(name, value) };
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    bound_glibc_heap();
    let pidfile = pidfile_path()?;
    let _pid_guard = PidfileGuard::acquire(&pidfile, inherited.is_some())?;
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
        let runtime = tokio::runtime::Builder::new_multi_thread()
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

/// environment for a command process: `/usr/bin/git` is the macOS xcrun
/// shim, about 6ms of cpu in front of every git call, so a command whose git
/// resolves there runs the real binary through the link the daemon made at
/// start. xcrun follows `DEVELOPER_DIR`, which the link does not, so that
/// keeps the shim.
pub(crate) fn path_with_existing_direct_git() -> Option<Vec<(&'static str, std::ffi::OsString)>> {
    if !cfg!(target_os = "macos") || std::env::var_os("DEVELOPER_DIR").is_some() {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    let entries: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let resolving = entries.iter().position(|entry| {
        entry.file_name().and_then(|name| name.to_str()) != Some("git-guard")
            && entry.join("git").is_file()
    })?;
    if entries[resolving] != FsPath::new("/usr/bin") {
        return None;
    }
    let dir = crate::paths::state_dir().ok()?.join("direct-git");
    if !dir.join("git").is_file() {
        return None;
    }
    direct_git_env(entries, resolving, dir)
}

/// PATH with `dir`, which holds the link to the real git, in front of the
/// entry that resolved git, plus the paths the shim hands that git. an
/// Xcode git has its install's helpers and templates compiled in as
/// `/Applications/Xcode.app`, so under any other bundle name https remotes
/// and `git init` templates are missing unless they are named.
fn direct_git_env(
    mut entries: Vec<PathBuf>,
    resolving: usize,
    dir: PathBuf,
) -> Option<Vec<(&'static str, std::ffi::OsString)>> {
    let usr = std::fs::canonicalize(dir.join("git"))
        .ok()?
        .parent()?
        .parent()?
        .to_path_buf();
    let exec_path = usr.join("libexec/git-core");
    if !exec_path.is_dir() {
        return None;
    }
    entries.insert(resolving, dir);
    Some(vec![
        ("PATH", std::env::join_paths(entries).ok()?),
        ("GIT_EXEC_PATH", exec_path.into()),
        (
            "GIT_TEMPLATE_DIR",
            usr.join("share/git-core/templates").into(),
        ),
    ])
}

/// PATH with git resolving to its real binary. macOS's `/usr/bin/git` is a
/// shim that locates the selected developer tools and execs their git, nearly
/// doubling the cost of each of the many git reads this daemon and its
/// sessions make. git names its own install through `--exec-path`; a
/// directory holding only a link to that binary goes just before the entry
/// that resolved git, so every other tool resolves as before. `None` when
/// git already resolves to its real binary.
fn path_with_direct_git() -> Option<Vec<(&'static str, std::ffi::OsString)>> {
    let path = std::env::var_os("PATH")?;
    let entries: Vec<PathBuf> = std::env::split_paths(&path).collect();
    // a session's git guard stays in front; the link replaces what it execs.
    let resolving = entries.iter().position(|entry| {
        entry.file_name().and_then(|name| name.to_str()) != Some("git-guard")
            && entry.join("git").is_file()
    })?;
    let output = std::process::Command::new("git")
        .arg("--exec-path")
        .output()
        .ok()?;
    let exec_path = String::from_utf8(output.stdout).ok()?;
    let real = std::fs::canonicalize(FsPath::new(exec_path.trim()).join("git")).ok()?;
    if std::fs::canonicalize(entries[resolving].join("git")).ok()? == real {
        return None;
    }
    let dir = crate::paths::state_dir().ok()?.join("direct-git");
    std::fs::create_dir_all(&dir).ok()?;
    let staged = dir.join(format!(".git.{}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    std::os::unix::fs::symlink(&real, &staged).ok()?;
    std::fs::rename(&staged, dir.join("git")).ok()?;
    direct_git_env(entries, resolving, dir)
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

/// Require a private child of the system temporary directory for fixture writes.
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
    /// this daemon's stable machine id, stamped onto every ws frame so a
    /// remote client (and, later, the federation layer) can attribute
    /// each event to its origin machine. see `remote.md` §3.
    machine_id: Arc<str>,
    /// This machine's full identity — needed for federation pairing
    /// (the coordinator pubkey trust fingerprint, `hello` machine summary).
    pub(crate) machine: Arc<crate::machine::Machine>,
    /// True when started with `--coordinator`. Gates `/federation` + `/pair`.
    pub(crate) coordinator: bool,
    /// Broadcasts shutdown to active WebSockets, federation links, and long-lived handlers.
    shutdown_rx: watch::Receiver<bool>,
    /// A graceful snapshot from an earlier daemon is spent after this boot's
    /// first full session repair, but never the snapshot for this boot's exit.
    boot_started_at_ms: u64,
    peer_reconnect_started_at_ms: Arc<std::sync::atomic::AtomicU64>,
    /// The live-session ledger behind the shutdown snapshot; frozen when
    /// shutdown begins so the drain cannot overwrite it with survivors.
    live_ledger: Arc<session::LiveLedger>,
    /// this machine has joined another coordinator and owns an outbound
    /// federation client. alerts are durably queued onto that connection.
    pub(crate) participant: bool,
    /// The participant's authenticated coordinator link, including the start
    /// of a reconnect window for launches that have not yet been submitted.
    coordinator_link: watch::Sender<(bool, u64)>,
    /// wakes the participant federation loop as soon as a durable alert is
    /// queued, instead of waiting for the next heartbeat.
    participant_alert_notify: Arc<tokio::sync::Notify>,
    /// wakes the participant federation loop as soon as a local session identity
    /// (slug/title) changes, instead of waiting for the next periodic scan.
    participant_identity_notify: Arc<tokio::sync::Notify>,
    /// machine id -> (session prefix, ms) of each peer link that closed, so a
    /// command for a session there waits out the reconnect instead of failing.
    peer_drops: Arc<StdMutex<HashMap<String, (String, u64)>>>,
    /// wakes a command waiting on a reconnect when a peer link registers.
    peer_registered: Arc<tokio::sync::Notify>,
    participant_alert_results: Arc<StdMutex<HashMap<String, tokio::sync::oneshot::Sender<bool>>>>,
    /// alert ids accepted from peers during this daemon lifetime. a participant
    /// retries until its ack arrives, so dedupe before broadcasting or waking
    /// the coordinator agent.
    seen_federated_alerts: Arc<tokio::sync::Mutex<HashSet<String>>>,
    /// Content digest -> when that content last reached the owner, and how many
    /// identical repeats have been swallowed since. Keyed by content rather than
    /// by alert id, because a probe that fails every 95 seconds mints a fresh id
    /// for byte-identical text and would otherwise re-alert forever.
    recent_alerts: Arc<tokio::sync::Mutex<HashMap<String, AlertRepeat>>>,
    /// Standing agent -> oldest queued seq already alerted as stale this daemon
    /// lifetime; a restart repeats it once and the inbox collapses the repeat.
    standing_mail_alerted: Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
    /// Coordinator-side registry of connected peers, keyed by machine id.
    /// Empty (and unused) on a standalone or participant daemon.
    peers: federation::PeerRegistry,
    /// Coordinator-side last-known shares per peer, keyed by machine id.
    /// Survives disconnects (and restarts, via `peers/*.shares.json`) so the
    /// share list does not flap with the link. A participant files the
    /// coordinator's pushed `ShareSnapshot` rows here too, grouped by owning
    /// machine, so its local share list carries the fleet view.
    retained_peer_shares: Arc<RwLock<HashMap<String, RetainedPeerShares>>>,
    /// Changes whenever the remote inputs to the share projection change.
    share_generation: Arc<std::sync::atomic::AtomicU64>,
    /// Peers awaiting their first share snapshot on the current connection.
    share_snapshot_pending: Arc<tokio::sync::Mutex<HashSet<String>>>,
    /// Machine id of the coordinator whose `ShareSnapshot` rows this
    /// participant last filed. Used to start the retained grace window when
    /// the uplink drops. None on a coordinator or a never-pushed participant.
    share_uplink_machine: Arc<StdMutex<Option<String>>>,
    /// Artifacts exposed only while one authenticated peer install request is
    /// active. The participant pulls byte ranges over HTTP instead of forcing
    /// large binary frames through the federation control socket.
    peer_update_sources: Arc<StdMutex<HashMap<String, PeerUpdateSource>>>,
    /// Serializes durable record changes per peer without holding the global
    /// live-peer registry across filesystem I/O. Authentication, pairing,
    /// rename, revoke, reconnect, and bearer rotation all take the same lock.
    peer_record_locks: Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Coordinator-side mirror of remote sessions: one broadcast fanout per
    /// remote session id, fed by `PeerFanout` `event` frames. `/ws` and
    /// `/api/sessions` see the union of `fanouts` (local) + these.
    remote_fanouts: Arc<RwLock<HashMap<String, Arc<RemoteFanout>>>>,
    /// Coordinator-side registry of federated terminal attachments: one
    /// entry per `/ws` client that `term.attach`ed a remote session, keyed by
    /// the client id sent in `TermCtl`. `TermStream` frames from the owning
    /// peer route straight to that client's outbound queue. Entries are
    /// removed on detach/unsubscribe/disconnect; a stale entry after a peer
    /// reconnect just goes silent and the client's watchdog re-attaches.
    remote_term_clients: Arc<RwLock<HashMap<String, tokio::sync::mpsc::Sender<Arc<WsEvent>>>>>,
    /// Last `Detach` nudge sent per remote term client id. A peer that keeps
    /// streaming `TermStream` frames for a detached or drowning client would
    /// otherwise cost a full config refresh (service-actor rebuild) plus an
    /// outbound `Detach` on EVERY frame; repeats inside
    /// [`TERM_DETACH_RESEND_GAP`] drop silently instead, and the gap
    /// re-nudges a peer that missed the first one.
    term_detach_sent: Arc<StdMutex<HashMap<String, Instant>>>,
    /// Per-(remote session, data kind) in-flight federated read counter. One
    /// slow remote session — e.g. a huge live terminal on a busy peer — lets
    /// mobile+GUI ~1/s poll storms stack unbounded requests on the peer link
    /// and hold the shared HTTP connection pool open, which is the observed
    /// mobile-starvation mode. Beyond a small cap we shed the redundant read
    /// fast instead of hanging; the reads are idempotent, so shedding just
    /// defers to the next poll. Keyed `"{session}\u{1}{kind:?}"`.
    remote_data_inflight: Arc<std::sync::Mutex<HashMap<String, u32>>>,
    /// the coordinator is the single writer for parent-edge moves. holding
    /// this across fleet ancestry validation and the owner write prevents two
    /// machines from accepting opposite edges from the same prior snapshot.
    session_organization_lock: Arc<tokio::sync::Mutex<()>>,
    launch_gate: Arc<LaunchGate>,
    /// Coordinator-side store of live one-shot pairing tokens.
    pair_tokens: federation::PairTokenStore,
    /// Participant-side memory of federated commands already applied, so a
    /// coordinator retry replays the first ack instead of injecting twice.
    /// Daemon-wide on purpose — see [`AppliedCommands`].
    applied_commands: Arc<tokio::sync::Mutex<AppliedCommands>>,
    send_resumes: session_control::SendResumes,
    /// Accepted local `/api/spawn` operations from handler entry through
    /// detached launch ownership, tokened or not
    /// (`crate::spawn_inventory`). Memory-only: a restart clears it, and an
    /// empty list means "no tracked active spawns", never universal absence.
    spawn_inventory: crate::spawn_inventory::SharedSpawnInventory,
    /// Logical terminal input streams survive carrier reconnects for the daemon
    /// lifetime and deduplicate monotonic keystroke batches before PTY writes.
    terminal_input_streams:
        Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<TerminalInputStreamState>>>>>,
    /// Cache of the most recent local dev-server scan (`remote.md` §4b).
    /// Refreshed by `local_server_scan_loop`; read by `/api/local-servers`
    /// and the project/server routes. Scanning shells out to `lsof` + HTTP
    /// probes, so it is done off the request path.
    local_servers: Arc<RwLock<Vec<LocalServerRecord>>>,
    /// Cache of browsable sites (`src/sites.rs`). Refreshed by
    /// `sites_reconcile_loop` from live manual exposes plus auto-exposed local
    /// servers on configured dev ports.
    sites: Arc<RwLock<Vec<SiteRecord>>>,
    /// single-flight + TTL caches for the git-heavy diff/worktree-list reads
    /// the GUI polls in bursts. Without these, a burst of identical polls each
    /// spawned its own `git diff`/`git status`, pegging the daemon CPU.
    /// `diff_cache` is keyed `wt:<id>` / `sess:<id>:<scope>:<turn>`; the value
    /// is a built `ChangeSet`. `session_git_cache` holds the live uncommitted
    /// file and commit activity for a session's worker tree. `worktrees_cache`
    /// is keyed by project id. `remote_git_cache` holds origin's default branch
    /// history keyed by checkout path and commit limit.
    diff_cache: Arc<GitReadCache<crate::turns::ChangeSet>>,
    session_git_cache: Arc<GitReadCache<crate::attribution::SessionGitActivity>>,
    remote_git_cache: Arc<GitReadCache<crate::worktrees::WorktreeGitOverview>>,
    worktrees_cache: Arc<GitReadCache<Vec<crate::worktrees::WorktreeRecord>>>,
    /// Daemon-wide broadcast bus for non-session events. Session events use
    /// per-session fanouts; project/server inventory events are global.
    global_tx: broadcast::Sender<Arc<WsEvent>>,
    global_seq: Arc<std::sync::atomic::AtomicU64>,
    /// authorization resources for projected session-state events. every
    /// connected full-scope socket projects each broadcast, and each lookup
    /// reads the session record from disk, so a burst reuses one result for a
    /// second instead of loading the record once per socket.
    event_resources: Arc<StdMutex<HashMap<String, (Instant, crate::authorization::Resource)>>>,
    /// This daemon's own bound port, excluded from the dev-server scan.
    /// Set once the listener binds; 0 until then.
    self_port: Arc<std::sync::atomic::AtomicU16>,
    /// Serializes dev-server scans so the background loop and any number of
    /// `POST /api/local-servers/scan` requests coalesce onto one scan at a
    /// time — a scan spawns up to 32 probe threads + an `lsof`, so without
    /// this a request loop could amplify into N×32 threads at once.
    scan_lock: Arc<tokio::sync::Mutex<()>>,
    /// cached listener classifications keyed by `(port, pid)`. listener
    /// enumeration still detects exits promptly, while unchanged HTTP and
    /// non-HTTP listeners avoid repeating the expensive probe suite.
    local_server_scanner: Arc<StdMutex<crate::local_servers::Scanner>>,
    /// Launch cooldowns for sessions owned by Phase 3 agent activation.
    agent_lifecycle_last_attempts: Arc<tokio::sync::Mutex<HashMap<String, AgentLifecycleAttempt>>>,
    /// Earliest time canonical agent definitions may be scanned again.
    agent_lifecycle_next_reconcile: Arc<tokio::sync::Mutex<Instant>>,
    /// Manual agents a messenger message asked to start; the reconciler
    /// launches each one and drops it once it is live or stopped.
    agent_demand: Arc<tokio::sync::Mutex<std::collections::HashSet<String>>>,
    /// Last session row projected into Zero. Live records are checked every
    /// two seconds, but unchanged rows must not execute another SQLite write.
    session_projection_fingerprints: Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
    /// last task row each id landed with, so the 30s task mirror skips
    /// unchanged rows instead of rewriting every task every tick.
    task_projection_fingerprints: Arc<tokio::sync::Mutex<HashMap<String, TaskProjection>>>,
    /// the task mirror's latest status totals, published on this machine's row.
    task_counts: Arc<StdMutex<Option<crate::sync::writer::TaskCounts>>>,
    /// event-derived session fields are stable until the durable record, event
    /// log, or rolling-summary log changes. Keep the enriched result so the
    /// fast reconcile does metadata checks instead of rereading every live log.
    session_enrichment_cache: Arc<StdMutex<HashMap<String, CachedSessionEnrichment>>>,
    /// Machine, project, worktree, and stale-session reconciliation is a
    /// repair pass. Live session rows have their own change-driven path.
    reference_projection_next_reconcile: Arc<tokio::sync::Mutex<Instant>>,
    /// the session-table repair scans every cloud projection row. Its inputs
    /// are the known machines and this machine's live ids, so repeating it
    /// with the same inputs only clones the complete projection.
    session_reconcile_fingerprint: Arc<tokio::sync::Mutex<Option<u64>>>,
    /// Project/worktree identity is stable for a cwd between reference repair
    /// passes. Cache it so the two-second live loop does not spawn Git once per
    /// record just to rediscover the same checkout.
    local_record_identity_cache: Arc<StdMutex<HashMap<String, CachedLocalRecordIdentity>>>,
    /// whether a reconcile tick has projected this machine's live sessions,
    /// before backfilling exited sessions.
    live_sessions_seeded: Arc<std::sync::atomic::AtomicBool>,
    /// whether this daemon incarnation has folded recently-exited session logs.
    /// sessions can finish while serve is down, so this also catches up inbox
    /// delivery on machines without a cloud outbox.
    exited_history_reconciled: Arc<std::sync::atomic::AtomicBool>,
    /// Coordinator-side cache of each peer's project + worktree inventory,
    /// fetched over federation (`MachineAction::Inventory`) on a TTL by the
    /// reconcile loop. Lets the trees sidebar / machine picker see a peer's
    /// checkouts even while that peer has no live sessions. A failed refresh
    /// keeps the last good data — stale checkouts beat vanishing ones.
    peer_inventories: Arc<RwLock<HashMap<String, PeerInventory>>>,
    /// Coordinator-side last-good endpoint answer per peer. Failed probes
    /// advance only the attempt clock; the last route and its original
    /// `refreshed_at` remain available because stale-but-possible beats gone.
    peer_endpoints: Arc<RwLock<HashMap<String, PeerEndpointCache>>>,
    /// Coordinator-built or participant-received fleet endpoint catalog.
    /// Participants deliberately keep it across federation disconnects.
    fleet_endpoints: Arc<RwLock<Option<federation::FleetEndpointsV1>>>,
    /// Serializes route-triggered, reconcile-triggered, and reconnect-triggered
    /// refreshes so one peer never gets duplicate endpoint probes.
    fleet_endpoint_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// This machine's own last-good routes, on the same TTL clock as the
    /// coordinator's peer answers. Every role reads it, so the local probe
    /// cannot outrun the TTL no matter who asks.
    own_endpoints: Arc<RwLock<Option<PeerEndpointCache>>>,
    /// The supervised Bun writer's ephemeral loopback fleet interface.
    /// Registration is process-instance scoped; failed requests invalidate it
    /// rather than queueing reads for a replacement sidecar.
    fleet_registry: crate::fleet::Registry,
    /// Authorization and routing context learned from direct or cloud
    /// projections. Missing relationship fields fail closed until an
    /// authoritative session row fills them.
    fleet_session_authorization: Arc<RwLock<HashMap<String, FleetSessionAuthorizationContext>>>,
    /// Participant-side fleet rows decoded from the signed cloud projection,
    /// refreshed by the reconcile loop on FLEET_MIRROR_TTL. A participant owns
    /// no peer sockets, so without this its Zero mirror holds only its own
    /// sessions while the coordinator (and every client paired to it) sees the
    /// fleet. Readers never fetch — they serve the cache or fall back to local.
    fleet_mirror: Arc<RwLock<Option<FleetMirrorCache>>>,
    /// Participant-side copy of the coordinator's placement ranking. Only the
    /// coordinator holds peer loads and inventories, so without its rows a
    /// participant's placement cache names no peer for heavy work.
    coordinator_placement: Arc<RwLock<Option<CoordinatorPlacementCache>>>,
    local_machine_samples: Arc<machine_sample::LocalMachineSamples>,
    local_window_samples: Arc<machine_sample::LocalWindowSamples>,
    fleet_samples: Arc<machine_sample::FleetSamples>,
    pub(crate) load_governor: Arc<crate::governor::LoadGovernor>,
    // the debug-only mock load hook refuses non-isolated daemons.
    #[cfg(debug_assertions)]
    pub(crate) isolated: bool,
}

impl AppState {
    /// Whether a fleet-wide read has to come from the signed cloud projection
    /// instead of this daemon's own federation view.
    ///
    /// A participant joined someone else's coordinator, so it owns no peer
    /// sockets and `build_machines` sees only itself. Its cloud projection is
    /// the only complete answer it can give.
    ///
    /// This deliberately does not ask `coordinator`. Every daemon sets that
    /// field true (194fb6cbb, "every daemon is always coordinator-capable"),
    /// so `!coordinator` is a constant false and every fallback behind it was
    /// unreachable fleet-wide.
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
    /// The owner's digest of `agent_catalogs`, sent back on the next pull so
    /// unchanged catalogs are not resent.
    catalogs_digest: Option<String>,
    /// Whether this entry came from a successful inventory answer. A peer whose
    /// first request failed gets an empty placeholder, which must not read as
    /// "this peer has no checkouts" when pruning its mirrored rows.
    reported: bool,
    /// preserve a failed refresh separately from the last successful rows.
    read_error: Option<String>,
    /// Last refresh attempt (success or failure) — the TTL clock.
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
    /// Last refresh attempt, successful or not. A pre-v3/misbehaving peer
    /// therefore costs at most one bounded request per TTL.
    attempted_at: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MachineInventoryPayload {
    machine_id: String,
    projects: Vec<ProjectRecord>,
    worktrees: Vec<crate::worktrees::WorktreeRecord>,
    /// `None` when this machine's agent configuration could not be resolved.
    /// Checkouts are the payload's reason to exist, so an unbuildable catalog
    /// reports itself as missing instead of taking the whole inventory with
    /// it: a single stale runner definition once erased two machines' entire
    /// project + worktree inventory from the fleet.
    #[serde(default)]
    agent_catalogs: Option<Vec<crate::agents::AgentCatalogContext>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fleet_configuration: Option<crate::fleet_policies::FleetConfiguration>,
    /// Why the catalog is missing, carried so the coordinator can say which
    /// definition is broken instead of reporting an empty machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_catalogs_error: Option<String>,
    /// sha256 of `agent_catalogs` as built. absent from an older owner, which
    /// then always sends them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    catalogs_digest: Option<String>,
    /// the catalogs still hash to the coordinator's `known_catalogs_digest`,
    /// so `agent_catalogs` was left out. projects and worktrees always travel:
    /// they are small and a worktree's `last_active_ms` moves with every
    /// active session.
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
    fleet_configuration: Option<crate::fleet_policies::FleetConfiguration>,
}

/// How long a fetched peer inventory stays fresh before `peer_inventory_loop`
/// asks that peer again. Checkouts change rarely; this only bounds how fast a
/// new clone/worktree on a peer shows up in the picker.
const PEER_INVENTORY_TTL: Duration = Duration::from_secs(30);
/// How often `peer_inventory_loop` looks for a stale or missing inventory.
const PEER_INVENTORY_POLL: Duration = Duration::from_secs(5);
const FLEET_ENDPOINT_TTL: Duration = Duration::from_secs(30);
/// How long a fetched cloud fleet mirror stays fresh before the reconcile
/// loop asks the projection again. Same 30s presence clock as the peer
/// inventories it replaces on a participant.
const FLEET_MIRROR_TTL: Duration = Duration::from_secs(30);
/// How long a failed refresh may keep serving its last good mirror before the
/// participant drops back to local-only rows. Stale fleet rows beat a
/// flapping overview, but a dead cloud must not pin phantom sessions forever.
const FLEET_MIRROR_STALE_MAX: Duration = Duration::from_secs(10 * 60);

/// A participant's fleet rows, decoded from the signed cloud projection.
/// The local machine's own rows never land here: the reconcile's local path
/// is authoritative for self and always fresher than replication.
struct FleetMirrorCache {
    data: FleetMirrorData,
    /// Last fetch attempt (success or failure) — the TTL clock. Failures
    /// advance only this, so a down cloud costs one bounded request per TTL
    /// while the last good data keeps serving underneath.
    attempted_at: Instant,
    /// When `data` was fetched — the staleness clock.
    fetched_at: Instant,
}

struct CoordinatorPlacementCache {
    attempted_at: Instant,
    ranking: Option<tm_machine::machine::CachedPlacementRanking>,
}

/// How often a participant asks the coordinator for its placement ranking.
const COORDINATOR_PLACEMENT_TTL: Duration = Duration::from_secs(10);

#[derive(Default)]
struct FleetMirrorData {
    sessions: Vec<SessionRecord>,
    projected_machines: Vec<crate::fleet::ProjectedMachine>,
    projects: Vec<ProjectRecord>,
    worktrees: Vec<crate::worktrees::WorktreeRecord>,
}

/// How long a cached worktree list stays fresh. The GUI polls it in bursts
/// (≈4–7 identical requests within a second, repeating every few seconds); a
/// short window collapses each burst onto one scan.
const GIT_READ_CACHE_TTL: Duration = Duration::from_millis(1500);

/// How long a diff or git-activity read stays fresh. These are the slowest
/// reads the phone makes (a busy checkout or a big fan-out takes tens of
/// seconds under load) and nobody needs them more often than this.
const GIT_DIFF_CACHE_TTL: Duration = Duration::from_secs(10);

/// How long origin's default branch history stays fresh. Every open Code view
/// on every client polls it each minute and each read is an ssh `ls-remote`
/// plus a fetch when origin moved, so this bounds a repository to two origin
/// probes a minute however many clients watch it. The response's
/// `remote.checked_at_ms` says when origin was read.
const REMOTE_GIT_CACHE_TTL: Duration = Duration::from_secs(30);

/// The longest a request waits for a cold git read. A slower computation keeps
/// running and lands in the cache for the next request.
const GIT_READ_WAIT: Duration = Duration::from_secs(5);

/// A cold origin read waits as long as one bounded remote git command, since a
/// first fetch after origin moved routinely outlasts [`GIT_READ_WAIT`].
const REMOTE_GIT_READ_WAIT: Duration = Duration::from_secs(30);

/// How long an expired value stays resident to be served stale.
const GIT_READ_RETAIN: Duration = Duration::from_secs(300);

/// A keyed single-flight, stale-while-revalidate cache for the expensive
/// git-shelling read handlers. A fresh value returns immediately; a stale one
/// also returns immediately while one background task refreshes it. Only a key
/// with no value yet waits, and never longer than [`GIT_READ_WAIT`]. The
/// refresh runs detached, so a client that gives up never wastes the git work.
struct GitReadSlot<V> {
    value: Option<(Instant, Arc<V>)>,
    /// Receivers see the channel close when the in-flight refresh finishes.
    refreshing: Option<tokio::sync::watch::Receiver<()>>,
    /// a failed read answers for the same window a value would, so a broken
    /// path or unreachable origin is not recomputed on every poll.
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
                // a slot with a value past the retain window, or only a
                // finished error, cannot serve anything; a locked or
                // refreshing slot is in use and stays.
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
                        // the inner task turns a panicking compute into an
                        // error, so the key always leaves the refreshing state.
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
                            // drop the stale value so a deleted session or
                            // worktree reports its error instead of its last
                            // diff forever.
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

/// Coordinator-side broadcast fanout for one remote (peer-mirrored)
/// session. Unlike [`SessionFanout`] it owns no file tailers — the
/// `PeerFanout` pushes already-decoded `WsEvent`s into `tx`.
struct RemoteFanout {
    tx: broadcast::Sender<Arc<WsEvent>>,
    /// The coordinator has no remote events.jsonl to replay. Keep the same
    /// bounded history as the live broadcast bus so a subscribe that races an
    /// inbound federation event still receives that event.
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
        // Hold the history lock while creating the receiver. A publisher either
        // lands in `recent` before this snapshot or sends after this receiver
        // exists, so no federation frame can fall through the subscribe seam.
        let recent = self.recent.lock().expect("remote fanout lock poisoned");
        let rx = self.tx.subscribe();
        (rx, recent.iter().cloned().collect())
    }
}

/// Back off after a failed managed launch.
const AGENT_RESPAWN_COOLDOWN: Duration = Duration::from_secs(60);

/// The router under construction, together with every path registered on it.
///
/// axum does not expose a built router's paths, and `auth_middleware` treats a
/// path missing from the authorization inventory as a static asset. That is only
/// fail-closed while every registered route is in the inventory, and nothing
/// checked: the six product prefixes were the whole guarantee, so a new
/// top-level route would authenticate as transport with no actor.
/// `every_registered_route_is_in_the_authorization_inventory` closes that.
struct RoutedApp {
    router: Router<AppState>,
    paths: Vec<&'static str>,
    /// Mount points, which cover every path beneath them rather than one path.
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

/// Every route this daemon serves, before the SPA fallback and the middleware.
fn routed_app(state: &AppState) -> RoutedApp {
    let mut app = RoutedApp::new()
        .route(
            "/api/machines/{id}/landing-check",
            post(machine_landing_check_handler),
        )
        .route("/health", get(health))
        .route("/doc", get(doc_handler))
        .route("/api/version", get(version))
        .route("/api/endpoints", get(endpoints_handler))
        .route("/api/fleet/endpoints", get(fleet_endpoints_handler))
        .route("/api/connect-profile", get(connect_profile_handler))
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
            get(cloud_trusted_device_status_handler),
        )
        .route(
            "/api/cloud/fleet-membership",
            get(cloud_fleet_membership_handler)
                .post(cloud_fleet_membership_install_handler)
                .layer(DefaultBodyLimit::max(512 * 1024)),
        )
        .route("/api/accounts", get(accounts_handler))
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
        // Reverse-proxy a live site through the daemon origin so a real device
        // (where `localhost` is the phone) can browse it. Both the bare prefix
        // and the wildcard route the same handler. `any` — proxied apps issue
        // every method. See `site_proxy_handler`.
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
        // The embedded sync engine is a read model over the same sessions and
        // messages `/api/*` serves, so it gets the same gate: `auth_middleware`
        // wraps the whole app below, and this mount is deliberately NOT exempt
        // from it. That middleware is the ONLY thing authenticating `/zero` —
        // the engine's own auth callbacks are stubs that accept every request,
        // for the reasons written at them in `sync::SyncEngine`. Exempt this
        // path and the replica is readable with no credential.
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
        // remove the old URL once the OTA caller has shipped (plans/composer-attachments.md).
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
        // `/ws/attach` and `/ws` are the same connection: both re-establish
        // the claim behind them at its deadline. The two paths are kept
        // because clients address them separately.
        .route("/ws/attach", get(ws_handler))
        .route("/ws", get(ws_handler));

    // Fake-load hook for isolated governor integration tests. Compiled only
    // into debug builds: no production binary serves this route, and the
    // handler additionally refuses non-isolated daemons.
    #[cfg(debug_assertions)]
    {
        app = app.route("/api/test/mock-load", post(test_mock_load_handler));
    }

    // Coordinator surface (always mounted — every daemon is coordinator-capable):
    // peer connections + pairing + control. On a loopback bind only local
    // clients reach it; on 0.0.0.0/tailnet it's exposed but token-gated.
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

// keep the producer construction in the same operation as supervisor replacement.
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
    // a definition written before the token file existed still passes
    // --token; storing it lets the next re-registration drop it from argv.
    let token = match request.token.clone() {
        Some(token) => {
            write_serve_token(&token)?;
            scrub_argv_token(&token);
            Some(token)
        }
        None => match read_serve_token()? {
            Some(token) => Some(token),
            // a loopback daemon is reachable by every local process, including
            // sandboxed customer code relaying to 127.0.0.1, so it always has a
            // user-only token.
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
        // a deployed binary carries its shell files to every set-up machine; a
        // refusal here must not keep the daemon down.
        if let Err(error) =
            crate::commands::setup_shell::refresh_installed_setup(FsPath::new(&home))
        {
            eprintln!("[tm serve] shell setup refresh failed: {error:#}");
        }
    }
    let boot_started_at_ms = crate::session::now_ms();

    // From here until the listener is published there is nothing for an
    // outside observer to connect to, and on a machine holding a lot of history
    // that stretch is minutes, not seconds. Publish what this boot is doing so
    // a deployment waits on observed work instead of a fixed guess
    // (`src/startup_progress.rs`).
    crate::startup_progress::publish(Phase::Starting, Some("loading machine identity".into()));

    let machine = crate::machine::Machine::load_or_init().context("load machine identity")?;
    federation::PeerRecord::ensure_configured_labels()
        .context("migrate peer labels into config")?;

    // Every daemon is always coordinator-capable: it exposes the
    // peer/pairing/spawn surface so any machine can host peers AND join others.
    // `bind` (loopback vs 0.0.0.0/tailnet) is the only reach knob — there is no
    // coordinator "mode" to choose. A machine that has also joined a network
    // (network.json present) is additionally a participant; the two coexist.
    let network = federation::Network::load().context("load network.json")?;

    crate::startup_progress::publish(Phase::Starting, Some("opening embedded sync store".into()));
    let (global_tx, _) = broadcast::channel(GLOBAL_FANOUT_CAPACITY);
    let (mutation_wake_tx, mutation_wake_rx) = mpsc::channel(1);
    let (account_wake_tx, account_wake_rx) = mpsc::channel(1);
    let (spawn_wake_tx, spawn_wake_rx) = mpsc::channel(1);
    let sync_engine = Arc::new(
        crate::sync::SyncEngine::open_with_trigger(
            crate::home_layout::SYNC_STORE.versioned_path()?,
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
    // replace the prior build's supervisor before bootstrap or reconciliation
    // can queue rows that only this build's runtime understands. replacement
    // failure refuses startup, keeping the new producer out of the outbox.
    if !request.isolated && crate::commands::cloud_writer::RELEASE_RUNTIME.is_some() {
        let executable = std::env::current_exe()?;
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
        share_snapshot_pending: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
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

    // Take the dispatch-time reboot-recovery selection: `run()` selected
    // before any in-process reader could archive the dead-but-unrecovered
    // records, and selection claimed its ids against every later reader.
    // Select fresh only when no preselection exists (tests, embeddings).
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

    // Start the session manager: periodically reconciles the set of live
    // sessions with the set of running per-session fanouts.
    let session_manager = tokio::spawn(session_manager_loop(state.clone()));

    // Task projection is independent of session fanout reconciliation. It
    // reads the on-disk caches only, and REST mutations write through to Zero
    // immediately, so this slower sweep exists for CLI writes, dead claims,
    // and pruning rather than adding Git work to the two-second hot loop.
    let (task_slots_tx, task_slots_rx) = watch::channel(Vec::new());
    tokio::spawn(task_mirror_loop(state.clone(), task_slots_tx));
    if !request.isolated {
        tokio::spawn(task_slots_loop(state.clone(), task_slots_rx));
    }

    // Bound otherwise-unbounded pty.logs by age, then by the optional disk
    // budget, trimming only ended sessions (never a live one).
    tokio::spawn(pty_log_reaper_loop());
    tokio::spawn(log_rotation_loop(request.isolated));
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    tokio::spawn(allocator_trim_loop());
    tokio::spawn(search_index_team_machine_repair(search_index.clone()));
    tokio::spawn(search_index_external_loop(search_index));

    // Sweep orphaned session sockets. Clean exit / reap unlinks a session's
    // own sockets, but a *killed* session (closed lid, SIGKILL, crash) never
    // runs that teardown and leaks its `*.sock` + `*.hk.sock` into the sessions
    // dir forever (this once built up to ~1500 dead sockets). This backstop
    // removes any socket with no live owning record.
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

    // Periodically run scheduled workflows defined in global / project config
    // (e.g. resource guards, health checks, background sweeps).
    tokio::spawn(scheduled_workflow_loop());

    // Context owns one event-driven writer path. The watcher lives with the
    // daemon so direct native edits and context checkout edits use the same
    // debounced reconciliation and never need a second CLI supervisor.
    tokio::spawn(global_context_watch_loop(state.clone()));

    // Participant: dial the coordinator with a persistent federation client.
    if let Some(net) = network.clone() {
        tokio::spawn(participant_client_loop(
            state.clone(),
            net,
            Arc::new(machine.clone()),
        ));
    }

    // Keep the direct carrier, then the Cloudflare Tunnel if configured, alive.
    // Both run in their own detached processes. The carrier keeps its socket
    // across daemon restarts unless its header revision changes.
    //
    // The carrier is deliberately NOT gated on `auto_start` or on cloudflared
    // being installed. It serves the LAN/tailnet route that every cross-machine
    // attach/tail/summary depends on, and that route has nothing to do with
    // Cloudflare. Gating them together is what silently cut whole machines out
    // of the fleet while their tailnet link was perfectly healthy.
    //
    // This repeats instead of running once at startup: a carrier that dies
    // while the daemon stays up (alpha-24, primary-128 and compute-64 all sat with a dead
    // carrier and a stale record, so every route candidate fell back to a
    // tunnel whose origin was that same dead port) was never replaced until
    // the next daemon restart. The Cloudflare supervisor is asked only at
    // startup. An isolated daemon never starts one: the port
    // is fixed, so it would collide with the real carrier and leak.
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
                    // the cloudflare supervisor keeps its own crash budget and
                    // failure marker, so only startup asks for it.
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
        // macos permits a more specific bind to shadow a wildcard bind.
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
    // publish the bound port before serving: `/api/endpoints` renders this
    // machine's reachable URLs from it, so it must be right on the first request
    // rather than whenever the local-server scan loop first ticks.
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
    // Publish discovery info now that we know the bound address.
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
    // terminal phase: readiness is `/health`'s answer from here, not this file's.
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
    // one-shot reboot recovery: resume the pre-selected sessions under their
    // exact ids. fire-and-forget past readiness so provider startups never
    // gate `/health`; the pass itself runs once, never a loop.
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

    // Messenger adapters share this daemon's authenticated session APIs and
    // lifetime. The runtime waits without network activity until an account is
    // configured, then owns every configured bot in one process.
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

    // Local dev-server discovery (remote.md §4b): periodically scan
    // listening processes, excluding our own bound port, into the cache the
    // project/server routes read.
    tokio::spawn(local_server_scan_loop(state.clone(), bound.port()));

    // Browsable sites (`src/sites.rs`): reconcile manual per-session exposes
    // plus auto-exposed local dev ports into the `/api/sites` cache.
    let (sites_mirror_tx, sites_mirror_rx) = watch::channel(Vec::new());
    tokio::spawn(sites_reconcile_loop(state.clone(), sites_mirror_tx));
    tokio::spawn(sites_sync_mirror_loop(state.clone(), sites_mirror_rx));

    // Explicit shares (`tm share`): small session-bound metadata rows go
    // to Zero; content stays on-demand under `/api/share/item/{id}/...`.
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
    // the OS may have TERMed every wrapper already: stop the repair passes
    // from rewriting the ledger with whoever is left before the drain runs.
    {
        let ledger = state.live_ledger.clone();
        let _ = tokio::task::spawn_blocking(move || ledger.freeze()).await;
    }
    let drain_started = Instant::now();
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
    session_manager.abort();
    let _ = session_manager.await;
    // Leave the ids still listed as live, so the next boot can tell a session
    // that died while the daemon was down from one that was already gone.
    // Socket liveness is probed in parallel: an unrepaired record from a
    // wrapper that died before shutdown must not enter this snapshot.
    {
        let live = tokio::task::spawn_blocking(crate::session::shutdown_live_sessions)
            .await
            .unwrap_or_else(|_| Ok(Vec::new()))
            .unwrap_or_default();
        crate::session::write_shutdown_snapshot_with_ledger(state.boot_started_at_ms, live);
    }
    http_phase.send_replace(http::Phase::Stopping {
        carry: exec.is_some(),
    });
    if !exec.as_ref().is_some_and(ExecRequest::carries_accepted) {
        acceptors.shutdown().await;
    }
    let _ = shutdown_tx.send(true);
    // release stopped work before the runtime tears down the governor task.
    let _ = governor_loop.await;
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
    eprintln!("[tm serve] shutdown complete");

    Ok(match exec {
        Some(exec) if launch_drained => ServeExit::Exec(exec),
        Some(exec) => ServeExit::Resume(exec.failed("accepted launches did not drain".to_owned())),
        None => ServeExit::Stop,
    })
}

/// Drains every journaled mutation except the receipt-backed account and
/// worktree actions, which have their own workers.
const GENERIC_JOURNAL_FILTER: &str = "name NOT IN ('machine|setAccountStatus', 'worktree|spawn')";

/// JSON we publish so other `tm` invocations can discover us.
#[derive(Serialize, Deserialize)]
pub(crate) struct ServeInfo {
    pub pid: u32,
    pub addr: String,
    /// Bearer token required for non-/health endpoints. None when no token
    /// was set on `serve` (open loopback access).
    pub token: Option<String>,
    /// true when the publisher runs with `--isolated`: its maintenance loop
    /// returns immediately, so it never owns scheduled maintenance. defaults
    /// false so pre-flag records still read as a real scheduler.
    #[serde(default)]
    pub isolated: bool,
}

impl ServeInfo {
    /// Read the running daemon's `serve.info` (address + bearer). Errors with
    /// a hint if no daemon is running.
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

    /// The recorded pid, only while it is live and the recorded address
    /// answers with the daemon signature advertising that same pid. A crash
    /// leaves this file behind, so the bare pid may by now belong to an
    /// unrelated process, and any other daemon's signature proves nothing
    /// about it.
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

/// The bearer token from the user-only token file, if one was stored.
pub(crate) fn read_serve_token() -> Result<Option<String>> {
    let path = crate::paths::serve_token_path()?;
    match fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text.trim().to_string()).filter(|token| !token.is_empty())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// Overwrite the token where the kernel reports this process's arguments, so
/// `ps` stops printing it while a supervisor definition still passes it.
#[cfg(target_os = "macos")]
fn scrub_argv_token(token: &str) {
    unsafe extern "C" {
        fn _NSGetArgc() -> *mut libc::c_int;
        fn _NSGetArgv() -> *mut *mut *mut libc::c_char;
    }
    // SAFETY: the libSystem accessors return the process's own argc/argv,
    // whose strings stay mapped for its lifetime; an equal-length overwrite
    // keeps every terminator in place.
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

/// Store the bearer token user-only, created 0600 so no other user ever reads
/// it, then renamed into place.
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

/// Bind the listener, turning the kernel's terse "Address already in use" into
/// an actionable diagnostic that names whatever is holding the port. The canonical
/// Team Machine port (7777) is what every client defaults to, so a foreign squatter
/// (e.g. a dev server on the wrong port) silently breaks the whole GUI — this
/// makes the failure self-explanatory instead of a 10-minute manual `lsof` hunt.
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

/// Best-effort identification of the process holding a TCP port, via `lsof`.
/// Returns e.g. `pid 46594 (node, cwd /Users/alex/soot)` or None if lsof is
/// unavailable / yields nothing.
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

/// Who is actually answering on the daemon port, classified by the `/health`
/// signature. `probe_port_holder` connects (raw blocking TCP — safe to call from
/// the PTY hot path, no reqwest) and inspects the response.
pub enum PortHolder {
    /// A genuine Team Machine daemon answered with the signature header, which
    /// advertises the answering process's pid (absent only if malformed).
    TeamMachine { pid: Option<u32> },
    /// Something answered, but without the signature — a foreign process
    /// shadowing the port. Every local Team Machine client hitting this gets the
    /// squatter's responses (e.g. a 404 that reads as "session not found").
    Foreign,
    /// Nothing accepted the connection.
    Unreachable,
}

/// Map an unspecified (wildcard) bind to a loopback address a local client can
/// actually `connect()` to. `0.0.0.0`/`::` are bind-only wildcards; the reachable
/// local address is loopback of the same family. A concrete IP is returned as-is.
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

/// GET /health at `addr` over raw blocking TCP and classify who answered by the
/// signature header. Used by CLI paths to tell a real daemon from a squatter
/// without dragging in an http client.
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
    // a busy daemon accepts and then misses the read deadline: silence is no
    // answer at all, never evidence of a foreign server.
    if buf.is_empty() {
        return PortHolder::Unreachable;
    }
    let head = String::from_utf8_lossy(&buf);
    // Only the header block matters; split off the body.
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

/// When a local client got an unexpected response from the daemon port, decide
/// whether the real cause is a foreign process shadowing the port. Returns:
///   - `None` if a genuine Team Machine daemon is answering, or the probe got no
///     answer at all (the caller's own error stands — e.g. a real "session not
///     found").
///   - `Some(err)` naming the squatter (and the shadowed daemon) when a foreign
///     process answers on the port, so callers surface the real cause instead of
///     the foreign 404.
///
/// only a server that answers without the daemon signature is a squatter. a busy
/// daemon that misses the probe deadline is unreachable, not foreign: calling it
/// a squatter hid its real error behind "holder pid <the daemon's own pid>".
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

    /// Spawn a one-shot listener that answers `probe_port_holder`'s request
    /// with `response`.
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
        // a live pid whose recorded address is answered by a different daemon is not that daemon.
        let other = one_shot_responder(signature(std::process::id() + 1));
        assert_eq!(record(other.to_string()).verified_pid(), None);
        // a crashed daemon's leftover record: nothing answers, so its pid is unverified.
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
    // Numeric host (IP) — accept directly.
    if let Ok(ip) = bind.parse::<std::net::IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    // Interface name (e.g. "tailscale0"). Resolve to its first non-loopback
    // address via getifaddrs.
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

pub(crate) fn acquire_serve_gate() -> Result<(
    crate::session_id::FileLock,
    Option<crate::session_id::FileLock>,
)> {
    let root = paths::require_state_dir()?;
    let lock = |path: &FsPath| {
        crate::session_id::FileLock::try_acquire(path)?
            .context("another `tm daemon serve` is starting or running")
    };
    let current = lock(&root.join("runtime/daemon/serve.lock"))?;
    let legacy = if paths::organized_home_at(&root)? {
        None
    } else {
        Some(lock(&root.join("serve.lock"))?)
    };
    Ok((current, legacy))
}

pub(crate) fn ensure_serve_pidfile_available() -> Result<()> {
    ensure_pidfile_available(&pidfile_path()?)
}

fn ensure_pidfile_available(path: &FsPath) -> Result<()> {
    if let Ok(existing) = fs::read_to_string(path)
        && let Ok(pid) = existing.trim().parse::<i32>()
        && pid > 0
        && pid_is_live(pid)
    {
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
