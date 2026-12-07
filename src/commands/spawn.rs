//! `tm run` launches one configured agent or explicit inline session,
//! detached.
//!
//! Resolves the requested agent definition, launches the hidden `_session` PTY owner as a detached
//! child whose PTY Team Machine owns (no controlling terminal, no tmux),
//! receives the wrapper's identity and ready signals, optionally injects
//! the agent's durable instructions, and prints
//! the new id. The child outlives this process. A shorthand with no prompt
//! typed at a terminal attaches instead. Watch a detached session with
//! `tm show tail` or the terminal lens.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::IsTerminal;
#[cfg(unix)]
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::accounts::{AccountRoutingStrategy, LaunchAccountMetadata, LaunchAccountRequest};
use crate::cli::SendRequest;
use crate::paths;
use crate::scope;
use crate::session::{self, SessionRecord};

pub(crate) const EXPLICIT_PROVIDER_ENV_MARKER: &str = "TM_EXPLICIT_PROVIDER_ENV";
const AGENT_INSTRUCTIONS_FILE_ENV: &str = "TM_AGENT_INSTRUCTIONS_FILE";
const AGENT_INSTRUCTIONS_NAME_ENV: &str = "TM_AGENT_INSTRUCTIONS_NAME";
pub(crate) const AGENT_INSTRUCTIONS_SOURCE_ENV: &str = "TM_AGENT_INSTRUCTIONS_SOURCE";
pub(crate) const CONFIG_CONTEXT_ENV: &str = "TM_CONFIG_CONTEXT";
pub(crate) const FIRST_PROMPT_ACTOR_ENV: &str = "TM_FIRST_PROMPT_ACTOR";
const MODEL_PERMISSION_ENV: &str = "TM_MODEL_PERMISSION_ATTESTATION";
const MODEL_PERMISSION_FLOOR_ENV: &str = "TM_MODEL_PERMISSION_FLOOR";
const AGENT_INSTRUCTIONS_TEXT_ENV: &str = "TM_AGENT_INSTRUCTIONS_TEXT";
/// The first turn of a detached saved-agent launch given no prompt or task.
const AGENT_KICKOFF_PROMPT: &str = "Begin: do the job your instructions describe.";
const CODEX_AGENT_INSTRUCTIONS_MARKER: &str = "[tm agent instructions]\n";
const REVIEW_SETTINGS_ENV: &str = "TM_REVIEW_SETTINGS";
/// the runner's `cpu_clamp`, applied by the session wrapper at exec.
pub(crate) const CPU_CLAMP_ENV: &str = "TM_RUNNER_CPU_CLAMP";
pub(crate) const LAUNCH_METADATA_ENV_KEYS: &[&str] = &[
    session::ChatControls::ENV,
    "TM_COMPACT_AT_OVERRIDE",
    "TM_CONFIG_REVISION",
    CPU_CLAMP_ENV,
    "TM_LAUNCH_RECEIPT",
    crate::policy::PRIVILEGE_ORIGIN_ENV,
    crate::authorization::LAUNCH_ACTOR_KIND_ENV,
    FIRST_PROMPT_ACTOR_ENV,
    MODEL_PERMISSION_ENV,
    MODEL_PERMISSION_FLOOR_ENV,
    "TM_RUNNER",
    "TM_RUNNER_MODE",
    "TM_RUNNER_OPTIONS",
    "TM_RUNNER_SCHEMA",
    session::WORKFLOW_ENV,
    session::ROSTER_HIDDEN_ENV,
    crate::commands::execution::NARROW_START_ENV,
    RUNNER_EXECUTION_ENV,
    PROVIDER_ROUTE_ENV,
];
pub(crate) const SESSION_START_TIMEOUT: Duration = Duration::from_secs(10);
/// How much longer than the HTTP start budget a daemon spawn thread keeps
/// working after the caller was handed a pending id. A start that only
/// missed the 10s budget under load finishes instead of being stopped and
/// double-spawned; a start still wedged at the abandon deadline is stopped.
/// the wrapper fsyncs its receipt and record inside single startup phases, and
/// fsync on a builder at load 100 measured p90 1.4s and max 4.8s, so a phase
/// summing several outran the old 10s grace (20s of silence) and aborted
/// launches that were only slow (t-mwe2yuw9-1h3h0).
pub(crate) const SESSION_START_ABANDON_GRACE: Duration = Duration::from_secs(50);
/// Backstop for a start that keeps printing yet never becomes ready or starts
/// its first turn. Normal starts are bounded by silence, never by this.
pub(crate) const SESSION_START_CEILING: Duration = Duration::from_secs(180);
/// How long a stopped startup candidate may keep tearing down before its
/// cleanup reads as unconfirmed.
const SPAWN_CLEANUP_CONFIRM: Duration = Duration::from_secs(10);
/// How long a remote launch may go unacknowledged before the caller is handed
/// its launch token while it keeps waiting.
const LAUNCH_ACK_NOTICE_AFTER: Duration = Duration::from_secs(10);
/// exit status of a launch the target proved never started (EX_UNAVAILABLE).
/// the build dispatcher retries placement on it.
pub(crate) const EXIT_LAUNCH_NOT_STARTED: i32 = 69;
/// how often one launch resubmits after its target fenced a spawn that never arrived.
const MAX_UNREACHED_LAUNCH_RETRIES: u32 = 2;
/// the lookup a waiting caller makes after its launch-ack deadline expired. the
/// deadline spends the whole `--timeout`, so a budget of "time remaining" is
/// zero and the lookup would never run: a command that finished while the
/// carrier was slow (t-mvnbm3cb-1ubf0) reported 124 with its output unread.
const LAUNCH_RECONCILE_GRACE: Duration = Duration::from_secs(15);
/// Client budget for a federated spawn: the daemon's worst-case answer plus
/// room for the loopback hop, so its reconciled verdict always arrives.
const REMOTE_SPAWN_CLIENT_TIMEOUT: Duration =
    Duration::from_secs(crate::serve::REMOTE_SPAWN_ANSWER_WORST_CASE.as_secs() + 30);
/// Client budget for the read-only federated spawn preview. The daemon's own
/// capability fetch allows 30s for the target, so this leaves room for the
/// loopback hop on either side.
pub(crate) const SPAWN_PREVIEW_TIMEOUT: Duration = Duration::from_secs(45);
/// Shared client budget for a dry run's machine lookup and automatic placement,
/// which run before any preview. The preview then has its own
/// [`SPAWN_PREVIEW_TIMEOUT`]. Publishing the pending caller task happens before
/// the preview call and is covered by neither budget.
const DRY_RUN_PRELAUNCH_BUDGET: Duration = Duration::from_secs(45);
/// How long a harness may stay silent before it draws its first screen.
pub(crate) const SESSION_FIRST_DRAW_TIMEOUT: Duration = Duration::from_secs(60);
/// Pty output below this is terminal escapes, not a drawn screen.
const FIRST_DRAW_BYTES: u64 = 256;
static SESSION_START_THREAD_ID: AtomicU64 = AtomicU64::new(1);

/// The HTTP start budget fired but the launch announced a session id and is
/// still working: the caller must poll the session, not respawn.
#[derive(Debug, Clone)]
pub(crate) struct SessionStartPending {
    pub id: String,
}

impl std::fmt::Display for SessionStartPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "session {} is still starting after {:?}; poll it instead of respawning",
            self.id, SESSION_START_TIMEOUT
        )
    }
}

impl std::error::Error for SessionStartPending {}

/// accepted preparation has no session identity yet; its durable receipt owns
/// the result while the HTTP observer stops waiting.
#[derive(Debug)]
pub(crate) struct SessionPreparationPending {
    pub token: String,
}

impl std::fmt::Display for SessionPreparationPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "launch {} is still preparing; reconcile its receipt instead of respawning",
            self.token
        )
    }
}

impl std::error::Error for SessionPreparationPending {}

/// Run resolution and launch on a dedicated thread, off Tokio's shared
/// blocking pool so a launch never queues behind unrelated SQLite/archive work.
/// The launch must fork before `startup_deadline`; after that every phase is
/// bounded by its own silence window, so the caller waits for the real outcome.
/// Capping the whole start at the deadline threw away harnesses that boot
/// slower than it (Muse needs ~40s to its first turn) while they kept running.
pub(crate) async fn run_session_start<F>(launch: F) -> Result<String>
where
    F: FnOnce(Instant) -> Result<String> + Send + 'static,
{
    run_session_start_until(Instant::now() + SESSION_START_TIMEOUT, launch).await
}

async fn run_session_start_until<F>(startup_deadline: Instant, launch: F) -> Result<String>
where
    F: FnOnce(Instant) -> Result<String> + Send + 'static,
{
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let thread_id = SESSION_START_THREAD_ID.fetch_add(1, Ordering::Relaxed);
    std::thread::Builder::new()
        .name(format!("session-start-{thread_id}"))
        .spawn(move || {
            let _ = result_tx.send(launch(startup_deadline));
        })
        .context("start session launch thread")?;
    result_rx
        .await
        .context("session launch thread ended without a result")?
}

/// Caller-selected launch options shared by spawn, federation, and replacement.
#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
pub struct LaunchSpec {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schema(value_type = Vec<String>)]
    pub who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub options: std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_strategy: Option<AccountRoutingStrategy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub account_pool: Vec<String>,
    #[serde(skip_serializing_if = "crate::model_selection::SelectionHints::is_empty")]
    pub selection: crate::model_selection::SelectionHints,
    pub artifact_overrides: crate::config::ArtifactConfigOverrides,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_override: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier_authority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_hydrate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_target: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub in_place: bool,
}

impl LaunchSpec {
    pub(crate) fn requires_local_shell(
        &self,
        snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    ) -> bool {
        use crate::launch_shorthand::LaunchChoice;

        let runner = match self.who.as_slice() {
            [] => self.runner.as_deref(),
            [selector] => match selector.resolve(snapshot) {
                Ok(LaunchChoice::Runner(spec)) => Some(spec),
                _ => None,
            },
            _ => None,
        };
        runner.is_some_and(|runner| {
            crate::launch_plan::runner_supports_shell_hook(
                snapshot,
                runner,
                self.agent.as_deref(),
                &self.options,
            )
            .is_ok_and(|supported| !supported)
        })
    }

    pub(crate) fn wire_body(&self, mut envelope: serde_json::Value) -> serde_json::Value {
        let serde_json::Value::Object(choices) =
            serde_json::to_value(self).expect("serialize launch spec")
        else {
            unreachable!("launch spec serializes as an object");
        };
        envelope
            .as_object_mut()
            .expect("launch envelope must be an object")
            .extend(choices);
        envelope
    }

    pub(crate) fn receipt_body<'a>(
        &'a self,
        mut request: serde_json::Value,
        legacy_fields: &'a [&'a str],
        legacy_defaults: &'a [(&'a str, serde_json::Value)],
    ) -> Result<impl Serialize + 'a> {
        let fields = request
            .as_object_mut()
            .map(std::mem::take)
            .context("launch request must serialize as an object")?;
        Ok(LaunchReceiptBody {
            fields,
            launch: self,
            legacy_fields,
            legacy_defaults,
        })
    }
}

struct LaunchReceiptBody<'a> {
    fields: serde_json::Map<String, serde_json::Value>,
    launch: &'a LaunchSpec,
    legacy_fields: &'a [&'a str],
    legacy_defaults: &'a [(&'a str, serde_json::Value)],
}

impl Serialize for LaunchReceiptBody<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        // an in-flight request may be retried after a daemon update.
        let mut map = serializer.serialize_map(None)?;
        for &field in self.legacy_fields {
            let value = self.fields.get(field).or_else(|| {
                self.legacy_defaults
                    .iter()
                    .find_map(|(name, value)| (*name == field).then_some(value))
            });
            match (field, value) {
                ("selection", Some(_)) => map.serialize_entry(field, &self.launch.selection)?,
                ("artifact_overrides", Some(_)) => {
                    map.serialize_entry(field, &self.launch.artifact_overrides)?
                }
                (_, Some(value)) => map.serialize_entry(field, value)?,
                (_, None) => {}
            }
        }
        for (field, value) in &self.fields {
            if !self.legacy_fields.contains(&field.as_str()) {
                map.serialize_entry(field, value)?;
            }
        }
        map.end()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpawnRequest {
    #[serde(flatten)]
    pub launch: LaunchSpec,
    pub cwd: Option<PathBuf>,
    /// The chosen peer's own absolute cwd for a federated spawn, mapped from
    /// the caller cwd by project identity during placement. The peer
    /// receives this path, never the caller cwd. `None` for local spawns and
    /// explicit `--machine` launches (the target maps those itself).
    pub target_cwd: Option<PathBuf>,
    /// The caller cwd is implicit (no `--cwd`): a federated target maps it
    /// onto its own checkout by project identity, or onto its home when the
    /// caller cwd is outside a project. Explicit `--cwd` stays exact there.
    /// Local and `run` launches leave this false and keep strict validation.
    pub cwd_implicit: bool,
    /// This cwd stays literal: it names an exact path, never a directory
    /// to map onto a project checkout. Resolution skips the git-derived
    /// project identity and checkout remap, and no sender-derived project
    /// identity travels with it (see `project_identity`). The exec CLI sets
    /// this for `--cwd`, and the model API for its configuration cwd (a
    /// config context, not a checkout; the execution cwd is assigned after
    /// resolution); `run --cwd` leaves it false and keeps its pre-existing
    /// project mapping.
    pub exec_explicit_cwd: bool,
    /// Spawn on a federated peer: route the request through the local
    /// coordinator daemon's `/api/machines/<id>/spawn`. When
    /// `None`, spawn locally.
    pub machine: Option<String>,
    /// Pin this CLI launch to the caller's machine, bypassing placement.
    pub here: bool,
    /// Session that should be recorded as the spawned worker's parent. CLI and
    /// daemon-routed (REST) spawns pass their own `TM_SESSION` explicitly
    /// because the daemon's environment is not the caller's environment.
    pub parent_id: Option<String>,
    /// Existing Team Machine id to continue when launching a harness-native resume.
    /// Used by GUI resume-handoffs so the same conversation timeline stays under
    /// one session id.
    pub adopt_session_id: Option<String>,
    /// The brief a successor saves for later respawns: its predecessor's
    /// original brief, so succession notes and handoffs do not nest.
    pub kept_brief: Option<String>,
    /// Explicit command when no runner is selected, or arguments appended to
    /// the selected configured runner (everything after `--`).
    pub command: Vec<String>,
    /// Required runtime semantics for an explicit command with no configured
    /// runner. Configured runner launches leave these unset.
    pub inline_mode: Option<crate::config_engine::RunnerMode>,
    pub inline_capture_provider_raw: Option<bool>,
    /// disable rolling-summary sidecar for the spawned session.
    pub sidecars_off: bool,
    /// Coalesce inbound agent messages into one delivery per window, in ms,
    /// from the selected agent's `throttle:` policy. `None` delivers each
    /// message as it arrives.
    pub throttle_interval_ms: Option<u64>,
    /// Internal ownership marker for sessions maintained by agent activation.
    pub lifecycle_managed: bool,
    /// Skip the automatic finish notice to the parent (`--no-finish-notice`).
    #[serde(default)]
    pub finish_notice_muted: bool,
    /// Print the launch plan without spawning.
    pub dry_run: bool,
    /// Emit dry-run output as JSON.
    pub json: bool,
    /// Print only the new session id (for programmatic capture).
    pub quiet: bool,
    /// Extra env injected into the spawned harness (custom-harness spawns).
    /// Values carry `!cmd` indirection, resolved here on the launching machine
    /// so a secret (e.g. a deepseek API key) never travels over the wire.
    pub env: std::collections::BTreeMap<String, String>,
    /// piped caller stdin for an explicit exec command, base64-encoded and
    /// capped at [`MAX_EXEC_STDIN_BYTES`]. Only the exec CLI sets this; every
    /// other launch leaves it none so the piped-brief guard still applies.
    /// The launcher stages it to a temp file the command's shell redirects
    /// its stdin from, so bytes cross exactly with a real EOF and never ride
    /// in argv or env.
    pub stdin_b64: Option<String>,
    /// start idle: compose the first prompt and brief exactly as usual, but
    /// inject nothing. the composed prompt lands in the session's
    /// pending-context file instead, and the wrapper prepends it to the first
    /// submitted send exactly once. only `tm session respawn --idle` sets this;
    /// `tm run --prompt` and ordinary respawn inject at once.
    pub idle: bool,
    /// respawn-computed named-agent tier verdict. a fresh respawn merges
    /// inherited captured options into `options`, which would masquerade as
    /// explicit caller overrides under the resolver's usual check, so the
    /// respawn seam evaluates the same predicate (explicit agent runner,
    /// no caller model/effort overrides) against caller input only and
    /// records it here. ordinary launches leave this false and the resolver
    /// derives the verdict itself.
    pub tier_via_named_agent: bool,
    /// Wait for the session or command to complete and output its transcript.
    pub wait: bool,
    /// Maximum duration to wait when `wait` is true.
    pub wait_timeout: Option<Duration>,
    /// The pty captures output bytes verbatim (no ONLCR translation), so a
    /// waited reader reproduces them exactly instead of undoing terminal
    /// translation. Set for waited runnerless inline commands (see
    /// `raw_pty_output_for`); carried over both spawn wire bodies and into
    /// `_session` through env so the session record can persist it.
    pub pty_raw_output: bool,
    /// Resolved launch account metadata. Filled by `resolved_spawn_request`;
    /// carried to `_session` through env so the session record can persist it.
    pub launch_account: Option<LaunchAccountMetadata>,
    /// Session id that issued this spawn, for framing the first prompt as the
    /// spawner's assignment. The daemon fills it from the authenticated actor;
    /// direct spawns fall back to the current session. `None` means launched
    /// outside any session (a human at a terminal).
    pub spawner_id: Option<String>,
    /// Daemon-attested privilege facts about the originating session, stamped
    /// into the spawned env (and from there the record) by resolution. Only
    /// daemon code past the wire sets this: CLI parsing always leaves it
    /// `None`, and neither spawn wire body carries it, so client input can
    /// never forge it. Resolution strips any caller env value first.
    pub privilege_origin: Option<crate::policy::PrivilegeOrigin>,
    /// Unique launch token for correlating lost spawn replies.
    pub launch_token: Option<String>,
}

impl std::ops::Deref for SpawnRequest {
    type Target = LaunchSpec;

    fn deref(&self) -> &Self::Target {
        &self.launch
    }
}

impl std::ops::DerefMut for SpawnRequest {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.launch
    }
}

/// Spawn a detached agent and return its session id. Writes nothing to stdout,
/// so it is safe to call from the daemon and other structured callers that own
/// their stdout (the REST spawn endpoint).
pub fn spawn_detached(request: &SpawnRequest) -> Result<String> {
    spawn_detached_inner(request, SESSION_START_TIMEOUT, None)
}

pub(crate) fn spawn_detached_with_deadline(
    request: &SpawnRequest,
    _startup_deadline: Instant,
    startup_budget: Duration,
    announced: Option<&Arc<Mutex<Option<String>>>>,
) -> Result<String> {
    spawn_detached_inner(request, startup_budget, announced)
}

/// Daemon spawn: the HTTP caller stops waiting at `http_deadline` and polls
/// the announced id, while this thread keeps working until the abandon
/// deadline. A start that only missed the HTTP budget under load finishes
/// instead of being stopped and double-spawned.
pub(crate) fn spawn_detached_with_pending(
    request: &SpawnRequest,
    _http_deadline: Instant,
    announced: &Arc<Mutex<Option<String>>>,
) -> Result<String> {
    spawn_detached_inner(
        request,
        SESSION_START_TIMEOUT + SESSION_START_ABANDON_GRACE,
        Some(announced),
    )
}

/// How many times a daemon launch runs before a revision change is final.
const CONFIG_REVISION_ATTEMPTS: usize = 3;

/// Daemon spawn of a request it resolved itself: when a configuration write
/// lands between resolving and launching, resolve the original request again
/// against the new revision and launch that, instead of refusing a valid spawn.
pub(crate) fn spawn_detached_resolving(
    resolved: SpawnRequest,
    resolve: impl Fn() -> Result<SpawnRequest>,
    http_deadline: Instant,
    announced: &Arc<Mutex<Option<String>>>,
) -> Result<String> {
    relaunch_on_revision_change(resolved, resolve, |request| {
        spawn_detached_with_pending(request, http_deadline, announced)
    })
}

pub(super) fn relaunch_on_revision_change<T>(
    resolved: SpawnRequest,
    resolve: impl Fn() -> Result<SpawnRequest>,
    mut launch: impl FnMut(&SpawnRequest) -> Result<T>,
) -> Result<T> {
    let mut request = resolved;
    for _ in 1..CONFIG_REVISION_ATTEMPTS {
        match launch(&request) {
            Err(error)
                if error
                    .downcast_ref::<crate::config_engine::ConfigRevisionChanged>()
                    .is_some() =>
            {
                request = resolve()?;
            }
            outcome => return outcome,
        }
    }
    launch(&request)
}

/// Names the step a slow launch waited in. Each `lap` closes the step since the
/// previous one; the single INFO line logs on drop, so a launch that fails
/// midway still names the steps it reached (t-mw3xsp5t-16sx0).
pub(crate) struct Laps {
    what: &'static str,
    session: Option<String>,
    started: Instant,
    last: Instant,
    steps: Vec<(&'static str, u128)>,
}

impl Laps {
    pub(crate) fn new(what: &'static str, session: Option<&str>) -> Self {
        let now = Instant::now();
        Self {
            what,
            session: session.map(str::to_owned),
            started: now,
            last: now,
            steps: Vec::new(),
        }
    }

    pub(crate) fn lap(&mut self, step: &'static str) {
        let now = Instant::now();
        self.steps
            .push((step, now.duration_since(self.last).as_millis()));
        self.last = now;
    }

    pub(crate) fn identify(&mut self, session: &str) {
        self.session = Some(session.to_owned());
    }

    pub(crate) fn steps(&self) -> String {
        self.steps
            .iter()
            .map(|(step, ms)| format!("{step}={ms}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl Drop for Laps {
    fn drop(&mut self) {
        tracing::info!(
            pid = std::process::id(),
            session = self.session.as_deref().unwrap_or(""),
            steps = %self.steps(),
            elapsed_ms = self.started.elapsed().as_millis(),
            "{} phases",
            self.what,
        );
    }
}

fn spawn_detached_inner(
    request: &SpawnRequest,
    silence: Duration,
    announced: Option<&Arc<Mutex<Option<String>>>>,
) -> Result<String> {
    let mut laps = Laps::new("spawn launch", None);
    let resumed = request
        .adopt_session_id
        .as_deref()
        .map(session::load_record_readonly)
        .transpose()?;
    let prompt_actor = request
        .env
        .get(FIRST_PROMPT_ACTOR_ENV)
        .map(|actor| serde_json::from_str(actor))
        .transpose()
        .context("decode first prompt actor")?;
    let embedded = is_embedded_execution(&request.env);
    if request.command.is_empty() && !embedded {
        bail!("run needs a configured runner/agent or a command after `--`, e.g. `tm run claude`");
    }
    let config_context = request
        .env
        .get(CONFIG_CONTEXT_ENV)
        .map(PathBuf::from)
        .context("detached spawn requires a canonically resolved configuration context")?;
    let config_revision = request
        .env
        .get("TM_CONFIG_REVISION")
        .context("detached spawn requires a canonically resolved configuration revision")?;
    // fail before anything with a side effect (the managed worktree, the
    // child) if the pinned revision has since been replaced: the child is
    // launched against this exact revision, and a caller holding the original
    // request can resolve it again and retry cleanly.
    let snapshot =
        crate::config_engine::runtime_snapshot_at_revision(&config_context, config_revision)?;
    // every launch of a standing agent's identity passes this reservation: it
    // holds until the new session announces its id, so two launches cannot
    // both find the identity free.
    let reservation = crate::agent_holder::reserve(request, &snapshot, &config_context)?;
    laps.lap("snapshot_reserve");
    // task ownership belongs to the repository lane, so refuse a held task
    // before creating and hydrating a checkout that cannot host this launch.
    let source_cwd = spawn_cwd(request)?;
    let task_context = resolve_spawn_task(&source_cwd, request.task.as_deref())?;
    let declared = request
        .agent
        .as_deref()
        .and_then(|name| snapshot.resolve_agent(name))
        .is_some_and(|agent| agent.value.definition.parent.is_some());
    let parent_id = spawn_parent_id(
        request.parent_id.clone(),
        !request.lifecycle_managed && !declared && !spawner_detaches_what_it_launches(),
        implicit_spawn_parent(),
    );
    // Fall back to the ambient session for spawns issued outside the daemon
    // (triage, canary, activation); the daemon fills `spawner_id` from its
    // authenticated actor instead, since its own environment is not the
    // caller's.
    let spawner_id = request
        .spawner_id
        .clone()
        .or_else(crate::authorization::current_session)
        .or_else(|| parent_id.clone());
    let spawner = spawner_label(parent_id.as_deref(), spawner_id.as_deref());
    let parent_id = if declared {
        parent_id
    } else {
        crate::session_placement::place(request, &source_cwd, parent_id, spawner_id.as_deref())
    };
    let fresh_slug = (request.adopt_session_id.is_none()
        && !request.env.contains_key(crate::agent_holder::SUCCEEDS_ENV))
    .then(|| {
        request
            .slug
            .as_deref()
            .and_then(crate::title::slugify_explicit)
    })
    .flatten();
    let _slug_reservation = if let Some(slug) = fresh_slug.as_deref() {
        let reservation = crate::names::try_reserve_launch_slug(slug)?.with_context(|| {
            format!("slug `{slug}` is already launching; wait for that launch or use another slug")
        })?;
        crate::names::refuse_held_launch_slug(slug)?;
        let agent = request
            .agent
            .as_deref()
            .and_then(|name| snapshot.resolve_agent(name));
        crate::commands::respawn::refuse_fresh_slug_with_children(
            slug,
            &source_cwd,
            parent_id.as_deref(),
            agent.as_ref().map(|agent| agent.qualified_id.as_str()),
            agent.as_ref().is_some_and(|agent| {
                agent.value.definition.workspace.kind
                    == crate::config_engine::AgentWorkspaceKind::State
            }),
        )?;
        Some(reservation)
    } else {
        None
    };
    let mut launch_request = request.clone();
    let slot_fence = launch_request
        .env
        .remove(crate::task_slots::SERIES_FENCE_ENV)
        .map(|fence| serde_json::from_str::<crate::task_slots::SeriesFence>(&fence))
        .transpose()
        .context("decode task series launch fence")?;
    refuse_held_spawn_task(task_context.as_ref())?;
    let predecessor = launch_request.env.remove(crate::agent_holder::SUCCEEDS_ENV);
    launch_request.spawner_id = spawner_id.clone();
    laps.lap("task");
    let mut execution_guard = crate::execution_target::prepare(&mut launch_request, &snapshot)?;
    laps.lap("prepare_execution_target");
    prepare_managed_worktree(&mut launch_request)?;
    laps.lap("prepare_worktree");
    let cwd = spawn_cwd(&launch_request)?;
    let model_permission = launch_request.env.remove(MODEL_PERMISSION_ENV);
    if let Some(expected) = model_permission.as_deref()
        && !launch_request.env.contains_key(MODEL_PERMISSION_FLOOR_ENV)
    {
        let actual = model_permission_for_command(
            &snapshot,
            &launch_request.command,
            &launch_request.env,
            &cwd,
        )
        .and_then(|(reference, _)| {
            snapshot.resolve_permission_set(reference, crate::config_engine::ConfigScope::Global)
        });
        // the attested set is the model default or, for a launcher holding
        // less, a set fitted inside it; either must fit the worktree's default.
        let attested =
            snapshot.resolve_permission_set(expected, crate::config_engine::ConfigScope::Global);
        if !actual.zip(attested).is_some_and(|(actual, attested)| {
            crate::config_engine::permission_grants_are_subset(
                &attested.value.grants,
                &actual.value.grants,
            )
        }) {
            bail!("model permission could not be confirmed in the launch worktree");
        }
    }
    crate::worktree_lifecycle::require_finished_tree(
        &launch_request
            .env
            .get("TM_MANAGED_WORKTREE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| cwd.clone()),
    )?;
    // delivers a shipped hook change to the repo this launch works in.
    if let Err(error) = crate::commands::setup_git::refresh_managed_hooks(&cwd) {
        tracing::warn!(cwd = %cwd.display(), "managed git hook refresh failed: {error:#}");
    }
    laps.lap("tree_checks_hooks");
    let blocked_models = crate::policy::load_blocked_models_for(&config_context)?;
    let model_env = spawn_model_environment(&request.env);
    crate::launch_plan::enforce_blocked_models(
        &blocked_models,
        &request.command,
        &model_env,
        crate::authorization::launch_is_human(
            request
                .env
                .get(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
                .map(String::as_str),
        )?,
    )?;
    let owner_status_snapshot = crate::owner_status::current_snapshot_auto().ok();
    let owner_status_eligible = {
        let candidate = crate::hooks::events::HookSession {
            id: String::new(),
            slug: None,
            machine: request.machine.clone(),
            provider: crate::harness::Harness::detect(&launch_request.command)
                .as_str()
                .into(),
            model: None,
            cwd: cwd.to_string_lossy().into_owned(),
            scope: scope::resolve(&cwd),
            parent: parent_id.clone(),
            agent: launch_request.agent.clone(),
            permissions: model_permission
                .clone()
                .or_else(|| launch_request.permissions.clone()),
        };
        crate::owner_status::recipients(std::slice::from_ref(&candidate))
            .map(|chosen| chosen.contains(&candidate.id))
            .unwrap_or(false)
    };
    let owner_status_block = if owner_status_eligible {
        owner_status_snapshot
            .as_ref()
            .and_then(|snap| crate::owner_status::render_context(snap, false))
    } else {
        None
    };
    let mut owner_status_injected = false;

    // ownership can change during preparation; re-read before starting a child.
    let task_context = resolve_spawn_task(&cwd, request.task.as_deref())?;
    refuse_held_spawn_task(task_context.as_ref())?;
    let agent = request
        .agent
        .as_deref()
        .and_then(|id| snapshot.resolve_agent(id));
    let agent_lane = agent
        .as_ref()
        .and_then(|agent| agent.value.definition.inbox.as_ref())
        .and_then(|inbox| inbox.task.as_deref());
    let durable_instructions = matches!(
        crate::harness::Harness::detect(&launch_request.command),
        crate::harness::Harness::Claude
            | crate::harness::Harness::Codex
            | crate::harness::Harness::Agy
    );
    let mut receipt = launch_request
        .env
        .get("TM_LAUNCH_RECEIPT")
        .map(|raw| serde_json::from_str::<crate::config_engine::LaunchReceipt>(raw))
        .transpose()?;
    let lane = if durable_instructions || predecessor.is_some() {
        launch_lane_task(
            &config_context,
            request,
            task_context.as_ref(),
            agent_lane,
            predecessor.as_deref(),
            receipt
                .as_ref()
                .and_then(|receipt| receipt.lane_task.as_deref()),
        )
    } else {
        agent_lane.map(str::to_owned)
    };
    if let Some(receipt) = receipt.as_mut()
        && (task_context.is_some() || receipt.lane_task.is_some() || lane.is_some())
    {
        receipt.lane_task.clone_from(&lane);
        if let Some(task) = &task_context {
            receipt.task_id = Some(task.record.id.clone());
        }
        launch_request
            .env
            .insert("TM_LAUNCH_RECEIPT".into(), serde_json::to_string(receipt)?);
    }
    let agent_instructions = (
        launch_request.env.remove(AGENT_INSTRUCTIONS_NAME_ENV),
        launch_request.env.remove(AGENT_INSTRUCTIONS_SOURCE_ENV),
        launch_request.env.remove(AGENT_INSTRUCTIONS_TEXT_ENV),
    );
    let (mut name, source, mut instructions) = match agent_instructions {
        (None, None, None) => ("lane".to_string(), config_context.clone(), String::new()),
        (Some(name), Some(source), Some(mut instructions)) => {
            if let Some(block) = &owner_status_block {
                instructions.push_str("\n\n");
                instructions.push_str(block);
                owner_status_injected = true;
            }
            let path = PathBuf::from(&source);
            launch_request
                .env
                .insert(AGENT_INSTRUCTIONS_SOURCE_ENV.to_string(), source);
            (name, path, instructions)
        }
        _ => bail!("incomplete agent instruction metadata in resolved spawn request"),
    };
    if lane.is_some()
        && launch_request.agent.is_none()
        && let Some(lane_agent) = snapshot
            .engine
            .as_ref()
            .and_then(|engine| engine.value.lane_profile.as_deref())
            .and_then(|id| snapshot.resolve_agent(id))
    {
        instructions.push_str(lane_agent.value.prompt.trim());
        name = format!("{name}-{}", lane_agent.id);
    }
    if !instructions.is_empty() {
        let instruction_file =
            crate::agents::materialize_instructions(&name, &source, &instructions)?;
        launch_request.env.insert(
            AGENT_INSTRUCTIONS_FILE_ENV.to_string(),
            instruction_file.to_string_lossy().to_string(),
        );
    }
    let scope = scope::resolve(&cwd);
    apply_durable_agent_instructions(&mut launch_request.command, &launch_request.env)?;
    // a standing agent's definition body is its whole context. its configured
    // startup turn or first incoming message arrives without launcher framing.
    let standing = request.lifecycle_managed;
    // a shell reads its first turn as a command line, so assignment prose
    // would execute; it receives the prompt verbatim, like an inline command.
    let is_inline_command = launch_takes_verbatim_prompt(
        &launch_request.command,
        launch_request.runner.is_none()
            && launch_request.agent.is_none()
            && request.group.is_none(),
    );
    let base_intro = if launch_request.adopt_session_id.is_some() {
        None
    } else if !durable_instructions
        && !is_inline_command
        && !instructions.trim().is_empty()
        && (!standing || launch_request.prompt_override.is_some())
    {
        let mut prompt = instructions;
        if let Some(brief) = launch_request.prompt_override.as_deref() {
            prompt.push_str("\n\n");
            prompt.push_str(brief);
        }
        Some(prompt)
    } else {
        launch_request.prompt_override.clone()
    };
    let (brief, intro) = if is_inline_command {
        (None, base_intro)
    } else {
        let verbatim_intro = if launch_request.adopt_session_id.is_some() {
            Some(launch_request.prompt_override.as_deref())
        } else if standing {
            Some(base_intro.as_deref())
        } else {
            None
        };
        compose_launch_prompts(
            base_intro.as_deref(),
            task_context.as_ref(),
            &spawner,
            Some(&launch_request),
            verbatim_intro,
        )?
    };
    let intro_to_inject = match intro {
        Some(intro)
            if !request.idle
                && slot_fence.is_none()
                && fold_intro_into_inline_claude_print_prompt(
                    &mut launch_request.command,
                    &intro,
                ) =>
        {
            None
        }
        other => other,
    };
    // an idle start keeps the composed first prompt out of the harness: it is
    // staged below into the pending-context file next to the brief, and the
    // wrapper prepends it to the first submitted send exactly once. folding
    // it into an inline `--print` prompt instead would start a turn at boot,
    // which is what idle refuses to do.
    let deferred_prompt = if request.idle {
        intro_to_inject.clone()
    } else {
        None
    };
    let intro_to_inject = if deferred_prompt.is_some() {
        None
    } else {
        intro_to_inject
    };
    // an exec stdin payload is staged on the machine that launches: the temp
    // file the command's shell redirects fd 0 from. staging here (after every
    // command rewrite, before the wrapper spawns) covers the daemon, direct,
    // and federated-target launches through one site.
    // the guard owns the staged payload until the wrapper hands off: any
    // early exit below (log path, log open, provider or account env, spawn,
    // session-id wait) removes it, so no failure litters the temp dir.
    let mut staged_stdin = StagedExecStdin(stage_exec_stdin(&mut launch_request)?);
    laps.lap("compose");
    let launch_id = session::new_session_id()?;
    // a fresh pty launch can reuse the id already reserved for its log.
    // a native resume may still discover a previous session in the wrapper.
    let embedded = is_embedded_execution(&launch_request.env);
    let session_id = (launch_request.adopt_session_id.is_none()
        && !embedded
        && crate::harness::Harness::detect(&launch_request.command)
            .native_resume_id(&launch_request.command)
            .is_none())
    .then_some(launch_id.as_str());
    let stderr_path = spawn_stderr_path(&scope, &launch_id)?;
    let stderr = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&stderr_path)
        .with_context(|| format!("open spawn stderr log {}", stderr_path.display()))?;

    let mut cmd = Command::new(current_exe());
    cmd.env_remove(crate::scheduled_commands::COMMAND_ID_ENV);
    cmd.env_remove(crate::commands::respawn::SUMMARY_RESUME_ENV);
    cmd.args(session_wrapper_args(
        &launch_request,
        parent_id.as_deref(),
        spawner_id.as_deref(),
        intro_to_inject.is_some(),
        session_id,
    ));
    apply_spawn_wrapper_bypass_env(&mut cmd);
    cmd.env_remove(crate::execution_target::ENV);
    apply_spawn_provider_env(&mut cmd, &launch_request.env)?;
    cmd.env_remove(crate::names::EXACT_LAUNCH_SLUG_ENV);
    if fresh_slug.is_some() {
        cmd.env(crate::names::EXACT_LAUNCH_SLUG_ENV, "1");
    }
    apply_spawn_launch_account_env(&mut cmd, request.launch_account.as_ref())?;
    if request.lifecycle_managed {
        cmd.env("TM_LIFECYCLE_MANAGED", "1");
    } else {
        cmd.env_remove("TM_LIFECYCLE_MANAGED");
    }
    if launch_request.pty_raw_output || raw_pty_output_for(&launch_request) {
        cmd.env("TM_PTY_RAW_OUTPUT", "1");
    } else {
        cmd.env_remove("TM_PTY_RAW_OUTPUT");
    }
    crate::process_env::mark_detached(&mut cmd);
    if let Some(path) = launch_request.env.get("TM_MANAGED_WORKTREE_PATH") {
        cmd.env("TM_MANAGED_WORKTREE_PATH", path);
    }
    if let Some(id) = launch_request.env.get("TM_MANAGED_WORKTREE_ID") {
        cmd.env("TM_MANAGED_WORKTREE_ID", id);
    }
    cmd.env(crate::diag::WRAPPER_HANDSHAKE_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr));

    if let Some(target) = crate::worktree_lifecycle::cargo_target_dir_for(&cwd) {
        cmd.env("CARGO_TARGET_DIR", target);
    }
    // id-reusing relaunches (resume adopts the closed session's id) race the
    // new wrapper: until it overwrites the record, waiters still see the
    // previous attempt's terminal state. stamp the launch so readiness waits
    // can tell a stale exit from this launch failing.
    let launched_at_ms = crate::session::now_ms();
    // a spawn failure returns through the guard, which removes the staged
    // payload the never-started wrapper cannot unlink.
    let mut child = cmd.spawn().map_err(|error| {
        if error.raw_os_error() == Some(libc::E2BIG) {
            let argv_bytes = cmd.get_args().map(|arg| arg.len() + 1).sum::<usize>();
            let largest = cmd.get_args().map(|arg| arg.len()).max().unwrap_or(0);
            anyhow::Error::new(error).context(format!(
                "failed to start internal `_session`: operating system rejected the launch size \
                 ({argv_bytes} argument bytes; largest argument {largest} bytes); no session or \
                 command started. For a large exec script, pipe it to `tm run --wait --stdin --machine <machine> \
                 -- python3 -` or carry it as a declared input file instead of embedding it in argv"
            ))
        } else {
            anyhow::Error::new(error).context("failed to start internal `_session`")
        }
    })?;
    laps.lap("wrapper_spawn");
    let mut identified = false;
    let id = wait_for_session_ready(&mut child, &stderr_path, silence, |id| {
        laps.identify(id);
        laps.lap("wrapper_identity");
        identified = true;
    })
    .context("spawned session did not finish wrapper startup; its wrapper was stopped")?;
    laps.identify(&id);
    laps.lap(if identified {
        "wrapper_ready"
    } else {
        "wrapper_identity"
    });
    if let Some(reservation) = &reservation {
        reservation.mark(&id)?;
    }
    // the wrapper has a durable session identity and owns its lifecycle
    // from here: disarm the guard so the target shell's unlink-after-open
    // is the one that removes the payload.
    staged_stdin.handoff();
    let (mut intro_to_inject, mut deferred_prompt) = (intro_to_inject, deferred_prompt);
    if !owner_status_injected
        && !is_inline_command
        && let Some(block) = &owner_status_block
    {
        if let Some(intro) = intro_to_inject.as_mut() {
            intro.push_str("\n\n");
            intro.push_str(block);
            owner_status_injected = true;
        } else if let Some(deferred) = deferred_prompt.as_mut() {
            deferred.push_str("\n\n");
            deferred.push_str(block);
            owner_status_injected = true;
        }
    }
    if owner_status_injected
        && let Some(snap) = owner_status_snapshot.as_ref()
        && !snap.digest.is_empty()
    {
        let _ = crate::owner_status::record_delivered_digest(&id, &snap.digest);
    }
    // Claim the tree this launch actually runs in, not only the one a
    // `--worktree` request has just created. A relaunch (`tm session resume`,
    // `tm session respawn`, `tm session handoff`) inherits the record's own cwd, so the managed
    // path is not in the env even though that cwd *is* a managed worktree:
    // without this the resumed worker ran unlocked in a tree the sweep and
    // `tm git worktree prune` are free to reap under it. `attach_session` is a
    // no-op for a path that is not a managed worktree.
    let managed_path = launch_request
        .env
        .get("TM_MANAGED_WORKTREE_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.clone());
    // a failed attach leaves a running writer no sweep or sibling exit can see,
    // so the tree is reapable under it. keep the error for the stop below.
    let attach_result = launch_request.attach_worktree(&managed_path, &id, predecessor.as_deref());
    if let Some(guard) = execution_guard.as_mut() {
        guard.disarm();
    }
    laps.lap("attach");
    finalize_spawn_stderr_path(&scope, &stderr_path, &id);
    if let Some(brief) = launch_request.kept_brief.as_ref().or(brief.as_ref()) {
        // a failed write only costs a later respawn its brief, and that
        // respawn says so; it is no reason to fail a started session.
        let _ = paths::launch_brief_path(&id).and_then(|path| {
            OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .and_then(|mut file| file.write_all(brief.as_bytes()))
                .with_context(|| format!("write launch brief {}", path.display()))
        });
    }
    // from this point the wrapper has a durable session identity and owns its
    // own lifecycle. keep only a waiter in the daemon so every exit status is
    // consumed, including failures in task claim or first-prompt delivery.
    crate::reaper::reap_detached(child);
    if let Err(error) = attach_result {
        let cause = format!("attach to {}: {error:#}", managed_path.display());
        return Err(error).with_context(|| {
            format!(
                "attach session {id} to {}; {}",
                managed_path.display(),
                abort_started_launch(&id, &cause)
            )
        });
    }
    if let Some(deferred) = &deferred_prompt
        && let Err(error) = write_pending_context(&id, deferred)
    {
        let cause = format!("write pending context: {error:#}");
        // without its pending context an idle start is a blank session that
        // claims a brief: stop it rather than leave it running context-free.
        return Err(error).with_context(|| {
            format!(
                "write pending context for idle session {id}; {}",
                abort_started_launch(&id, &cause)
            )
        });
    }

    if let Some(previous) = &resumed
        && let Err(error) = super::resume::record_resume_action(
            previous,
            prompt_actor
                .clone()
                .unwrap_or_else(crate::events::ActionActor::current_or_local),
            &cwd,
        )
    {
        tracing::warn!(session_id = %id, "record resume: {error:#}");
    }

    let mut claim_failed = false;
    let finish_spawn = (|| -> Result<()> {
        if let Some(task) = &task_context {
            let claim = if let Some(fence) = &slot_fence {
                session::load_record_readonly(&id).and_then(|worker| {
                    crate::tasks::claim_series(
                        &task.dir,
                        &task.record.id,
                        fence,
                        &worker,
                        request.slug.as_deref().unwrap_or_default(),
                    )
                })
            } else {
                crate::tasks::claim_unheld(&task.dir, &task.record.id, &id, None)
            };
            if let Err(error) = claim {
                if slot_fence.is_some() || crate::tasks::is_held_elsewhere(&error) {
                    claim_failed = true;
                    return Err(error).with_context(|| {
                        format!("claim task {} for spawned session {id}", task.record.id)
                    });
                }
                tracing::warn!(session_id = %id, task = %task.record.id, "task claim not published at launch: {error:#}");
                if let Some(prompt) = intro_to_inject.as_mut() {
                    prompt.push_str(&format!(
                        "\n\n[team-machine] The launch could not publish the claim of this task ({error:#}). Run `tm task update {} --claim --status in_progress` yourself before starting.",
                        task.record.id
                    ));
                }
            }
        }

        laps.lap("claim");
        // the first-prompt owner outlives daemon restarts. save its input before
        // returning the id, then launch it in its own process group.
        let skip_delivery = intro_to_inject.is_none()
            && (is_inline_command
                || launch_request.inline_mode == Some(crate::config_engine::RunnerMode::Terminal));
        if !skip_delivery {
            // staged after the claim above, so carrying it means the claim was
            // made and the delivery worker must undo it on startup failure.
            let delivery = SpawnDelivery {
                id: id.clone(),
                prompt: intro_to_inject,
                actor: prompt_actor,
                launched_at_ms,
                task: task_context.as_ref().map(|task| SpawnTaskClaim {
                    dir: task.dir.clone(),
                    id: task.record.id.clone(),
                }),
            };
            let mut delivery_file = None;
            let start_delivery = (|| {
                let path = paths::startup_prompt_marker_path(&id)?
                    .with_extension(format!("spawn-delivery-{:016x}", rand::random::<u64>()));
                delivery_file = Some(path.clone());
                let mut staged = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&path)
                    .with_context(|| format!("create delivery file {}", path.display()))?;
                staged.write_all(&serde_json::to_vec(&delivery)?)?;
                staged.sync_all()?;
                let delivery_log = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path.with_extension("spawn-delivery.log"))
                    .context("open delivery log")?;
                let mut worker = Command::new(current_exe());
                worker
                    .arg("_spawn-delivery")
                    .arg(&id)
                    .arg(&path)
                    .current_dir(&cwd)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::from(delivery_log));
                apply_spawn_wrapper_bypass_env(&mut worker);
                start_independent_worker(&mut worker).with_context(|| {
                    format!(
                        "spawn {} in {}",
                        worker.get_program().to_string_lossy(),
                        cwd.display()
                    )
                })?;
                Ok::<_, anyhow::Error>(())
            })();
            if let Err(error) = start_delivery {
                if let Some(file) = delivery_file {
                    let _ = fs::remove_file(file);
                }
                record_spawn_delivery_failure(
                    &id,
                    delivery.task.as_ref(),
                    &format!("start delivery worker: {error:#}"),
                )?;
                return Err(error).context("start independent spawn delivery worker");
            }
        }

        laps.lap("start_delivery");
        if let Some(slot) = announced {
            *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(id.clone());
            crate::serve::launch_executor::announce(&id);
        } else {
            // internal callers such as respawn, resume, handoff and activation
            // still receive the old ready-to-work contract. only /api/spawn opts
            // into an id before the first turn.
            wait_for_initial_delivery_since(&id, launched_at_ms)?;
            laps.lap("initial_delivery_wait");
        }

        Ok(())
    })();
    if let Err(error) = finish_spawn {
        if !claim_failed {
            return Err(error);
        }
        // a detached caller can leave before task handoff or the initial
        // delivery wait fails. retain that error before cleanup for every
        // failure, which otherwise records only an unexplained internal stop.
        let outcome = Some(
            record_spawn_startup_failure(&id, &format!("startup aborted: {error:#}")).map(|_| ()),
        );
        let actor = crate::events::ActionActor::current_or_local();
        let cleanup = crate::commands::control_verbs::stop_with_actor_preserve_children(
            &id,
            &actor,
            Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
        );
        // only emit the final notice once the startup failure is durable and the candidate has stopped.
        let completion = if matches!(outcome, Some(Ok(()))) && cleanup.is_ok() {
            Some(complete_spawn_startup_failure(&id))
        } else {
            None
        };
        tracing::warn!(
            session_id = %id,
            "spawned session failed; startup outcome: {outcome:?}; candidate cleanup: {cleanup:?}; completion: {completion:?}"
        );
        return Err(error).with_context(|| format!("spawned session {id} failed to start"));
    }
    // stamp the spawner's durable lead mark while the outcome is known. when
    // the child runs on another machine this daemon holds no child record, so
    // without the mark idle maintenance reads a remote-only lead as a plain
    // worker. best-effort and idempotent: a parent this machine does not hold
    // is skipped, and marking never fails the launch.
    if let Some(parent) = parent_id.as_deref() {
        crate::session::mark_worker_launched(parent);
    }

    Ok(id)
}

pub(crate) fn wait_for_initial_delivery(id: &str) -> Result<()> {
    // the executor can observe a short inline command after it has ended.
    // use that command's launch, not the later time this wait was entered.
    let record = session::load_record(id)?;
    let launched_at_ms = if !record.harness.has_conversation_turns() {
        record.started_at_ms
    } else {
        crate::session::now_ms()
    };
    wait_for_initial_delivery_since(id, launched_at_ms)
}

pub(crate) fn initial_delivery_pending(id: &str) -> Result<bool> {
    let pending: Result<bool> =
        (|| Ok(session::spawn_delivery_pending(id)? || session::startup_prompt_pending(id)?))();
    pending.with_context(|| {
        format!("session {id} delivery ownership unconfirmed; inspect it with `tm show {id}`; do not relaunch")
    })
}

/// readiness after a launch that stamped `launched_at_ms`: an `Exited` record
/// older than the launch is the previous attempt's terminal state (resume
/// reuses the closed session's id), not this launch failing.
///
/// the delivery worker stages its file before the id is returned, so when one
/// owns this launch its outcome is the answer: it waits for readiness, injects
/// the prompt, and records any failure on the record. waiting for an idle
/// composer here as well raced it: once the prompt landed the agent was busy,
/// the composer never read ready again, and a working agent was reported as
/// "did not become ready; its prompt was not delivered" (r83928, t-mv3f5da1).
/// only a launch without a worker (inline command, bare terminal) waits for
/// readiness itself.
pub(crate) fn wait_for_initial_delivery_since(id: &str, launched_at_ms: u64) -> Result<()> {
    if !initial_delivery_pending(id)? {
        let record = wait_for_startup_since(id, SESSION_START_TIMEOUT, launched_at_ms, true)?;
        if command_has_final_outcome(&record, launched_at_ms) {
            return Ok(());
        }
    }
    let started = Instant::now();
    loop {
        // the worker records its outcome strictly before it releases its
        // file, so the ownership read must come first: loading the record and
        // then observing the release can report a clean start from a record
        // sampled before the failure landed (linux ci returned Ok for a
        // refused prompt exactly this way). every outcome below reads from a
        // record loaded after the ownership it answers.
        let pending = initial_delivery_pending(id)?;
        let record = session::load_record(id);
        if pending {
            if let Ok(record) = record
                && let Some(reason) = startup_failure_pending_cleanup(&record, launched_at_ms)
            {
                bail!(
                    "session {id} failed to start its first turn: {reason}; delivery cleanup is pending, do not relaunch"
                );
            }
        } else {
            let record = record?;
            if let Some(reason) = record.exit_reason.as_deref() {
                bail!("session {id} failed to start its first turn: {reason}");
            }
            if command_has_final_outcome(&record, launched_at_ms) {
                return Ok(());
            }
            if record.state == crate::state::State::Exited
                || !session::is_record_live_fresh(&record)
            {
                return Err(first_turn_exit_error(&record));
            }
            return Ok(());
        }
        // the worker bounds its own readiness by the same ceiling and then
        // confirms the submission; this outlasts it and only catches a worker
        // that died without recording an outcome.
        let ceiling = SESSION_START_CEILING + 2 * SESSION_START_TIMEOUT;
        if started.elapsed() > ceiling {
            bail!(
                "session {id} startup outcome is unconfirmed after {ceiling:?}; inspect it with `tm show {id}`; do not relaunch"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn startup_failure_pending_cleanup(record: &SessionRecord, launched_at_ms: u64) -> Option<&str> {
    if record.startup_failed
        && record.state == crate::state::State::Exited
        && exit_is_fresh(record.exited_at_ms, launched_at_ms)
    {
        record.exit_reason.as_deref()
    } else {
        None
    }
}

fn first_turn_exit_error(record: &crate::session::SessionRecord) -> anyhow::Error {
    let diagnostic = record
        .exit_reason
        .clone()
        .or_else(|| startup_diagnostic(&record.id));
    let diagnostic = diagnostic
        .map(|text| format!("; {text}"))
        .unwrap_or_default();
    let receipt = pre_turn_exit_receipt(record)
        .map(|text| format!("; {text}"))
        .unwrap_or_default();
    anyhow::anyhow!(
        "session {} exited before its first turn (exit {:?}){diagnostic}{receipt}",
        record.id,
        record.exit_code,
    )
}

/// who ended a session that never started a turn, and whether its first
/// prompt was ever delivered. a bare exit code plus the startup banner
/// cannot tell a provider failure from a stop with an undelivered prompt:
/// two contributor workers were stopped idle with no send ever recorded,
/// and every surface reported only exit 1 and the banner (t-mvs5wus9-uxm0).
fn pre_turn_exit_receipt(record: &crate::session::SessionRecord) -> Option<String> {
    let termination = crate::events::read_termination_attribution(&record.events_path).ok()??;
    let ending = match termination.action {
        crate::events::SessionActionKind::Stop => format!(
            "stopped by {} ({})",
            termination.actor,
            termination.cause.receipt_reason()
        ),
        _ => format!("no stop recorded ({})", termination.cause.receipt_reason()),
    };
    let stop_lead = record.exited_at_ms.map(|exited| {
        let lead_secs = exited.saturating_sub(termination.ts_ms) / 1000;
        format!("{lead_secs}s before exit")
    });
    let sends = crate::events::read_actions(&record.events_path)
        .map(|actions| {
            actions
                .iter()
                .filter(|action| action.action == crate::events::SessionActionKind::Send)
                .count()
        })
        .unwrap_or(0);
    let delivery = if sends == 0 {
        "its first prompt was never delivered (no send recorded)".to_string()
    } else {
        format!("{sends} send(s) recorded")
    };
    let lived = record.exited_at_ms.map(|exited| {
        format!(
            "lived {}s",
            exited.saturating_sub(record.started_at_ms) / 1000
        )
    });
    let mut parts = vec![ending];
    parts.extend(stop_lead);
    parts.push(delivery);
    parts.extend(lived);
    Some(parts.join("; "))
}

#[derive(Serialize, Deserialize)]
struct SpawnDelivery {
    id: String,
    prompt: Option<String>,
    #[serde(default)]
    actor: Option<crate::events::ActionActor>,
    // 0 = unstamped (staged by a binary predating the launch gate): the
    // readiness wait falls back to bailing on any terminal record.
    #[serde(default)]
    launched_at_ms: u64,
    // the --task claim this launch made for `id`, staged after the claim so a
    // delivery file carrying it means the claim was made. a startup failure
    // releases it while it is still ours (t-mvsxjecb-1vl40).
    #[serde(default)]
    task: Option<SpawnTaskClaim>,
}

/// A task claim one spawn launch made and its delivery worker must undo when
/// the session fails before its first prompt.
#[derive(Serialize, Deserialize, Clone)]
struct SpawnTaskClaim {
    dir: PathBuf,
    id: String,
}

pub(crate) fn run_spawn_delivery(id: &str, file: &Path) -> Result<i32> {
    paths::validate_session_id(id)?;
    let marker = paths::startup_prompt_marker_path(id)?;
    let prefix = format!("{id}.spawn-delivery-");
    if file.parent() != marker.parent()
        || !file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&prefix))
    {
        bail!("spawn delivery file does not belong to session {id}");
    }
    let mut ready = None;
    let mut staged_task = None;
    let result = (|| {
        let delivery: SpawnDelivery = serde_json::from_slice(&fs::read(file)?)?;
        if delivery.id != id {
            bail!("spawn delivery file names a different session");
        }
        // captured only for this session's own file: a foreign claim is never
        // ours to release.
        staged_task = delivery.task.clone();
        // a raw command that already finished cleanly is a launched command
        // with its own exit status, not a start that failed before readiness.
        let record =
            wait_for_startup_since(id, SESSION_START_TIMEOUT, delivery.launched_at_ms, true)?;
        ready = Some(record.clone());
        if let Some(prompt) = delivery.prompt {
            // terminal scripts execute their argv; a launch brief is not stdin.
            if shell_script_runs_from_argv(&record) {
                record_undelivered_first_prompt(
                    &record,
                    "terminal script executes its command from argv",
                )?;
                return Ok(());
            }
            if record.harness == crate::harness::Harness::Shell {
                // shells refuse chat at sender and listener; their first prompt
                // arrives as terminal input in one lossless request: the
                // wrapper holds the slave non-canonical across the write so
                // long lines survive the tty canonical limit, and a failed
                // write errors instead of parking a half-submitted line. no
                // turn to confirm: a shell child reads plain text, and
                // readiness (a prompt or a completed line) already proved it
                // is past its initializer.
                let socket = session::live_socket_path(id)?;
                crate::control::submit_shell_first_prompt(&socket, &prompt, None)
                    .with_context(|| format!("inject first prompt into {id}"))?;
                session::clear_startup_prompt(id)
                    .with_context(|| format!("release first-prompt delivery gate for {id}"))?;
            } else {
                let transport = crate::control::delivery_transport(&record)?;
                let injected_at_ms = crate::events::now_ms();
                // the launch resolver recorded the author before detaching.
                // old pending deliveries have no author evidence; retain that
                // uncertainty instead of claiming the delivery worker's user.
                let actor = delivery.actor.unwrap_or_else(|| {
                    crate::events::ActionActor::external("unattributed_spawn_prompt", None)
                });
                crate::control::send(
                    SendRequest {
                        session: id.to_string(),
                        children_recursive: None,
                        machine: None,
                        text: prompt.clone(),
                        enter: true,
                        source_session: None,
                        client_message_id: Some(format!(
                            "spawn:{id}:{injected_at_ms}:{}",
                            crate::federation::random_hex(6)
                        )),
                        read_stdin: false,
                        priority: crate::delivery::SendPriority::Regular,
                        attachments: Vec::new(),
                        wake_cold: false,
                        unverified: false,
                    },
                    Some(actor),
                )
                .or_else(|error| {
                    // a failed send confirmation does not undo a first prompt
                    // the harness already received and started executing.
                    if crate::events::turn_progress_or_user_message_seen_since(
                        &record.events_path,
                        record.harness,
                        &prompt,
                        injected_at_ms,
                    ) {
                        Ok(0)
                    } else {
                        Err(error)
                    }
                })
                .with_context(|| format!("inject first prompt into {id}"))?;
                confirm_spawn_prompt_submission(
                    &record,
                    transport,
                    &prompt,
                    injected_at_ms,
                    SESSION_START_TIMEOUT,
                )?;
                session::clear_startup_prompt(id)
                    .with_context(|| format!("release first-prompt delivery gate for {id}"))?;
            }
        }
        Ok::<_, anyhow::Error>(())
    })();
    // the staged file marks this worker as the outcome's owner until the
    // failure is recorded, so command readers never report the bare exit
    let recorded = result.as_ref().err().map(|error| {
        record_delivery_error(
            id,
            ready.as_ref(),
            staged_task.as_ref(),
            &format!("{error:#}"),
        )
    });
    if let Some(recorded) = recorded {
        recorded?;
    }
    let _ = fs::remove_file(file);
    result.map(|()| 0)
}

fn record_delivery_error(
    id: &str,
    ready: Option<&SessionRecord>,
    staged_task: Option<&SpawnTaskClaim>,
    error: &str,
) -> Result<()> {
    match ready {
        Some(record) if command_finished_before_prompt(record) => {
            record_undelivered_first_prompt(record, error)
        }
        _ => {
            // a conversation session that finished on its own before delivery
            // confirmed keeps its own terminal state. stamping a startup abort
            // over it presents a finished session as one that never started a
            // turn, beside its own finish (r59103). the prompt outcome stays a
            // separate note that never touches the session's exit.
            if let Ok(record) = session::load_record(id)
                && record.finished_at_ms.is_some()
            {
                return record_undelivered_first_prompt(&record, error);
            }
            record_spawn_delivery_failure(id, staged_task, error)
        }
    }
}

fn shell_script_runs_from_argv(record: &SessionRecord) -> bool {
    record.harness == crate::harness::Harness::Shell
        && record.runner_mode == Some(crate::config_engine::RunnerMode::Terminal)
        && !record.command.is_empty()
        && !crate::shell_argv::is_bare_shell(&record.command)
}

fn command_has_final_outcome(record: &SessionRecord, launched_at_ms: u64) -> bool {
    let completed = !record.harness.has_conversation_turns()
        && record.started_at_ms >= launched_at_ms
        && record.state == crate::state::State::Exited
        && exit_is_fresh(record.exited_at_ms, launched_at_ms)
        && record.exit_code.is_some()
        && !record.failed_to_start()
        && record.exit_reason.is_none();
    if !completed {
        return false;
    }
    // unrecognized commands can still emit an explicit provider failure.
    let tail = crate::pty::read_attempt_pty_tail_stripped(
        &record.pty_log_path,
        record.pty_attempt_start_offset,
        16 * 1024,
    );
    crate::pty::detect_auth_or_startup_failure(
        record.harness,
        &tail,
        &crate::pty::typed_segments(&record.events_path),
    )
    .is_none()
}

/// A command without conversation turns (a raw shell or script) does its work
/// from its own argv, and its exit code is its outcome. When it started and has
/// already ended by the time its first prompt is injected, the injection fails
/// against a closed control socket: that is a separate prompt outcome, never a
/// failed start that would overwrite the command's own exit. The wrapper drops
/// the injection while it tears down, a moment before its socket goes away, so
/// this waits for that with uncached probes instead of reading a socket that
/// was live a moment ago as a command still running.
fn command_finished_before_prompt(ready: &SessionRecord) -> bool {
    if ready.harness.has_conversation_turns() {
        return false;
    }
    let deadline = Instant::now() + COMMAND_TEARDOWN_TIMEOUT;
    while session::is_record_live_fresh(ready) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

const COMMAND_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5);

fn record_undelivered_first_prompt(ready: &SessionRecord, error: &str) -> Result<()> {
    session::clear_startup_prompt(&ready.id)
        .with_context(|| format!("release first-prompt delivery gate for {}", ready.id))?;
    crate::events::record_action(
        &ready.id,
        &ready.scope,
        &ready.events_path,
        crate::events::SessionActionKind::Send,
        crate::events::ActionActor::system("spawn_delivery"),
        crate::events::ActionCause::Direct {
            reason: Some(format!("first prompt not delivered: {error}")),
        },
        Some(serde_json::json!({ "message": error, "first_prompt_delivered": false })),
    )
    .context("record undelivered first prompt")
}

fn record_spawn_startup_failure(id: &str, reason: &str) -> Result<SessionRecord> {
    session::mutate_record(id, |record| {
        record.exit_reason = Some(reason.to_string());
        record.startup_failed = true;
        record.exit_code = Some(1);
        record.clone()
    })
}

fn record_spawn_delivery_failure(
    id: &str,
    staged_task: Option<&SpawnTaskClaim>,
    error: &str,
) -> Result<()> {
    // readiness failures already carry the startup output
    let diagnostic = startup_diagnostic(id)
        .filter(|_| !error.contains("startup output:"))
        .map(|output| format!("\nstartup output:\n{output}"))
        .unwrap_or_default();
    let reason = format!("startup aborted: {error}{diagnostic}");
    let record = record_spawn_startup_failure(id, &reason)?;
    // a launch that died at the harness's own sign-in error marks its account,
    // so placement stops choosing it before the next probe
    if let Some(account) = record.launch_account.as_ref()
        && let Some((status, line)) = crate::pty::classify_launch_account_health(&reason)
    {
        crate::accounts::record_launch_output_health(account, status, line);
    }
    // this session never received its first prompt, so the --task claim its
    // launch made would pin the task until the liveness sweep. release it
    // while it is still ours so a replacement can claim it at once
    // (t-mvsxjecb-1vl40). conditional on the holder, so a claim that already
    // moved on is untouched. a failed release must not prevent the stop or
    // the completion below; it surfaces at the end instead.
    let release_error = staged_task.and_then(|task| {
        crate::tasks::release_if_claimed_by(&task.dir, &task.id, id)
            .err()
            .map(|error| {
                anyhow::anyhow!("release task `{}` of failed spawn {id}: {error:#}", task.id)
            })
    });
    let action = crate::events::record_action(
        id,
        &record.scope,
        &record.events_path,
        crate::events::SessionActionKind::Finish,
        crate::events::ActionActor::system("spawn_delivery"),
        crate::events::ActionCause::Direct {
            reason: Some(reason.clone()),
        },
        Some(serde_json::json!({ "message": reason, "startup_failure": true })),
    );
    let actor = crate::events::ActionActor::current_or_local();
    let stop = crate::commands::control_verbs::stop_with_actor_preserve_children(
        id,
        &actor,
        Some(&reason),
    );
    // the failure record precedes cleanup, but a failed stop leaves a possible
    // working session. keep its prompt gate and delivery owner until cleanup
    // is confirmed, and do not send a final failure notice that invites a retry.
    stop.with_context(|| format!("session {id} startup cleanup unconfirmed; do not relaunch"))?;
    complete_spawn_startup_failure(id)?;
    action.context("record failed spawn result")?;
    if let Some(error) = release_error {
        return Err(error);
    }
    Ok(())
}

/// stops a launch that cannot continue and says only what was confirmed. a
/// stop that errors before signaling, or a wrapper still live afterwards, leaves
/// a running session, so the text names it and tells the caller not to relaunch.
/// the cause is recorded as the startup failure first, so the wrapper's exit
/// finalization keeps it instead of archiving an unexplained stop.
fn abort_started_launch(id: &str, cause: &str) -> String {
    let recorded = record_spawn_startup_failure(id, &format!("startup aborted: {cause}"));
    let actor = crate::events::ActionActor::current_or_local();
    let stop = crate::commands::control_verbs::stop_with_actor_preserve_children(
        id,
        &actor,
        Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
    );
    let unrecorded = recorded
        .err()
        .map(|error| format!(" (startup failure not recorded: {error:#})"))
        .unwrap_or_default();
    match stop.and_then(|_| ensure_spawn_cleanup_complete(id)) {
        Ok(()) => format!("session {id} was stopped{unrecorded}"),
        Err(error) => format!(
            "session {id} may still be running and was not confirmed stopped ({error:#}); do not relaunch, stop it with `tm stop {id}`"
        ),
    }
}

fn complete_spawn_startup_failure(id: &str) -> Result<()> {
    ensure_spawn_cleanup_complete(id)?;
    // a failed same-id resume leaves the original conversation stopped, not
    // finished: a finish mark would make it unresumable by an agent and
    // unregister the slug it still owns.
    if session::has_prior_launch(id)? {
        return session::clear_startup_prompt(id).context("clear failed spawn prompt gate");
    }
    // the finish sweep can retry notices from this mark independently of us.
    let record = session::mutate_record(id, |record| {
        record
            .finished_at_ms
            .get_or_insert_with(crate::events::now_ms);
        record.clone()
    })?;
    let _ = crate::names::unregister_session_slugs(id);
    let clear = session::clear_startup_prompt(id);
    let notice = crate::commands::finish::daemon_complete_finish_notify(&record);
    if notice.is_ok() {
        session::mutate_record(id, |current| {
            current.finish_notified_at_ms = Some(crate::events::now_ms());
            current.slug = None;
        })?;
    }
    clear.context("clear failed spawn prompt gate")?;
    notice.context("notify spawner of failed spawn")?;
    Ok(())
}

fn ensure_spawn_cleanup_complete(id: &str) -> Result<()> {
    let unconfirmed = || format!("session {id} startup cleanup unconfirmed; do not relaunch");
    // stop returns once the leader is gone; its wrapper files the exit about a
    // second later. one check straight after the stop read that teardown as a
    // live session, so the completion mark, the spawner's final notice and the
    // launch receipt's failure were all skipped (p106167).
    let deadline = Instant::now() + SPAWN_CLEANUP_CONFIRM;
    loop {
        let record = session::load_record_readonly(id).with_context(unconfirmed)?;
        // stop can accept a young socketless record or observe a closed socket
        // before its processes end. check the known pids as well as session
        // ownership: unreadable identity of a live recorded pid is not absence.
        let live = session::is_record_live_fresh(&record)
            || session::pid_is_live(record.pid)
            || record.wrapper_pid.is_some_and(session::pid_is_live)
            || session::session_wrapper_is_live(&record)
            || crate::process_env::session_has_live_process(id);
        if !live {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("{}", unconfirmed());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// launch a worker in its own session so it outlives the daemon. the daemon
/// still owns its exit status: an unwaited child stays a zombie for the
/// daemon's whole life.
fn start_independent_worker(
    worker: &mut Command,
) -> io::Result<(u32, std::thread::JoinHandle<()>)> {
    crate::process_env::mark_independent(worker);
    #[cfg(unix)]
    unsafe {
        worker.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = worker.spawn()?;
    Ok((child.id(), crate::reaper::reap_detached(child)))
}

struct SpawnTaskContext {
    dir: PathBuf,
    record: crate::tasks::TaskRecord,
}

fn resolve_spawn_task(cwd: &Path, task_id: Option<&str>) -> Result<Option<SpawnTaskContext>> {
    let Some(task_id) = task_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    // the read path: `locate_for_cwd` reconciles every ref of the lane first, and
    // a fresh launch process has no parsed-object cache, so on a large checkout
    // that held a launch silent for minutes (t-mvhlmmwt-1kjg0). the claim
    // below is published under the writer lock either way.
    let (dir, resolved_id) = crate::tasks::locate_for_read(cwd, task_id)
        .with_context(|| format!("resolve task `{task_id}` for spawn cwd {}", cwd.display()))?;
    let record = crate::tasks::load_record_for_read(&dir, &resolved_id)
        .with_context(|| format!("load task `{task_id}` from {}", dir.display()))?;
    Ok(Some(SpawnTaskContext { dir, record }))
}

// the handoff repeats the holder check under the task writer lock. the local
// record can predate the holder's release (lane mirrors refresh on a
// minute-scale interval), so a refusal is confirmed against origin first: a
// stale observation must never turn a released task into a 422.
fn refuse_held_spawn_task(task: Option<&SpawnTaskContext>) -> Result<()> {
    let Some(task) = task else {
        return Ok(());
    };
    if crate::tasks::foreign_holder(&task.record, "", None).is_none() {
        return Ok(());
    }
    let current = crate::tasks::load_record_fresh(&task.dir, &task.record.id)?;
    if let Some(holder) = crate::tasks::foreign_holder(&current, "", None) {
        bail!(
            "task `{id}` is claimed by {holder}; ask it to release (tm task update {id} --release) or spawn without --task",
            id = current.id,
        );
    }
    Ok(())
}

/// Who to name in the first prompt's assignment frame: the parent session when
/// this worker was adopted into a tree, else the session that issued the
/// spawn, else the human operator at a terminal.
fn spawner_label(parent_id: Option<&str>, spawner_id: Option<&str>) -> String {
    let id = parent_id
        .filter(|id| !id.is_empty())
        .or_else(|| spawner_id.filter(|id| !id.is_empty()));
    match id {
        Some(id) => match session::load_record(id) {
            Ok(record) => match record.slug.filter(|slug| !slug.is_empty()) {
                Some(slug) => format!("session `{id}` (`{slug}`)"),
                None => format!("session `{id}`"),
            },
            Err(_) => format!("session `{id}`"),
        },
        None => "a human operator (local `tm run`)".to_string(),
    }
}

/// the task the spawner can see, for publication before a peer preview or
/// carrying its record with a remote spawn. reads
/// the spawn cwd's lanes first, then the spawner's own shell lanes; `None`
/// when the spawner cannot see the task either, leaving the peer to resolve
/// it in its own lane (peer-only tasks keep working).
fn spawner_visible_task(cwd: &Path, task_id: &str) -> Option<SpawnTaskContext> {
    let mut dirs = crate::tasks::cached_lookup_dirs_for_cwd(cwd);
    if let Ok(here) = std::env::current_dir() {
        dirs.extend(crate::tasks::cached_lookup_dirs_for_cwd(&here));
    }
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    for dir in &dirs {
        if let Some((_, record)) =
            crate::tasks::load_visible_record(std::slice::from_ref(dir), task_id)
        {
            return Some(SpawnTaskContext {
                dir: dir.clone(),
                record,
            });
        }
    }
    None
}

/// Make the task for a federated spawn visible in this machine's lane. When
/// the lane already holds the task, that record wins; otherwise the spawner's
/// copy (carried in the spawn) is written through the normal record path, so
/// the claim below and later `task show` work, and lane sync pushes the ref.
pub(crate) fn ensure_spawn_task_visible(cwd: &Path, task_id: &str, record_str: &str) -> Result<()> {
    let task_id = task_id.trim();
    if task_id.is_empty() {
        return Ok(());
    }
    // local knowledge only: reconciling the lane or fetching an absent task
    // here ran before the launch could start, and the carried record is the
    // spawner's own copy of what a fetch would find.
    // the lanes the next `resolve_spawn_task` searches count too: a configured
    // project that already holds the id would otherwise gain a second copy here.
    if crate::tasks::held_in_known_lanes(cwd, task_id)? {
        return Ok(());
    }
    let dir = crate::tasks::project_dir_for_write(cwd)?;
    let record = crate::tasks::parse(record_str).context("parse spawner's task record")?;
    if record.id != task_id {
        bail!("spawn carried task `{}` for `--task {task_id}`", record.id);
    }
    crate::tasks::write_record(&dir, &record)?;
    Ok(())
}

/// True when the first turn must arrive as typed, with no assignment framing:
/// a runner-less inline command, or any shell (it would execute the prose).
fn launch_takes_verbatim_prompt(command: &[String], runnerless: bool) -> bool {
    runnerless || crate::harness::Harness::detect(command) == crate::harness::Harness::Shell
}

/// a waited runnerless inline command captures its pty output verbatim: the
/// kernel's ONLCR translation duplicates carriage returns under concurrent
/// load, and only a translation-free capture is byte-exact (t-mv8o8s6w-21ut0).
/// interactive shells (`tm run`) never wait, so they keep cooked output for
/// attached display; agent runs always resolve a runner, agent, or group.
pub(crate) fn raw_pty_output_for(request: &SpawnRequest) -> bool {
    request.wait
        && request.who.is_empty()
        && request.runner.is_none()
        && request.agent.is_none()
        && request.group.is_none()
        && !request.command.is_empty()
}

fn launch_lane_task(
    cwd: &Path,
    request: &SpawnRequest,
    task: Option<&SpawnTaskContext>,
    configured: Option<&str>,
    predecessor: Option<&str>,
    carried_lane: Option<&str>,
) -> Option<String> {
    if let Some(task) = task
        && crate::task_slots::is_open_lane(&task.dir, &task.record)
    {
        return Some(task.record.id.clone());
    }
    if let Some(lane) = configured {
        return Some(lane.to_owned());
    }
    if task.is_some() {
        return None;
    }
    if let Some(id) = request.adopt_session_id.as_deref().or(predecessor) {
        return carried_lane
            .map(str::to_owned)
            .or_else(|| recorded_lane_task(&session::load_record_readonly(id).ok()?))
            .and_then(|lane| resolve_spawn_task(cwd, Some(&lane)).ok().flatten())
            .filter(|context| !context.record.status.is_terminal())
            .map(|context| context.record.id);
    }
    let slug = request
        .slug
        .as_deref()
        .and_then(crate::title::slugify_explicit);
    if slug.is_none() && request.agent.is_none() {
        return None;
    }
    crate::task_slots::lane_for_launch(cwd, "", slug.as_deref(), request.agent.as_deref())
}

pub(crate) fn recorded_lane_task(record: &session::SessionRecord) -> Option<String> {
    record
        .launch_receipt
        .as_ref()
        .and_then(|receipt| receipt.lane_task.clone())
        // a per-session inbox override routes notices without assigning the lane.
        .or_else(|| crate::delivery::agent_inbox(record).ok().flatten()?.task)
        .or_else(|| {
            crate::task_slots::lane_for_launch(
                crate::session::config_resolution_cwd(record),
                &record.id,
                record.slug.as_deref(),
                record.agent.as_deref(),
            )
        })
}

fn compose_launch_prompts(
    base_intro: Option<&str>,
    task_context: Option<&SpawnTaskContext>,
    spawner: &str,
    launch: Option<&SpawnRequest>,
    verbatim_intro: Option<Option<&str>>,
) -> Result<(Option<String>, Option<String>)> {
    #[derive(serde::Serialize)]
    struct TaskSummary<'a> {
        id: &'a str,
        title: &'a str,
        status: &'a str,
        priority: Option<u8>,
        labels: &'a [String],
        body: &'a str,
    }
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Input<'a> {
        mode: &'static str,
        base_intro: Option<&'a str>,
        task: Option<TaskSummary<'a>>,
        spawner: &'a str,
        runner: Option<&'a str>,
        harness: Option<&'a str>,
        model: Option<&'a str>,
        verbatim_intro: bool,
        first_prompt: Option<&'a str>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Output {
        assignment: Option<String>,
        intro: Option<String>,
        first_prompt: Option<String>,
    }

    let trimmed_base = base_intro.map(str::trim).filter(|base| !base.is_empty());
    let first_prompt = verbatim_intro.flatten();
    let has_assignment = trimmed_base.is_some() || task_context.is_some();
    if !has_assignment && first_prompt.is_none() {
        return Ok((None, None));
    }
    let task = task_context.map(|ctx| TaskSummary {
        id: &ctx.record.id,
        title: &ctx.record.title,
        status: ctx.record.status.as_str(),
        priority: ctx.record.priority,
        labels: &ctx.record.labels,
        body: &ctx.record.body,
    });
    let harness = launch.map(|launch| crate::harness::Harness::detect(&launch.command));
    let model = launch.and_then(|launch| crate::launch_plan::model_from_command(&launch.command));
    let input = Input {
        mode: "both",
        base_intro: trimmed_base,
        task,
        spawner,
        runner: launch.and_then(|launch| launch.runner.as_deref()),
        harness: harness.map(crate::harness::Harness::as_str),
        model: model.as_deref(),
        verbatim_intro: verbatim_intro.is_some(),
        first_prompt,
    };
    let out: Output = crate::tree::decide(
        "launch-prompt",
        &serde_json::json!({}),
        &input,
        std::time::Duration::from_secs(10),
    )
    .context("compose the launch prompt")?;
    if has_assignment
        && [out.assignment.as_deref(), out.intro.as_deref()]
            .into_iter()
            .any(|text| text.map(str::trim).is_none_or(str::is_empty))
    {
        anyhow::bail!(
            "session/launch-prompt.ts returned an empty assignment or intro for a non-empty launch"
        );
    }
    let intro = if verbatim_intro.is_some() {
        out.first_prompt.or_else(|| first_prompt.map(str::to_owned))
    } else {
        out.intro
    };
    Ok((out.assignment, intro))
}

fn fold_intro_into_inline_claude_print_prompt(command: &mut [String], intro: &str) -> bool {
    if crate::harness::Harness::detect(command) != crate::harness::Harness::Claude {
        return false;
    }
    let intro = intro.trim();
    if intro.is_empty() {
        return false;
    }
    let mut idx = 1;
    while idx < command.len() {
        let arg = command[idx].as_str();
        if let Some(prompt) = arg.strip_prefix("--print=") {
            command[idx] = format!("--print={intro}\n\n{}", prompt.trim_start());
            return true;
        }
        if matches!(arg, "-p" | "--print")
            && let Some(prompt) = command.get_mut(idx + 1)
            && !prompt.starts_with('-')
        {
            *prompt = format!("{intro}\n\n{}", prompt.trim_start());
            return true;
        }
        idx += 1;
    }
    false
}

fn apply_durable_agent_instructions(
    command: &mut Vec<String>,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    let Some(path) = env
        .get(AGENT_INSTRUCTIONS_FILE_ENV)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    else {
        return Ok(());
    };
    match crate::harness::Harness::detect(command) {
        crate::harness::Harness::Claude => {
            let instruction_path = path.to_string_lossy().to_string();
            if !command
                .windows(2)
                .any(|pair| pair[0] == "--append-system-prompt-file" && pair[1] == instruction_path)
            {
                let insert_at = command.len().min(1);
                command.splice(
                    insert_at..insert_at,
                    ["--append-system-prompt-file".to_string(), instruction_path],
                );
            }
        }
        crate::harness::Harness::Codex => {
            let instructions = fs::read_to_string(&path)
                .with_context(|| format!("read agent instruction file {}", path.display()))?;
            let value = format!(
                "developer_instructions={}",
                serde_json::to_string(&format!(
                    "{CODEX_AGENT_INSTRUCTIONS_MARKER}{}",
                    instructions.trim()
                ))?
            );
            let mut replaced = false;
            for index in 0..command.len().saturating_sub(1) {
                if matches!(command[index].as_str(), "-c" | "--config")
                    && command[index + 1]
                        .starts_with("developer_instructions=\"[tm agent instructions]")
                {
                    command[index + 1] = value.clone();
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                let insert_at = command.len().min(1);
                command.splice(insert_at..insert_at, ["-c".to_string(), value]);
            }
        }
        crate::harness::Harness::Agy => {
            if let Some(dir) = path.parent() {
                let dir = dir.to_string_lossy().to_string();
                if !command
                    .windows(2)
                    .any(|pair| pair[0] == "--add-dir" && pair[1] == dir)
                {
                    let insert_at = command.len().min(1);
                    command.splice(insert_at..insert_at, ["--add-dir".to_string(), dir]);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// the role file a harness auto-loads from a state workspace, and the sidecar
/// recording the bytes Team Machine wrote there.
const STATE_WORKSPACE_ROLE_FILE: &str = "AGENTS.md";
const STATE_WORKSPACE_ROLE_MARKER: &str = "AGENTS.md.team-machine";

/// agy has no system-prompt flag and reads its role from the state workspace;
/// every other harness receives the role through the launch. A role file an
/// earlier agy launch wrote is therefore loaded as a second, older role after
/// a runner change. Retire exactly the bytes this launch would have written
/// (or the bytes the sidecar records), and leave every other file alone: a
/// hand-written workspace instruction stays where its author put it.
fn sync_state_workspace_role(
    workspace: &Path,
    role: &str,
    harness: crate::harness::Harness,
) -> Result<()> {
    let path = workspace.join(STATE_WORKSPACE_ROLE_FILE);
    let marker = workspace.join(STATE_WORKSPACE_ROLE_MARKER);
    let existing = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read state workspace role {}", path.display()));
        }
    };
    let recorded = match fs::read_to_string(&marker) {
        Ok(text) => Some(text.trim().to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read state workspace role marker {}", marker.display()));
        }
    };
    let generated_by_team_machine = existing.as_deref().is_some_and(|bytes| {
        recorded.as_deref() == Some(crate::federation::sha256_hex(bytes).as_str())
            || bytes == role.as_bytes()
    });
    if harness == crate::harness::Harness::Agy {
        if existing
            .as_deref()
            .is_some_and(|bytes| bytes != role.as_bytes())
            && !generated_by_team_machine
        {
            bail!(
                "refusing to overwrite user-authored {}; move it aside so the agy launch can write the agent role",
                path.display()
            );
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temporary = workspace.join(format!(
            ".{STATE_WORKSPACE_ROLE_FILE}.{}.{stamp}.tmp",
            std::process::id()
        ));
        fs::write(&temporary, role)
            .with_context(|| format!("write state workspace role {}", temporary.display()))?;
        fs::rename(&temporary, &path)
            .with_context(|| format!("install state workspace role {}", path.display()))?;
        fs::write(
            &marker,
            format!("{}\n", crate::federation::sha256_hex(role.as_bytes())),
        )
        .with_context(|| format!("record state workspace role marker {}", marker.display()))?;
        return Ok(());
    }
    if generated_by_team_machine {
        fs::remove_file(&path)
            .with_context(|| format!("retire state workspace role {}", path.display()))?;
        match fs::remove_file(&marker) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("retire state workspace role marker {}", marker.display())
                });
            }
        }
    } else if existing.is_some() {
        tracing::warn!(
            path = %path.display(),
            "state workspace role was not written by Team Machine and loads beside the current instructions"
        );
    }
    Ok(())
}

/// Dispatch a spawn request through the daemon so local workers always inherit
/// its clean launch environment instead of the caller's shell, SSH, or sandbox
/// context. Remote spawns route through the same daemon's federation path.
/// Returns the new session id without writing to stdout.
pub fn spawn_one(request: &SpawnRequest) -> Result<String> {
    spawn_one_until(
        request,
        request.wait.then_some(request.wait_timeout).flatten(),
    )
}

/// `deadline` is the caller's own bound on the whole launch, including a wait
/// for a restarting daemon. The request's `wait_timeout` only bounds one
/// acknowledgement, so a retry after the restart gets a fresh one.
fn spawn_one_until(request: &SpawnRequest, deadline: Option<Duration>) -> Result<String> {
    let started = Instant::now();
    let mut request = request.clone();
    request
        .launch_token
        .get_or_insert_with(crate::session::mint_launch_token);
    let mut first = true;
    super::federated::retry_launch_after_restart(request.machine.as_deref(), deadline, || {
        let mut attempt = request.clone();
        if !std::mem::take(&mut first)
            && let Some(deadline) = deadline
        {
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(no_launch_submitted_error(anyhow::anyhow!(
                    "launch deadline expired while the daemon restarted; nothing was started"
                )));
            }
            attempt.wait_timeout = Some(remaining);
        }
        spawn_one_on_daemon(&attempt)
    })
}

fn spawn_one_on_daemon(request: &SpawnRequest) -> Result<String> {
    match &request.machine {
        Some(machine_id) if is_local_machine(machine_id) => spawn_local_daemon(request),
        Some(machine_id) => spawn_remote(machine_id, request),
        None => spawn_local_daemon(request),
    }
}

/// a waiting exec to a peer the fleet view lists offline refuses up front: the
/// launch would only time out and leave an unconfirmed token to settle.
fn refuse_offline_exec_peer(request: &SpawnRequest, started: Instant) -> Result<()> {
    let Some(machine) = request.machine.as_deref() else {
        return Ok(());
    };
    if !request.is_raw_command() || !request.wait || is_local_machine(machine) {
        return Ok(());
    }
    let timeout = prelaunch_budget(request, started, "machine liveness")?;
    let client = super::federated::DaemonClient::load_fleet_for_spawn(timeout)?;
    let machines = loop {
        let timeout = prelaunch_budget(request, started, "daemon restart")?;
        let machines = super::list::known_machines_with_timeout(&client, timeout)?;
        if !machines
            .iter()
            .any(|row| row.machine_id == machine && row.restarting)
        {
            break machines;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // a peer whose link dropped within the last minute, or every peer of a
    // coordinator that just restarted, is reconnecting; the coordinator waits
    // for it itself in that window.
    let coordinator_settled = || -> Result<bool> {
        let timeout = prelaunch_budget(request, started, "machine liveness")?;
        Ok(match timeout {
            Some(timeout) => {
                client.get_json_with_timeout::<serde_json::Value>("/api/version", timeout)
            }
            None => client.get_json::<serde_json::Value>("/api/version"),
        }
        .ok()
        .and_then(|version| version["uptime_ms"].as_u64())
        .is_some_and(|uptime| uptime >= crate::serve::PEER_RECENT_DROP_MS))
    };
    if let Some(row) = machines.iter().find(|row| row.machine_id == machine)
        && !row.online
        && crate::session::now_ms().saturating_sub(row.last_seen_ms)
            >= crate::serve::PEER_RECENT_DROP_MS
        && coordinator_settled()?
    {
        bail!(
            "--machine {} is offline in the fleet view; no launch was submitted. retry when it is back",
            row.label
        );
    }
    Ok(())
}

fn is_local_machine(reference: &str) -> bool {
    crate::machine::Machine::load_or_init().is_ok_and(|machine| {
        reference.eq_ignore_ascii_case(machine.id())
            || reference.eq_ignore_ascii_case(&machine.current_label())
    })
}

/// A brief an operator piped or redirected into a launch that never reads it.
///
/// `tm run` takes its first prompt from `--prompt`/`--task`, so bytes waiting on
/// stdin are a task nobody receives: the harness boots to an empty input and the
/// worker idles there until someone notices. Returns a one-line preview of what
/// is waiting so the refusal can quote it back (empty for a pipe, which cannot
/// be peeked).
///
/// Only data that is already there counts. A terminal, `/dev/null`, and the
/// empty pipe a harness hands its children all read as nothing waiting, so an
/// ordinary scripted launch is untouched. Nothing is consumed: the stdin a
/// `while read` spawn loop shares with `tm run` still holds its next lines.
#[cfg(unix)]
fn waiting_stdin_preview(fd: std::os::fd::BorrowedFd<'_>) -> Option<String> {
    use std::os::fd::AsRawFd;

    let raw = fd.as_raw_fd();
    if unsafe { libc::isatty(raw) } == 1 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(raw, info.as_mut_ptr()) } != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    match info.st_mode & libc::S_IFMT {
        // `tm run < brief.md`: everything past the current offset is unread,
        // and pread leaves that offset where it is.
        libc::S_IFREG => {
            let offset = unsafe { libc::lseek(raw, 0, libc::SEEK_CUR) };
            if offset < 0 || offset >= info.st_size {
                return None;
            }
            let mut buffer = [0u8; 256];
            let read =
                unsafe { libc::pread(raw, buffer.as_mut_ptr().cast(), buffer.len(), offset) };
            Some(one_line_preview(&String::from_utf8_lossy(
                &buffer[..read.max(0) as usize],
            )))
        }
        // `cat brief.md | tm run`: a writer that has not written yet looks the
        // same as one that never will, so give the pipe a moment and treat
        // silence as nothing waiting. POLLIN is also set at end of file, so the
        // byte count, not the poll, decides.
        libc::S_IFIFO | libc::S_IFSOCK => {
            let mut poll = libc::pollfd {
                fd: raw,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut poll, 1, 100) } <= 0 {
                return None;
            }
            let mut waiting: libc::c_int = 0;
            if unsafe { libc::ioctl(raw, libc::FIONREAD, &mut waiting) } != 0 || waiting <= 0 {
                return None;
            }
            Some(String::new())
        }
        // a character device here is a terminal or /dev/null; neither is a brief.
        _ => None,
    }
}

/// The first non-empty line of a prompt or brief, short enough to sit on one
/// line of a refusal or a launch plan.
fn one_line_preview(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let preview: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        format!("{preview}...")
    } else {
        preview
    }
}

#[cfg(not(unix))]
fn waiting_stdin_preview(_fd: std::os::fd::BorrowedFd<'_>) -> Option<String> {
    None
}

/// Refuse a launch whose brief was piped instead of passed. Silently dropping
/// it costs a worker its whole task: two Codex sessions once sat on an
/// untouched boot screen for the better part of an hour because
/// `tm run <runner> --cwd <dir> < brief.md` launched them with nothing to do.
fn refuse_piped_brief() -> Result<()> {
    use std::os::fd::AsFd;

    let Some(preview) = waiting_stdin_preview(std::io::stdin().as_fd()) else {
        return Ok(());
    };
    let quoted = if preview.is_empty() {
        String::new()
    } else {
        format!(" (it starts `{preview}`)")
    };
    bail!(
        "tm run does not read stdin, and there is text waiting on it{quoted}. \
         Launching now would start a worker with no brief.\n\n\
         Pass the first prompt instead:\n  \
         tm run --group lg --slug <slug> --prompt \"$(cat brief.md)\"\n\
         or launch first and deliver after:\n  \
         rid=$(tm run --group lg --slug <slug> --quiet) && tm send \"$rid\" --stdin < brief.md\n\n\
         If that stdin is not a brief, redirect it away: tm run ... < /dev/null"
    )
}

/// Largest piped caller stdin an exec delivers as its command's stdin: large
/// enough for heredoc scripts, small enough to ride the spawn bodies without
/// crowding the 4 MiB spawn budget.
pub(crate) const MAX_EXEC_STDIN_BYTES: usize = 1024 * 1024;

/// Read piped caller stdin for `tm exec`, which consumes it fully as the
/// command's stdin (like `ssh host cmd < file`). Returns the raw bytes, or
/// none when nothing waits (a closed or empty input keeps the EOF path).
/// Only call when stdin is not a terminal: a terminal caller keeps the
/// interactive pty untouched. Reads to EOF with a hard cap; over-cap input
/// refuses loudly instead of truncating. A closed stdin reads as empty, the
/// same as today's `/dev/null` prefix path. Any other read failure refuses
/// loudly before anything launches: running the command with empty input
/// when the caller piped something in would do the opposite of what was
/// asked, including when the failure lands after partial input.
///
/// The command cannot start before its input ends, so the read shares the
/// exec deadline: a stdin left open and never closed (an agent shell's
/// background socket) refuses at the deadline instead of hanging forever.
///
/// Unless `wait_for_eof` (`tm exec --stdin`), a pipe or socket that shows
/// neither data nor EOF within a short grace is treated as carrying no input,
/// loudly: some callers inherit a pipe nobody writes to. The command cannot
/// stream stdin after launch because the input rides the spawn body.
pub(crate) fn capture_exec_stdin(
    deadline: Duration,
    wait_for_eof: bool,
) -> Result<Option<Vec<u8>>> {
    if !wait_for_eof && !exec_stdin_has_input() {
        eprintln!(
            "tm run: stdin is an open pipe or socket with no data or EOF after {}s, so the \
             command runs with empty input; pass --stdin to wait for it to close",
            EXEC_STDIN_FIRST_BYTE_GRACE_MS / 1000
        );
        return Ok(None);
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(capture_exec_stdin_from(std::io::stdin().lock()));
    });
    receiver.recv_timeout(deadline).unwrap_or_else(|_| {
        bail!(
            "tm run stdin stayed open for {} without closing, so the command never started; \
             pass </dev/null when there is no input to send",
            crate::commands::format_age(deadline.as_millis() as u64)
        )
    })
}

/// How long a pipe or socket stdin may stay silent before exec treats it as
/// carrying no input. An agent shell leaves fd 0 as an open pipe nobody writes
/// to; a real producer (`cat file | tm exec`) has data or EOF almost at once.
const EXEC_STDIN_FIRST_BYTE_GRACE_MS: libc::c_int = 2000;

/// False when stdin is a pipe or socket that shows neither data nor EOF within
/// the grace window. POLLIN and POLLHUP both count as activity, so a producer
/// that wrote or closed is read to EOF as before; files and other devices
/// always read.
#[cfg(unix)]
fn exec_stdin_has_input() -> bool {
    use std::os::fd::AsRawFd;

    let raw = std::io::stdin().as_raw_fd();
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(raw, &mut stat) } != 0
        || !matches!(stat.st_mode & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK)
    {
        return true;
    }
    let mut poll = libc::pollfd {
        fd: raw,
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut poll, 1, EXEC_STDIN_FIRST_BYTE_GRACE_MS) != 0 }
}

#[cfg(not(unix))]
fn exec_stdin_has_input() -> bool {
    true
}

/// How long an exec runs when `--timeout` is not given.
pub(crate) const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(45 * 60);

/// True for the read error a deliberately closed stdin produces: closing
/// fd 0 means empty input, while every other read failure must refuse.
fn closed_stdin(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::EBADF)
}

/// Read piped caller stdin from an injected source: the test seam for
/// [`capture_exec_stdin`], so read failures are reproducible without
/// sabotaging the test process's own fd 0.
pub(crate) fn capture_exec_stdin_from<R: std::io::Read>(source: R) -> Result<Option<Vec<u8>>> {
    use std::io::Read;

    let mut bytes = Vec::new();
    match source
        .take((MAX_EXEC_STDIN_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
    {
        Ok(_) => {}
        // a closed stdin still reads as empty input; anything else,
        // including a failure after partial input, refuses payload-free.
        Err(error) if closed_stdin(&error) && bytes.is_empty() => return Ok(None),
        Err(error) => {
            return Err(error)
                .context("read tm run stdin: refusing rather than running with empty input");
        }
    }
    if bytes.len() > MAX_EXEC_STDIN_BYTES {
        bail!("tm run stdin exceeds 1 MiB; pipe less input or stage it on the target first");
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some(bytes))
}

/// Owns a staged exec-stdin payload file from staging until the launched
/// wrapper hands off to the target shell. Every early `?` exit drops the
/// guard and removes the payload, so a launch that never starts leaves no
/// litter; a successful handoff disarms the guard and the shell unlinks the
/// file after opening it as fd 0. Removing an already-unlinked path (a
/// wrapper that started its shell anyway) is a harmless no-op.
struct StagedExecStdin(Option<PathBuf>);

impl StagedExecStdin {
    /// The wrapper announced its session: the target shell now owns the
    /// unlink-after-open, so the guard must not remove the payload.
    fn handoff(&mut self) {
        self.0 = None;
    }
}

impl Drop for StagedExecStdin {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Stage an exec stdin payload on the launching machine and point the
/// command's shell at it. Writes the bytes to a uniquely-named `0600` temp
/// file and prefixes the `sh -c` script with a redirect of fd 0 from it, so
/// the command reads exact bytes with a real EOF and fd 0 is not a terminal.
/// The payload is generated-path only (never caller text), so the script
/// prefix cannot interpolate caller input. Returns the staged path: the
/// shell unlinks it after opening, so a started command leaves no litter;
/// a spawn that fails before starting removes it on the error path. Refuses
/// before launching when the payload is undecodable, over cap, or the
/// command is not the expected `sh -c` shape: running without the input
/// would silently do the wrong thing.
pub(crate) fn stage_exec_stdin(launch_request: &mut SpawnRequest) -> Result<Option<PathBuf>> {
    let Some(payload) = launch_request.stdin_b64.as_deref() else {
        return Ok(None);
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .context("decode exec stdin payload")?;
    if bytes.len() > MAX_EXEC_STDIN_BYTES {
        bail!("exec stdin payload exceeds 1 MiB");
    }
    if bytes.is_empty() {
        launch_request.stdin_b64 = None;
        return Ok(None);
    }
    let sh_c_script = launch_request.command.len() == 3
        && launch_request
            .command
            .get(1)
            .is_some_and(|flag| flag == "-c")
        && launch_request.command.get(2).is_some();
    if !sh_c_script {
        bail!("exec stdin payload needs an `sh -c` command");
    }
    let path =
        std::env::temp_dir().join(format!("tm-exec-stdin-{:016x}.bin", rand::random::<u64>()));
    let stage = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(&bytes));
    if let Err(error) = stage {
        let _ = fs::remove_file(&path);
        return Err(error).with_context(|| format!("stage exec stdin {}", path.display()));
    }
    let Some(script) = launch_request.command.get_mut(2) else {
        let _ = fs::remove_file(&path);
        bail!("exec stdin payload needs an `sh -c` command");
    };
    script.insert_str(
        0,
        &format!(
            "exec < '{}' || exit 74; rm -f '{}'; ",
            path.display(),
            path.display()
        ),
    );
    Ok(Some(path))
}

/// The explicit `--machine` that placement must still validate. A human's
/// explicit machine is a deliberate choice (a device-dependent test, say) and
/// stays untouched. An agent's is checked against the idle floor and session
/// cap like any placement. The launcher decides this, never parent linkage: a
/// coordinator launches detached, and keying on the parent let its
/// `--machine` pile sessions onto a machine past its cap.
fn explicit_machine_to_validate(request: &SpawnRequest) -> Option<String> {
    request.spawner_id.as_ref().and(request.machine.clone())
}

/// A shorthand typed at a terminal with no brief attaches. A prompt, `--quiet`,
/// `--wait`, or a launch from inside an agent stays detached and prints the id.
fn launch_attaches_immediately(request: &SpawnRequest) -> bool {
    launch_wants_attach(
        request.quiet,
        request.json,
        request.wait,
        request.prompt_override.is_some(),
        request.task.is_some(),
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        caller_is_agent(),
    )
}

fn launch_wants_attach(
    quiet: bool,
    json: bool,
    wait: bool,
    has_prompt: bool,
    has_task: bool,
    interactive: bool,
    caller_is_agent: bool,
) -> bool {
    interactive && !quiet && !json && !wait && !has_prompt && !has_task && !caller_is_agent
}

/// Minimal machine-readable receipt for a detached real launch under
/// `--json`: the new session id plus the already-resolved machine identity.
/// It carries no prompt, env, or account data. `--wait` and attach return
/// before the detached receipt, so `--json` with either keeps its existing
/// behavior; `--json` with `--quiet` renders this receipt (it still carries
/// the id), while bare `--quiet` keeps the plain id line.
/// One placement candidate whose confirmed startup failure moved the launch
/// to the next machine. Reported in the final receipt, never hidden.
#[derive(Debug, Clone, serde::Serialize)]
struct FailedPlacementAttempt {
    machine: String,
    reason: String,
}

#[derive(serde::Serialize)]
struct SpawnReceipt {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slug: Option<String>,
    /// where the session's shell runs: its execution target's host, absent for
    /// a shell on the session machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    shell: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    failed_machines: Vec<FailedPlacementAttempt>,
}

/// Render a detached launch result: structured JSON when requested, else the
/// human pending line. Pure so the receipt shape is unit-testable without
/// spawning.
fn render_pending_receipt(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    json: bool,
    request: &SpawnRequest,
) -> String {
    // the slug and requested shell come from this request; the target may
    // still settle the shell differently.
    let slug = request.slug.as_deref();
    let shell = request.execution_target.as_deref();
    if json {
        let mut value = serde_json::to_value(receipt).unwrap_or_default();
        if let Some(object) = value.as_object_mut() {
            if let Some(slug) = slug {
                object.insert("slug".into(), slug.into());
            }
            if let Some(shell) = shell {
                object.insert("shell".into(), shell.into());
            }
        }
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| receipt.to_string())
    } else {
        let mut line = format!("{} {receipt}", crate::diag::MESSAGE_PREFIX);
        if let Some(slug) = slug {
            line.push_str(&format!("; slug `{slug}`"));
        }
        if let Some(shell) = shell {
            line.push_str(&format!("; shell on {shell}"));
        }
        line
    }
}

/// What the started session's record says about it, for the receipt. The
/// request's own slug and shell stand in when the record cannot be read.
#[derive(Default)]
struct StartedDetails {
    runner: Option<String>,
    slug: Option<String>,
    shell: Option<String>,
    /// placement chose the shell; the caller named no execution target.
    placed_shell: bool,
}

/// The host an execution target binding runs the shell on, else its id.
fn binding_shell(binding: &serde_json::Value) -> Option<String> {
    binding["state"]["host"]
        .as_str()
        .or_else(|| binding["id"].as_str())
        .map(str::to_string)
}

fn started_details(
    id: &str,
    machine: Option<&str>,
    request: &SpawnRequest,
    caller_shell: bool,
) -> StartedDetails {
    let fallback = StartedDetails {
        runner: None,
        slug: request.slug.clone(),
        shell: request.execution_target.clone(),
        placed_shell: false,
    };
    let local = machine.is_none_or(is_local_machine);
    let record = if local {
        crate::session::load_record(id)
            .ok()
            .and_then(|record| serde_json::to_value(record).ok())
    } else {
        super::federated::DaemonClient::load_for_session(id)
            .ok()
            .and_then(|client| {
                super::federated::get_session_view_with_client_and_timeout(
                    &client,
                    id,
                    machine,
                    Duration::from_secs(2),
                )
                .ok()
            })
    };
    let Some(record) = record else {
        return fallback;
    };
    let runner = record["runner"].as_str().map(|runner| {
        std::iter::once(runner)
            .chain(record["runner_options"]["model"].as_str())
            .chain(record["runner_options"]["effort"].as_str())
            .collect::<Vec<_>>()
            .join(", ")
    });
    StartedDetails {
        runner,
        slug: record["slug"]
            .as_str()
            .map(str::to_string)
            .or(fallback.slug),
        shell: if record["execution_target"].is_object() {
            binding_shell(&record["execution_target"])
        } else {
            None
        },
        placed_shell: !caller_shell,
    }
}

/// The `--json` receipt, the plain id for `--quiet`, else the human
/// `started` line naming the session, machine, slug and shell.
fn render_detached_receipt(
    id: &str,
    machine: Option<&str>,
    details: &StartedDetails,
    json: bool,
    quiet: bool,
    failures: &[FailedPlacementAttempt],
) -> String {
    if json {
        let receipt = SpawnReceipt {
            id: id.to_string(),
            machine: machine.map(str::to_string),
            slug: details.slug.clone(),
            shell: details.shell.clone(),
            failed_machines: failures.to_vec(),
        };
        return serde_json::to_string_pretty(&receipt)
            .unwrap_or_else(|_| format!("{{\"id\":\"{id}\"}}"));
    }
    if quiet {
        return id.to_string();
    }
    let mut line = format!("{} started {id}", crate::diag::MESSAGE_PREFIX);
    if let Some(machine) = machine {
        line.push_str(&format!(" on {machine}"));
    }
    if let Some(runner) = &details.runner {
        line.push_str(&format!(" ({runner})"));
    }
    if let Some(slug) = &details.slug {
        line.push_str(&format!(" as `{slug}`"));
    }
    match &details.shell {
        Some(shell) if details.placed_shell => line.push_str(&format!(
            ", shell on {shell} by placement policy (`--execution-target local` keeps it on the session machine)"
        )),
        Some(shell) => line.push_str(&format!(", shell on {shell}")),
        None => line.push_str(", shell on the session machine"),
    }
    let retried = failures
        .iter()
        .map(|failure| {
            format!(
                "{} failed startup: {}",
                failure.machine,
                one_line_preview(&failure.reason)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if !retried.is_empty() {
        line.push_str(&format!("; retried after {retried}"));
    }
    line
}

/// Attach earlier placement attempts to a terminal spawn error, so an
/// exhausted retry reports every machine it tried, not just the last.
fn with_prior_startup_failures(
    error: anyhow::Error,
    failures: &[FailedPlacementAttempt],
) -> anyhow::Error {
    if failures.is_empty() {
        return error;
    }
    let prior = failures
        .iter()
        .map(|failure| {
            format!(
                "{} failed startup: {}",
                failure.machine,
                one_line_preview(&failure.reason)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    anyhow::anyhow!("{error:#}; earlier placement attempts failed: {prior}")
}

/// True when this process is an agent session or a shell that agent spawned.
/// A human terminal has no `TM_SESSION`. A human `tm` shell's parents are shells.
fn caller_is_agent() -> bool {
    let Some(start) = crate::authorization::current_session() else {
        return false;
    };
    let mut id = start;
    let mut seen = std::collections::BTreeSet::new();
    loop {
        if !seen.insert(id.clone()) {
            return true;
        }
        let Ok(record) = crate::session::load_record(&id) else {
            return true;
        };
        if record.agent.is_some() || record.harness.has_conversation_turns() {
            return true;
        }
        match record.parent_id {
            Some(parent) => id = parent,
            None => return false,
        }
    }
}

/// Format a placed spawn failure for the operator. A definitive refusal
/// names the next-best candidate for a clean retry; a spawn that may still
/// be starting (timeout, lost reply, pending worktree preparation) must
/// never read as refused and must never suggest another machine, since
/// retrying would duplicate the launch (t-mv796ixb-ext0).
fn placement_spawn_error(
    machine: &str,
    decision: &crate::placement::PlacementDecision,
    error: anyhow::Error,
) -> anyhow::Error {
    if is_spawn_in_progress_error(&error) {
        return anyhow::anyhow!("spawn on `{machine}` is still starting: {error:#}");
    }
    let next = decision
        .next_after(machine)
        .map(|candidate| {
            format!(
                "; next-best candidate: {} ({})",
                candidate.label, candidate.machine_id
            )
        })
        .unwrap_or_default();
    anyhow::anyhow!("chosen machine `{machine}` refused the spawn: {error:#}{next}")
}

/// True when a spawn failure leaves the launch outcome unknown: a transport
/// timeout, a gateway error, or a coordinator/daemon verdict that says the
/// target may still be preparing. Such an error must not invite a retry on
/// another machine. A settled failure stays a refusal even when its reason
/// mentions a timeout or a lost reply (t-mv796ixb-ext0).
fn is_spawn_in_progress_error(error: &anyhow::Error) -> bool {
    if settled_spawn_verdict(error) || daemon_refused_launch(error) {
        return false;
    }
    if error.downcast_ref::<reqwest::Error>().is_some() {
        return true;
    }
    if let Some(fleet) = error.downcast_ref::<crate::fleet::FleetError>() {
        use crate::fleet::FleetErrorCode as Code;
        if matches!(
            fleet.code,
            Code::DeadlineExceeded
                | Code::EnqueuedUnacknowledged
                | Code::SidecarUnavailable
                | Code::ZeroDisconnected
                | Code::Internal
                | Code::RouteUnavailable
                | Code::CommandExpired
        ) {
            return true;
        }
    }
    let message = format!("{error:#}").to_ascii_lowercase();
    [
        "still starting",
        "do not relaunch",
        "do not retry",
        "could not be confirmed",
        "reply was lost",
        "unconfirmed",
        "pending",
        "timed out",
        "timeout",
        "deadline exceeded",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

/// The target daemon answered the launch with a definitive 4xx, so nothing
/// started there, whatever words its reason uses (an account named "pending"
/// is still a refusal). A token conflict (409) is not one: the token may
/// already run.
pub(crate) fn daemon_refused_launch(error: &anyhow::Error) -> bool {
    matches!(
        crate::commands::federated::daemon_rejection_status(error),
        Some(400 | 401 | 403 | 404)
    ) || crate::commands::federated::draining_daemon_started_at(error).is_some()
}

/// A settled spawn failure the next candidate may take instead: the target
/// confirmed the launch will never start there (a 422 startup verdict, a
/// session that failed to start, a reconcile that proved nothing runs).
/// Caller-fixable refusals (signed-out accounts, claimed tasks) and unknown
/// outcomes (still starting, gateway timeouts) never qualify: retrying those
/// would fail identically or duplicate the launch (t-mv7r5sq9-1mn60).
fn is_confirmed_startup_failure(error: &anyhow::Error) -> bool {
    if is_spawn_in_progress_error(error) || !settled_spawn_verdict(error) {
        return false;
    }
    let message = format!("{error:#}").to_ascii_lowercase();
    [
        "failed to start",
        "exited while",
        "did not see",
        "without progress in phase",
        "startup",
        "harness",
        "config_directory",
        "directory read made no progress",
        "create managed worktree jail",
        "so a fresh retry is safe",
        "so a retry is safe",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

/// A spawn the target already settled: it failed, it never arrived, or the
/// daemon answered 422. The reason text is not the verdict. "harness startup
/// timed out" and "its reply was lost" appear inside these answers and must
/// not read as a launch that is still running.
fn settled_spawn_verdict(error: &anyhow::Error) -> bool {
    if error.downcast_ref::<LocalLaunchSettled>().is_some() {
        return true;
    }
    if crate::commands::federated::daemon_rejection_status(error) == Some(422) {
        return true;
    }
    let message = format!("{error:#}").to_ascii_lowercase();
    [
        "so a fresh retry is safe",
        "so a retry is safe",
        "failed to start:",
        "exited while it was starting",
        "exited while still starting",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacementRetryKind {
    CarriedFile,
    StartupFailure,
    MachineRefusal,
}

fn is_machine_owned_refusal(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    if message.contains(crate::launch_policy::MACHINE_ADMISSION_REFUSED) {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("cannot estimate worktree checkout") && lower.contains("not a tree object") {
        return true;
    }
    [
        "no checkout of the project",
        "worktree refused",
        "a quiet measurement window is running",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

enum FollowLaunchOutcome {
    Session(String),
    SettledFailure(anyhow::Error),
    SettledAbsent,
    TimedOut,
}

fn follow_unresolved_launch(
    token: &str,
    machine: &str,
    timeout: Duration,
    poll_interval: Duration,
    launched_at: Instant,
    mut check_verdict: impl FnMut(&str, &str, Duration) -> crate::launch_receipt::LaunchVerdict,
) -> FollowLaunchOutcome {
    use crate::launch_receipt::LaunchVerdict;
    let remaining = || timeout.saturating_sub(launched_at.elapsed());
    while !remaining().is_zero() {
        match check_verdict(token, machine, remaining()) {
            LaunchVerdict::Session(id) => return FollowLaunchOutcome::Session(id),
            LaunchVerdict::Failed(error) => {
                return FollowLaunchOutcome::SettledFailure(anyhow::Error::new(
                    LocalLaunchSettled(format!(
                        "remote launch `{token}` on `{machine}` refused: {error}"
                    )),
                ));
            }
            LaunchVerdict::SettledAbsent => return FollowLaunchOutcome::SettledAbsent,
            LaunchVerdict::Pending | LaunchVerdict::Unknown => {
                std::thread::sleep(remaining().min(poll_interval));
            }
        }
    }
    FollowLaunchOutcome::TimedOut
}

/// Classify a spawn error on an auto-placed candidate. Only affirmative
/// machine-owned checkout/worktree/admission refusals (under a settled
/// verdict), confirmed startup failures, carried-file mismatches, and
/// shutting-down daemons fail over; unknown 422s, caller-fixable 422s, and
/// in-progress errors stay terminal.
fn placement_retry_kind(error: &anyhow::Error) -> Option<PlacementRetryKind> {
    if is_spawn_in_progress_error(error) {
        return None;
    }
    let message = format!("{error:#}");
    if message.contains(super::spawn_files::CARRIED_FILE_DIFFERS) {
        return Some(PlacementRetryKind::CarriedFile);
    }
    if is_confirmed_startup_failure(error) {
        return Some(PlacementRetryKind::StartupFailure);
    }
    if crate::commands::federated::daemon_rejection_status(error).is_some()
        && message.contains("daemon is shutting down")
    {
        return Some(PlacementRetryKind::MachineRefusal);
    }
    if settled_spawn_verdict(error) && is_machine_owned_refusal(error) {
        return Some(PlacementRetryKind::MachineRefusal);
    }
    None
}

pub fn run(request: SpawnRequest) -> Result<i32> {
    run_with_receipt(request, false)
}

pub(crate) fn run_peer_exec(request: SpawnRequest) -> Result<i32> {
    run_with_receipt(request, true)
}

fn run_with_receipt(mut request: SpawnRequest, retain_receipt: bool) -> Result<i32> {
    // placement writes its chosen shell into the request; the receipt needs the caller's.
    let caller_shell = request.execution_target.is_some();
    if let Some(directory) = std::env::var_os("TM_EXECUTION_OUTPUT_DIRECTORY") {
        let directory = PathBuf::from(directory);
        anyhow::ensure!(
            directory.is_absolute(),
            "execution output directory must be absolute"
        );
        request.env.insert(
            "TM_EXECUTION_OUTPUT_DIRECTORY".to_string(),
            directory.display().to_string(),
        );
    }
    if request.launch_token.is_none() {
        request.launch_token = crate::execution_receipt::requested_id()?;
    }
    let pinned_launch_token = request.launch_token.is_some();
    if retain_receipt && !pinned_launch_token {
        request.launch_token = Some(crate::session::mint_launch_token());
    }
    request.validate_worktree_options()?;
    // a task launch reports on its task; only a Blocker still mails the parent
    request.finish_notice_muted |= request.task.is_some();
    let launched_at = Instant::now();
    if request.here && request.machine.is_some() {
        bail!("run accepts either --here or --machine, not both");
    }
    // monotonic: daemon-side rebuilds carry the caller's verdict in the
    // field (their own `wait` is always false), so this only ever adds it.
    request.pty_raw_output |= raw_pty_output_for(&request);
    if request.agent.is_none()
        && request.runner.is_none()
        && request.group.is_none()
        && request.who.is_empty()
        && request.command.is_empty()
    {
        if let Some(crate::config_engine::OptionValue::String(model)) = request.options.get("model")
            && let Ok(cwd) = spawn_cwd(&request)
            && let Ok(snapshot) = crate::config_engine::runtime_snapshot(&cwd)
            && let Ok(parsed) = crate::launch_shorthand::resolve_runner_spec(model, &snapshot)
            && let Some(inferred) = parsed.runner
        {
            request.runner = Some(inferred);
            for (k, v) in parsed.options {
                request.options.entry(k).or_insert(v);
            }
        }
        if request.runner.is_none() {
            return print_launch_picker(request.cwd.as_deref(), request.machine.as_deref());
        }
    }
    // with a first prompt passed (directly or via a claimed task), stdin is
    // not where the brief is, and a caller's loop may be reading it. an exec
    // stdin payload is the opposite: the caller already captured stdin as the
    // command's input, so there is no unread brief to refuse.
    if request.prompt_override.is_none() && request.task.is_none() && request.stdin_b64.is_none() {
        refuse_piped_brief()?;
    }
    request.parent_id = spawn_parent_id(
        request.parent_id,
        !spawner_detaches_what_it_launches(),
        implicit_spawn_parent(),
    );
    request.spawner_id = request
        .spawner_id
        .or_else(crate::authorization::current_session);
    // a hostname or alias names a machine as well as its id or label does;
    // placement candidates know only ids and labels.
    if let Some(machine) = request.machine.as_deref() {
        let timeout = prelaunch_budget(&request, launched_at, "machine resolution")
            .map_err(no_launch_submitted_error)?;
        match super::federated::resolve_machine_id_for_spawn(machine, timeout) {
            Ok(Some(resolved)) => request.machine = Some(resolved),
            Ok(None) => {}
            Err(error) if request.wait || request.dry_run => {
                return Err(no_launch_submitted_error(
                    error.context("machine resolution before command admission"),
                ));
            }
            Err(_) => {}
        }
        refuse_offline_exec_peer(&request, launched_at).map_err(no_launch_submitted_error)?;
    }
    let explicit_child_machine = explicit_machine_to_validate(&request);
    let placement = if request.here
        || request.is_raw_command()
        || (request.machine.is_some() && explicit_child_machine.is_none())
    {
        None
    } else {
        let (decision, chosen) =
            place_once(&mut request, explicit_child_machine.as_deref(), launched_at)?;
        place_on(
            &mut request,
            &decision,
            &chosen,
            explicit_child_machine.is_some(),
        );
        Some(decision)
    };
    // Only the chosen local launch uses this machine's agent catalog. A peer
    // resolves its own project overlay and may expose an agent absent here.
    if request.machine.as_deref().is_none_or(is_local_machine) {
        if let Some(agent) = request.agent.as_deref() {
            let cwd = spawn_cwd(&request)?;
            let snapshot = crate::config_engine::runtime_snapshot(&cwd)?;
            snapshot.ensure_agent_usable(agent)?;
            if snapshot.resolve_agent(agent).is_none() {
                bail!(
                    "{}",
                    crate::launch_shorthand::describe_unknown_agent(&snapshot, agent)
                );
            }
            emit_config_warnings(&snapshot);
        } else if let Ok(cwd) = spawn_cwd(&request)
            && let Ok(snapshot) = crate::config_engine::runtime_snapshot(&cwd)
        {
            emit_config_warnings(&snapshot);
        }
    }
    if request.dry_run {
        return dry_run(&request, placement.as_ref());
    }
    // a saved agent's body arrives as system instructions, not a turn: a
    // detached launch with no prompt or task would sit at the welcome screen
    // with nobody to type into it. its body is the job, so start it.
    if request.agent.is_some()
        && request.prompt_override.is_none()
        && request.task.is_none()
        && !request.idle
        && !launch_attaches_immediately(&request)
    {
        request.prompt_override = Some(AGENT_KICKOFF_PROMPT.to_string());
    }
    let mut placement = placement;
    // candidates whose confirmed startup failure moved this launch along.
    // reported in the final receipt and recorded as placement blockers, so a
    // retry never hides the machine it retried from.
    let mut startup_failures: Vec<FailedPlacementAttempt> = Vec::new();
    let mut unreached_retries = 0;
    let id = 'launch: loop {
        let mut attempt = request.clone();
        if request.wait {
            attempt.wait_timeout = prelaunch_budget(&request, launched_at, "command admission")?;
        }
        let result = if explicit_child_machine.is_none() && placement.is_some() {
            spawn_one_on_daemon(&attempt)
        } else {
            let caller_deadline = request
                .wait
                .then_some(request.wait_timeout)
                .flatten()
                .map(|timeout| timeout.saturating_sub(launched_at.elapsed()));
            spawn_one_until(&attempt, caller_deadline)
        };
        let mut error = match result {
            Ok(id) => break Ok(id),
            Err(error) => error,
        };
        if error.downcast_ref::<NoLaunchSubmitted>().is_some() {
            crate::tm_eprintln!("{error:#}");
            return Ok(EXIT_LAUNCH_NOT_STARTED);
        }
        let mut ack_pending = error.downcast_ref::<LaunchAckPending>().is_some();
        let mut pending_receipt = error
            .downcast_ref::<crate::launch_receipt::PendingLaunchReceipt>()
            .cloned();
        let unresolved = error
            .downcast_ref::<LaunchAckPending>()
            .map(|ack| (ack.launch_token.clone(), ack.machine_id.clone()))
            .or_else(|| {
                pending_receipt
                    .as_ref()
                    .map(|receipt| (receipt.launch_token.clone(), receipt.machine.clone()))
            });
        // an acknowledgement deadline is shorter than preparation. keep observing
        // the original token through the detached launch or awaited exec budget.
        let follow_timeout = if request.wait && retain_receipt {
            Some(request.wait_timeout.unwrap_or(DEFAULT_EXEC_TIMEOUT))
        } else if !request.wait && !request.is_raw_command() && !early_worktree_receipt(&request) {
            Some(crate::launch_receipt::SLOT_LAUNCH_DEADLINE)
        } else {
            None
        };
        if let Some(timeout) = follow_timeout
            && let Some((token, machine)) = unresolved
            && !machine.is_empty()
            && !is_local_machine(&machine)
        {
            let poll_interval = if request.wait {
                EXEC_IDLE_POLL_MAX
            } else {
                Duration::from_secs(5)
            };
            match follow_unresolved_launch(
                &token,
                &machine,
                timeout,
                poll_interval,
                launched_at,
                crate::commands::status::launch_verdict_on_target,
            ) {
                FollowLaunchOutcome::Session(id) => {
                    note_launch_resolved(&token, &machine, &id);
                    break 'launch Ok(id);
                }
                FollowLaunchOutcome::SettledFailure(settled) => {
                    error = settled;
                    ack_pending = false;
                    pending_receipt = None;
                }
                FollowLaunchOutcome::SettledAbsent => {
                    crate::tm_eprintln!(
                        "the target `{machine}` fenced launch `{token}` before it started"
                    );
                    return Ok(EXIT_LAUNCH_NOT_STARTED);
                }
                FollowLaunchOutcome::TimedOut => {
                    crate::tm_eprintln!(
                        "launch `{token}` on `{machine}` is unresolved after {timeout:?}. Check the outcome with `tm show {token}`."
                    );
                    return Ok(124);
                }
            }
        }
        if ack_pending {
            crate::tm_eprintln!("{error}");
            return Ok(124);
        }
        // the outcome is unconfirmed whether or not the caller waits, so the
        // exit is the same incomplete status as a lost launch-ack deadline and
        // never 0. bare `--quiet` promises a plain session id on stdout, so the
        // token line goes to stderr and stdout stays empty: a caller capturing
        // `rid=$(tm run --quiet)` must not read the token line as an id.
        if let Some(receipt) = pending_receipt.as_ref() {
            // the session id exists only once the target finishes preparing, so
            // the receipt names the token and the command that resolves it.
            if early_worktree_receipt(&request) && receipt.preparing {
                if request.json {
                    println!("{}", render_pending_receipt(receipt, true, &request));
                } else {
                    println!("{}", receipt.launch_token);
                    eprintln!("{}", render_pending_receipt(receipt, false, &request));
                }
                return Ok(0);
            }
            let rendered = render_pending_receipt(receipt, request.json, &request);
            if request.quiet && !request.json {
                crate::tm_eprintln!("{rendered}");
            } else {
                println!("{rendered}");
            }
            return Ok(124);
        }
        // the target fenced the token as never received: the request was lost
        // on the way there (a coordinator restart or link flap), so nothing
        // ran and the same machine takes a fresh token. a caller-pinned token
        // is fenced for good and stays a failure.
        if !pinned_launch_token
            && unreached_retries < MAX_UNREACHED_LAUNCH_RETRIES
            && format!("{error:#}").contains(crate::serve::SPAWN_NEVER_REACHED)
        {
            unreached_retries += 1;
            if request.launch_token.is_some() {
                request.launch_token = Some(crate::session::mint_launch_token());
            }
            eprintln!(
                "note: the spawn never reached `{}`; resubmitting with a fresh launch token",
                request.machine.as_deref().unwrap_or("the target")
            );
            continue;
        }
        // an automatic placement cannot see what a peer holds. a carried-file
        // refusal happens on the target before anything launches, so the next
        // eligible machine is a clean second choice (t-mv3fu1if: pm's board
        // differed on stowe-64 and the daily pm launch failed). a confirmed
        // startup failure is the same shape: the target settled the launch as
        // never starting there, so the next eligible machine takes it instead
        // (t-mv7r5sq9-1mn60: alpha-24 stalled 20s in `config_directory` and
        // answered 422). an explicit --machine never moves.
        if explicit_child_machine.is_none()
            && let (Some(refused), Some(decision)) = (request.machine.clone(), placement.as_mut())
            && let Some(retry_kind) = placement_retry_kind(&error)
        {
            if let Some(candidate) = decision
                .candidates
                .iter_mut()
                .find(|candidate| candidate.machine_id == refused)
            {
                candidate.eligible = false;
                candidate.reason = format!("{error:#}");
            }
            if retry_kind == PlacementRetryKind::StartupFailure {
                let reason = format!("{error:#}");
                let ttl_ms =
                    crate::placement_blockers::configured_ttl_ms(request.cwd.as_deref());
                if let Err(block_error) =
                    crate::placement_blockers::record(&refused, &reason, ttl_ms)
                {
                    eprintln!(
                        "note: could not record placement blocker for {refused}: {block_error:#}"
                    );
                }
                startup_failures.push(FailedPlacementAttempt {
                    machine: refused.clone(),
                    reason,
                });
            }
            if let Some(next) = decision.next_after(&refused).map(|c| c.machine_id.clone()) {
                match retry_kind {
                    PlacementRetryKind::StartupFailure => eprintln!(
                        "note: {refused} failed startup ({}); placing on {next}",
                        one_line_preview(&format!("{error:#}"))
                    ),
                    PlacementRetryKind::MachineRefusal => eprintln!(
                        "note: {refused} cannot host the launch ({}); placing on {next}",
                        one_line_preview(&format!("{error:#}"))
                    ),
                    PlacementRetryKind::CarriedFile => eprintln!(
                        "note: {refused} holds a different copy of a carried file; placing on {next}"
                    ),
                }
                if !pinned_launch_token && request.launch_token.is_some() {
                    request.launch_token = Some(crate::session::mint_launch_token());
                }
                decision.chosen_machine_id = Some(next.clone());
                place_on(&mut request, decision, &next, false);
                continue;
            }
        }
        break Err(error);
    }
    .map_err(|error| {
        let error = with_prior_startup_failures(error, &startup_failures);
        if let (Some(machine), Some(decision)) = (request.machine.as_deref(), placement.as_ref()) {
            placement_spawn_error(machine, decision, error)
        } else {
            error
        }
    });
    let id = match id {
        Ok(id) => id,
        // the target settled the launch as never starting, so a caller that
        // owns the retry (the build transport) can place it again at once
        // instead of reading a bare failure as an unknown outcome.
        Err(error) if is_confirmed_startup_failure(&error) => {
            crate::tm_eprintln!("{error:#}");
            return Ok(EXIT_LAUNCH_NOT_STARTED);
        }
        Err(error) => return Err(error),
    };
    if id.trim().is_empty() {
        bail!(
            "spawn returned an empty session id; the target answered without a session — retry with a fresh launch"
        );
    }
    if request.wait {
        let remote = request
            .machine
            .as_deref()
            .filter(|machine| !is_local_machine(machine));
        if remote.is_some()
            && request.is_raw_command()
            && let Err(error) =
                super::wait::remember_remote_command(&id, request.parent_id.as_deref())
        {
            crate::tm_eprintln!("could not record waited remote session `{id}`: {error:#}");
        }
        let result = wait_for_session_output(
            &id,
            remote,
            request.wait_timeout,
            request.quiet,
            launched_at,
            request
                .env
                .contains_key(crate::child_startup::SPLIT_OUTPUT_ENV),
        );
        return match request.launch_token.as_deref() {
            Some(token) => record_waited_exit(token, result),
            None => result,
        }
        .map_err(|error| anyhow::Error::new(WaitedSessionError(error)));
    }
    if launch_attaches_immediately(&request) {
        return crate::commands::attach::run(crate::cli::AttachRequest {
            session: id.clone(),
        })
        .with_context(|| {
            format!("session {id} started but could not be attached; run `tm attach {id}`")
        });
    }
    // the detached receipt is the only stdout: config warnings, placement
    // notices, and task sync notices all go to stderr, so `--json` stays
    // parseable. the machine is already resolved here (explicit, placed, or
    // local); no further lookup is needed to print it.
    let machine = request.machine.clone().or_else(|| {
        if request.json {
            crate::machine::this_machine_id()
        } else {
            None
        }
    });
    let details = started_details(&id, machine.as_deref(), &request, caller_shell);
    println!(
        "{}",
        render_detached_receipt(
            &id,
            machine.as_deref(),
            &details,
            request.json,
            request.quiet,
            &startup_failures,
        )
    );
    // bare `--quiet` keeps stdout to the id; the full receipt goes to stderr.
    if request.quiet && !request.json {
        eprintln!(
            "{}",
            render_detached_receipt(
                &id,
                machine.as_deref(),
                &details,
                false,
                false,
                &startup_failures
            )
        );
    }
    // A `--task` resolve/claim above may have queued sync notices; they flush
    // after the id line, never ahead of it. Without `--task` nothing was
    // queued and this is a no-op.
    crate::tasks::flush_task_sync_notices();
    Ok(0)
}

/// Point `request` at the placed machine: a peer receives its own absolute
/// cwd for the same project, never the caller cwd (homes differ across the
/// fleet), and this machine launches locally unless it was named explicitly.
fn place_on(
    request: &mut SpawnRequest,
    decision: &crate::placement::PlacementDecision,
    chosen: &str,
    explicit: bool,
) {
    let candidate = decision
        .candidates
        .iter()
        .find(|candidate| candidate.machine_id == chosen);
    if let Some(shell) = candidate.and_then(|candidate| candidate.execution_target.as_deref()) {
        request.execution_target = Some(shell.to_owned());
    }
    request.target_cwd = None;
    if request.project_identity().is_some()
        && let Some(target) = candidate.and_then(|candidate| candidate.target_cwd.as_deref())
    {
        request.target_cwd = Some(PathBuf::from(target));
    }
    if Some(chosen) == crate::machine::this_machine_id().as_deref() {
        request.machine = explicit.then(|| chosen.to_string());
    } else {
        request.machine = Some(chosen.to_string());
        if request.project_identity().is_some()
            && let Some(cwd) = request.cwd.as_deref()
        {
            let label = candidate.map_or(chosen, |candidate| candidate.label.as_str());
            warn_local_work_left_behind(cwd, label);
        }
    }
}

impl SpawnRequest {
    fn attach_worktree(&self, path: &Path, id: &str, predecessor: Option<&str>) -> Result<()> {
        // an in-place exec holds the tree for its caller after the exec ends.
        // a successor carries historical attribution and owns its checkout directly.
        let caller = self
            .spawner_id
            .as_deref()
            .filter(|_| predecessor.is_none() && self.in_place && self.execution_target.is_none());
        crate::worktree_lifecycle::attach_launch(path, id, caller)
    }

    pub(crate) fn is_replacement(&self) -> bool {
        self.env.contains_key(crate::agent_holder::SUCCEEDS_ENV)
    }

    pub(crate) fn is_person_launch(&self, actor: &crate::events::ActionActor) -> bool {
        (!self.lifecycle_managed || self.is_replacement())
            && !self
                .env
                .contains_key(crate::reboot_recovery::REBOOT_ADOPTION_ENV)
            && actor.speaks_for_a_person()
    }

    pub(crate) fn mark_reboot_recovery(&mut self, boot_ms: Option<u64>) {
        if let Some(boot_ms) = boot_ms {
            self.env.insert(
                crate::reboot_recovery::REBOOT_ADOPTION_ENV.into(),
                boot_ms.to_string(),
            );
        }
    }

    /// a native resume or move continues a session at the runner and options
    /// its own launch was admitted with, so xl-tier rules for new launches do
    /// not apply to it again.
    pub(crate) fn continues_admitted_session(&self) -> bool {
        self.adopt_session_id.as_deref().is_some_and(|id| {
            session::efforts_from_command(&self.command)
                .next()
                .is_none()
                && session::load_record_readonly(id).is_ok_and(|record| {
                    record.runner == self.runner && record.runner_options == self.options
                })
        })
    }

    fn allows_signed_out_login(&self) -> bool {
        self.agent.is_none()
            && self.runner.is_some()
            && self.group.is_none()
            && self.prompt_override.is_none()
            && self.task.is_none()
            && !self.wait
            && !self.idle
            && self.adopt_session_id.is_none()
            && !self.is_replacement()
    }

    pub(crate) fn set_effort_provenance(&mut self, explicit: Option<bool>) -> Result<()> {
        if let Some(raw) = self.env.get_mut("TM_LAUNCH_RECEIPT") {
            let mut receipt: crate::config_engine::LaunchReceipt = serde_json::from_str(raw)?;
            receipt.effort_is_explicit = explicit;
            *raw = serde_json::to_string(&receipt)?;
        }
        Ok(())
    }

    fn validate_worktree_options(&self) -> Result<()> {
        if self.no_hydrate && (self.worktree.is_none() || self.in_place) {
            bail!("--no-hydrate requires --worktree and cannot be used with --in-place");
        }
        Ok(())
    }

    pub(crate) fn compaction_support(&self) -> Result<String> {
        if self.runner.is_none() {
            return Ok("no native token limit for explicit commands".to_string());
        }
        let receipt: crate::config_engine::LaunchReceipt = serde_json::from_str(
            self.env
                .get("TM_LAUNCH_RECEIPT")
                .context("resolved runner requires a launch receipt")?,
        )
        .context("parse resolved launch receipt")?;
        Ok(crate::launch_plan::compaction_support(&receipt.harness))
    }

    /// an explicit `-- <command>` with no agent, runner or group. its paths
    /// and binaries belong to the calling machine and placement cannot tell
    /// whether they exist on a peer, so it is never placed elsewhere.
    fn is_raw_command(&self) -> bool {
        self.who.is_empty()
            && self.agent.is_none()
            && self.runner.is_none()
            && self.group.is_none()
            && !self.command.is_empty()
    }

    /// Caller-derived cross-machine project identity (root commit + path
    /// inside the repo) for placement and federated spawns. `None` when the
    /// cwd is not on local disk or is outside a repo: such a cwd has no
    /// cross-machine identity and only ever matches by literal path.
    pub(crate) fn project_identity(&self) -> Option<crate::projects::ProjectIdentity> {
        // An explicit exec cwd is a peer path: even when it happens to be a
        // sender-local Git directory, its identity must not travel — the
        // target would map a missing peer relpath onto its repo root instead
        // of refusing the missing directory.
        if self.exec_explicit_cwd {
            return None;
        }
        let cwd = self.cwd.as_deref().filter(|cwd| cwd.is_dir())?;
        crate::projects::ProjectIdentity::derive(cwd)
    }
}

/// The selector-only body of a read-only federated preview. It deliberately has
/// no `env`, `prompt`, `task_record`, `worktree`, or raw `command`:
/// those can carry secrets or trigger writes. task ids are read-only references.
/// The one exception is `carried_paths`: home-relative paths (never bytes) of
/// the prompt references the real launch would carry, so the target can
/// preflight the same checkout admission `materialize` enforces at launch.
/// `deny_unknown_fields` makes a caller that sends one fail loudly instead of
/// having it silently dropped.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpawnPreviewRequest {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_target: Option<String>,
    pub source_cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_authority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "crate::model_selection::SelectionHints::is_empty"
    )]
    pub selection: crate::model_selection::SelectionHints,
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::projects::ProjectIdentity>,
    /// The caller cwd is implicit (no `--cwd`); the target may fall back to
    /// its home when the mapped path is missing. Absent from older callers.
    #[serde(default)]
    pub cwd_implicit: bool,
    /// The cwd came from `exec --cwd` and names a peer path: the target
    /// validates it literally, with no home-relative or project mapping.
    /// Absent from older callers, which keep the previous mapping behavior.
    #[serde(default)]
    pub exec_explicit_cwd: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, crate::config_engine::OptionValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_strategy: Option<AccountRoutingStrategy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_pool: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_mode: Option<crate::config_engine::RunnerMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_capture_provider_raw: Option<bool>,
    #[serde(default)]
    pub in_place: bool,
    /// The real launch carries a prompt/task (or waits), so it is automated
    /// intent. The preview never carries the prompt text, only this non-secret
    /// bit, so the target's signed-out-login decision matches the real launch.
    #[serde(default)]
    pub automated_launch: bool,
    /// Home-relative paths of the prompt references the real launch would
    /// carry (`collect` set, bytes excluded). The target preflights them
    /// against its own checkout; absent from older callers, whose previews
    /// skip the carried-reference check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_paths: Vec<String>,
}

impl SpawnPreviewRequest {
    /// Build the preview body from a caller request. A `!`-indirected option
    /// value runs a command to produce a secret on the launching machine; it is
    /// rejected here rather than dropped, so no secret can enter the preview request
    /// and the caller is told why.
    pub(crate) fn from_request(
        request: &SpawnRequest,
        cwd: PathBuf,
        project: Option<crate::projects::ProjectIdentity>,
    ) -> Result<Self> {
        for (key, value) in &request.options {
            if let crate::config_engine::OptionValue::String(text) = value
                && text.starts_with('!')
            {
                bail!(
                    "cannot preview a spawn whose option `{key}` is a `!` command indirection; \
                     the read-only preview does not carry secret-producing values"
                );
            }
        }
        // Collect the exact home-relative reference set the real launch would
        // carry, bytes excluded: only the paths travel, so the target can
        // preflight its checkout admission without ever seeing prompt text.
        // The same inputs as the launch (caller HOME, caller project root),
        // the same error text, and the same credential/capacity notes.
        let home = std::env::var_os("HOME").context("preview needs caller HOME")?;
        let (carried, _) = super::spawn_files::collect(
            request.prompt_override.as_deref(),
            Path::new(&home),
            &git_toplevel(&cwd).unwrap_or_else(|_| cwd.clone()),
        )?;
        let carried_paths = carried
            .into_iter()
            .map(|file| file.relative_path)
            .collect::<Vec<_>>();
        Ok(Self {
            who: request.who.clone(),
            // the selected project decides config and validation, never the
            // directory the caller happened to run from
            source_cwd: cwd.to_string_lossy().into_owned(),
            task: request.task.clone(),
            tier_authority: request.tier_authority.clone(),
            cwd: Some(cwd.to_string_lossy().into_owned()),
            source_home: std::env::var("HOME").ok(),
            project,
            cwd_implicit: request.cwd_implicit,
            exec_explicit_cwd: request.exec_explicit_cwd,
            parent_id: request.parent_id.clone(),
            agent: request.agent.clone(),
            runner: request.runner.clone(),
            group: request.group.clone(),
            permissions: request.permissions.clone(),
            compact_at: request.compact_at,
            selection: request.selection.clone(),
            options: request.options.clone(),
            effort_level: request.effort_level.clone(),
            account: request.account.clone(),
            account_strategy: request.account_strategy,
            account_pool: request.account_pool.clone(),
            execution_target: request.execution_target.clone(),
            inline_mode: request.inline_mode,
            inline_capture_provider_raw: request.inline_capture_provider_raw,
            in_place: request.in_place,
            automated_launch: request.prompt_override.is_some()
                || request.task.is_some()
                || request.wait,
            carried_paths,
        })
    }

    /// Rebuild the federated spec the target resolves, injecting the actor the
    /// requester authenticated as. command/env/prompt/task contents and
    /// worktree stay empty; the task reference is a read-only lookup.
    pub(crate) fn into_spec(
        self,
        actor: crate::authorization::Actor,
    ) -> crate::federation::SpawnSpec {
        crate::federation::SpawnSpec {
            launch: LaunchSpec {
                who: self.who,
                selection: self.selection,
                permissions: self.permissions,
                agent: self.agent,
                runner: self.runner,
                group: self.group,
                compact_at: self.compact_at,
                options: self.options,
                effort_level: self.effort_level,
                account: self.account,
                account_strategy: self.account_strategy,
                account_pool: self.account_pool,
                tier_authority: self.tier_authority,
                task: self.task,
                execution_target: self.execution_target,
                in_place: self.in_place,
                ..Default::default()
            },
            early_receipt: false,
            carried_files: Vec::new(),
            carried_paths: self.carried_paths,
            actor,
            cwd: self.cwd,
            parent_id: self.parent_id,
            spawner_id: None,
            privilege_origin: None,
            adopt_session_id: None,
            command: Vec::new(),
            inline_mode: self.inline_mode,
            inline_capture_provider_raw: self.inline_capture_provider_raw,
            sidecars_off: false,
            finish_notice_muted: false,
            lifecycle_managed: false,
            env: BTreeMap::new(),
            source_blocked_models: Vec::new(),
            source_tier_rules: Vec::new(),
            source_tier_sizes: Vec::new(),
            source_tier_caller_size: None,
            source_home: self.source_home,
            project: self.project,
            cwd_implicit: self.cwd_implicit,
            exec_explicit_cwd: self.exec_explicit_cwd,
            stdin_b64: None,
            pty_raw_output: false,
            task_record: None,
            launch_token: None,
        }
    }
}

/// Restrict the options that travel in a preview request to the runner's declared
/// public selectors: booleans and enum choices. A free-form string (or an
/// unknown key) is refused, not silently dropped, because an arbitrary string
/// value can carry a secret. `schema` is the resolved runner's option schema;
/// without one there is nothing to check a value against, so the option is
/// refused.
pub(crate) fn validate_preview_options(
    options: &BTreeMap<String, crate::config_engine::OptionValue>,
    schema: Option<&BTreeMap<String, crate::config_engine::RunnerOptionSchema>>,
) -> Result<()> {
    use crate::config_engine::{OptionValue, RunnerOptionKind};
    for (key, value) in options {
        let Some(schema) = schema.and_then(|schema| schema.get(key)) else {
            bail!(
                "cannot preview option `{key}`; only declared runner selectors travel in a read-only preview"
            );
        };
        match (schema.kind, value) {
            (RunnerOptionKind::Boolean, OptionValue::Boolean(_)) => {}
            (RunnerOptionKind::Enum, _) if schema.values.iter().any(|c| &c.value == value) => {}
            (RunnerOptionKind::String, _) => {
                bail!(
                    "cannot preview free-form string option `{key}`; only declared enum/boolean selectors travel in the preview request"
                );
            }
            _ => {
                bail!("cannot preview option `{key}` value `{value}`: it is not a declared choice");
            }
        }
    }
    Ok(())
}

/// One machine's read-only answer to a preview: the path it would run in plus
/// the actor-aware launch plan and account it resolved, or the refusal that
/// stopped it. `home`/`project_id` on the account are intentionally absent — a
/// preview returns public launch meaning, not target paths.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct SpawnPreviewOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<SpawnDryRunTask>,
    pub compact_at: Option<u64>,
    pub compaction_support: Option<String>,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// the resolved model and effort: public catalog selectors
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<PreviewAccount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_runners: Vec<crate::launch_plan::RunnerSkip>,
    /// how a group or agent chose its runner: tier, odds, pace and repo class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::model_selection::SelectionReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved: Option<String>,
    /// Home-relative prompt references the launch would carry, as preflighted
    /// against the target checkout. Paths only, never bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PreviewAccount {
    pub provider: String,
    pub requested: String,
    pub strategy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub status: String,
}

impl SpawnPreviewOutcome {
    /// The public launch meaning of one resolved account, without target paths.
    pub(crate) fn account_from(metadata: &LaunchAccountMetadata) -> PreviewAccount {
        PreviewAccount {
            provider: metadata.provider.clone(),
            requested: metadata.requested.clone(),
            strategy: metadata.strategy.as_str().to_string(),
            name: metadata.name.clone(),
            fallback_reason: metadata.fallback_reason.clone(),
            status: metadata.status_at_start.as_str().to_string(),
        }
    }

    pub(crate) fn skips_from(
        skips: &[crate::launch_plan::RunnerSkip],
    ) -> Vec<crate::launch_plan::RunnerSkip> {
        skips.to_vec()
    }
}

/// Automatic placement hands the worker a peer's own checkout of the project,
/// which has origin but none of this tree's uncommitted edits or unpushed
/// commits. A review of local work placed that way reads the wrong tree, so
/// the launch says what stays behind and how to keep the worker here.
fn warn_local_work_left_behind(cwd: &Path, machine: &str) {
    let uncommitted = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(cwd)
        .arg("--no-optional-locks")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or(0, |output| {
            output
                .stdout
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .count()
        });
    let unpushed = crate::drift::unpublished_local_commits(cwd).unwrap_or(0);
    let mut left = Vec::new();
    if uncommitted > 0 {
        left.push(format!("{uncommitted} uncommitted file(s)"));
    }
    if unpushed > 0 {
        left.push(format!("{unpushed} unpushed commit(s)"));
    }
    if left.is_empty() {
        return;
    }
    eprintln!(
        "warning: placed on {machine}, which works from its own checkout and cannot see the {} in {}; \
         pass --here if this worker must read them",
        left.join(" and "),
        cwd.display()
    );
}

/// Placement ranks capacity and checkouts, not grants. A grant scoped to a
/// machine or project refuses a peer only after it was chosen, so drop every
/// automatic candidate this actor cannot spawn on and move the choice to the
/// next eligible one.
fn exclude_unauthorized_machines(
    request: &SpawnRequest,
    decision: &mut crate::placement::PlacementDecision,
) {
    let Ok(actor) = crate::authorization::local_actor(crate::session::now_ms()) else {
        return;
    };
    let Some(cwd) = request.cwd.as_deref() else {
        return;
    };
    let identity = request.project_identity();
    for candidate in decision.candidates.iter_mut().filter(|c| c.eligible) {
        // a mapped target_cwd is the peer's own path: its project id comes
        // from the shared root commit, never from deriving that path here.
        let target = match (&identity, candidate.target_cwd.is_some()) {
            (Some(identity), true) => planned_spawn_target_for_project(
                &actor,
                identity.project_id_on(Some(&candidate.machine_id)),
                Some(&candidate.machine_id),
                request.parent_id.as_deref(),
            ),
            _ => planned_spawn_target(
                &actor,
                candidate
                    .target_cwd
                    .as_deref()
                    .map(Path::new)
                    .unwrap_or(cwd),
                Some(&candidate.machine_id),
                request.parent_id.as_deref(),
            ),
        };
        let refused =
            crate::authorization::authorize_spawn(&actor, &target, &[], crate::session::now_ms());
        if let Err(error) = refused {
            candidate.eligible = false;
            candidate.reason = format!("spawn not permitted: {error}");
        }
    }
    let chosen_usable = decision.chosen_machine_id.as_deref().is_some_and(|chosen| {
        decision
            .candidates
            .iter()
            .any(|candidate| candidate.machine_id == chosen && candidate.eligible)
    });
    if !chosen_usable {
        decision.chosen_machine_id = decision
            .candidates
            .iter()
            .find(|candidate| candidate.eligible)
            .map(|candidate| candidate.machine_id.clone());
    }
}

/// ranks the machines for this request and picks one, refusing with the placement reason.
fn place_once(
    request: &mut SpawnRequest,
    explicit_child_machine: Option<&str>,
    launched_at: Instant,
) -> Result<(crate::placement::PlacementDecision, String)> {
    let mut decision = choose_placement(
        request,
        prelaunch_budget(request, launched_at, "placement").map_err(no_launch_submitted_error)?,
    )
    .map_err(no_launch_submitted_error)?;
    // peers whose startup just failed stay out of automatic placement
    // until their block expires; an explicit --machine bypasses it.
    crate::placement_blockers::apply_to_decision(
        &mut decision,
        explicit_child_machine,
        crate::events::now_ms(),
    );
    if explicit_child_machine.is_none() {
        exclude_unauthorized_machines(request, &mut decision);
        relocate_reproducible_worktree(request, &mut decision, launched_at)
            .map_err(no_launch_submitted_error)?;
    }
    let chosen = crate::placement::pick_machine(explicit_child_machine, &decision)
        .map_err(|detail| {
            if let Some(requested) = explicit_child_machine {
                anyhow::anyhow!(
                    "--machine {requested} refused: {detail}. name another machine with --machine, or relaunch when it recovers"
                )
            } else {
                anyhow::anyhow!(
                    "no eligible placement target: {detail}{}",
                    remote_shell_hint(request)
                )
            }
        })
        .map_err(no_launch_submitted_error)?;
    decision.chosen_machine_id = Some(chosen.clone());
    Ok((decision, chosen))
}

pub(crate) fn choose_placement(
    request: &SpawnRequest,
    timeout: Option<Duration>,
) -> Result<crate::placement::PlacementDecision> {
    let source_machine_id =
        crate::machine::this_machine_id().context("resolve this machine for placement")?;
    let input = placement_request(request, source_machine_id, request.project_identity())?;
    // placement needs the coordinator's live sockets and checkout inventory.
    // a participant's local view cannot substitute when that read fails.
    // placement only ranks machines; the coordinator launches nothing for
    // this request, so a failed read, including one that never reached the
    // coordinator, proves nothing started. say so plainly: the caller
    // otherwise has to rule out a duplicate launch by hand.
    let no_launch = |error: anyhow::Error| {
        anyhow::anyhow!(
            "placement before command admission: {error:#}; no launch was submitted, so no session or launch token exists and retrying cannot start a duplicate"
        )
    };
    let client = crate::commands::federated::DaemonClient::load_coordinator_for_spawn(timeout)
        .context("read placement from the coordinator")
        .map_err(no_launch)?;
    match timeout {
        Some(timeout) => client.post_json_with_timeout("/api/placement", &input, timeout),
        None => client.post_json("/api/placement", &input),
    }
    .map_err(no_launch)
}

/// A helper joining its lead's linked worktree is pinned to the lead's machine,
/// even when that machine is past its capacity floor (placement then takes it
/// "anyway", so a lead's Mac fills with every helper's builds and browsers).
/// When the tree is clean and its HEAD is reachable from a pushed origin ref,
/// nothing exists only here: ask for a new worktree instead, which placement may
/// put on a machine with capacity. The exact revision rides in
/// `WORKTREE_BASE_ENV` so the peer's tree starts at the lead's commit, not
/// `origin/main`.
/// env key carrying the revision a relocated helper's new worktree starts from.
const WORKTREE_BASE_ENV: &str = "TM_WORKTREE_BASE_REV";
/// env key naming the origin branch that carries `WORKTREE_BASE_ENV`'s revision.
const WORKTREE_BASE_BRANCH_ENV: &str = "TM_WORKTREE_BASE_BRANCH";

fn relocate_reproducible_worktree(
    request: &mut SpawnRequest,
    decision: &mut crate::placement::PlacementDecision,
    launched_at: Instant,
) -> Result<()> {
    let Some(identity) = request.project_identity() else {
        return Ok(());
    };
    if !identity.from_worktree
        || decision.chosen_machine_id.is_some()
        || (request.worktree.is_some() && !request.in_place)
    {
        return Ok(());
    }
    let Some(cwd) = request.cwd.clone() else {
        return Ok(());
    };
    let clean = crate::git::git_output(&cwd, &["status", "--porcelain"])
        .is_ok_and(|output| output.status.success() && output.stdout.is_empty());
    // the peer fetches only origin, so the revision must be on an origin ref.
    let head = crate::git::git_output(&cwd, &["rev-parse", "HEAD"])
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
    let branch = head.as_deref().and_then(|head| {
        let output = crate::git::git_output(
            &cwd,
            &["branch", "-r", "--contains", head, "--list", "origin/*"],
        )
        .ok()
        .filter(|output| output.status.success())?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.contains("->"))
            .find_map(|line| line.strip_prefix("origin/").map(str::to_string))
    });
    let (Some(head), Some(branch)) = (head.filter(|_| clean), branch) else {
        return Ok(());
    };
    let slug = request.slug.clone().or_else(|| {
        let root = crate::git::toplevel(&cwd)?;
        root.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });
    let Some(slug) = slug else {
        return Ok(());
    };
    let mut moved = request.clone();
    moved.worktree = Some(slug);
    moved.in_place = false;
    moved.env.insert(WORKTREE_BASE_ENV.to_string(), head);
    moved
        .env
        .insert(WORKTREE_BASE_BRANCH_ENV.to_string(), branch);
    let mut relocated =
        choose_placement(&moved, prelaunch_budget(&moved, launched_at, "placement")?)?;
    // the fresh decision ranks every machine again, so reapply the exclusions
    // the caller's decision already carried.
    crate::placement_blockers::apply_to_decision(&mut relocated, None, crate::events::now_ms());
    exclude_unauthorized_machines(&moved, &mut relocated);
    let source = crate::machine::this_machine_id();
    let on_peer = relocated
        .chosen_machine_id
        .as_ref()
        .is_some_and(|chosen| Some(chosen) != source.as_ref());
    if on_peer {
        *request = moved;
        *decision = relocated;
    }
    Ok(())
}

const EXEC_POLL_MIN: Duration = Duration::from_millis(100);
const EXEC_IDLE_POLL_MAX: Duration = Duration::from_secs(1);
/// most commands finish within a few seconds, so the wait keeps the fast
/// cadence that long before backing off; doubling from the first poll left a
/// one-second command waiting most of another second for its exit to be read.
const EXEC_FAST_POLL_WINDOW: Duration = Duration::from_secs(3);
/// one remote transcript attempt. it outlasts the daemon's own bound on a
/// peer read (10s federation, 30s cloud capability fetch) so the daemon
/// answers with its error instead of this client hanging up. a cold route
/// takes 4-10s on a loaded host; a shorter attempt drops the request
/// mid-warmup, the daemon cancels it, and every retry starts cold again until
/// the command deadline reports the output unconfirmed. a long command
/// deadline must still not sit inside a single read, so an exit already on
/// the session record is found between attempts.
const EXEC_TRANSCRIPT_ATTEMPT: Duration = Duration::from_secs(35);
/// at the run deadline, stop only if the transcript route answered recently.
const EXEC_RECENT_READ_WINDOW: Duration = Duration::from_secs(120);
/// how often an idle remote wait asks the owner record whether the command
/// already exited.
const EXEC_RECORD_LOOKUP_INTERVAL: Duration = Duration::from_secs(15);
const EXEC_EXIT_LOOKUP: Duration = Duration::from_secs(2);

/// How one command-output page reaches stdout. Every decodable page prints
/// its bytes bit-for-bit; only old daemons (which omit the field) and
/// undecodable payloads keep the lossy text lens.
enum OutputPage {
    Text,
    Raw(Vec<u8>),
}

fn output_page_bytes(bytes_b64: &str) -> OutputPage {
    if bytes_b64.is_empty() {
        // old daemons omit the field; keep the lossy text lens.
        return OutputPage::Text;
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(bytes_b64) else {
        return OutputPage::Text;
    };
    OutputPage::Raw(bytes)
}

/// Render one waited-command output page to the bytes the caller receives. A
/// raw-capture session recorded exact command bytes, so its pages print
/// verbatim; a cooked session recorded terminal translation, so its pages
/// undo ONLCR. An empty page carried no new bytes (a poll that landed
/// between writes), so a CR held from a cooked page split stays held for
/// the next page instead of being dropped with the text lens.
fn render_waited_page(
    output: &crate::transcript::CommandOutput,
    newlines: &mut PtyNewlines,
    stripper: &mut crate::ansi::Stripper,
) -> Vec<u8> {
    match output_page_bytes(&output.bytes_b64) {
        OutputPage::Raw(bytes) if !bytes.is_empty() => {
            if output.pty_raw_output {
                bytes
            } else {
                newlines.push(&bytes)
            }
        }
        _ => {
            let stripped = stripper.push(&output.text);
            if stripped.is_empty() {
                return Vec::new();
            }
            // the text lens drops every CR, a held one included.
            *newlines = PtyNewlines::default();
            stripped.into_bytes()
        }
    }
}

/// Undo the terminal's output translation on raw pages. The command writes
/// into a pty whose ONLCR setting turns every LF into CR LF, so dropping the
/// one CR directly before each LF restores the command's bytes exactly (its
/// own CR LF arrived as CR CR LF). A CR at a page end waits for the next byte.
#[derive(Default)]
struct PtyNewlines {
    pending_cr: bool,
}

impl PtyNewlines {
    fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        for &byte in bytes {
            if std::mem::take(&mut self.pending_cr) && byte != b'\n' {
                out.push(b'\r');
            }
            if byte == b'\r' {
                self.pending_cr = true;
            } else {
                out.push(byte);
            }
        }
        out
    }

    /// a CR the output ended on was the command's own.
    fn finish(&mut self) -> Option<u8> {
        std::mem::take(&mut self.pending_cr).then_some(b'\r')
    }
}

/// explicit cleanup has its own bound after the command's wait ends. the owner
/// acks a stop only after its whole teardown, so the budget is that worst case
/// plus room for route selection and one retry.
pub(crate) const EXEC_CLEANUP_TIMEOUT: Duration =
    Duration::from_secs(crate::pty::SESSION_TEARDOWN_WORST_CASE.as_secs() + 10);

/// a lost route says nothing about the command's liveness. reads may resume,
/// and an explicitly requested stop stays owned until acknowledgement or a
/// bounded recovery receipt.
pub(crate) fn waited_transport_unavailable(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|http| http.is_connect() || http.is_timeout())
            || cause
                .downcast_ref::<hyper::Error>()
                .is_some_and(hyper::Error::is_incomplete_message)
            || cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::HostUnreachable
                        | std::io::ErrorKind::NetworkUnreachable
                )
            })
            || cause
                .downcast_ref::<crate::fleet::FleetError>()
                .is_some_and(|fleet| {
                    matches!(
                        fleet.code,
                        crate::fleet::FleetErrorCode::RouteUnavailable
                            | crate::fleet::FleetErrorCode::DeadlineExceeded
                            | crate::fleet::FleetErrorCode::WriterUnavailable
                            | crate::fleet::FleetErrorCode::SidecarUnavailable
                            | crate::fleet::FleetErrorCode::ZeroDisconnected
                    )
                })
    })
}

/// stop the session a broken-pipe waiter started, always through a daemon
/// and never in process: the in-process stop reports to stdout, and this
/// caller stdout is already broken, so its `println!` would panic and the
/// panic hook would exit 0, reintroducing the false success. a remote waiter
/// reuses its read route; a local waiter uses the local daemon that owns the
/// spawn. the daemon prints to its own log, never to this pipe.
fn stop_waited_session(
    id: &str,
    client: Option<&crate::commands::federated::DaemonClient>,
) -> Result<()> {
    let path = crate::commands::federated::session_path(id, "stop");
    let local_client;
    let client = match client {
        Some(client) => client,
        None => {
            local_client = crate::commands::federated::DaemonClient::load()?;
            &local_client
        }
    };
    stop_waited_session_with_budget(id, EXEC_CLEANUP_TIMEOUT, |remaining| {
        client.post_empty_with_timeout(&path, remaining)
    })
}

/// retry idempotent cleanup within one budget, including each http request.
/// an unreachable owner must leave an actionable receipt rather than an
/// unbounded waiter or an implied successful stop.
fn stop_waited_session_with_budget(
    id: &str,
    budget: Duration,
    mut stop: impl FnMut(Duration) -> Result<()>,
) -> Result<()> {
    let started = Instant::now();
    let mut reported = false;
    let recovery = format!(
        "inspect `tm show record {id}` and retry `tm stop {id}`; recover output with `tm show tail {id} --full`"
    );
    loop {
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            bail!("session `{id}` cleanup unconfirmed after {budget:?}; {recovery}");
        }
        match stop(remaining) {
            Ok(()) => return Ok(()),
            Err(error)
                if waited_transport_unavailable(&error)
                    || crate::commands::federated::is_retryable_stop_transport_error(&error) =>
            {
                if !reported {
                    use std::io::Write;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "[tm exec] cannot reach `{id}` to stop it; retrying cleanup for up to {budget:?} ({error:#})"
                    );
                    reported = true;
                }
                let remaining = budget.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(anyhow::anyhow!(
                        "session `{id}` cleanup unconfirmed after {budget:?} ({error:#}); {recovery}"
                    ));
                }
                std::thread::sleep(remaining.min(Duration::from_millis(250)));
            }
            Err(error) => {
                // retain the cleanup outcome alongside the failed stop diagnostic.
                return Err(anyhow::anyhow!(
                    "session `{id}` stop request failed ({error:#}); cleanup unconfirmed; {recovery}"
                ));
            }
        }
    }
}

/// how long a finished command waits on its best-effort close. the exit code
/// is already published and the wrapper archives the record itself, so a
/// route that does not answer immediately must not hold the caller. the
/// request is still sent; a timeout means the owner can finish after we
/// return. any other failure still surfaces.
const EXEC_CLOSE_TIMEOUT: Duration = Duration::from_millis(300);

/// the owner's record already showed this session exited, so closing it only
/// drops it from live listings. one short request, never the explicit-stop
/// retry loop: a route that cannot carry the close (a writer-off owner has no
/// command lane) must not hold a finished command for the cleanup budget.
fn close_exited_remote_session(
    id: &str,
    client: &crate::commands::federated::DaemonClient,
    remaining: Duration,
) -> Result<()> {
    if remaining.is_zero() {
        return Ok(());
    }
    let mut path = crate::commands::federated::session_path(id, "stop");
    path.push_str("?preserve_children=true");
    match client.post_empty_with_timeout(&path, EXEC_CLOSE_TIMEOUT.min(remaining)) {
        Ok(()) => Ok(()),
        Err(error) if client_timeout(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Close a waited session whose command exited and whose output is
/// drained: the one-shot session drops from live listings instead of
/// lingering on teardown. Anything it spawned keeps running as a root: a
/// command that launched a worker and exited must not take that worker down
/// with it, the way a timed-out waiter's cascading stop would.
fn close_waited_session(
    id: &str,
    client: &Option<crate::commands::federated::DaemonClient>,
    remaining: Duration,
) -> Result<()> {
    match client.as_ref() {
        Some(client) => close_exited_remote_session(id, client, remaining),
        None => {
            let actor = crate::events::ActionActor::current_or_local();
            crate::commands::control_verbs::stop_with_actor_preserve_children(
                id,
                &actor,
                Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
            )
        }
    }
}

/// the waiter could not deliver this page, so the command verdict is
/// unconfirmed. report the session identity with the sink failure so the
/// caller knows which command still needs a terminal verdict.
fn waited_output_error(id: &str, error: &std::io::Error) -> anyhow::Error {
    anyhow::anyhow!(
        "session `{id}` output ended before the command exited ({error}); completion is unconfirmed"
    )
}

/// the waiter could not read this page, so the command verdict is
/// unconfirmed. report the session identity with the transport failure so the
/// caller can reconcile the command under its existing owner.
fn waited_transport_error(id: &str, error: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!(
        "read command output for `{id}` ({error:#}); completion is unconfirmed; current command state is unknown (no stop requested). Do not relaunch. Recover output with `tm show tail {id} --full` and completion with `tm show record {id}`; if cancellation is intended, use `tm stop {id}`"
    )
}

/// write one waited-command output page to stdout. when the sink fails the
/// caller is gone (a closed pipe) or cannot receive the verdict (a failed
/// sink), so the waited session is stopped like a signalled or timed-out
/// waiter stops its own, and the failure reports unconfirmed completion
/// instead of success.
fn emit_waited_output(
    id: &str,
    client: &Option<crate::commands::federated::DaemonClient>,
    bytes: &[u8],
) -> Result<()> {
    emit_waited_stream(id, client, bytes, false)
}

fn emit_waited_stream(
    id: &str,
    client: &Option<crate::commands::federated::DaemonClient>,
    bytes: &[u8],
    stderr: bool,
) -> Result<()> {
    use std::io::Write;
    let result = if stderr {
        std::io::stderr()
            .write_all(bytes)
            .and_then(|()| std::io::stderr().flush())
    } else {
        std::io::stdout()
            .write_all(bytes)
            .and_then(|()| std::io::stdout().flush())
    };
    if let Err(error) = result {
        let stop_note = match stop_waited_session(id, client.as_ref()) {
            Ok(()) => String::new(),
            Err(stop_error) => format!("; session stop also failed: {stop_error:#}"),
        };
        let mut message = format!("{:#}", waited_output_error(id, &error));
        message.push_str(&stop_note);
        return Err(anyhow::anyhow!(message));
    }
    Ok(())
}

/// a cancelled `tm wait` or an interrupted caller signals this client; the
/// session it started would run on under its owner, so it is stopped first,
/// as the timeout below stops it. a blocked read cannot delay this thread.
struct WaitedSignalGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl WaitedSignalGuard {
    fn wait_for_cleanup(&self) {
        // once cancellation starts, only its cleanup thread may end the caller.
        while self.0.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::park();
        }
    }
}

impl Drop for WaitedSignalGuard {
    fn drop(&mut self) {
        self.wait_for_cleanup();
    }
}

/// the coordinator owns the peer link the launch rode; the local cloud lane
/// cannot reach cloud-off peers. route selection is part of the same cleanup
/// budget as the idempotent stop request.
fn stop_remote_waited_session(id: &str, budget: Duration) -> Result<()> {
    stop_waited_session_with_budget(id, budget, |remaining| {
        let started = Instant::now();
        let client =
            crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(remaining))?;
        let remaining = remaining.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::DeadlineExceeded,
                "cleanup route selection exhausted its deadline",
            )
            .into());
        }
        let path = crate::commands::federated::session_path(id, "stop");
        client.post_empty_with_timeout(&path, remaining)
    })
}

pub(crate) fn stop_transferred_waited_session(
    id: &str,
    owner: &str,
    started: Instant,
) -> Result<bool> {
    let budget = EXEC_CLEANUP_TIMEOUT.saturating_sub(started.elapsed());
    let path = crate::commands::federated::session_path(id, "");
    let stop_path = crate::commands::federated::session_path(id, "stop");
    let mut stop_requested = false;
    let mut stopped = false;
    stop_waited_session_with_budget(id, budget, |remaining| {
        let attempt = Instant::now();
        let client =
            crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(remaining))?;
        let time_left = || -> Result<Duration> {
            let time = remaining.saturating_sub(attempt.elapsed());
            anyhow::ensure!(
                !time.is_zero(),
                "wait cancellation cleanup deadline expired"
            );
            Ok(time)
        };
        loop {
            let view: serde_json::Value = client.get_json_once_with_timeout(&path, time_left()?)?;
            if view.get("parent_id").and_then(serde_json::Value::as_str) != Some(owner) {
                return Ok(());
            }
            if view.get("state").and_then(serde_json::Value::as_str) == Some("exited") {
                stopped = stop_requested;
                return Ok(());
            }
            if !stop_requested {
                client.post_empty_with_timeout(&stop_path, time_left()?)?;
                stop_requested = true;
            }
            std::thread::sleep(time_left()?.min(EXEC_POLL_MIN));
        }
    })?;
    Ok(stopped)
}

/// if cleanup panics, do not leave the waiting caller parked forever.
struct ExitOnUnwind(i32);

impl Drop for ExitOnUnwind {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::exit(self.0);
        }
    }
}

/// signal watch for a waited remote launch whose session id is not known yet.
/// the post may sit in the target's admission queue and start long after this
/// caller died, so a signal fences the launch by its token (or stops the
/// session it already started) before the caller exits. it stays armed until
/// the session guard takes over, so no signal falls between the two.
struct LaunchSignalGuard(signal_hook::iterator::Handle);

impl Drop for LaunchSignalGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

static LAUNCH_SIGNAL_GUARD: std::sync::Mutex<Option<LaunchSignalGuard>> =
    std::sync::Mutex::new(None);

fn cancel_launch_on_signal(token: &str) -> Result<LaunchSignalGuard> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP])
        .context("watch launch termination signals")?;
    let guard = LaunchSignalGuard(signals.handle());
    let token = token.to_string();
    std::thread::spawn(move || {
        let Some(signal) = signals.forever().next() else {
            return;
        };
        let _exit_on_unwind = ExitOnUnwind(128 + signal);
        let started = Instant::now();
        let outcome = loop {
            let cancelled = crate::commands::status::cancel_inflight_launch(
                &token,
                EXEC_CLEANUP_TIMEOUT
                    .saturating_sub(started.elapsed())
                    .min(Duration::from_secs(15)),
            )
            .and_then(|cancel| match cancel {
                crate::commands::status::TokenCancel::Session(id) => stop_remote_waited_session(
                    &id,
                    EXEC_CLEANUP_TIMEOUT.saturating_sub(started.elapsed()),
                )
                .map(|()| format!("session `{id}` stopped")),
                crate::commands::status::TokenCancel::Fenced => {
                    Ok("launch fenced before it started".to_string())
                }
            });
            match cancelled {
                Err(_) if started.elapsed() < EXEC_CLEANUP_TIMEOUT => {
                    std::thread::sleep(Duration::from_secs(1));
                }
                other => break other,
            }
        };
        use std::io::Write;
        let mut stderr = std::io::stderr().lock();
        let _ = match outcome {
            Ok(done) => writeln!(
                stderr,
                "{} launch `{token}` cancelled: {done}; its caller was signalled",
                crate::diag::MESSAGE_PREFIX
            ),
            Err(error) => writeln!(
                stderr,
                "{} launch `{token}` cancel unconfirmed: {error:#}; resolve with: tm stop {token}",
                crate::diag::MESSAGE_PREFIX
            ),
        };
        std::process::exit(128 + signal);
    });
    Ok(guard)
}

/// the session now parenting a waited command that its caller no longer owns.
/// an unreadable record answers `None`, so cleanup stays the default.
fn moved_to_another_owner(id: &str, remote: bool) -> Option<String> {
    let expected = implicit_spawn_parent()?;
    let current = if remote {
        let client = crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(
            Duration::from_secs(5),
        ))
        .ok()?;
        let view: serde_json::Value = client
            .get_json(&crate::commands::federated::session_path(id, ""))
            .ok()?;
        view.get("parent_id")?.as_str()?.to_string()
    } else {
        crate::session::load_record_readonly(id).ok()?.parent_id?
    };
    (current != expected).then_some(current)
}

fn stop_session_on_signal(id: &str, remote: bool) -> Result<WaitedSignalGuard> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP])
        .context("watch exec termination signals")?;
    // both watchers see a signal in the overlap; the stop is idempotent.
    LAUNCH_SIGNAL_GUARD.lock().unwrap().take();
    let id = id.to_string();
    let cancelling = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let signal_cancelling = cancelling.clone();
    std::thread::spawn(move || {
        let Some(signal) = signals.forever().next() else {
            return;
        };
        let _exit_on_unwind = ExitOnUnwind(128 + signal);
        signal_cancelling.store(true, std::sync::atomic::Ordering::Release);
        use std::io::Write;
        // a respawn moves the caller's children to its successor, but this
        // client still dies with the predecessor's process tree. the command
        // belongs to the new owner now, and the peer's own deadline still ends it.
        if let Some(owner) = moved_to_another_owner(&id, remote) {
            let _ = writeln!(
                std::io::stderr().lock(),
                "{} session `{id}` now belongs to `{owner}`; left running",
                crate::diag::MESSAGE_PREFIX
            );
            std::process::exit(128 + signal);
        }
        let stopped = if remote {
            stop_remote_waited_session(&id, EXEC_CLEANUP_TIMEOUT)
        } else {
            crate::commands::control_verbs::stop(&id)
        };
        let mut stderr = std::io::stderr().lock();
        let _ = match stopped {
            Ok(()) => writeln!(
                stderr,
                "{} session `{id}` stopped: its caller was signalled",
                crate::diag::MESSAGE_PREFIX
            ),
            Err(error) => writeln!(
                stderr,
                "{} session `{id}` stop failed: {error:#}",
                crate::diag::MESSAGE_PREFIX
            ),
        };
        std::process::exit(128 + signal);
    });
    Ok(WaitedSignalGuard(cancelling))
}

/// the waiting caller hit its launch-ack bound. the token stays the
/// reconciliation key; the outcome is unknown, so the caller must not
/// relaunch and must not treat the launch as absent.
fn stalled_launch_notice(machine_id: &str, deadline: Duration, launch_token: &str) -> String {
    format!(
        "note: launch acknowledgement from `{machine_id}` produced no spawn reply after {deadline:?}; launch token `{launch_token}` keeps reconciliation authority and the outcome is unknown (do not relaunch). reconcile with: tm show {launch_token}"
    )
}

/// the launch resolved to a session: the caller's receipt stays as the record
/// of that session, so `tm show <token>` keeps answering after the wait ends.
fn note_launch_resolved(token: &str, machine: &str, session_id: &str) {
    if let Err(error) = crate::launch_receipt::resolve(token, machine, session_id) {
        eprintln!("note: could not record resolved launch {token}: {error:#}");
    }
}

/// keep the exit status a waited launch returned beside its receipt.
fn record_waited_exit(token: &str, result: Result<i32>) -> Result<i32> {
    if let Ok(code) = &result
        && let Err(error) = crate::launch_receipt::finish(token, *code)
    {
        eprintln!("note: could not record the result of launch {token}: {error:#}");
    }
    result
}

#[derive(Debug)]
struct LaunchAckPending {
    machine_id: String,
    launch_token: String,
    deadline: Duration,
}

impl std::fmt::Display for LaunchAckPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&stalled_launch_notice(
            &self.machine_id,
            self.deadline,
            &self.launch_token,
        ))
    }
}

impl std::error::Error for LaunchAckPending {}

/// acknowledgement has its own budget, independent of command lifetime.
fn launch_ack_deadline(request: &SpawnRequest) -> Result<Duration> {
    let configured =
        Duration::from_secs(crate::execution_receipt::settings()?.acknowledgement_secs);
    Ok(request.wait_timeout.unwrap_or(configured).min(configured))
}

fn prelaunch_budget(
    request: &SpawnRequest,
    started: Instant,
    phase: &str,
) -> Result<Option<Duration>> {
    let timeout = if request.dry_run {
        request
            .wait_timeout
            .unwrap_or(DRY_RUN_PRELAUNCH_BUDGET)
            .min(DRY_RUN_PRELAUNCH_BUDGET)
    } else {
        launch_ack_deadline(request)?
    };
    let remaining = timeout.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        if request.dry_run {
            bail!(
                "dry-run {phase} did not finish within {timeout:?}; no launch was submitted, and the plan is unknown rather than refused"
            );
        }
        bail!("{phase} before command admission: command deadline expired; no launch submitted");
    }
    Ok(Some(remaining))
}

fn client_timeout(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|http| http.is_timeout())
    })
}

/// a spawn can resolve from its canonical session id. respawn must retain
/// the owner's complete result, including resume and brief-delivery metadata.
pub(crate) trait RemoteLaunchReply: Send + Sized + 'static {
    fn from_session(_id: String) -> Option<Self> {
        None
    }

    fn needs_reconciliation(&self, _token: &str, _machine: &str, _early_receipt: bool) -> bool {
        false
    }
}

impl RemoteLaunchReply for crate::commands::respawn::RespawnResult {}

impl RemoteLaunchReply for serde_json::Value {
    fn from_session(id: String) -> Option<Self> {
        Some(serde_json::json!({ "session_id": id, "reply_lost": true }))
    }

    fn needs_reconciliation(&self, token: &str, machine: &str, early_receipt: bool) -> bool {
        crate::launch_receipt::pending_receipt_from_spawn_body(self, token, machine, None)
            .is_some_and(|receipt| !early_receipt || !receipt.preparing)
    }
}

/// Run the remote launch call. A waiting caller returns at `deadline` with
/// [`LaunchAckPending`] when the reply has not arrived: the http budget is
/// that same deadline, and a timeout leaves the launch token as the
/// reconciliation authority instead of reporting the launch absent.
pub(crate) fn finish_remote_launch_ack<T, F>(
    machine_id: &str,
    launch_token: &str,
    deadline: Option<Duration>,
    early_receipt: bool,
    call: F,
) -> Result<T>
where
    T: RemoteLaunchReply,
    F: FnOnce(Duration) -> Result<T> + Send + 'static,
{
    let started = Instant::now();
    let budget = deadline.unwrap_or(REMOTE_SPAWN_CLIENT_TIMEOUT);
    let remaining = || budget.saturating_sub(started.elapsed());
    // a caller-set deadline is the whole bound: reconciling past it would hold
    // the ack for the lookup window. only the unbounded ceiling gets a grace.
    let reconcile_window = || {
        if deadline.is_some() {
            remaining()
        } else {
            remaining().max(LAUNCH_RECONCILE_GRACE)
        }
    };
    // the lookup is read-only, authenticated by the local daemon, and bound
    // to this exact target and token. never replace a settled outcome with
    // the older pending spawn reply.
    let mut accepted = false;
    let mut resolve = || {
        use crate::launch_receipt::LaunchVerdict;
        match crate::commands::status::launch_verdict_on_target(
            launch_token,
            machine_id,
            reconcile_window(),
        ) {
            LaunchVerdict::Session(id) => {
                accepted = true;
                T::from_session(id).map(Ok)
            }
            LaunchVerdict::Failed(error) => Some(Err(anyhow::anyhow!(
                "remote launch on `{machine_id}` failed to start: {error}"
            ))),
            LaunchVerdict::SettledAbsent => Some(Err(anyhow::anyhow!(
                "remote launch on `{machine_id}` failed to start: target fenced the absent launch"
            ))),
            LaunchVerdict::Pending => {
                accepted = true;
                None
            }
            _ => None,
        }
    };
    let http_timeout = budget
        .min(REMOTE_SPAWN_CLIENT_TIMEOUT)
        .max(Duration::from_millis(1));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(call(http_timeout));
    });
    let first = remaining().min(LAUNCH_ACK_NOTICE_AFTER);
    let received = match rx.recv_timeout(first) {
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            if budget > LAUNCH_ACK_NOTICE_AFTER && !remaining().is_zero() =>
        {
            // expose the recovery identity before a lookup can block on transport.
            eprintln!(
                "note: launch on `{machine_id}` is unresolved after {LAUNCH_ACK_NOTICE_AFTER:?}; still waiting. if this stops, resolve with: tm show {launch_token} (do not relaunch)"
            );
            if let Some(result) = resolve() {
                return result;
            }
            rx.recv_timeout(remaining())
        }
        other => other,
    };
    // a pending body or a lost transport reply can be older than the target's
    // session record. reconcile it once before handing back an incomplete
    // result, including for detached callers, without resubmitting the spawn.
    let unconfirmed = match &received {
        Ok(Ok(value)) => value.needs_reconciliation(launch_token, machine_id, early_receipt),
        Ok(Err(error)) => is_spawn_in_progress_error(error),
        Err(_) => true,
    };
    if unconfirmed && let Some(result) = resolve() {
        return result;
    }
    let pending = |deadline| {
        if accepted {
            return Err(anyhow::Error::new(
                crate::launch_receipt::PendingLaunchReceipt::preparing(
                    launch_token,
                    machine_id,
                    None,
                ),
            ));
        }
        Err(anyhow::Error::new(LaunchAckPending {
            machine_id: machine_id.to_string(),
            launch_token: launch_token.to_string(),
            deadline,
        }))
    };
    match received {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) if deadline.is_some() && client_timeout(&error) => {
            pending(deadline.unwrap_or_default())
        }
        Ok(Err(error)) if is_spawn_in_progress_error(&error) => {
            let receipt = if accepted {
                crate::launch_receipt::PendingLaunchReceipt::preparing(
                    launch_token,
                    machine_id,
                    None,
                )
            } else {
                crate::launch_receipt::PendingLaunchReceipt::new(launch_token, machine_id, None)
            };
            Err(anyhow::Error::new(receipt).context(format!(
                "remote spawn acknowledgement is unconfirmed: {error:#}"
            )))
        }
        Ok(Err(error)) => Err(error),
        Err(_) => pending(budget),
    }
}

/// an expired reader never claims complete output or stops a command whose
/// liveness it could not read. retain the last transport error when available.
fn waited_read_deadline_error(
    id: &str,
    timeout: Duration,
    error: Option<&anyhow::Error>,
) -> anyhow::Error {
    let detail = error
        .map(|error| format!(" ({error:#})"))
        .unwrap_or_default();
    anyhow::anyhow!(
        "session `{id}` output read deadline expired after {timeout:?}{detail}; completion is unconfirmed; current command state is unknown (no stop requested). recover output with `tm show tail {id} --full` and completion with `tm show record {id}`; cancel with `tm stop {id}`"
    )
}

/// the output read ran out of time. a published exit is named in the receipt,
/// but the caller still fails: the output it waited for never arrived, and an empty stdout
/// must not pass for a successful run. only a read that delivers every byte
/// returns the command's own code. the unread output stays recoverable with
/// `tm show tail`, and nothing is stopped.
fn settle_read_deadline(
    id: &str,
    timeout: Duration,
    owner_exit: Option<i64>,
    error: Option<&anyhow::Error>,
) -> Result<i32> {
    match owner_exit {
        Some(code) => Err(waited_unread_exit_error(id, timeout, code, error)),
        None => Err(waited_read_deadline_error(id, timeout, error)),
    }
}

/// the owner record published the command's own verdict, but its output was
/// never read. the receipt keeps the two apart: it names the exit code and
/// says the output is unavailable, and the caller fails so missing output
/// cannot pass for success.
fn waited_unread_exit_error(
    id: &str,
    timeout: Duration,
    code: i64,
    error: Option<&anyhow::Error>,
) -> anyhow::Error {
    let detail = error
        .map(|error| format!(" ({error:#})"))
        .unwrap_or_default();
    anyhow::anyhow!(
        "session `{id}` output read deadline expired after {timeout:?}{detail}; the command already exited with code {code} (reported by its owner), but its output was not read and is unavailable here. recover it with `tm show tail {id} --full`"
    )
}

/// the exit code the owner record already published. the transcript read is
/// not the only place that fact is published: `tm show record` reads this same
/// view, and a stalled `transcript?raw=true` must not hide it.
fn remote_command_exit_published(
    client: &crate::commands::federated::DaemonClient,
    id: &str,
    machine: Option<&str>,
    remaining: Duration,
) -> Option<i64> {
    if remaining.is_zero() {
        return None;
    }
    let path = crate::commands::federated::session_path(id, "");
    let view = client
        .get_json_once_with_timeout::<serde_json::Value>(&path, remaining.min(EXEC_EXIT_LOOKUP))
        .ok()?;
    crate::commands::federated::ensure_machine(&view, machine).ok()?;
    if view.get("state").and_then(|value| value.as_str()) != Some("exited") {
        return None;
    }
    view.get("exit_code").and_then(|value| value.as_i64())
}

/// A restarted daemon that has not seen the owner's session yet answers
/// either a typed unknown target or a plain 404.
pub(crate) fn owner_not_visible(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<crate::fleet::FleetError>()
            .is_some_and(|fleet| fleet.code == crate::fleet::FleetErrorCode::UnknownTarget)
            || cause
                .downcast_ref::<crate::commands::federated::DaemonNotFound>()
                .is_some()
    })
}

pub(crate) fn wait_for_session_output(
    id: &str,
    machine: Option<&str>,
    timeout: Option<Duration>,
    quiet: bool,
    launched_at: Instant,
    separate_streams: bool,
) -> Result<i32> {
    wait_for_session_output_with_read_grace(
        id,
        machine,
        timeout,
        quiet,
        launched_at,
        Duration::ZERO,
        separate_streams,
    )
}

/// A launch already returned a session id. A later wait failure must never be
/// treated as evidence that the launch was absent and submitted again.
#[derive(Debug)]
pub(crate) struct WaitedSessionError(pub anyhow::Error);

impl std::fmt::Display for WaitedSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for WaitedSessionError {}

/// A pre-admission failure: machine resolution, liveness, or placement failed
/// before anything was submitted, so no session or launch token exists. The
/// peer exec retry must not spend the caller's deadline settling a token that
/// was never sent, against the same stalled daemon that caused this failure.
#[derive(Debug)]
pub(crate) struct NoLaunchSubmitted(pub anyhow::Error);

impl std::fmt::Display for NoLaunchSubmitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for NoLaunchSubmitted {}

pub(crate) fn no_launch_submitted_error(error: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(NoLaunchSubmitted(error))
}

/// `read_grace` extends only the output reads past `timeout`: a command that
/// already exited keeps its output and code readable, while one still running
/// at `timeout` is stopped there.
fn wait_for_session_output_with_read_grace(
    id: &str,
    machine: Option<&str>,
    timeout: Option<Duration>,
    quiet: bool,
    launched_at: Instant,
    read_grace: Duration,
    separate_streams: bool,
) -> Result<i32> {
    let run_timeout = timeout.unwrap_or(DEFAULT_EXEC_TIMEOUT);
    let timeout = run_timeout.max(launched_at.elapsed() + read_grace);
    // the deadline bounds launch plus output, so the clock starts when the
    // launch did, not when the first output read runs.
    let started = launched_at;
    let remaining = timeout.saturating_sub(started.elapsed());
    // a remote read has no time left to cross the hub; a local read needs no
    // transport, so a launch that used the whole deadline still reads once and
    // then stops the command at the deadline instead of leaking it.
    if remaining.is_zero() && machine.is_some() {
        return Err(waited_read_deadline_error(id, timeout, None));
    }
    let signal_guard = stop_session_on_signal(id, machine.is_some())?;
    // resolve a label to its id once: every poll re-resolving it read the peer
    // registry and fleet projection, and one failed read refused a live exec as
    // belonging to another machine.
    let machine_id = machine
        .map(|machine| {
            crate::commands::federated::resolve_machine_id_with_timeout(machine, Some(remaining))?
                .with_context(|| format!("unknown machine `{machine}`"))
        })
        .transpose()
        .map_err(|error| waited_transport_error(id, &error))?;
    let machine = machine_id.as_deref();
    let mut client = machine
        .map(|_| {
            // read through the coordinator that admitted the launch; the local
            // cloud lane cannot reach cloud-off peers.
            crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(
                timeout.saturating_sub(started.elapsed()),
            ))
        })
        .transpose()
        .map_err(|error| waited_transport_error(id, &error))?;
    let mut cursor = 0;
    let mut stderr_cursor = 0;
    let mut stripper = crate::ansi::Stripper::default();
    let mut newlines = PtyNewlines::default();
    let mut any_output = false;
    let mut owner_exit: Option<i64> = None;
    let mut last_record_lookup = Instant::now();
    // when the last failed-read lookup ran. a failed transcript read must not
    // become one owner record read per failure (see below).
    let mut last_failure_lookup: Option<Instant> = None;
    let mut final_status_checked = false;
    let mut last_route_refresh: Option<Instant> = None;
    let mut last_read_ok: Option<Instant> = None;
    let mut idle_poll = EXEC_POLL_MIN;
    loop {
        signal_guard.wait_for_cleanup();
        let output = if let Some(remote_client) = &mut client {
            let path = crate::commands::federated::session_path(
                id,
                &format!("transcript?since={cursor}&stderr_since={stderr_cursor}&raw=true"),
            );
            let mut recovery_reported = false;
            let mut last_read_error = None;
            let response: crate::commands::tail::TranscriptResponse = loop {
                signal_guard.wait_for_cleanup();
                let remaining = timeout.saturating_sub(started.elapsed());
                // a read that was answering until the deadline cut its last
                // attempt short met the run deadline, not a lost route.
                if remaining.is_zero()
                    && owner_exit.is_none()
                    && started.elapsed() >= run_timeout
                    && last_read_ok.is_some_and(|at| at.elapsed() < EXEC_RECENT_READ_WINDOW)
                {
                    return stop_at_run_deadline(
                        id,
                        run_timeout,
                        Some(remote_client),
                        &signal_guard,
                    );
                }
                if remaining.is_zero() {
                    return settle_read_deadline(id, timeout, owner_exit, last_read_error.as_ref());
                }
                // leave time for one owner status read when the last transcript
                // attempt could consume the entire remaining observation window.
                let status_budget = if remaining <= EXEC_TRANSCRIPT_ATTEMPT
                    && owner_exit.is_none()
                    && !final_status_checked
                {
                    EXEC_EXIT_LOOKUP.min(remaining / 2)
                } else {
                    Duration::ZERO
                };
                let read_budget = remaining.min(EXEC_TRANSCRIPT_ATTEMPT) - status_budget;
                match remote_client.get_transcript_with_timeout(&path, read_budget) {
                    Ok(response) => {
                        last_read_ok = Some(Instant::now());
                        break response;
                    }
                    Err(error) => {
                        let mut remaining = timeout.saturating_sub(started.elapsed());
                        let response_body_error = error.chain().any(|cause| {
                            cause
                                .downcast_ref::<reqwest::Error>()
                                .is_some_and(|http| http.is_body() || http.is_decode())
                        });
                        let interrupted_body = response_body_error
                            && error.chain().any(|cause| {
                                cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                                    matches!(
                                        io.kind(),
                                        std::io::ErrorKind::UnexpectedEof
                                            | std::io::ErrorKind::ConnectionReset
                                            | std::io::ErrorKind::ConnectionAborted
                                            | std::io::ErrorKind::BrokenPipe
                                    )
                                })
                            });
                        // a daemon restart (every deploy) refuses connections for
                        // seconds, or drops one mid-request, while the command
                        // keeps running under its owner.
                        // once it listens again, its cloud writer and fleet sidecar
                        // still start for a few seconds and answer unavailable, and
                        // until peers project again it cannot find their sessions.
                        let missing_owner_row = owner_not_visible(&error);
                        let daemon_down = !interrupted_body && waited_transport_unavailable(&error);
                        let transient_read = !missing_owner_row
                            && !daemon_down
                            && crate::commands::federated::is_retryable_transcript_read_error(
                                &error,
                            );
                        let recoverable = missing_owner_row || daemon_down || transient_read;
                        let unread = recoverable || interrupted_body;
                        if (daemon_down || missing_owner_row)
                            && last_route_refresh
                                .is_none_or(|at| at.elapsed() >= EXEC_IDLE_POLL_MAX)
                        {
                            last_route_refresh = Some(Instant::now());
                            // A command owns its session and cursor, not a LAN
                            // address. Re-select within the same paired
                            // coordinator when that address stops answering.
                            let budget = remaining.saturating_sub(status_budget);
                            let refresh_started = Instant::now();
                            if daemon_down && !budget.is_zero() {
                                let _ = remote_client.refresh_coordinator_route(budget);
                            }
                            // a client that fell back to the local daemon while
                            // the coordinator restarted cannot see the peer's session.
                            let budget = budget.saturating_sub(refresh_started.elapsed());
                            if !budget.is_zero() {
                                let _ = remote_client.reselect_fallback_read_route(budget);
                            }
                            remaining = timeout.saturating_sub(started.elapsed());
                        }
                        // a transient read failure with the owner possibly
                        // alive: the same idempotent read resumes from the
                        // same cursor within the caller deadline. refusals
                        // never match, so they still fail on the first attempt.
                        // a failed transcript read is not a liveness answer.
                        // the record may confirm exit, but cannot grant more time
                        // or substitute for the unread output and its exact code.
                        // share the idle path's record cadence across repeated
                        // failures. each lookup pins one of the owner's few
                        // view permits past this side's timeout (its compute
                        // runs to the owner's deadline even after this read
                        // gives up), so a lookup per failed read fills the
                        // view pool with abandoned computes and every later
                        // view — this waiter's own deadline settle, `tm show
                        // record`, `tm show tail` — is shed as `owner busy ... at
                        // view admission cap` with the exit unconfirmed. the
                        // first failure still looks up at once; only repeats
                        // back off.
                        let failure_lookup_due = last_failure_lookup
                            .is_none_or(|at| at.elapsed() >= EXEC_RECORD_LOOKUP_INTERVAL);
                        let final_lookup = !status_budget.is_zero();
                        if owner_exit.is_none() && unread && (failure_lookup_due || final_lookup) {
                            final_status_checked |= final_lookup;
                            last_failure_lookup = Some(Instant::now());
                            let lookup_budget = if final_lookup {
                                remaining.min(status_budget)
                            } else {
                                remaining
                            };
                            owner_exit = remote_command_exit_published(
                                remote_client,
                                id,
                                machine,
                                lookup_budget,
                            );
                            if owner_exit.is_some() {
                                eprintln!("[tm exec] `{id}` has exited; reading its output");
                            }
                        }
                        let remaining = timeout.saturating_sub(started.elapsed());
                        if !unread {
                            return Err(waited_transport_error(id, &error));
                        }
                        if recoverable && !recovery_reported {
                            if missing_owner_row {
                                eprintln!(
                                    "[tm exec] owner session `{id}` is not visible yet; retrying the read ({remaining:?} remaining): {error:#}"
                                );
                            } else if transient_read {
                                eprintln!(
                                    "[tm exec] transcript read for `{id}` hit a transient transport failure; retrying the read ({remaining:?} remaining): {error:#}"
                                );
                            } else {
                                eprintln!(
                                    "[tm exec] daemon unreachable reading `{id}`; retrying the read ({remaining:?} remaining): {error:#}"
                                );
                            }
                            recovery_reported = true;
                        }
                        let pause = if recoverable {
                            Duration::from_millis(250)
                        } else {
                            Duration::from_millis(100)
                        };
                        std::thread::sleep(remaining.min(pause));
                        last_read_error = Some(error);
                    }
                }
            };
            response.raw.context(
                "owner daemon did not return raw command output; completion is unconfirmed",
            )?
        } else {
            crate::transcript::command_output_since(id, cursor, stderr_cursor)?
        };
        crate::commands::federated::ensure_machine(
            &serde_json::json!({"machine_id": output.machine_id}),
            machine,
        )?;
        if separate_streams && output.stderr.is_none() {
            bail!(
                "session `{id}` read route did not preserve separate command streams; output is unconfirmed; upgrade the daemon route and recover with `tm show tail {id} --full`"
            );
        }
        if output.history_truncated {
            bail!(
                "session `{id}` output was truncated before byte {}; completion output is incomplete",
                output.retained_start_offset
            );
        }
        if output.next < cursor || output.next > output.head {
            bail!("session `{id}` returned an invalid command output cursor");
        }
        let rendered = if separate_streams {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&output.bytes_b64)
                .context("invalid command stdout bytes")?;
            anyhow::ensure!(
                bytes.len() as u64 == output.next - cursor,
                "session `{id}` stdout bytes do not match its cursor; output is unconfirmed"
            );
            bytes
        } else {
            render_waited_page(&output, &mut newlines, &mut stripper)
        };
        if !rendered.is_empty() {
            // fallible write, never `print!`: a `print!` panic on a
            // closed pipe exits 0 through the panic hook, the same
            // false success the `?` on a raw write used to report.
            emit_waited_output(id, &client, &rendered)?;
            any_output = true;
        }
        let mut stderr_drained = true;
        let mut stderr_advanced = false;
        if let Some(stderr) = &output.stderr {
            if stderr.history_truncated {
                bail!(
                    "session `{id}` stderr was truncated before byte {}; completion output is incomplete",
                    stderr.retained_start_offset
                );
            }
            if stderr.next < stderr_cursor || stderr.next > stderr.head {
                bail!("session `{id}` returned an invalid stderr cursor");
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&stderr.bytes_b64)
                .context("invalid command stderr bytes")?;
            anyhow::ensure!(
                bytes.len() as u64 == stderr.next - stderr_cursor,
                "session `{id}` stderr bytes do not match its cursor; output is unconfirmed"
            );
            emit_waited_stream(id, &client, &bytes, true)?;
            stderr_advanced = stderr.next > stderr_cursor;
            stderr_cursor = stderr.next;
            stderr_drained = stderr_cursor == stderr.head;
            any_output |= !bytes.is_empty();
        }
        let advanced = output.next > cursor || stderr_advanced;
        cursor = output.next;
        // a reaped child publishes its code before the wrapper finishes
        // teardown; only the owner record's exited state settles the session.
        let exited = output.state == crate::state::State::Exited && !output.delivery_pending;
        if exited || output.capture_incomplete {
            owner_exit = output.exit_code.map(i64::from);
        }
        if exited {
            signal_guard.wait_for_cleanup();
        }
        // drain all bounded pages after exit before returning the owner's code.
        if exited && cursor == output.head && stderr_drained {
            let code = output
                .exit_code
                .context("owner session exited without a command exit code")?;
            if let Some(cr) = newlines.finish() {
                emit_waited_output(id, &client, &[cr])?;
            }
            if output.capture_incomplete {
                bail!(
                    "session `{id}`'s command exited with code {code}, but its wrapper ended before confirming output capture; recover retained output with `tm show tail {id} --full`"
                );
            }
            // a reason marks an abnormal end (a prompt that never reached a
            // command which exited first), so it shows even after output;
            // its startup-output tail repeats what was just printed.
            if !quiet && let Some(reason) = output.exit_reason {
                let reason = if any_output {
                    let first = reason.lines().next().unwrap_or_default();
                    first
                        .split_once("; startup output:")
                        .map_or(first, |(head, _)| head)
                        .to_string()
                } else {
                    reason
                };
                crate::tm_eprintln!("session `{id}` exited ({code}): {reason}");
            }
            // the command is done and its output is drained: close the
            // one-shot session now. a failed close must not rewrite a
            // command that already succeeded, so it warns instead of failing.
            if let Err(error) =
                close_waited_session(id, &client, timeout.saturating_sub(started.elapsed()))
            {
                crate::tm_eprintln!(
                    "warning: session `{id}` exited but could not be closed: {error:#}"
                );
            }
            return Ok(code);
        }
        if exited {
            if !advanced {
                bail!("session `{id}` command output stopped advancing before its final byte");
            }
            continue;
        }
        // every remote read crosses the hub with full authorization, so an
        // idle command (a lock wait, a long build) backs off to
        // EXEC_IDLE_POLL_MAX instead of costing the hub ten requests a second
        // for its whole timeout; fresh output snaps back to the fast cadence.
        idle_poll = if advanced {
            EXEC_POLL_MIN
        } else {
            std::thread::sleep(idle_poll.min(run_timeout.saturating_sub(started.elapsed())));
            if started.elapsed() < EXEC_FAST_POLL_WINDOW {
                EXEC_POLL_MIN
            } else {
                (idle_poll * 2).min(EXEC_IDLE_POLL_MAX)
            }
        };
        // a peer transcript view can stay stale (still running, no new bytes)
        // after the owner record published the exit, so an idle remote wait
        // asks the record itself on a slow cadence and, once it has exited,
        // continues reading the output within the original deadline.
        if let Some(remote_client) = &client {
            if advanced {
                last_record_lookup = Instant::now();
            } else if owner_exit.is_none()
                && last_record_lookup.elapsed() >= EXEC_RECORD_LOOKUP_INTERVAL
            {
                last_record_lookup = Instant::now();
                owner_exit = remote_command_exit_published(
                    remote_client,
                    id,
                    machine,
                    timeout.saturating_sub(started.elapsed()),
                );
                if owner_exit.is_some() {
                    eprintln!("[tm exec] `{id}` has exited; reading its output");
                }
            }
            if started.elapsed() >= run_timeout && owner_exit.is_some() {
                return settle_read_deadline(id, timeout, owner_exit, None);
            }
        }
        if started.elapsed() >= run_timeout {
            return stop_at_run_deadline(id, run_timeout, client.as_ref(), &signal_guard);
        }
    }
}

fn stop_at_run_deadline(
    id: &str,
    run_timeout: Duration,
    client: Option<&crate::commands::federated::DaemonClient>,
    signal_guard: &WaitedSignalGuard,
) -> Result<i32> {
    signal_guard.wait_for_cleanup();
    if client.is_some() {
        stop_waited_session(id, client)
            .with_context(|| format!("session `{id}` timed out; stop request failed"))?;
    } else {
        crate::commands::control_verbs::stop(id)?;
    }
    // a deadline is a failure verdict, not progress, so it prints even
    // for `--quiet` (`tm exec`): exit 124 alone never says which limit
    // ended the command.
    crate::tm_eprintln!(
        "session `{id}` stopped: its {run_timeout:?} deadline expired before the command exited"
    );
    Ok(124)
}

/// Bare `tm run` lists what it can launch instead of erroring: every runner,
/// group, and agent in the catalog, plus copy-pasteable examples.
fn print_launch_picker(cwd: Option<&Path>, machine: Option<&str>) -> Result<i32> {
    let cwd = match cwd {
        Some(cwd) => cwd.to_path_buf(),
        None => std::env::current_dir().context("read current directory")?,
    };
    let snapshot = crate::config_engine::runtime_snapshot(&cwd)
        .or_else(|_| crate::config_engine::runtime_global_snapshot())?;
    let catalog = snapshot.public_runner_catalog();
    let groups = snapshot.public_runner_groups();

    println!("tm run needs a runner, group, agent, or explicit command after `--`.");
    if machine.is_some() {
        println!("(this lists the local catalog; the target machine resolves its own.)");
    }
    println!();
    println!("runners (tm run --runner <runner>, * marks the default model):");
    let builtin: Vec<&&str> = crate::launch_shorthand::CANONICAL_HARNESS_RUNNERS
        .iter()
        .filter(|harness| !catalog.runners.iter().any(|runner| &runner.id == *harness))
        .collect();
    if catalog.runners.is_empty() && builtin.is_empty() {
        println!("  (none configured)");
    } else {
        let width = catalog
            .runners
            .iter()
            .map(|runner| runner.id.len())
            .chain(builtin.iter().map(|harness| harness.len()))
            .max()
            .unwrap_or(0);
        for runner in &catalog.runners {
            print_picker_row(width, &runner.id, &runner_suffix(runner));
        }
        for harness in builtin {
            print_picker_row(width, harness, "(built-in)");
        }
    }
    println!();
    println!("groups (tm run --group <group>):");
    if groups.is_empty() {
        println!("  (none configured)");
    } else {
        let width = groups.iter().map(|group| group.id.len()).max().unwrap_or(0);
        for group in &groups {
            print_picker_row(
                width,
                &group.id,
                &group.runners().cloned().collect::<Vec<_>>().join(", "),
            );
        }
    }
    println!();
    println!("agents (tm run --profile <agent>):");
    if snapshot.effective_agents.is_empty() {
        println!("  (none configured)");
    } else {
        let width = snapshot
            .effective_agents
            .keys()
            .map(String::len)
            .max()
            .unwrap_or(0);
        for (name, qualified) in &snapshot.effective_agents {
            let description = snapshot
                .agents
                .get(qualified)
                .and_then(|agent| agent.value.definition.description.as_deref())
                .unwrap_or("");
            print_picker_row(width, name, description);
        }
    }
    println!();
    println!("examples:");
    let example = catalog
        .runners
        .iter()
        .find(|runner| runner.available)
        .or(catalog.runners.first());
    let example_runner = example.map(|runner| runner.id.as_str()).unwrap_or("claude");
    let example_models = example.map(runner_models).unwrap_or_default();
    println!("  tm run {example_runner} -p \"triage the inbox\" -s inbox-triage");
    if let Some((model, _)) = example_models.first() {
        let model = if model.contains(' ') {
            format!("\"{model}\"")
        } else {
            model.clone()
        };
        println!("  tm run {example_runner} -m {model} -e high -p \"...\"");
    }
    if let Some(group) = groups.first() {
        println!("  tm run --group {} -p \"...\"", group.id);
    }
    if let Some((agent, _)) = snapshot.effective_agents.iter().next() {
        println!("  tm run --agent {agent} -p \"...\"");
    }
    println!("  tm run {example_runner} --machine build-host -p \"...\"");
    println!("  tm run --dry-run {example_runner}");
    println!("  tm run -- sh -c \"bun run dev\"");
    println!();
    println!("see `tm run --help` for all flags.");
    Ok(0)
}

fn print_picker_row(width: usize, name: &str, suffix: &str) {
    if suffix.is_empty() {
        println!("  {name}");
    } else {
        println!("  {name:<width$}  {suffix}", width = width);
    }
}

fn runner_suffix(runner: &crate::config_engine::PublicRunner) -> String {
    let mut parts = Vec::new();
    let models = runner_models(runner);
    if !models.is_empty() {
        let mut shown: Vec<(String, bool)> = models.iter().take(8).cloned().collect();
        if !shown.iter().any(|(_, is_default)| *is_default)
            && let Some(default) = models.iter().find(|(_, is_default)| *is_default)
        {
            shown.push(default.clone());
        }
        let mut list = shown
            .iter()
            .map(|(model, is_default)| {
                if *is_default {
                    format!("{model}*")
                } else {
                    model.clone()
                }
            })
            .collect::<Vec<_>>();
        if models.len() > shown.len() {
            list.push(format!("+{} more", models.len() - shown.len()));
        }
        parts.push(format!("models: {}", list.join(", ")));
    }
    if !runner.available {
        parts.push(
            runner
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "unavailable".to_string()),
        );
    }
    parts.join("; ")
}

/// Models the runner accepts via `-m`, as lowercase labels (what `-m`
/// matches), each flagged when it is the runner default.
fn runner_models(runner: &crate::config_engine::PublicRunner) -> Vec<(String, bool)> {
    let Some(schema) = runner.options.get("model") else {
        return Vec::new();
    };
    let default = runner.defaults.get("model");
    schema
        .values
        .iter()
        .map(|choice| {
            (
                choice.label.to_ascii_lowercase(),
                default.is_some_and(|default| default == &choice.value),
            )
        })
        .collect()
}

fn spawn_parent_id(
    explicit_parent: Option<String>,
    allow_implicit: bool,
    current_session: Option<String>,
) -> Option<String> {
    explicit_parent.or_else(|| allow_implicit.then_some(current_session).flatten())
}

/// The session that adopts a spawn issued without an explicit parent.
///
/// A plain command session with no agent, such as the one `tm exec` runs a
/// command in, exits with its command, and its exit cascades a stop to its children. A
/// worker launched from inside it belongs to the command's own parent.
fn implicit_spawn_parent() -> Option<String> {
    let id = crate::authorization::current_session()?;
    implicit_spawn_parent_of(id)
}

fn implicit_spawn_parent_of(id: String) -> Option<String> {
    match crate::session::load_record(&id) {
        Ok(record) if record.agent.is_none() && !record.harness.has_conversation_turns() => {
            record.parent_id
        }
        _ => Some(id),
    }
}

/// Does the session issuing this spawn leave what it launches at top level?
///
/// `spawn_parenting` is the migrated `structural_spawner` flag, so it belongs
/// to the agent doing the spawning, never to the agent being spawned. A
/// long-lived operator launches roots that outlive it; an ordinary agent adopts
/// what it launches, so stopping it takes its workers down with it. Reading it
/// off the requested agent instead reverses both.
///
/// It comes from the spawner's session record rather than its launch
/// environment. The two agree today, since `record.agent` is written once at
/// creation and `respawn --agent` starts a new session rather than rebinding a
/// live one. The record is still the right source: it is what every other
/// resolution reads, and a future path that rebinds a running session would
/// otherwise keep spawning under the binding its environment was stamped with.
fn spawner_detaches_what_it_launches() -> bool {
    let Some(mut id) = crate::authorization::current_session() else {
        return false;
    };
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(id.clone()) {
            return false;
        }
        let Ok(record) = crate::session::load_record(&id) else {
            return false;
        };
        let Ok(snapshot) =
            crate::config_engine::runtime_snapshot(crate::session::config_resolution_cwd(&record))
        else {
            return false;
        };
        let parenting = match record.agent.as_deref() {
            Some(agent) => snapshot
                .resolve_agent(agent)
                .map(|agent| agent.value.definition.spawn_parenting),
            // a session with no agent definition takes the rule from its
            // permission set when one is configured.
            None => record
                .permissions
                .as_deref()
                .and_then(|set| snapshot.permission_set(set))
                .and_then(|set| set.value.spawn_parenting),
        };
        if let Some(parenting) = parenting {
            return parenting == crate::config_engine::SpawnParenting::Independent;
        }
        // one-shot command sessions (for example `tm exec`) are transparent
        // to spawn ownership. Their own permission set may not carry the
        // agent's parenting rule, so continue through their recorded owner.
        if record.agent.is_some() || record.harness.has_conversation_turns() {
            return false;
        }
        let Some(owner) = record.parent_id.or(record.spawner_id) else {
            return false;
        };
        id = owner;
    }
}

pub(crate) fn resolved_spawn_request(request: &SpawnRequest) -> Result<SpawnRequest> {
    resolved_spawn_request_with_commit(request, true).map(|(resolved, _, _)| resolved)
}

pub(crate) fn planned_spawn_target(
    actor: &crate::authorization::Actor,
    cwd: &Path,
    machine_id: Option<&str>,
    parent_id: Option<&str>,
) -> crate::authorization::Resource {
    let machine_id = machine_id
        .map(str::to_string)
        .or_else(crate::machine::this_machine_id);
    let project_id = crate::projects::ProjectRecord::derive(cwd, machine_id.as_deref()).project_id;
    planned_spawn_target_for_project(actor, project_id, machine_id.as_deref(), parent_id)
}

fn planned_spawn_target_for_project(
    actor: &crate::authorization::Actor,
    project_id: String,
    machine_id: Option<&str>,
    parent_id: Option<&str>,
) -> crate::authorization::Resource {
    let machine_id = machine_id.map(str::to_string);
    let project_id = Some(project_id);
    let team_run_id = parent_id
        .and_then(|parent| session::load_record(parent).ok())
        .and_then(|record| record.team_run_id)
        .or_else(|| {
            (parent_id == Some(actor.id.as_str()))
                .then(|| actor.team_run_id.clone())
                .flatten()
        });
    crate::authorization::Resource::spawn_target(
        machine_id,
        project_id,
        parent_id.map(str::to_string),
        team_run_id,
    )
}

pub(crate) fn authorize_spawn_target(
    request: &SpawnRequest,
    actor: &crate::authorization::Actor,
    target_machine_id: Option<&str>,
) -> Result<()> {
    let cwd = request
        .cwd
        .as_deref()
        .context("spawn requires a configuration cwd")?;
    crate::authorization::authorize_spawn(
        actor,
        &planned_spawn_target(actor, cwd, target_machine_id, request.parent_id.as_deref()),
        &[],
        crate::session::now_ms(),
    )
}

/// Disable the Claude CLI's interactive auto-updater for spawned workers.
///
/// A spawned session runs detached with no human at the keyboard. When the
/// Claude CLI decides to self-update it renders a blocking "Checking for
/// updates" / "Installing update" screen that silently swallows any input
/// injected into the PTY — the session then sits idle-looking-alive forever
/// (two real incidents). `DISABLE_AUTOUPDATER=1` is the CLI's own opt-out
/// (v2.1.198 reads it as a truthy env flag), so a spawned worker never
/// self-updates mid-task. Applied only when the launch actually runs `claude`,
/// and never clobbering a value the caller set explicitly. Interactive
/// Shell-wrapper sessions (`claude` / `codex` typed directly) do not go through
/// here, so a user's attached session keeps normal update behavior.
/// The advisor tool is disabled too: a per-account `advisorModel` made agents
/// consult a second large model on every hard step and doubled usage.
fn disable_claude_autoupdater_for_spawn(
    runs_claude: bool,
    env: &mut std::collections::BTreeMap<String, String>,
) {
    if runs_claude {
        env.entry("DISABLE_AUTOUPDATER".to_string())
            .or_insert_with(|| "1".to_string());
        env.entry("CLAUDE_CODE_DISABLE_ADVISOR_TOOL".to_string())
            .or_insert_with(|| "1".to_string());
    }
}

/// Agent sessions must never pop an interactive editor on the user's desktop.
/// Setting GIT_EDITOR=true and GIT_MERGE_AUTOEDIT=no ensures git commands that
/// need a commit message fail safely if -m was not provided, rather than inheriting
/// the user's default EDITOR (e.g. GUI editor windows).
fn apply_agent_git_editor_defaults(env: &mut std::collections::BTreeMap<String, String>) {
    env.entry("GIT_EDITOR".to_string())
        .or_insert_with(|| "true".to_string());
    env.entry("GIT_MERGE_AUTOEDIT".to_string())
        .or_insert_with(|| "no".to_string());
}

/// also returns the runners a group or agent passed over, so a dry run can say
/// why it picked the runner it did
pub(crate) fn resolved_spawn_request_with_commit(
    request: &SpawnRequest,
    commit_round_robin: bool,
) -> Result<(
    SpawnRequest,
    crate::launch_plan::SelectionTrace,
    Option<String>,
)> {
    let cwd = request
        .cwd
        .as_deref()
        .context("spawn requires a configuration cwd")?;
    let actor = crate::authorization::local_actor_for_cwd(crate::session::now_ms(), cwd)?;
    resolved_spawn_request_for_actor_at_target(
        request,
        commit_round_robin,
        &actor,
        None,
        None,
        None,
        None,
        None,
    )
}

pub(crate) fn resolved_spawn_request_for_actor(
    request: &SpawnRequest,
    commit_round_robin: bool,
    actor: &crate::authorization::Actor,
    target_machine_id: Option<&str>,
) -> Result<SpawnRequest> {
    resolved_spawn_request_for_actor_with_commit(
        request,
        commit_round_robin,
        actor,
        target_machine_id,
    )
    .map(|(resolved, _, _)| resolved)
}

/// The actor-aware resolver behind every spawn, preview included. A preview
/// caller passes `commit_round_robin = false` and a `dry_run` request so the
/// delegation/model refusal comes back as data and no round-robin cursor or
/// state workspace is touched; the real launch passes `true`. One resolver, so
/// a preview and a launch resolve identical selectors.
pub(crate) fn resolved_spawn_request_for_actor_with_commit(
    request: &SpawnRequest,
    commit_round_robin: bool,
    actor: &crate::authorization::Actor,
    target_machine_id: Option<&str>,
) -> Result<(
    SpawnRequest,
    crate::launch_plan::SelectionTrace,
    Option<String>,
)> {
    resolved_spawn_request_for_actor_at_target(
        request,
        commit_round_robin,
        actor,
        target_machine_id,
        None,
        None,
        None,
        None,
    )
}

/// refusal reroutes use the ordinary resolver with a transient account exclusion.
pub(crate) fn resolved_spawn_request_excluding_account(
    request: &SpawnRequest,
    actor: &crate::authorization::Actor,
    excluded_account: Option<&crate::accounts::AccountExclusion>,
    inherited_effort: Option<(&str, &crate::config_engine::OptionValue)>,
    replacement: ReplacementBinding<'_>,
    required_harness: Option<crate::harness::Harness>,
) -> Result<SpawnRequest> {
    resolved_spawn_request_for_actor_at_target(
        request,
        true,
        actor,
        crate::machine::this_machine_id().as_deref(),
        excluded_account,
        inherited_effort,
        Some(replacement),
        required_harness,
    )
    .map(|(resolved, _, _)| resolved)
}

pub(crate) fn preview_slot_launch(
    cwd: &Path,
    parent_id: &str,
    actor: &crate::authorization::Actor,
    launch: LaunchSpec,
) -> Result<ResolvedSpawn> {
    let req = SpawnRequest {
        launch,
        finish_notice_muted: true,
        spawner_id: Some(actor.id.clone()),
        cwd: Some(cwd.to_path_buf()),
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        machine: None,
        here: false,
        parent_id: Some(parent_id.to_string()),
        adopt_session_id: None,
        kept_brief: None,
        command: Vec::new(),
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: false,
        throttle_interval_ms: None,
        lifecycle_managed: false,
        dry_run: true,
        json: false,
        quiet: true,
        env: BTreeMap::new(),
        stdin_b64: None,
        pty_raw_output: false,
        idle: false,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account: None,
        privilege_origin: None,
        launch_token: None,
    };
    resolved_spawn_request_for_actor_at_target(
        &req,
        false,
        actor,
        crate::machine::this_machine_id().as_deref(),
        None,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolved_spawn_request_for_actor_at_target(
    request: &SpawnRequest,
    commit_round_robin: bool,
    actor: &crate::authorization::Actor,
    target_machine_id: Option<&str>,
    excluded_account: Option<&crate::accounts::AccountExclusion>,
    inherited_effort: Option<(&str, &crate::config_engine::OptionValue)>,
    replacement: Option<ReplacementBinding<'_>>,
    required_harness: Option<crate::harness::Harness>,
) -> Result<(
    SpawnRequest,
    crate::launch_plan::SelectionTrace,
    Option<String>,
)> {
    let cwd = request
        .cwd
        .clone()
        .unwrap_or(std::env::current_dir().context("read current directory")?);
    let cwd = if request.exec_explicit_cwd {
        cwd
    } else {
        let identity = crate::projects::ProjectIdentity::derive(&cwd);
        crate::projects::map_spawn_cwd_onto_local_checkout(Some(cwd), identity.as_ref())?
            .context("spawn requires a configuration cwd")?
    };
    let config_context = crate::config::config_resolution_cwd(&cwd)?;
    // A launch resolves the config on disk now, not the snapshot a debounced
    // read left in place a moment ago: a runner or permission set written just
    // before the launch must not read as unknown. The refresh reuses the
    // snapshot when no watched file moved.
    let snapshot = crate::config_engine::refresh_runtime_snapshot(&config_context)?;
    let mut policy_request;
    // a dry run reports what a real launch would do now; load that would hold
    // the launch back is that report, not a failure to resolve the plan.
    let mut admission_refusal = None;
    let request = if let Some(engine) = snapshot.engine.as_ref().map(|engine| &engine.value)
        && (!request.is_raw_command()
            || crate::harness::Harness::detect(&request.command).has_conversation_turns())
    {
        policy_request = request.clone();
        policy_request.cwd = Some(cwd.clone());
        let admission = crate::launch_policy::select_local_shell(
            engine,
            &mut policy_request,
            crate::placement::LaunchRole::for_actor(
                actor,
                request.is_person_launch(&crate::events::ActionActor::from(actor)),
            ),
        );
        if request
            .env
            .contains_key(crate::task_slots::SERIES_FENCE_ENV)
        {
            admission.map_err(|error| {
                anyhow::anyhow!("{}{error:#}", crate::serve::TASK_SLOT_ADMISSION)
            })?;
        } else if request.dry_run {
            admission_refusal = admission
                .err()
                .map(|error| format!("{DRY_RUN_ADMISSION}{error:#}"));
        } else {
            admission?;
        }
        &policy_request
    } else {
        request
    };
    let resolution = SpawnResolution {
        commit_round_robin,
        actor,
        target_machine_id,
        excluded_account,
        inherited_effort,
        replacement,
        required_harness,
        cwd: &cwd,
        config_context: &config_context,
        snapshot: &snapshot,
    };
    let (resolved, trace, refusal) = resolution.resolve(request)?;
    Ok((resolved, trace, admission_refusal.or(refusal)))
}

/// marks a dry run's load admission inside its refusal. load passes, so the
/// plan output reports it apart from refusals that hold.
const DRY_RUN_ADMISSION: &str = "launch would wait for capacity: ";

type ResolvedSpawn = (
    SpawnRequest,
    crate::launch_plan::SelectionTrace,
    Option<String>,
);

#[derive(Clone, Copy)]
pub(crate) struct ReplacementBinding<'a> {
    pub record: &'a session::SessionRecord,
    pub inherit_authorization: bool,
    pub require_available: bool,
}

#[derive(Clone, Copy)]
struct SpawnResolution<'a> {
    commit_round_robin: bool,
    actor: &'a crate::authorization::Actor,
    target_machine_id: Option<&'a str>,
    excluded_account: Option<&'a crate::accounts::AccountExclusion>,
    inherited_effort: Option<(&'a str, &'a crate::config_engine::OptionValue)>,
    replacement: Option<ReplacementBinding<'a>>,
    required_harness: Option<crate::harness::Harness>,
    cwd: &'a Path,
    config_context: &'a Path,
    snapshot: &'a crate::config_engine::EffectiveConfigSnapshot,
}

impl SpawnResolution<'_> {
    fn resolve(self, request: &SpawnRequest) -> Result<ResolvedSpawn> {
        use crate::launch_shorthand::LaunchChoice;

        let mut candidates = Vec::new();
        let mut path = Vec::new();
        let mut base = request.clone();
        if !request.who.is_empty() {
            anyhow::ensure!(
                request.runner.is_none()
                    && request.group.is_none()
                    && request.command.is_empty()
                    && request.adopt_session_id.is_none(),
                "--who replaces the runner, group and inline command"
            );
            base.who.clear();
            for selector in &request.who {
                self.expand(
                    selector.resolve(self.snapshot)?,
                    &base,
                    None,
                    &mut path,
                    &mut candidates,
                )?;
            }
        } else if request.command.is_empty() {
            if let Some(agent) = request
                .agent
                .as_deref()
                .filter(|_| request.runner.is_none())
            {
                if self.snapshot.resolve_agent(agent).is_some_and(|agent| {
                    !agent.value.definition.who.is_empty()
                        || agent
                            .value
                            .definition
                            .group
                            .as_deref()
                            .is_some_and(|group| self.snapshot.group_has_selectors(group))
                }) {
                    self.expand(
                        LaunchChoice::Agent(agent),
                        &base,
                        None,
                        &mut path,
                        &mut candidates,
                    )?;
                }
            } else if let Some(group) = request.group.as_deref()
                && self.snapshot.group_has_selectors(group)
            {
                base.group = None;
                if let Some(preferred) = base.runner.take() {
                    self.expand(
                        LaunchChoice::Runner(&preferred),
                        &base,
                        None,
                        &mut path,
                        &mut candidates,
                    )?;
                }
                self.expand(
                    LaunchChoice::Group(group),
                    &base,
                    None,
                    &mut path,
                    &mut candidates,
                )?;
            }
        }
        if candidates.is_empty() {
            return resolve_spawn_candidate(self, request, None, false, None);
        }

        let probe = Self {
            commit_round_robin: false,
            ..self
        };
        let mut refused = Vec::new();
        for strict in [true, false] {
            refused.clear();
            for (label, candidate, group) in &candidates {
                let group = group.as_deref();
                match resolve_spawn_candidate(probe, candidate, Some(strict), true, group) {
                    Ok(result) if result.2.is_none() => {
                        return resolve_spawn_candidate(
                            self,
                            candidate,
                            Some(strict),
                            false,
                            group,
                        );
                    }
                    Ok((_, _, Some(reason))) => refused.push(format!("{label}: {reason}")),
                    Err(error) => refused.push(format!("{label}: {error:#}")),
                    Ok(_) => unreachable!(),
                }
            }
        }
        bail!("no available launch choice: {}", refused.join("; "))
    }

    fn expand(
        self,
        choice: crate::launch_shorthand::LaunchChoice<'_>,
        base: &SpawnRequest,
        enclosing_group: Option<&str>,
        path: &mut Vec<String>,
        candidates: &mut Vec<(String, SpawnRequest, Option<String>)>,
    ) -> Result<()> {
        use crate::launch_shorthand::{LaunchChoice, LaunchSelector};
        let mut candidate = base.clone();
        let selected = match choice {
            LaunchChoice::Runner(runner) => {
                candidate.runner = Some(runner.to_string());
                runner
            }
            LaunchChoice::Group(group) => {
                let definition = self
                    .snapshot
                    .runner_group(group)
                    .with_context(|| format!("unknown runner group `{group}`"))?;
                if self.snapshot.group_has_selectors(group) {
                    let key = format!("group:{group}");
                    anyhow::ensure!(
                        !path.contains(&key),
                        "cyclic launch selectors: {} -> {key}",
                        path.join(" -> ")
                    );
                    path.push(key);
                    for entry in definition.members() {
                        self.expand(
                            entry.parse::<LaunchSelector>()?.resolve(self.snapshot)?,
                            base,
                            enclosing_group.or(Some(group)),
                            path,
                            candidates,
                        )?;
                    }
                    path.pop();
                    return Ok(());
                }
                candidate.group = Some(group.to_string());
                group
            }
            LaunchChoice::Agent(reference) => {
                self.snapshot.ensure_agent_usable(reference)?;
                let agent = self
                    .snapshot
                    .resolve_agent(reference)
                    .with_context(|| format!("unknown profile `{reference}`"))?;
                let definition = &agent.value.definition;
                // a group can borrow a runner recipe without changing the successor's identity.
                let inherits_agent = enclosing_group.is_some()
                    && self
                        .replacement
                        .is_some_and(|source| source.record.agent.is_some());
                if candidate.agent.is_none() && !inherits_agent {
                    candidate.agent = Some(agent.qualified_id.clone());
                }
                let nested = candidate.agent.as_deref() != Some(agent.qualified_id.as_str());
                if !definition.who.is_empty()
                    || nested
                    || definition
                        .group
                        .as_deref()
                        .is_some_and(|group| self.snapshot.group_has_selectors(group))
                {
                    let key = format!("profile:{}", agent.qualified_id);
                    anyhow::ensure!(
                        !path.contains(&key),
                        "cyclic launch selectors: {} -> {key}",
                        path.join(" -> ")
                    );
                    path.push(key);
                    for selector in &definition.who {
                        let choice = selector.resolve(self.snapshot)?;
                        let global_reference;
                        let choice = if let LaunchChoice::Agent(reference) = choice
                            && agent.scope == crate::config_engine::ConfigScope::Global
                            && !reference.contains(':')
                        {
                            global_reference = format!("global:{reference}");
                            LaunchChoice::Agent(&global_reference)
                        } else {
                            choice
                        };
                        self.expand(choice, &candidate, enclosing_group, path, candidates)?;
                    }
                    for runner in definition.runner.iter().chain(&definition.runners) {
                        self.expand(
                            LaunchChoice::Runner(runner),
                            &candidate,
                            enclosing_group,
                            path,
                            candidates,
                        )?;
                    }
                    if let Some(group) = &definition.group {
                        self.expand(
                            LaunchChoice::Group(group),
                            &candidate,
                            enclosing_group,
                            path,
                            candidates,
                        )?;
                    }
                    path.pop();
                    return Ok(());
                }
                reference
            }
        };
        candidates.push((
            selected.to_string(),
            candidate,
            enclosing_group.map(str::to_string),
        ));
        Ok(())
    }
}

pub(crate) const HARNESS_HOME_PREPARED_ENV: &str = "TM_HARNESS_HOME_PREPARED";

fn resolve_declared_agent_parent_with<'a>(
    agent: &'a crate::config_engine::Sourced<crate::config_engine::AgentRecord>,
    adopt_session_id: Option<&str>,
    resolve_agent: impl Fn(
        &str,
    ) -> Option<
        &'a crate::config_engine::Sourced<crate::config_engine::AgentRecord>,
    >,
    mut lookup_live: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<Option<String>> {
    let mut visited = BTreeSet::from([agent.qualified_id.as_str()]);
    let mut next_parent = agent.value.definition.parent.as_deref();
    while let Some(parent_ref) = next_parent.map(str::trim).filter(|name| !name.is_empty()) {
        let parent_agent = resolve_agent(parent_ref);
        let identity = parent_agent.map_or(parent_ref, |parent| parent.qualified_id.as_str());
        if !visited.insert(identity) {
            break;
        }
        if let Some(id) = lookup_live(parent_ref)?
            && adopt_session_id != Some(id.as_str())
        {
            return Ok(Some(id));
        }
        next_parent = parent_agent.and_then(|parent| parent.value.definition.parent.as_deref());
    }
    Ok(None)
}

fn resolve_spawn_candidate(
    resolution: SpawnResolution<'_>,
    request: &SpawnRequest,
    ordered_strict: Option<bool>,
    probe: bool,
    enclosing_group: Option<&str>,
) -> Result<ResolvedSpawn> {
    let SpawnResolution {
        commit_round_robin,
        actor,
        target_machine_id,
        excluded_account,
        inherited_effort,
        replacement,
        required_harness,
        cwd,
        config_context,
        snapshot,
    } = resolution;
    let launch_kind = actor.launch_kind();
    let adopted = request
        .adopt_session_id
        .as_deref()
        .map(session::load_record_readonly)
        .transpose()?;
    if request
        .tier_authority
        .as_deref()
        .is_some_and(|text| text.trim().is_empty())
    {
        bail!("--tier-authority must contain an owner quote or approved plan path");
    }
    if let Some(id) = &request.execution_target
        && id != "local"
        && snapshot
            .engine
            .as_ref()
            .is_none_or(|engine| !engine.value.execution_targets.contains_key(id))
    {
        bail!("unknown execution target `{id}`");
    }
    let blocked_models = crate::policy::load_blocked_models_for(config_context)?;
    let tier_context = crate::tier_admission::tier_context_for_caller(config_context, actor)?;
    let inherited = replacement.filter(|_| request.agent.is_none());
    let inherited_agent = inherited.and_then(|source| source.record.agent.as_deref());
    let agent_reference = request.agent.as_deref().or(inherited_agent);
    if let Some(agent) = agent_reference {
        snapshot.ensure_agent_usable(agent)?;
    }
    let inherited_permissions =
        inherited.and_then(|source| source.record.relaunch_permission_override());
    let explicit_permissions = request
        .permissions
        .as_deref()
        .or(inherited_permissions.as_deref());
    let requested_permissions = if agent_reference.is_none() {
        crate::launch_plan::resolve_launch_permissions(
            snapshot,
            enclosing_group.or(request.group.as_deref()),
            explicit_permissions,
        )
    } else {
        explicit_permissions
    };
    let fitted_default = requested_permissions
        .filter(|_| agent_reference.is_none() && explicit_permissions.is_none())
        .and_then(|default| fit_default_permission(snapshot, actor, default));
    let binding = crate::authorization::resolve_session_binding(
        snapshot,
        agent_reference,
        fitted_default.as_deref().or(requested_permissions),
    )?;
    let agent = binding.agent;
    let selected_agent = agent.filter(|_| request.agent.is_some());
    let parent_id =
        if let Some(agent) = agent.filter(|agent| agent.value.definition.parent.is_some()) {
            let client = crate::commands::federated::DaemonClient::load_fleet()?;
            resolve_declared_agent_parent_with(
                agent,
                request.adopt_session_id.as_deref(),
                |name| snapshot.resolve_agent(name),
                |parent| {
                    Ok(
                        crate::session_placement::live_session(&client, parent)?.and_then(|view| {
                            view.get("id")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                        }),
                    )
                },
            )?
        } else {
            request.parent_id.clone()
        };
    let authorize_permission = |permission: &crate::config_engine::Sourced<
        crate::config_engine::PermissionSetDefinition,
    >,
                                model_floor: bool|
     -> Result<Option<String>> {
        let inherited = replacement.is_some_and(|source| {
            source.inherit_authorization
                && source.record.agent.as_deref() == agent.map(|agent| agent.qualified_id.as_str())
                && source.record.permissions.as_deref() == Some(permission.qualified_id.as_str())
        });
        let delegated = if inherited {
            &[][..]
        } else {
            &permission.value.grants
        };
        match crate::authorization::authorize_spawn(
    actor,
    &planned_spawn_target(actor, cwd, target_machine_id, parent_id.as_deref()),
    delegated,
    crate::session::now_ms(),
)
.map_err(|err| {
    if crate::authorization::can_delegate(actor, delegated) {
        return err;
    }
    if model_floor {
        return anyhow::anyhow!(
            "{err}: the resolved model requires `{}`; ask a session that holds it to launch this model",
            permission.qualified_id,
        );
    }
    // a group's default set (group_permissions) can exceed what the
    // launching session holds; say which set was asked for and why.
    let source = match (explicit_permissions, request.group.as_deref()) {
        (None, Some(group)) if agent.is_none() => {
            format!(", the default for group `{group}`")
        }
        _ => String::new(),
    };
    let held = session::load_record(&actor.id)
        .ok()
        .and_then(|record| record.permissions)
        .map(|held| format!(" you hold `{held}`;"))
        .unwrap_or_default();
    anyhow::anyhow!(
        "{err}: this launch asks for `{}`{source};{held} pass --permissions with a set you hold, or ask a session that holds `{}` to launch it",
        permission.qualified_id,
        permission.qualified_id,
    )
}) {
    Ok(()) => Ok(None),
    Err(err) if request.dry_run => Ok(Some(err.to_string())),
    Err(err) => Err(err),
}
    };
    let mut refusal = authorize_permission(binding.permissions, false)?;
    // an approved agent recipe names its runner explicitly and takes no caller
    // model/effort overrides; a group-backed agent or any override escalating
    // to xl-tier enforces normally. No prompt or env flag approves xl. A
    // fresh respawn merges inherited captured options into `options`, so it
    // evaluates the same predicate against caller input only and threads the
    // verdict through the request instead of letting inheritance masquerade
    // as an explicit override.
    let mut via_named_agent = request.tier_via_named_agent
        || selected_agent.is_some_and(|agent| {
            let definition = &agent.value.definition;
            (definition.runner.is_some() || !definition.runners.is_empty())
                && !request.options.contains_key("model")
                && !request.options.contains_key("effort")
                && request.effort_level.is_none()
        });
    let person = request.is_person_launch(&crate::events::ActionActor::from(actor));
    let allow_paused = !replacement.is_some_and(|source| source.require_available)
        && ordered_strict != Some(true)
        && (person || (ordered_strict.is_none() && request.allows_signed_out_login()));
    let mut model_policy = Some(crate::launch_plan::LaunchModelPolicy {
        rules: &blocked_models,
        tier_rules: &tier_context.rules,
        tier_sizes: &tier_context.sizes,
        tier_caller_size: tier_context.caller_size,
        human: person,
        tier_operator: actor.has_operator_tier_authority() || request.continues_admitted_session(),
        tier_authority: request.tier_authority.as_deref(),
        via_named_agent,
    });

    if selected_agent.is_some()
        && ((ordered_strict.is_none() && request.group.is_some())
            || (!request.command.is_empty()
                && request.runner.is_none()
                && request.adopt_session_id.is_none()))
    {
        bail!("an agent definition owns runner selection; remove --group and the inline command");
    }
    let account_request = LaunchAccountRequest {
        model: None,
        agent: agent
            .as_ref()
            .map(|record| record.id.clone())
            .or_else(|| request.agent.clone()),
        selector: request.account.clone(),
        strategy: request.account_strategy,
        pool: request.account_pool.clone(),
        pinned_home: crate::commands::resume::pinned_unnamed_codex_home(request),
        excluded_account: excluded_account.cloned(),
    };
    let mut trace = crate::launch_plan::SelectionTrace::default();
    let mut selected_group = enclosing_group.map(str::to_string);
    let approved_repo = adopted
        .as_ref()
        .and_then(|record| record.launch_receipt.as_ref())
        .and_then(|receipt| receipt.contributor_repo.as_deref());
    let mut selection_hints = request.selection.clone();
    let contributor_repo =
        if !selection_hints.private && (selection_hints.contributor || approved_repo.is_some()) {
            crate::git::origin_url(cwd)
                .as_deref()
                .and_then(crate::model_selection::normalize_origin)
                .filter(|repo| selection_hints.contributor || approved_repo == Some(repo.as_str()))
        } else {
            None
        };
    selection_hints.contributor |= contributor_repo.is_some();
    // A read-only preview must not execute a configured `!command` env
    // indirection; the same resolver runs with the mode that refuses it.
    let resolution_mode = if request.dry_run {
        crate::launch_plan::LaunchResolutionMode::Preview
    } else {
        crate::launch_plan::LaunchResolutionMode::Launch
    };
    if ordered_strict.is_some() && (enclosing_group.is_some() || request.group.is_some()) {
        via_named_agent = false;
        if let Some(policy) = model_policy.as_mut() {
            policy.via_named_agent = false;
        }
    }
    let runner_admission = crate::launch_policy::RunnerAdmission::default();
    let overrides = crate::launch_plan::LaunchOverrides {
        compact_at: request.compact_at,
        options: Some(&request.options),
        effort_level: request.effort_level.as_deref(),
        inherited_effort,
        inline_mode: request.inline_mode,
        inline_capture_provider_raw: request.inline_capture_provider_raw,
        model_policy,
        resolution_mode,
        explicit_machine: request.machine.is_some(),
        selection: Some(&selection_hints),
        person,
        allow_paused,
        likeliest: false,
        execution_target: crate::execution_target::is_explicit(request),
        required_harness,
        runner_admission: (!person || request.account.is_none()).then_some(&runner_admission),
        runner_group: false,
        skip_prepare_home: false,
    };
    let runner = if let Some(runner) = request.runner.as_ref().filter(|_| ordered_strict.is_some())
    {
        let selection = crate::launch_plan::select_available_runner(
            snapshot,
            crate::launch_plan::RunnerTiers {
                name: enclosing_group,
                tiers: &[vec![runner.clone()]],
                keep: 1.0,
            },
            agent,
            overrides,
            Some(cwd),
            &account_request,
        )?;
        if selection.runner.is_none() {
            bail!(
                "runner `{runner}` is unavailable{}",
                crate::launch_plan::format_runner_skips(&selection.skipped)
            );
        }
        trace = selection.into_trace();
        Some(runner.clone())
    } else if let Some(agent) = selected_agent {
        if let Some(requested) = request.runner.as_deref() {
            Some(requested.to_string())
        } else {
            let selected = request
                .group
                .as_deref()
                .and_then(|id| snapshot.runner_group(id));
            let (agent_tiers, agent_keep) = if let Some(group) = selected {
                (group.tiers.clone(), group.keep)
            } else {
                snapshot
                    .tiers_for_agent(&agent.value.definition)
                    .map_err(anyhow::Error::msg)?
            };
            let selection = crate::launch_plan::select_runner_with_fallback(
                snapshot,
                crate::launch_plan::RunnerTiers {
                    name: request
                        .group
                        .as_deref()
                        .or_else(|| crate::launch_plan::agent_group_name(&agent.value.definition)),
                    tiers: &agent_tiers,
                    keep: agent_keep,
                },
                (selected.is_none()
                    && (agent.value.definition.runner.is_some()
                        || !agent.value.definition.runners.is_empty()))
                .then_some(agent.value.definition.group.as_deref())
                .flatten(),
                Some(agent),
                overrides,
                Some(cwd),
                &account_request,
            )?;
            let Some(runner) = selection.runner.clone() else {
                bail!(
                    "profile `{}` has no available runner{}",
                    agent.qualified_id,
                    crate::launch_plan::format_runner_skips(&selection.skipped)
                );
            };
            selected_group = selected_group.or_else(|| {
                selection
                    .report
                    .as_ref()
                    .filter(|report| {
                        !report.fallback_from.is_empty()
                            || (agent.value.definition.runner.is_none()
                                && agent.value.definition.runners.is_empty())
                    })
                    .map(|report| report.group.clone())
            });
            trace = selection.into_trace();
            Some(runner)
        }
    } else {
        match (&request.runner, &request.group, request.command.is_empty()) {
            (Some(runner), None, _) => Some(runner.clone()),
            (preferred, Some(group), _) => {
                if preferred.is_some() && !request.command.is_empty() {
                    bail!(
                        "a preferred runner with a fallback group requires structured options, not inline command arguments"
                    );
                }
                let definition = snapshot
                    .engine
                    .as_ref()
                    .and_then(|engine| engine.value.runner_groups.get(group))
                    .with_context(|| format!("unknown runner group `{group}`"))?;
                let preferred_tiers = preferred.as_ref().map(|runner| vec![vec![runner.clone()]]);
                let selection = crate::launch_plan::select_runner_with_fallback(
                    snapshot,
                    crate::launch_plan::RunnerTiers {
                        name: preferred.is_none().then_some(group.as_str()),
                        tiers: preferred_tiers.as_deref().unwrap_or(&definition.tiers),
                        keep: if preferred.is_some() {
                            1.0
                        } else {
                            definition.keep
                        },
                    },
                    preferred.as_ref().map(|_| group.as_str()),
                    agent,
                    overrides,
                    Some(cwd),
                    &account_request,
                )?;
                let Some(runner) = selection.runner.clone() else {
                    bail!(
                        "runner group `{group}` has no available runner{}",
                        crate::launch_plan::format_runner_skips(&selection.skipped)
                    );
                };
                trace = selection.into_trace();
                selected_group = selected_group.or_else(|| {
                    (preferred.is_none()
                        || trace
                            .report
                            .as_ref()
                            .is_some_and(|report| !report.fallback_from.is_empty()))
                    .then(|| group.clone())
                });
                Some(runner)
            }
            (None, None, false) => None,
            (None, None, true) => {
                if let Some(crate::config_engine::OptionValue::String(model)) =
                    request.options.get("model")
                {
                    if let Ok(parsed) =
                        crate::launch_shorthand::resolve_runner_spec(model, snapshot)
                    {
                        if let Some(inferred) = parsed.runner {
                            Some(inferred)
                        } else {
                            bail!(
                                "run requires a runner, group, agent, or explicit command after --"
                            )
                        }
                    } else {
                        bail!("run requires a runner, group, agent, or explicit command after --")
                    }
                } else {
                    bail!("run requires a runner, group, agent, or explicit command after --")
                }
            }
        }
    };
    if trace
        .report
        .as_ref()
        .is_some_and(|report| !report.fallback_from.is_empty())
    {
        via_named_agent = false;
        if let Some(policy) = model_policy.as_mut() {
            policy.via_named_agent = false;
        }
    }
    let plan = crate::launch_plan::compile_from_config_with_context(
        snapshot,
        crate::launch_plan::LaunchCompileRequest {
            runner: runner.as_deref(),
            agent,
            client_command: request.command.clone(),
            overrides: crate::launch_plan::LaunchOverrides {
                model_policy,
                skip_prepare_home: true,
                runner_group: selected_group.is_some(),
                ..overrides
            },
            cwd: Some(cwd),
            account_request: &account_request,
            commit_round_robin,
        },
    )?;
    if required_harness.is_some_and(|required| plan.harness(snapshot) != Some(required)) {
        bail!("automatic recovery must retain the session harness");
    }
    let allow_signed_out_login = allow_paused;
    if (ordered_strict.is_some() || replacement.is_some_and(|source| source.require_available))
        && let Some(refusal) = crate::launch_plan::plan_capacity_refusal(&plan, allow_paused)
    {
        bail!("{refusal}");
    }
    if let Some(account) = plan.account.as_ref() {
        // a pause steers new launches; a session continuing on its own
        // recorded account runs through it. every other check still applies.
        let continues_paused_account = account.status_at_start
            == crate::accounts::AccountStatus::Paused
            && request.adopt_session_id.as_deref().is_some_and(|id| {
                session::load_record_readonly(id).is_ok_and(|record| {
                    record.launch_account.as_ref().is_some_and(|recorded| {
                        recorded.provider == account.provider
                            && recorded.name.is_some()
                            && recorded.name == account.name
                    })
                })
            });
        if account.status_at_start == crate::accounts::AccountStatus::Paused
            && !continues_paused_account
            && !person
        {
            bail!(
                "refusing paused {} account `{}` without an explicit person choice",
                account.provider,
                account.name.as_deref().unwrap_or("unknown")
            );
        }
        if continues_paused_account {
            let provider = crate::accounts::AccountProvider::parse(&account.provider)?;
            let name = account
                .name
                .as_deref()
                .context("continued account has no name")?;
            let status = crate::accounts::continuation_account_status(snapshot, &provider, name)?;
            let unpaused = crate::accounts::LaunchAccountMetadata {
                status_at_start: status.status,
                ..account.clone()
            };
            crate::accounts::ensure_explicit_account_usable(
                &unpaused,
                allow_signed_out_login,
                person,
            )?;
        } else {
            crate::accounts::ensure_explicit_account_usable(
                account,
                allow_signed_out_login,
                person,
            )?;
        }
    }
    let runner_options =
        serde_json::to_string(&plan.options).context("serialize effective runner options")?;
    let runs_claude = crate::config::command_runs_claude(&plan.command);
    let harness = crate::harness::Harness::detect(&plan.command);
    let mut env = plan.env;
    for (key, value) in request.env.clone() {
        if plan.compact_at.is_some() && session::RUNNER_COMPACTION_ENV_KEYS.contains(&key.as_str())
        {
            continue;
        }
        env.insert(key, value);
    }
    if snapshot
        .local_machine_policy()
        .is_some_and(|policy| policy.allowed_accounts.is_some())
        && let Some(account) = &plan.account
        && let Some(name) = &account.name
    {
        // caller environment cannot replace the policy-approved account home.
        env.extend(crate::accounts::account_env_base(
            snapshot,
            &crate::accounts::AccountProvider::parse(&account.provider)?,
            name,
        )?);
    }
    // the record's account is the home the child runs in. caller env can
    // carry a previous home; leaving that in place names one account while
    // the process writes another.
    if let Some(account) = &plan.account {
        crate::accounts::apply_account_identity_env(&mut env, account)?;
    }
    // During outer selector probing, check read-only sign-in blockers without
    // running prepareHome or mutating rejected candidates.
    if probe
        && plan.runner.is_some()
        && !allow_signed_out_login
        && let Some(account) = plan.account.as_ref()
        && let Some(home) = account.home.as_deref()
        && let Some(reason) =
            crate::accounts::harness_sign_in_refusal(&account.provider, Some(Path::new(home)))
    {
        bail!("{reason}");
    }
    let default_from_model = agent.is_none()
        && request.group.is_none()
        && explicit_permissions.is_none()
        && request.runner.is_some()
        && request.adopt_session_id.is_none();
    let model_permission = plan
        .runner
        .as_ref()
        .and_then(|_| model_permission_for_command(snapshot, &plan.command, &env, cwd));
    let inferred_permission = model_permission.and_then(|(reference, group)| {
        (default_from_model && group.is_none()).then_some(reference)
    });
    let fitted_model =
        inferred_permission.and_then(|default| fit_default_permission(snapshot, actor, default));
    let binding = if let Some(permission) = fitted_model.as_deref().or(inferred_permission) {
        crate::authorization::resolve_session_binding(snapshot, None, Some(permission))?
    } else {
        binding
    };
    let floor = model_permission.and_then(|(_, group)| {
        let group = group?;
        let floor = crate::authorization::resolve_model_permission_floor(
            snapshot,
            group,
            &binding.permissions.value,
            agent.map(|agent| agent.scope),
        )?;
        Some((group, floor))
    });
    let permission = floor.map_or(binding.permissions, |(_, permission)| permission);
    env.remove(MODEL_PERMISSION_ENV);
    env.remove(MODEL_PERMISSION_FLOOR_ENV);
    if let Some((group, _)) = floor {
        env.insert(MODEL_PERMISSION_FLOOR_ENV.to_string(), group.to_string());
    }
    if inferred_permission.is_some() || floor.is_some() {
        env.insert(
            MODEL_PERMISSION_ENV.to_string(),
            permission.qualified_id.clone(),
        );
        refusal = authorize_permission(permission, floor.is_some())?;
    }
    let permissions = binding
        .explicit_permission
        .then(|| binding.permissions.qualified_id.clone());
    let mut launch_receipt = plan
        .runner
        .as_deref()
        .map(|runner| {
            let machine_id = crate::machine::this_machine_id()
                .context("resolve target machine identity for launch receipt")?;
            let project = crate::projects::ProjectRecord::derive(cwd, Some(&machine_id));
            snapshot.launch_receipt(crate::config_engine::LaunchReceiptRequest {
                machine_id: &machine_id,
                project_id: Some(&project.project_id),
                runner_id: runner,
                options: &plan.options,
                account: plan.account.as_ref(),
                permission_set: Some(permission.qualified_id.as_str()),
                mode: plan.mode,
                resolved_at_ms: crate::session::now_ms(),
            })
        })
        .transpose()?;
    if let Some(receipt) = launch_receipt.as_mut() {
        receipt.compact_at = plan.compact_at;
        receipt.compaction = plan.compaction.clone();
        receipt.runner_group = selected_group;
        receipt.lane_task = replacement.and_then(|source| recorded_lane_task(source.record));
        receipt.task_id = replacement
            .and_then(|source| source.record.launch_receipt.as_ref())
            .and_then(|receipt| receipt.task_id.clone());
        receipt.selection = trace.report.clone();
        receipt.contributor_repo = contributor_repo;
        // raw harness argv can override the effective option captured in the
        // receipt. until those values are canonicalized, their origin is unknown.
        receipt.effort_is_explicit = if let Some(record) = &adopted {
            // native resume adopts this durable identity. copied effective options
            // do not become caller intent, and an absent source stays unknown.
            record
                .launch_receipt
                .as_ref()
                .and_then(|receipt| receipt.effort_is_explicit)
        } else {
            crate::session::efforts_from_command(&request.command)
                .next()
                .is_none()
                .then(|| request.options.contains_key("effort") || request.effort_level.is_some())
        };
    }
    // Launch receipts are daemon-owned facts. A caller may provide extra
    // harness environment, but cannot forge or replace the receipt that the
    // target machine records.
    env.remove("TM_LAUNCH_RECEIPT");
    // Privilege origins are daemon-attested the same way: a caller env value
    // would become the record's origin, so strip it and stamp only the
    // resolved attestation. The shell's own runner options are untouched.
    env.remove(crate::policy::PRIVILEGE_ORIGIN_ENV);
    if let Some(origin) = request.privilege_origin.as_ref() {
        env.insert(
            crate::policy::PRIVILEGE_ORIGIN_ENV.to_string(),
            serde_json::to_string(origin).context("serialize privilege origin")?,
        );
    }
    env.remove("TM_COMPACT_AT_OVERRIDE");
    if let Some(tokens) = request.compact_at {
        env.insert("TM_COMPACT_AT_OVERRIDE".to_string(), tokens.to_string());
    }
    // a new launch that names a parent session was started by an agent, even
    // when its shell reached the daemon without session credentials (ssh,
    // `tm exec` on the target): recording it as a human launch would refuse
    // the parent's own `tm stop`.
    let launch_kind =
        if launch_kind.is_human() && parent_id.is_some() && request.adopt_session_id.is_none() {
            crate::authorization::ActorKind::AgentSession
        } else {
            launch_kind
        };
    env.insert(
        crate::authorization::LAUNCH_ACTOR_KIND_ENV.to_string(),
        serde_json::to_string(&launch_kind).context("encode authenticated launch actor kind")?,
    );
    env.insert(
        FIRST_PROMPT_ACTOR_ENV.to_string(),
        serde_json::to_string(&crate::events::ActionActor::from(actor))
            .context("encode authenticated first prompt actor")?,
    );
    disable_claude_autoupdater_for_spawn(runs_claude, &mut env);
    apply_agent_git_editor_defaults(&mut env);
    env.insert(
        "TM_CONFIG_REVISION".to_string(),
        plan.config_revision.clone(),
    );
    env.insert("TM_RUNNER_OPTIONS".to_string(), runner_options);
    if let Some(clamp) = plan.cpu_clamp {
        env.insert(CPU_CLAMP_ENV.to_string(), clamp.as_str().to_string());
    }
    match plan.execution {
        crate::config_engine::RunnerExecution::Process => {
            env.insert(RUNNER_EXECUTION_ENV.to_string(), "process".to_string());
        }
        crate::config_engine::RunnerExecution::Embedded { engine } => {
            let name = match engine {
                crate::config_engine::EmbeddedEngine::Fx => "fx",
                crate::config_engine::EmbeddedEngine::Grok => "grok",
                crate::config_engine::EmbeddedEngine::Acp => "acp",
            };
            env.insert(RUNNER_EXECUTION_ENV.to_string(), format!("embedded:{name}"));
        }
    }
    if let Some(provider) = plan.provider.as_deref() {
        env.insert(PROVIDER_ROUTE_ENV.to_string(), provider.to_string());
    }
    if let Some(schema) = &plan.runner_schema {
        env.insert(
            "TM_RUNNER_SCHEMA".to_string(),
            serde_json::to_string(schema).context("serialize resolved runner schema")?,
        );
    }
    env.insert("TM_RUNNER_MODE".to_string(), plan.mode.as_str().to_string());
    env.insert(
        CONFIG_CONTEXT_ENV.to_string(),
        config_context.to_string_lossy().to_string(),
    );
    if let Some(runner) = plan.runner.as_deref() {
        env.insert("TM_RUNNER".to_string(), runner.to_string());
    }
    if let Some(receipt) = launch_receipt {
        env.insert(
            "TM_LAUNCH_RECEIPT".to_string(),
            serde_json::to_string(&receipt).context("serialize launch receipt")?,
        );
    }
    let mut resolved_cwd = cwd.to_path_buf();
    if let Some(agent) = agent {
        let mut instructions = agent.value.prompt.clone();
        if !probe
            && !request.dry_run
            && let Some((_, settings)) = snapshot
                .legacy_inbox_profile()
                .filter(|(profile, _)| profile.qualified_id == agent.qualified_id)
        {
            let workspace = match settings.workspace.strip_prefix("~") {
                Ok(relative) => crate::paths::login_home_dir()?.join(relative),
                Err(_) => crate::paths::state_dir()?.join(&settings.workspace),
            };
            let path = workspace.join("preferences.md");
            if let Ok(preferences) = fs::read_to_string(&path)
                && !preferences.trim().is_empty()
            {
                use std::fmt::Write as _;
                let _ = write!(
                    instructions,
                    "\n\n## Memory: {}\n\n{preferences}",
                    path.display()
                );
            }
        }
        env.insert(AGENT_INSTRUCTIONS_NAME_ENV.to_string(), agent.id.clone());
        env.insert(
            AGENT_INSTRUCTIONS_SOURCE_ENV.to_string(),
            agent.path.to_string_lossy().to_string(),
        );
        env.insert(
            AGENT_INSTRUCTIONS_TEXT_ENV.to_string(),
            instructions.clone(),
        );
        resolved_cwd = match agent.value.definition.workspace.kind {
            crate::config_engine::AgentWorkspaceKind::Project => resolved_cwd,
            crate::config_engine::AgentWorkspaceKind::State => crate::paths::state_dir()?
                .join("state")
                .join("agents")
                .join(agent.scope.qualifier())
                .join(&agent.id),
            crate::config_engine::AgentWorkspaceKind::Path => {
                let path = agent
                    .value
                    .definition
                    .workspace
                    .path
                    .clone()
                    .context("path workspace has no path")?;
                // global agents name machine-portable checkouts as `~/<repo>`.
                match path.strip_prefix("~") {
                    Ok(relative) => crate::paths::login_home_dir()?.join(relative),
                    Err(_) => path,
                }
            }
        };
        if agent.value.definition.workspace.kind == crate::config_engine::AgentWorkspaceKind::State
            && !request.dry_run
            && !probe
        {
            fs::create_dir_all(&resolved_cwd).with_context(|| {
                format!("create agent state workspace {}", resolved_cwd.display())
            })?;
            // agy has no system-prompt flag; it reads its workspace AGENTS.md.
            // a state workspace belongs to this agent alone, so the body is
            // written there and the session starts with it as its context.
            // every other harness receives the role through the launch, so
            // reconcile the file rather than leave an older runner's role.
            sync_state_workspace_role(
                &resolved_cwd,
                &instructions,
                crate::harness::Harness::detect(&plan.command),
            )?;
        }
    }
    // Prepare the winning launch plan's harness home once, AFTER resolved_cwd
    // (including agent state/path workspaces) is finalized. Outer selector
    // probes skip prepareHome; dry-run/preview runs readonly=true.
    let harness_script_name = match harness {
        crate::harness::Harness::Agy => Some("agy"),
        crate::harness::Harness::Claude => Some("claude"),
        _ => None,
    };
    if !probe
        && let Some(script_name) =
            harness_script_name.filter(|name| crate::scripts::has_account_harness(name))
    {
        let script_home: Option<PathBuf> = match harness {
            crate::harness::Harness::Agy => Some(crate::activity::agy_home(&env)),
            crate::harness::Harness::Claude => env
                .get("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from)),
            _ => None,
        };
        let prepared = crate::scripts::harness_prepare_home(
            script_name,
            script_home.as_deref(),
            // a dry run plans a worktree it never creates, so its script starts in the default cwd.
            Some(resolved_cwd.as_path()).filter(|cwd| !request.dry_run || cwd.is_dir()),
            crate::scripts::HarnessPreparePurpose::Launch,
            request.dry_run,
        );
        match prepared {
            Ok(Some(prepared)) => {
                for key in &prepared.env_remove {
                    env.remove(key);
                }
                env.extend(prepared.env);
                if !request.dry_run {
                    env.insert(HARNESS_HOME_PREPARED_ENV.to_string(), "1".to_string());
                }
                // configured automated launches cannot hand a prompt to a login picker.
                if plan.runner.is_some()
                    && !allow_signed_out_login
                    && let Some(reason) = prepared.blocker
                {
                    bail!("{reason}");
                }
            }
            Ok(None) => {}
            Err(error) => {
                if harness == crate::harness::Harness::Agy
                    && plan.runner.is_some()
                    && !allow_signed_out_login
                {
                    return Err(error);
                }
                tracing::warn!(
                    harness = script_name,
                    "prepare harness home failed: {error:#}"
                );
            }
        }
    }
    let sidecars_off = request.sidecars_off || plan.sidecars == Some(false);
    let throttle_interval_ms = if agent.is_some_and(|agent| agent.value.definition.inbox.is_some())
    {
        plan.throttle_interval_ms
    } else {
        request.throttle_interval_ms.or(plan.throttle_interval_ms)
    };
    let prompt_override = request.prompt_override.clone().or_else(|| {
        (plan.mode != crate::config_engine::RunnerMode::Terminal
            && !request.idle
            && request.adopt_session_id.is_none()
            && request.task.is_none()
            && agent.is_some_and(|agent| {
                agent.value.definition.lifecycle.start
                    == crate::config_engine::AgentStart::Proactive
            }))
        .then(|| AGENT_KICKOFF_PROMPT.to_string())
    });
    let mut resolved = SpawnRequest {
        launch: LaunchSpec {
            selection: request.selection.clone(),
            compact_at: plan.compact_at,
            agent: plan.agent,
            permissions,
            runner: plan.runner,
            account: request.account.clone(),
            account_strategy: request.account_strategy,
            account_pool: request.account_pool.clone(),
            artifact_overrides: request.artifact_overrides.clone(),
            prompt_override,
            tier_authority: request.tier_authority.clone(),
            slug: request
                .slug
                .clone()
                .or_else(|| agent.map(|agent| agent.id.clone())),
            task: request.task.clone(),
            worktree: request.worktree.clone(),
            execution_target: request
                .execution_target
                .as_ref()
                .filter(|id| id.as_str() != "local")
                .cloned(),
            no_hydrate: request.no_hydrate,
            in_place: request.in_place,
            ..Default::default()
        },
        cwd: Some(resolved_cwd),
        target_cwd: None,
        cwd_implicit: request.cwd_implicit,
        exec_explicit_cwd: request.exec_explicit_cwd,
        machine: request.machine.clone(),
        here: request.here,
        parent_id,
        spawner_id: request.spawner_id.clone(),
        adopt_session_id: request.adopt_session_id.clone(),
        kept_brief: None,
        command: plan.command,
        inline_mode: Some(plan.mode),
        inline_capture_provider_raw: Some(plan.capture_provider_raw),
        sidecars_off,
        throttle_interval_ms,
        lifecycle_managed: request.lifecycle_managed,
        finish_notice_muted: request.finish_notice_muted,
        dry_run: request.dry_run,
        json: request.json,
        quiet: request.quiet,
        env,
        stdin_b64: request.stdin_b64.clone(),
        idle: request.idle,
        tier_via_named_agent: via_named_agent,
        wait: request.wait,
        wait_timeout: request.wait_timeout,
        pty_raw_output: request.pty_raw_output,
        launch_account: plan.account,
        privilege_origin: request.privilege_origin.clone(),
        launch_token: request.launch_token.clone(),
    };
    if !probe
        && agent.is_some_and(|agent| {
            agent.value.definition.isolation == Some(crate::config_engine::AgentIsolation::ReadOnly)
        })
    {
        apply_read_only_isolation(&mut resolved)?;
    }
    Ok((resolved, trace, refusal))
}

/// Enforce an agent's `read-only` isolation by construction so the reviewer
/// physically cannot modify the author's repo or push, while still reading the
/// author's work (including uncommitted changes).
///
/// Codex and Claude have different sandbox shapes, so the enforcement differs:
/// - **codex** has a true `read-only` OS sandbox that denies ALL writes and
///   network (no worktree needed). The reviewer returns its verdict as ordinary
///   terminal output, which remains observable in the session event log.
/// - **Claude** has only a workspace-write bash sandbox (the cwd stays writable)
///   and its Edit/Write tools bypass the sandbox, so we combine three things: a
///   throwaway detached worktree as the cwd (any write lands there, not the
///   author's repo), the bash sandbox with `denyWrite` over the author's repo,
///   and `--disallowedTools` removing the edit tools (honored even under
///   `--dangerously-skip-permissions`). Reads of the author's repo stay allowed,
///   and `network.allowLocalBinding` keeps the loopback daemon reachable so the
///   reviewer can still report over Team Machine (see `apply_claude_read_only`).
fn apply_read_only_isolation(request: &mut SpawnRequest) -> Result<()> {
    match crate::harness::Harness::detect(&request.command) {
        crate::harness::Harness::Codex => {
            apply_codex_read_only(request);
            Ok(())
        }
        crate::harness::Harness::Claude => apply_claude_read_only(request),
        _ => bail!("the selected harness does not support read-only agent isolation"),
    }
}

/// codex: launch under its `read-only` OS sandbox. Injecting the sandbox flags
/// also makes `apply_codex_launch_defaults` skip the usual
/// `--dangerously-bypass-approvals-and-sandbox`, so the reviewer never runs
/// unconfined.
fn apply_codex_read_only(request: &mut SpawnRequest) {
    let mut command = if request.command.is_empty() {
        vec!["codex".to_string()]
    } else {
        std::mem::take(&mut request.command)
    };
    // isolation is authoritative: strip any explicit full-access flags so a
    // caller can't spawn a nominally-isolated reviewer that is actually yolo.
    command.retain(|arg| {
        arg != "--dangerously-bypass-approvals-and-sandbox"
            && arg != "--dangerously-bypass-hook-trust"
    });
    let insert_at = command.len().min(1);
    command.splice(
        insert_at..insert_at,
        [
            "--sandbox".to_string(),
            "read-only".to_string(),
            "--ask-for-approval".to_string(),
            "never".to_string(),
        ],
    );
    request.command = command;
}

/// claude: run in a throwaway detached worktree off HEAD (so any write lands in
/// the throwaway, never the author's repo), with the bash sandbox denying writes
/// to the author's repo and the edit tools removed. The tree is a managed
/// worktree, so `_session` releases it on session end through
/// `worktree_lifecycle::on_session_exit` (`TM_MANAGED_WORKTREE_PATH`).
fn apply_claude_read_only(request: &mut SpawnRequest) -> Result<()> {
    let author_cwd = match request.cwd.clone() {
        Some(cwd) => cwd,
        None => std::env::current_dir().context("read current directory for review worktree")?,
    };
    let git_root = git_toplevel(&author_cwd).with_context(|| {
        format!(
            "isolation `read-only` for a claude reviewer needs a git repo cwd; {} is not one",
            author_cwd.display()
        )
    })?;
    // bash sandbox: writes to the author's repo are denied at the OS level, so a
    // `git -C <repo> …` or a stray redirect cannot touch it, while reads (the
    // author's diff and dirty files) stay allowed. The cwd (this worktree) stays
    // writable — a throwaway.
    //
    // `network.allowLocalBinding` re-opens outbound to loopback so the reviewer
    // can still reach the daemon on 127.0.0.1:7777 to report over Team Machine
    // (send/handoff/task update). Without it, enabling the sandbox defaults
    // network to deny-all and severs the reviewer's only reporting channel — it
    // emits exactly `(allow network-outbound (remote ip "localhost:*"))` in the
    // seatbelt profile, so the daemon is reachable while GitHub/npm stay denied
    // (git push over the network is still blocked, on top of the disallowed
    // `Bash(git push:*)` tool below).
    // `failIfUnavailable` + `allowUnsandboxedCommands:false` close the escape
    // hatches around the sandbox (Sol cross-review of eef8320b, P1): without the
    // former, a sandbox that fails to start silently runs the reviewer UNCONFINED
    // (claude's default is a warning + unsandboxed); without the latter, the Bash
    // tool's `dangerouslyDisableSandbox` parameter is honored, so the reviewer
    // could run a single write/`git push` command outside the sandbox and defeat
    // the whole isolation. With these, the sandbox is mandatory and there is no
    // opt-out.
    let settings = serde_json::json!({
        "sandbox": {
            "enabled": true,
            "failIfUnavailable": true,
            "allowUnsandboxedCommands": false,
            "network": { "allowLocalBinding": true },
            "filesystem": { "denyWrite": [git_root.to_string_lossy()] }
        }
    });
    let settings_dir = paths::state_dir()?.join("review-sandboxes");
    fs::create_dir_all(&settings_dir)
        .with_context(|| format!("create review sandbox directory {}", settings_dir.display()))?;
    let settings_dir = std::fs::canonicalize(&settings_dir).with_context(|| {
        format!(
            "canonicalize review sandbox directory {}",
            settings_dir.display()
        )
    })?;
    let settings_path = settings_dir.join(format!(
        "{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&settings_path, serde_json::to_vec_pretty(&settings)?)
        .with_context(|| format!("write review sandbox settings {}", settings_path.display()))?;
    let worktree = match create_review_worktree(&git_root) {
        Ok(worktree) => worktree,
        Err(error) => {
            let _ = fs::remove_file(&settings_path);
            return Err(error);
        }
    };
    request.env.insert(
        "TM_MANAGED_WORKTREE_PATH".to_string(),
        worktree.to_string_lossy().to_string(),
    );

    let mut command = if request.command.is_empty() {
        vec!["claude".to_string()]
    } else {
        std::mem::take(&mut request.command)
    };
    // remove the edit tools and block push (honored even under the yolo flag the
    // claude launch defaults add, which the reviewer keeps so it never hangs on
    // a permission prompt — isolation here is filesystem + tool removal, not the
    // permission mode). `--strict-mcp-config` with an empty `--mcp-config` loads
    // NO MCP servers: the OS bash sandbox only confines Bash subprocesses, so a
    // configured MCP tool with write/network access would otherwise sidestep it
    // entirely and touch the author's repo (Sol cross-review of eef8320b, P2). A
    // reviewer needs only built-in Read/Bash, so dropping MCP costs it nothing.
    let insert_at = command.len().min(1);
    command.splice(
        insert_at..insert_at,
        [
            "--disallowedTools".to_string(),
            "Edit,Write,NotebookEdit,Bash(git push:*)".to_string(),
            "--strict-mcp-config".to_string(),
            "--mcp-config".to_string(),
            "{\"mcpServers\":{}}".to_string(),
            "--settings".to_string(),
            settings_path.to_string_lossy().to_string(),
        ],
    );
    request.command = command;
    request.cwd = Some(worktree.clone());
    request.env.insert(
        REVIEW_SETTINGS_ENV.to_string(),
        settings_path.to_string_lossy().to_string(),
    );
    Ok(())
}

/// The git top-level of `cwd`, or an error when it is not a work tree.
/// Bounded through the shared metadata runner, never a second unbounded
/// `git -C` of its own.
pub(crate) fn git_toplevel(cwd: &Path) -> Result<PathBuf> {
    let out = crate::git::git_output(cwd, &["rev-parse", "--show-toplevel"])
        .context("run git rev-parse --show-toplevel")?;
    if !out.status.success() {
        bail!("not a git repository: {}", cwd.display());
    }
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if root.is_empty() {
        bail!("empty git top-level for {}", cwd.display());
    }
    Ok(PathBuf::from(root))
}

/// Create a disposable DETACHED managed worktree off HEAD for a review session.
fn create_review_worktree(git_root: &Path) -> Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let slug = format!("review-{}-{}", std::process::id(), stamp);
    let (path, _id) = add_managed_worktree(
        git_root,
        &slug,
        Some("HEAD"),
        true,
        false,
        crate::authorization::current_session().as_deref(),
    )?;
    Ok(path)
}

/// the one answer to "does this launch create a managed tree, and under what
/// slug": an explicit slug, else the cwd's `worktree.default_for_run`. placement,
/// preparation and the preview all read it so none can disagree.
pub(crate) fn effective_worktree_slug(
    request: &SpawnRequest,
    cwd: &Path,
) -> Result<Option<String>> {
    if request.in_place {
        return Ok(None);
    }
    match request.worktree.as_deref() {
        Some(slug) if slug.trim().is_empty() => bail!("worktree slug must not be empty"),
        Some(slug) => Ok(Some(slug.trim().to_string())),
        None => Ok(crate::config::Config::load_for_cwd(cwd)
            .ok()
            .filter(|c| c.worktree.default_for_run)
            .map(|_| {
                request
                    .slug
                    .clone()
                    .unwrap_or_else(|| format!("run-{}", std::process::id()))
            })),
    }
}

fn prepare_managed_worktree(request: &mut SpawnRequest) -> Result<()> {
    request.validate_worktree_options()?;
    if request.in_place {
        return Ok(());
    }
    // Resolve the slug BEFORE demanding a cwd: a launch that asked for no
    // worktree must still reach `spawn_cwd`, whose missing-cwd error tells the
    // caller what to pass.
    let Some(cwd) = request.cwd.clone() else {
        return Ok(());
    };
    let Some(slug) = effective_worktree_slug(request, &cwd)? else {
        return Ok(());
    };
    // shared main can hold another owner's unpublished work even locally.
    // only a local feature branch or detached checkout deliberately carries HEAD.
    let spawner = request
        .spawner_id
        .as_deref()
        .or(request.parent_id.as_deref());
    let carried_base = request.env.remove(WORKTREE_BASE_ENV);
    let carried_branch = request.env.remove(WORKTREE_BASE_BRANCH_ENV);
    if let (Some(rev), Some(carried_branch)) = (carried_base.as_deref(), carried_branch) {
        // the revision is on a pushed ref; this machine may not have it yet.
        // bounded like the main-base fetch: a slow volume must fail, not hang.
        let timeout = crate::git_operations::worktree_fetch_timeout();
        // the revision sits on the lead's pushed branch; fetch only that one.
        let mut fetch_args = crate::commands::worktree::base_fetch_scope(&cwd, &carried_branch);
        fetch_args.extend([
            "--quiet".to_string(),
            "origin".to_string(),
            format!("refs/heads/{carried_branch}"),
        ]);
        let fetch_args: Vec<&str> = fetch_args.iter().map(String::as_str).collect();
        match crate::git_operations::run_git_with_timeout(&cwd, &fetch_args, timeout) {
            Ok(output) if output.status.success() => {}
            Ok(output) => bail!(
                "could not fetch origin to start the worktree at {rev}: git fetch exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            Err(error) => {
                bail!("could not fetch origin to start the worktree at {rev}: {error:#}")
            }
        }
    }
    let base = match (spawner, crate::machine::this_machine_id()) {
        _ if carried_base.is_some() => carried_base.as_deref(),
        (Some(spawner), Some(here))
            if !crate::session::is_session_owned_by_machine(spawner, &here) =>
        {
            None
        }
        _ => {
            let branch =
                crate::git::git_output(&cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                    .context("read worktree source branch")?;
            match branch.status.code() {
                Some(0) if String::from_utf8_lossy(&branch.stdout).trim() == "main" => None,
                Some(0) | Some(1) => Some("HEAD"),
                _ => bail!(
                    "could not read worktree source branch: {}",
                    String::from_utf8_lossy(&branch.stderr).trim()
                ),
            }
        }
    };
    let (path, id) = add_managed_worktree(&cwd, &slug, base, false, request.no_hydrate, spawner)?;
    request.cwd = Some(path.clone());
    request.env.insert(
        "TM_MANAGED_WORKTREE_PATH".to_string(),
        path.to_string_lossy().to_string(),
    );
    request.env.insert("TM_MANAGED_WORKTREE_ID".to_string(), id);
    Ok(())
}

/// Create or reuse the managed tree for `slug`, without ever waiting on its
/// dependency install.
///
/// `None` uses the same default as `tm git worktree add`. A local feature
/// branch or detached review selects HEAD to keep its parent's committed work.
fn add_managed_worktree(
    git_root: &Path,
    slug: &str,
    base: Option<&str>,
    detach: bool,
    no_hydrate: bool,
    caller: Option<&str>,
) -> Result<(PathBuf, String)> {
    // launches never wait on the dependency install: the session starts on
    // the hydrated checkout as soon as it exists.
    let created = crate::commands::worktree::ensure_fast(
        git_root, slug, None, base, detach, no_hydrate, caller,
    )
    .with_context(|| {
        format!(
            "prepare managed worktree `{slug}` for tm run from {}",
            git_root.display()
        )
    })?;
    // same stderr notice as `tm git worktree add`, so a deferred install is visible
    for warning in &created.warnings {
        eprintln!("worktree: {warning}");
    }
    Ok((
        PathBuf::from(created.managed.canonical_path),
        created.managed.managed_worktree_id,
    ))
}

fn accept_detached_worktree_launch(request: &SpawnRequest) -> bool {
    !request.wait && request.worktree.is_some() && (request.quiet || !request.is_raw_command())
}

fn early_worktree_receipt(request: &SpawnRequest) -> bool {
    request.quiet && !request.wait && request.worktree.is_some()
}

/// the body `POST /api/spawn` reads on the local daemon. every launch field
/// the daemon resolves from must ride here, `selection` included: a field
/// missing from this body is silently defaulted on the other side.
pub(crate) fn local_daemon_spawn_body(
    request: &SpawnRequest,
    launch_token: &str,
    cwd: &Path,
) -> serde_json::Value {
    request.launch.wire_body(serde_json::json!({
        "launch_token": launch_token,
        "early_receipt": early_worktree_receipt(request),
        "explicit_machine": request.machine.is_some(),
        "cwd": cwd.to_string_lossy(),
        "exec_explicit_cwd": request.exec_explicit_cwd,
        "command": request.command.clone(),
        "inline_mode": request.inline_mode,
        "inline_capture_provider_raw": request.inline_capture_provider_raw,
        "sidecars_off": request.sidecars_off,
        "finish_notice_muted": request.finish_notice_muted,
        "env": request.env.clone(),
        "parent_id": request.parent_id.clone(),
        "spawner_id": request.spawner_id.clone(),
        "adopt_session_id": request.adopt_session_id.clone(),
        "stdin_b64": request.stdin_b64.clone(),
        "pty_raw_output": request.pty_raw_output,
    }))
}

fn spawn_local_daemon(request: &SpawnRequest) -> Result<String> {
    let preparing_at = Instant::now();
    // stamped before the request leaves: a child that exits during the 10s
    // budget finalizes before the pending wait begins, and a wait stamped
    // later would read that fresh exit as a previous attempt's record.
    let launched_at_ms = crate::session::now_ms();
    let cwd = if request.adopt_session_id.is_some() {
        request
            .cwd
            .clone()
            .context("resume requires the recorded cwd")?
    } else {
        spawn_cwd(request)?
    };
    let client = crate::commands::federated::DaemonClient::load()?;
    // minted before the request leaves, like a remote spawn: a reply lost to a
    // timeout or disconnect is answered from the daemon's attempt receipt.
    let launch_token = request
        .launch_token
        .clone()
        .unwrap_or_else(crate::session::mint_launch_token);
    let body = local_daemon_spawn_body(request, &launch_token, &cwd);
    let timeout = prelaunch_budget(request, preparing_at, "local launch")?
        .unwrap_or(REMOTE_SPAWN_CLIENT_TIMEOUT);
    let value: serde_json::Value =
        match client.post_json_idempotent_with_timeout("/api/spawn", &body, timeout) {
            Ok(value) => value,
            Err(error) => {
                // the daemon is still starting the spawn past the HTTP budget:
                // poll the pending session instead of failing and double-spawning.
                if let Some(id) = pending_spawn_id(&error) {
                    return wait_for_pending_spawn(
                        &id,
                        SESSION_START_ABANDON_GRACE,
                        SESSION_START_CEILING,
                        launched_at_ms,
                    );
                }
                // preparation can outlive the HTTP budget without a session id.
                // the exact token proves this is our accepted attempt, not a refusal.
                if let Some(fleet) = error.downcast_ref::<crate::fleet::FleetError>()
                    && fleet.code == crate::fleet::FleetErrorCode::DeadlineExceeded
                    && fleet
                        .data
                        .as_ref()
                        .and_then(|data| data.get("pending_launch_token"))
                        .and_then(serde_json::Value::as_str)
                        == Some(launch_token.as_str())
                {
                    return reconcile_local_spawn(&launch_token, request, error, launched_at_ms);
                }
                // a daemon that answered resolved the attempt in that answer; only
                // a lost reply leaves its outcome to the receipt.
                if error.downcast_ref::<reqwest::Error>().is_none() {
                    return Err(error);
                }
                return reconcile_local_spawn(&launch_token, request, error, launched_at_ms);
            }
        };
    if early_worktree_receipt(request)
        && let Some(receipt) = crate::launch_receipt::pending_receipt_from_spawn_body(
            &value,
            &launch_token,
            "",
            request.worktree.clone(),
        )
        && receipt.preparing
    {
        return Err(receipt.into());
    }
    let session_id = value
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .context("spawn response missing session_id")?;
    paths::validate_session_id(&session_id)?;
    if value.get("pending").and_then(serde_json::Value::as_bool) == Some(true) {
        return wait_for_pending_spawn(
            &session_id,
            SESSION_START_ABANDON_GRACE,
            SESSION_START_CEILING,
            launched_at_ms,
        );
    }
    Ok(session_id)
}

/// the target receipt settled this attempt. retain transport diagnostics in
/// the chain without letting them override that terminal verdict.
#[derive(Debug)]
struct LocalLaunchSettled(String);

impl std::fmt::Display for LocalLaunchSettled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for LocalLaunchSettled {}

/// Resolve a local spawn whose reply never arrived from the daemon's attempt
/// receipt. Only a receipt the caller itself settled as abandoned proves the
/// attempt cannot start; one still pending after the start ceiling stays
/// unknown and must not be relaunched.
fn reconcile_local_spawn(
    launch_token: &str,
    request: &SpawnRequest,
    error: anyhow::Error,
    launched_at_ms: u64,
) -> Result<String> {
    match crate::launch_attempt::settle(launch_token, SESSION_START_CEILING)? {
        crate::launch_attempt::Attempt::Started { session_id } => wait_for_pending_spawn(
            &session_id,
            SESSION_START_ABANDON_GRACE,
            SESSION_START_CEILING,
            launched_at_ms,
        ),
        crate::launch_attempt::Attempt::Failed { error: failure, .. } => Err(error.context(
            LocalLaunchSettled(format!("launch {launch_token} failed: {failure}")),
        )),
        crate::launch_attempt::Attempt::Abandoned => Err(error.context(LocalLaunchSettled(
            format!("launch {launch_token} never reached the daemon and can no longer start"),
        ))),
        crate::launch_attempt::Attempt::Pending { .. } => {
            let machine = crate::machine::this_machine_id()
                .context("local launch receipt requires a machine identity")?;
            let receipt = crate::launch_receipt::PendingLaunchReceipt::new(
                launch_token,
                machine,
                request.worktree.clone(),
            );
            crate::launch_receipt::remember(&receipt)?;
            Err(error.context(receipt))
        }
    }
}

/// The pending session id from a 504 whose daemon is still starting the
/// spawn past the HTTP budget. Anything else (plain refusal, transport
/// error) is not pollable.
fn pending_spawn_id(error: &anyhow::Error) -> Option<String> {
    let fleet = error.downcast_ref::<crate::fleet::FleetError>()?;
    if fleet.code != crate::fleet::FleetErrorCode::DeadlineExceeded {
        return None;
    }
    let id = fleet.data.as_ref()?.get("pending_session_id")?.as_str()?;
    paths::validate_session_id(id).ok()?;
    Some(id.to_string())
}

/// Wait out a spawn the daemon is still starting past the HTTP budget:
/// verify the session record is loaded and live. A session that exits or
/// fails errors instead of returning a half-started id. `launched_at_ms` is
/// when the launch began, so an exit during the HTTP budget still counts as
/// this attempt failing. A launch whose delivery worker still owns the first
/// prompt is waited on up to `delivery_timeout`: that worker bounds its
/// own readiness wait and records the outcome, so giving up at `timeout`
/// reported healthy launches as unconfirmed (t-mvrs7kre).
pub(crate) fn wait_for_pending_spawn(
    id: &str,
    timeout: Duration,
    delivery_timeout: Duration,
    launched_at_ms: u64,
) -> Result<String> {
    let started = Instant::now();
    let waited_since_ms = launched_at_ms;
    loop {
        // read ownership before the outcome: a delivery worker records failure
        // before releasing its file, so a stale record cannot confirm success.
        let delivery_pending = initial_delivery_pending(id)?;
        // an id-reusing relaunch (resume) still shows the previous attempt's
        // terminal record until the new wrapper overwrites it; only a fresh
        // exit fails the wait.
        let loaded = session::load_record(id).ok();
        if let Some(record) = loaded.as_ref()
            && (record.state != crate::state::State::Exited
                || exit_is_fresh(record.exited_at_ms, waited_since_ms))
        {
            let reason = if delivery_pending {
                startup_failure_pending_cleanup(record, waited_since_ms)
            } else {
                record.exit_reason.as_deref()
            };
            if let Some(reason) = reason {
                if delivery_pending {
                    bail!(
                        "spawned session `{id}` failed to start: {reason}; delivery cleanup is pending, do not relaunch"
                    );
                }
                bail!("spawned session `{id}` failed to start: {reason}");
            }
            // a raw command like `/bin/pwd` can finish before readiness; exit 0
            // with no failure reason is a completed launch, not a failed one.
            if !delivery_pending {
                if record.state == crate::state::State::Exited && record.exit_code != Some(0) {
                    let receipt = pre_turn_exit_receipt(record)
                        .map(|text| format!("; {text}"))
                        .unwrap_or_default();
                    bail!(
                        "spawned session `{id}` exited while still starting (exit {:?}); the launch failed, so a retry is safe{receipt}",
                        record.exit_code
                    );
                }
                return Ok(id.to_string());
            }
        }
        let limit = if delivery_pending {
            delivery_timeout
        } else {
            timeout
        };
        if started.elapsed() > limit {
            bail!(
                "spawned session `{id}` is still starting after {limit:?}; inspect it with `tm show {id}`; do not relaunch"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The placement body for one spawn. Account selectors ride with the runner
/// so the coordinator's eligibility check sees the same request the target
/// resolves. Older placement callers omit them and keep default-pool checks.
pub(crate) fn placement_request(
    request: &SpawnRequest,
    source_machine_id: String,
    project: Option<crate::projects::ProjectIdentity>,
) -> Result<crate::placement::PlacementRequest> {
    let cwd = request
        .cwd
        .as_ref()
        .context("run requires cwd for placement")?;
    let mut account = request.account.clone();
    let mut account_strategy = request.account_strategy;
    let mut account_pool = request.account_pool.clone();
    let snapshot = if request.agent.is_some() || request.runner.is_some() || request.who.len() == 1
    {
        spawn_cwd(request)
            .ok()
            .and_then(|cwd| crate::config_engine::runtime_snapshot(&cwd).ok())
    } else {
        None
    };
    if let Some(agent_ref) = request.agent.as_deref()
        && let Some(snapshot) = snapshot.as_ref()
        && let Some(agent) = snapshot.resolve_agent(agent_ref)
    {
        let definition = &agent.value.definition;
        if account_strategy.is_none() {
            account_strategy = definition.account_strategy;
        }
        if account_pool.is_empty() {
            account_pool = definition.account_pool.clone();
        }
        if account.is_none() && account_pool.is_empty() {
            account = definition.account.clone();
        }
    }
    let worktree = effective_worktree_slug(request, Path::new(cwd))?;
    let unattached_worktree = worktree.is_none()
        && project
            .as_ref()
            .is_some_and(|project| project.from_worktree)
        && crate::execution_target::unattached_managed_tree(cwd);
    let requires_local_shell = if request.is_raw_command() {
        !crate::pty::supports_execution_shell_hook(&request.command)
    } else {
        snapshot
            .as_ref()
            .is_some_and(|snapshot| request.launch.requires_local_shell(snapshot))
    };
    let replacement = request
        .env
        .get(crate::agent_holder::SUCCEEDS_ENV)
        .and_then(|id| session::load_record_readonly(id).ok())
        .is_some_and(|record| {
            record
                .machine_id
                .as_deref()
                .is_none_or(|machine| machine == source_machine_id)
                && session::is_record_live(&record)
        });
    Ok(crate::placement::PlacementRequest {
        cwd: cwd.to_string_lossy().into_owned(),
        project,
        agent: request.agent.clone(),
        runner: request.runner.clone(),
        group: request.group.clone(),
        who: request.who.clone(),
        options: request.options.clone(),
        worktree,
        in_place: request.in_place,
        explicit_machine: request.machine.clone(),
        source_machine_id,
        account,
        account_strategy,
        account_pool,
        execution_target: if !requires_local_shell
            && request.in_place
            && request.execution_target.is_none()
        {
            crate::execution_target::shared_target(cwd)
        } else {
            request.execution_target.clone()
        },
        repository: crate::execution_target::repo_name(cwd),
        unattached_worktree,
        staffing: request
            .env
            .contains_key(crate::task_slots::SERIES_FENCE_ENV),
        replacement,
        allow_signed_out_login: request.allows_signed_out_login()
            || request.is_person_launch(&crate::events::ActionActor::current_or_local()),
        requires_console_aqua: spawn_requires_console_aqua(request),
        requires_local_shell,
    })
}

fn spawn_requires_console_aqua(request: &SpawnRequest) -> bool {
    let Some(cwd) = request.cwd.as_ref() else {
        return false;
    };
    let Ok(snapshot) = crate::config_engine::runtime_snapshot(cwd) else {
        return false;
    };
    let Ok(binding) = crate::authorization::resolve_session_binding(
        &snapshot,
        request.agent.as_deref(),
        request.permissions.as_deref(),
    ) else {
        return false;
    };
    binding
        .permissions
        .value
        .grants
        .iter()
        .any(|grant| grant.action == "computer.use")
}

/// Ask the local coordinator daemon to spawn an agent on a federated peer
/// reads `serve.info` for the daemon address + bearer, POSTs
/// the spec to `/api/machines/<id>/spawn`, and returns the new session id.
fn spawn_remote(machine_id: &str, request: &SpawnRequest) -> Result<String> {
    let preparing_at = Instant::now();
    if machine_id.trim().is_empty() {
        bail!("run --machine needs a machine id, label, or hostname");
    }
    let cwd = remote_spawn_cwd(request)?;
    // placement already mapped the caller cwd onto the peer's own checkout;
    // an explicit `--machine` launch carries the caller path plus its
    // project identity and the target maps it (homes differ across the
    // fleet, so the caller path may exist nowhere there).
    let target_cwd = request.target_cwd.clone().unwrap_or(cwd.clone());
    let home = std::env::var_os("HOME").context("remote launch needs caller HOME")?;
    let (carried_files, prompt_override) = super::spawn_files::collect(
        request.prompt_override.as_deref(),
        Path::new(&home),
        &git_toplevel(&cwd).unwrap_or_else(|_| cwd.clone()),
    )?;
    // a task the spawner can see rides the spawn: the peer materializes it
    // when its own checkout has not fetched the ref yet.
    let task_record = request
        .task
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(|id| spawner_visible_task(&cwd, id))
        .and_then(|task| crate::tasks::to_file_string(&task.record).ok());

    // the caller mints the token: it must survive every hop so a lost reply can
    // be resolved from the target's record instead of retried into a duplicate.
    let launch_token = request
        .launch_token
        .clone()
        .unwrap_or_else(crate::session::mint_launch_token);

    // launch through the coordinator's peer links: a participant's local
    // daemon holds no link to other participants, and its cloud lane cannot
    // reach cloud-off peers. the coordinator records the owner binding before
    // it acknowledges the launch, so the output reader needs no projection
    // wait; load_fleet still falls back to the local daemon when the
    // coordinator is unreachable.
    let client = crate::commands::federated::DaemonClient::load_fleet_for_spawn(prelaunch_budget(
        request,
        preparing_at,
        "coordinator reconnect",
    )?)
    .map_err(|error| {
        if request.launch_token.is_some()
            && error
                .downcast_ref::<crate::fleet::FleetError>()
                .is_some_and(|fleet| fleet.code == crate::fleet::FleetErrorCode::RouteUnavailable)
        {
            no_launch_submitted_error(error)
        } else {
            error
        }
    })?;
    let machine = machine_id.trim().to_string();
    let path = format!("/api/machines/{machine}/spawn");
    // the daemon answers once the start resolves or, when the peer's reply is
    // lost, once it has reconciled the launch token there. a waiting caller
    // still returns at its own deadline: the reply carries the launch token
    // and an unknown outcome, which is not an absent launch and not a refusal.
    let mut launch = request.launch.clone();
    launch.prompt_override = prompt_override;
    let body = launch.wire_body(serde_json::json!({
            "launch_token": launch_token,
            "cwd": target_cwd.to_string_lossy(),
            "project": request.project_identity(),
            "source_home": std::env::var("HOME").ok(),
            "cwd_implicit": request.cwd_implicit,
            "exec_explicit_cwd": request.exec_explicit_cwd,
            "parent_id": request.parent_id.clone(),
            "spawner_id": request.spawner_id.clone(),
            "adopt_session_id": request.adopt_session_id.clone(),
            "command": request.command.clone(),
            "inline_mode": request.inline_mode,
            "inline_capture_provider_raw": request.inline_capture_provider_raw,
            "sidecars_off": request.sidecars_off,
            "finish_notice_muted": request.finish_notice_muted,
            "env": request.env.clone(),
            "stdin_b64": request.stdin_b64.clone(),
            "carried_files": carried_files,
        // carry the caller record if the target lane has not fetched its ref.
            "task_record": task_record,
            "early_receipt": accept_detached_worktree_launch(request),
            "pty_raw_output": request.pty_raw_output,
    }));
    // remember the launch before the post: the caller can be cut off while the
    // target prepares, and the saved receipt is what `tm show <token>` resolves.
    let ack_budget = prelaunch_budget(request, preparing_at, "launch preparation")?;
    crate::launch_receipt::remember(&crate::launch_receipt::PendingLaunchReceipt::new(
        &launch_token,
        &machine,
        request.worktree.clone(),
    ))
    .context("cannot save launch receipt; no spawn was submitted")?;
    if !request.is_raw_command()
        && request.adopt_session_id.is_none()
        && let Some(parent) = request.parent_id.as_deref()
    {
        let slug = request
            .slug
            .as_deref()
            .and_then(crate::title::slugify_explicit);
        crate::launch_receipt::index_for_slot(
            &launch_token,
            parent,
            slug.as_deref(),
            request.task.as_deref(),
        )
        .context("cannot index launch receipt for task slots; no spawn was submitted")?;
    }
    eprintln!("[team-machine] execution {launch_token}; read again with: tm show {launch_token}");
    // a waited caller owns the command: a cancel before the session id arrives
    // must fence the launch, or the target starts it for nobody.
    let launch_guard = request
        .wait
        .then(|| cancel_launch_on_signal(&launch_token))
        .transpose()?;
    let coordinator_route = client.routes_through_coordinator();
    let (local_path, local_body) = (path.clone(), body.clone());
    let reply = match finish_remote_launch_ack(
        &machine,
        &launch_token,
        ack_budget,
        accept_detached_worktree_launch(request),
        move |timeout| client.post_json_with_timeout(&path, &body, timeout),
    ) {
        // the coordinator had no live link to the target and cannot attest a
        // cloud launch for this machine's caller; nothing was sent, so this
        // machine's daemon sends it through its own cloud lane.
        Err(error)
            if coordinator_route
                && format!("{error:#}").contains(crate::serve::CLOUD_ATTESTATION_NEEDS_CALLER)
                && crate::commands::cloud_writer::command_transport_available() =>
        {
            let local = crate::commands::federated::DaemonClient::load()?;
            finish_remote_launch_ack(
                &machine,
                &launch_token,
                prelaunch_budget(request, preparing_at, "launch preparation")?,
                accept_detached_worktree_launch(request),
                move |timeout| local.post_json_with_timeout(&local_path, &local_body, timeout),
            )
        }
        reply => reply,
    };
    // the session guard takes over after a direct reply or token reconciliation.
    *LAUNCH_SIGNAL_GUARD.lock().unwrap() = launch_guard;
    let body: serde_json::Value = match reply {
        Ok(body) => body,
        Err(error) => {
            let pending = error
                .downcast_ref::<crate::launch_receipt::PendingLaunchReceipt>()
                .cloned()
                .or_else(|| {
                    error.downcast_ref::<LaunchAckPending>().map(|_| {
                        crate::launch_receipt::PendingLaunchReceipt::new(
                            &launch_token,
                            &machine,
                            request.worktree.clone(),
                        )
                    })
                });
            if let Some(mut receipt) = pending {
                receipt.worktree = request.worktree.clone();
                if let Err(save_error) = crate::launch_receipt::remember(&receipt) {
                    eprintln!(
                        "note: could not remember pending launch {launch_token}: {save_error:#}"
                    );
                }
                if error.downcast_ref::<LaunchAckPending>().is_some() {
                    return Err(error);
                }
                return Err(error.context(receipt));
            }
            // a definitive refusal launched nothing, so the pre-post receipt
            // must not read pending. a daemon's 4xx answer is one; transport
            // errors, busy or gateway answers and a token conflict keep it.
            if daemon_refused_launch(&error) || settled_spawn_verdict(&error) {
                crate::launch_receipt::forget(&launch_token);
                return Err(error.context(format!(
                    "launch acknowledgement from `{machine}` produced no spawn reply"
                )));
            }
            // the launch may still start there: carry the receipt so the caller
            // follows the token to its verdict instead of reporting a failure
            // for a session that then runs.
            return Err(
                error.context(crate::launch_receipt::PendingLaunchReceipt::new(
                    &launch_token,
                    &machine,
                    request.worktree.clone(),
                )),
            );
        }
    };
    let session_id = body
        .get("session_id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.is_empty())
        .map(|s| s.to_string());
    let Some(session_id) = session_id else {
        if let Some(receipt) = crate::launch_receipt::pending_receipt_from_spawn_body(
            &body,
            &launch_token,
            &machine,
            request.worktree.clone(),
        ) {
            if let Err(error) = crate::launch_receipt::remember(&receipt) {
                eprintln!("note: could not remember pending launch {launch_token}: {error:#}");
            }
            return Err(anyhow::Error::from(receipt));
        }
        bail!("spawn response missing session_id");
    };
    paths::validate_session_id(&session_id)?;
    note_launch_resolved(&launch_token, &machine, &session_id);
    if body
        .get("reply_lost")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        eprintln!(
            "note: spawn reply from {machine_id} was lost; resolved session `{session_id}` via launch token"
        );
    }
    // the target skips a file that lands inside its own checkout and logs that
    // only in its daemon, so this side can say what it sent, not what was written.
    for file in &carried_files {
        eprintln!("sent ~/{0} to {machine_id}", file.relative_path);
    }
    if !carried_files.is_empty() {
        eprintln!(
            "note: a sent file inside {machine_id}'s checkout is not written there; the worker reads the checkout's copy (`--dry-run` lists what is carried)"
        );
    }
    // the child runs on another machine and leaves no local record here, so
    // stamp the spawner's durable lead mark on this side while the outcome is
    // known. without it idle maintenance reads a remote-only lead as a plain
    // worker and tells it to finish. best-effort and idempotent: marking never
    // fails the launch.
    if let Some(parent) = request.parent_id.as_deref() {
        crate::session::mark_worker_launched(parent);
    }
    Ok(session_id)
}

/// Ask the local daemon — which owns the cloud capability lane — to resolve
/// this launch on the target machine: the mapped cwd plus the actor-aware plan
/// and account that machine would use. Read-only: it resolves with
/// `commit_round_robin = false`, launches nothing, and writes no task,
/// worktree, or round-robin state. Existing caller task writes are published
/// before target lookup, so queued creation cannot cause a false refusal.
fn preview_remote_spawn(machine_id: &str, request: &SpawnRequest) -> Result<SpawnPreviewOutcome> {
    if machine_id.trim().is_empty() {
        bail!("run --machine needs a machine id, label, or hostname");
    }
    let cwd = remote_spawn_cwd(request)?;
    let plan = SpawnPreviewRequest::from_request(request, cwd.clone(), request.project_identity())?;
    if let Some(task) = request
        .task
        .as_deref()
        .and_then(|id| spawner_visible_task(&cwd, id))
        && crate::tasks::task_publication_pending(&task.dir, &task.record.id)
    {
        crate::tasks::publish_acked(&task.dir, std::slice::from_ref(&task.record.id))
            .context("publish caller task before peer preview")?;
    }
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    client.post_json_with_timeout(
        "/api/spawn-preview",
        &serde_json::json!({ "machine": machine_id.trim(), "plan": plan }),
        SPAWN_PREVIEW_TIMEOUT,
    )
}

fn emit_config_warnings(snapshot: &crate::config_engine::EffectiveConfigSnapshot) {
    if snapshot.warnings.is_empty() {
        return;
    }
    eprintln!(
        "{}",
        crate::config_engine::format_warnings(&snapshot.warnings)
    );
}

fn dry_run(
    request: &SpawnRequest,
    decision: Option<&crate::placement::PlacementDecision>,
) -> Result<i32> {
    let chosen = request
        .machine
        .clone()
        .or(crate::machine::this_machine_id())
        .context("resolve chosen machine for dry-run")?;
    let explicit_decision = crate::placement::PlacementDecision {
        chosen_machine_id: Some(chosen.clone()),
        candidates: vec![crate::placement::RankedCandidate {
            machine_id: chosen.clone(),
            label: chosen.clone(),
            eligible: true,
            score: None,
            target_cwd: None,
            execution_target: None,
            group_tier: None,
            load_per_core: None,
            operating_system: None,
            reason: if request.here {
                "pinned by --here"
            } else if request.machine.is_none() && request.is_raw_command() {
                "a raw command runs on this machine unless --machine names another"
            } else {
                "pinned by --machine"
            }
            .to_string(),
        }],
    };
    let decision = decision.unwrap_or(&explicit_decision);
    let route = if !is_local_machine(&chosen) {
        "federation"
    } else if crate::serve::ServeInfo::load().is_ok() {
        "daemon"
    } else {
        "direct"
    };
    if route == "federation" {
        return federated_dry_run(request, decision, &chosen);
    }
    let cwd = spawn_cwd(request)?;
    let task = preview_spawn_task(&cwd, request.task.as_deref())?;
    let (resolved, trace, refusal) = resolved_spawn_request_with_commit(request, false)?;
    let (admission, refusal) = match refusal {
        Some(reason) if reason.starts_with(DRY_RUN_ADMISSION) => {
            (Some(reason[DRY_RUN_ADMISSION.len()..].to_string()), None)
        }
        refusal => (None, refusal),
    };
    if resolved.command.is_empty() && !is_embedded_execution(&resolved.env) {
        bail!("command must not be empty (and `--agent` named no harness with a command)");
    }
    let config_context = resolved
        .env
        .get(CONFIG_CONTEXT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.clone());
    let blocked_models = crate::policy::load_blocked_models_for(&config_context)?;
    let model_env = spawn_model_environment(&resolved.env);
    crate::launch_plan::enforce_blocked_models(
        &blocked_models,
        &resolved.command,
        &model_env,
        crate::authorization::launch_is_human(
            resolved
                .env
                .get(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
                .map(String::as_str),
        )?,
    )?;
    let redacted_env = crate::redaction::redact_env_map(&resolved.env);
    let planned_worktree_cwd = if !request.in_place {
        let slug = effective_worktree_slug(request, &cwd)?;
        if let Some(slug) = slug {
            let service = crate::commands::worktree::open_service(&cwd)?;
            if let Some(managed) =
                crate::commands::worktree::live_managed_for_slug(&service, &slug)?
            {
                Some(PathBuf::from(managed.canonical_path))
            } else {
                let name = crate::worktree_lifecycle::directory_name(service.project_name(), &slug);
                Some(crate::worktree_lifecycle::managed_worktree_root()?.join(name))
            }
        } else {
            None
        }
    } else {
        None
    };
    let plan = SpawnDryRun {
        execution_target: resolved.execution_target.as_deref(),
        machine: &chosen,
        placement: decision,
        route,
        permissions: resolved
            .env
            .get(MODEL_PERMISSION_ENV)
            .or(resolved.permissions.as_ref())
            .map(String::as_str),
        cwd: planned_worktree_cwd
            .as_deref()
            .or(resolved.cwd.as_deref())
            .unwrap_or(&cwd)
            .to_string_lossy()
            .to_string(),
        parent_id: resolved.parent_id.as_deref(),
        agent: resolved.agent.as_deref(),
        runner: resolved.runner.as_deref(),
        selection: trace.report.as_ref(),
        skipped_runners: trace
            .skipped
            .iter()
            .map(|skip| SpawnDryRunSkip {
                runner: &skip.runner,
                account: skip.account.as_deref(),
                reason: &skip.reason,
            })
            .collect(),
        command: &resolved.command,
        env: &redacted_env,
        account: resolved.launch_account.as_ref(),
        task,
        prompt: resolved
            .prompt_override
            .as_deref()
            .map(one_line_preview)
            .filter(|preview| !preview.is_empty()),
        sidecars_off: resolved.sidecars_off,
        throttle_interval_ms: resolved.throttle_interval_ms,
        compact_at: resolved.compact_at,
        compaction_support: resolved.compaction_support()?,
        refusal: refusal.map(|r| format!("real launch would be refused: {r}")),
        admission,
    };
    if request.json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        print_placement(decision);
        if request.group.is_some() {
            println!("effort notes: ~/.team-machine/config/docs/effort-notes.md");
        }
        println!("route: {}", plan.route);
        if let Some(target) = plan.execution_target {
            println!("execution target: {target} (workspace prepared at launch)");
        }
        if let Some(permissions) = plan.permissions {
            println!("permissions: {permissions}");
        }
        println!("cwd: {}", plan.cwd);
        println!(
            "compact at: {} ({})",
            plan.compact_at
                .map(|n| n.to_string())
                .unwrap_or_else(|| "harness default".to_string()),
            plan.compaction_support
        );
        if let Some(parent_id) = plan.parent_id {
            println!("parent: {parent_id}");
        }
        if let Some(agent) = plan.agent {
            println!("profile: {agent}");
        }
        match plan.selection {
            Some(report) => println!("{}", report.render()),
            None => {
                if let Some(runner) = plan.runner {
                    println!("runner: {runner}");
                }
            }
        }
        for skip in &trace.skipped {
            println!("  skipped {skip}");
        }
        if let Some(task) = &plan.task {
            println!("task: {} - {} ({})", task.id, task.title, task.status);
        }
        println!("command: {}", shell_words(&resolved.command));
        match &plan.prompt {
            Some(prompt) => println!("prompt: {prompt}"),
            None if plan.task.is_some() => println!("prompt: (task handoff only)"),
            None => println!("prompt: (none) - the worker boots with nothing to do"),
        }
        if plan.sidecars_off {
            println!("sidecars: off");
        }
        if plan.env.is_empty() {
            println!("env: (none)");
        } else {
            println!("env:");
            for (key, value) in plan.env {
                println!("  {key}={value}");
            }
        }
        if let Some(account) = plan.account {
            println!("account:");
            println!("  provider: {}", account.provider);
            println!("  requested: {}", account.requested);
            println!("  strategy: {}", account.strategy.as_str());
            if let Some(name) = &account.name {
                println!("  selected: {name}");
            }
            if let Some(reason) = &account.fallback_reason {
                println!("  fallback: {reason}");
            }
            println!("  status: {}", account.status_at_start.as_str());
        } else {
            // a missing section reads as a rendering bug; say plainly the
            // launch resolves no provider account at all.
            match plan.runner {
                Some(runner) => {
                    println!("account: (none — runner `{runner}` resolves no provider account)")
                }
                None => println!("account: (none — inline command with no runner)"),
            }
        }
        if let Some(refusal) = &plan.refusal {
            println!("refusal: {refusal}");
        }
        if let Some(admission) = &plan.admission {
            println!("admission: {admission}");
        }
    }
    if plan.refusal.is_some() {
        return Ok(1);
    }
    Ok(0)
}

/// A peer resolves its own plan: its catalog, its accounts and its sign-in
/// state. Resolving here as well would judge the peer by this machine's
/// logins, so a runner signed in only on the peer read as "not signed in".
fn federated_dry_run(
    request: &SpawnRequest,
    decision: &crate::placement::PlacementDecision,
    chosen: &str,
) -> Result<i32> {
    // only declared public selectors travel in the preview request: a
    // free-form string option can carry a secret. the peer picks the runner,
    // so an option passes when some runner here declares it as a choice.
    let source_cwd = match request.cwd.as_deref() {
        Some(cwd) => cwd.to_path_buf(),
        None => std::env::current_dir().context("resolve preview source cwd")?,
    };
    let snapshot = crate::config_engine::runtime_snapshot(&source_cwd)?;
    // `--model sonnet` names a declared choice the way a launch resolves it;
    // send the declared value itself (`claude-sonnet-5-5`), preferring the
    // requested runner's schema.
    let mut canonical = request.clone();
    let schemas = request
        .runner
        .as_deref()
        .and_then(|runner| snapshot.runners.get(runner))
        .into_iter()
        .chain(snapshot.runners.values())
        .map(|runner| &runner.value.options);
    for (key, value) in canonical.options.iter_mut() {
        if let crate::config_engine::OptionValue::String(raw) = value
            && let Some(declared) = schemas.clone().find_map(|options| {
                options
                    .get(key)
                    .and_then(|schema| crate::config_engine::resolve_enum_value(schema, raw))
            })
        {
            *value = declared;
        }
    }
    for (key, value) in &canonical.options {
        let single = BTreeMap::from([(key.clone(), value.clone())]);
        let declared = snapshot
            .runners
            .values()
            .any(|runner| validate_preview_options(&single, Some(&runner.value.options)).is_ok());
        if !declared {
            validate_preview_options(&single, None)?;
        }
    }
    let target = preview_remote_spawn(chosen, &canonical)?;
    let plan = FederatedDryRun {
        machine: chosen,
        placement: decision,
        route: "federation",
        permissions: request.permissions.as_deref(),
        target: &target,
        parent_id: request.parent_id.as_deref(),
        task: target.task.as_ref(),
        prompt: request
            .prompt_override
            .as_deref()
            .map(one_line_preview)
            .filter(|preview| !preview.is_empty()),
    };
    if request.json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        print_placement(decision);
        let label = decision
            .candidates
            .iter()
            .find(|candidate| candidate.matches(chosen))
            .map_or(chosen, |candidate| candidate.label.as_str());
        println!("route: federation ({label} resolved this plan)");
        if let Some(permissions) = plan.permissions {
            println!("permissions: {permissions}");
        }
        println!("cwd: {}", target.cwd);
        if let Some(support) = &target.compaction_support {
            println!(
                "compact at: {} ({support})",
                target
                    .compact_at
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "harness default".to_string())
            );
        }
        if let Some(unresolved) = &target.unresolved {
            println!("plan: {unresolved}");
        }
        if let Some(parent_id) = plan.parent_id {
            println!("parent: {parent_id}");
        }
        if let Some(agent) = &target.agent {
            println!("profile: {agent}");
        }
        match (&target.selection, &target.runner) {
            (Some(report), _) => println!("{}", report.render()),
            (None, Some(runner)) => println!("runner: {runner}"),
            (None, None) => {}
        }
        if let Some(model) = &target.model {
            println!("model: {model}");
        }
        if let Some(effort) = &target.effort {
            println!("effort: {effort}");
        }
        for skip in &target.skipped_runners {
            println!("  skipped {skip}");
        }
        if let Some(task) = &plan.task {
            println!("task: {} - {} ({})", task.id, task.title, task.status);
        }
        match &plan.prompt {
            Some(prompt) => println!("prompt: {prompt}"),
            None if plan.task.is_some() => println!("prompt: (task handoff only)"),
            None => println!("prompt: (none) - the worker boots with nothing to do"),
        }
        // the prompt references the real launch would carry, preflighted
        // against the target checkout: empty when the prompt names no
        // home files, or names only files inside the caller checkout.
        if target.carried.is_empty() {
            println!("carried: (none)");
        } else {
            println!("carried:");
            for path in &target.carried {
                println!("  ~/{path}");
            }
        }
        if let Some(account) = &target.account {
            println!("account:");
            println!("  provider: {}", account.provider);
            println!("  requested: {}", account.requested);
            println!("  strategy: {}", account.strategy);
            if let Some(name) = &account.name {
                println!("  selected: {name}");
            }
            if let Some(reason) = &account.fallback_reason {
                println!("  fallback: {reason}");
            }
            println!("  status: {}", account.status);
        }
        if let Some(refusal) = &target.refusal {
            println!("refusal: {refusal}");
        }
    }
    Ok(if target.refusal.is_some() { 1 } else { 0 })
}

#[derive(Serialize)]
struct FederatedDryRun<'a> {
    machine: &'a str,
    placement: &'a crate::placement::PlacementDecision,
    route: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<&'a str>,
    /// the chosen peer's own read-only resolution: mapped cwd, actor-aware
    /// plan, account, or refusal.
    target: &'a SpawnPreviewOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<&'a SpawnDryRunTask>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
}

fn print_placement(decision: &crate::placement::PlacementDecision) {
    println!(
        "machine: {}",
        decision.chosen_machine_id.as_deref().unwrap_or("(none)")
    );
    println!("ranked candidates:");
    for candidate in &decision.candidates {
        let score = candidate
            .score
            .map(|score| format!(" score={score:.2}"))
            .unwrap_or_default();
        let target = candidate
            .target_cwd
            .as_deref()
            .map(|cwd| format!(" -> {cwd}"))
            .unwrap_or_default();
        let shell = candidate
            .execution_target
            .as_deref()
            .map(|shell| format!(" shell={shell}"))
            .unwrap_or_default();
        println!(
            "  {} ({}){score}{shell}: {}{target}",
            candidate.label, candidate.machine_id, candidate.reason
        );
    }
}

pub(crate) fn refuse_blocked_recorded_launch(record: &SessionRecord, human: bool) -> Result<()> {
    let cwd = crate::session::config_resolution_cwd(record);
    let blocked_models = crate::policy::load_blocked_models_for(cwd)?;
    let env = crate::commands::respawn::launch_env_from_record(record)?;
    let mut extra = Vec::new();
    if let Some(model) = record.model.as_deref() {
        extra.push(model.to_string());
    }
    if let Some(runner) = record.runner.as_deref() {
        extra.push(runner.to_string());
    }
    if let Some(crate::config_engine::OptionValue::String(model)) =
        record.runner_options.get("model")
    {
        extra.push(model.clone());
    }
    crate::launch_plan::enforce_blocked_models_with_extra(
        &blocked_models,
        &record.command,
        &env,
        &extra,
        human,
    )
}

pub(crate) fn spawn_model_environment(
    explicit: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    let mut env = explicit.clone();
    if !env.contains_key("ANTHROPIC_MODEL")
        && let Ok(model) = std::env::var("ANTHROPIC_MODEL")
        && !model.trim().is_empty()
    {
        env.insert("ANTHROPIC_MODEL".to_string(), model);
    }
    env
}

pub(crate) fn wrapper_model_permission_floor<'a>(
    snapshot: &'a crate::config_engine::EffectiveConfigSnapshot,
    command: &[std::ffi::OsString],
    cwd: &Path,
) -> Result<Option<&'a str>> {
    let Ok(expected_group) = std::env::var(MODEL_PERMISSION_FLOOR_ENV) else {
        return Ok(None);
    };
    let env = std::env::vars().collect();
    let command: Vec<String> = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let group = model_permission_for_command(snapshot, &command, &env, cwd)
        .and_then(|(_, group)| group)
        .filter(|group| *group == expected_group)
        .context("model permission floor could not be confirmed for the session wrapper")?;
    Ok(Some(group))
}

/// a group or model default is a ceiling, not a demand: a launcher holding
/// less hands down the largest configured set it can delegate within that
/// default. an explicit --permissions still refuses.
fn fit_default_permission(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    actor: &crate::authorization::Actor,
    default: &str,
) -> Option<String> {
    use crate::config_engine::permission_grants_are_subset as subset;
    let scope = if snapshot.project_root.is_some() {
        crate::config_engine::ConfigScope::Project
    } else {
        crate::config_engine::ConfigScope::Global
    };
    let requested = &snapshot
        .resolve_permission_set(default, scope)?
        .value
        .grants;
    if crate::authorization::can_delegate(actor, requested) {
        return None;
    }
    let fits: Vec<_> = snapshot
        .permissions
        .values()
        .filter(|set| {
            subset(&set.value.grants, requested)
                && crate::authorization::can_delegate(actor, &set.value.grants)
        })
        .collect();
    fits.iter()
        .find(|set| {
            fits.iter()
                .all(|other| subset(&other.value.grants, &set.value.grants))
        })
        .map(|set| set.qualified_id.clone())
}

fn model_permission_for_command<'a>(
    snapshot: &'a crate::config_engine::EffectiveConfigSnapshot,
    command: &[String],
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Option<(&'a str, Option<&'a str>)> {
    let engine = &snapshot.engine.as_ref()?.value;
    if engine.model_permission_groups.is_empty() {
        return None;
    }
    let harness = crate::harness::Harness::detect(command);
    crate::launch_plan::model_from_command(command)?;
    if harness == crate::harness::Harness::Codex {
        if command.iter().any(|arg| {
            matches!(arg.as_str(), "-p" | "--profile" | "--oss")
                || arg.starts_with("--profile=")
                || arg.contains("model_provider")
        }) || env.contains_key("OPENAI_BASE_URL")
            || std::env::var_os("OPENAI_BASE_URL").is_some()
        {
            return None;
        }
        if env
            .get("CODEX_HOME")
            .is_some_and(|home| home.starts_with('!'))
        {
            return None;
        }
        let home = env
            .get("CODEX_HOME")
            .and_then(|home| (!home.starts_with('!')).then_some(home))
            .and_then(|home| crate::commands::resume::resolve_env_value(home))
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .or_else(|| {
                crate::paths::login_home_dir()
                    .ok()
                    .map(|home| home.join(".codex"))
            })?;
        let mut settings = vec![home.join("config.toml")];
        settings.extend(cwd.ancestors().map(|dir| dir.join(".codex/config.toml")));
        for path in settings {
            let text = match fs::read_to_string(path) {
                Ok(text) => text,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            let config: toml::Value = text.parse().ok()?;
            if config.get("profile").is_some()
                || config
                    .get("model_provider")
                    .is_some_and(|provider| provider.as_str() != Some("openai"))
                || config
                    .get("model_providers")
                    .and_then(|v| v.get("openai"))
                    .is_some()
            {
                return None;
            }
        }
    } else if harness == crate::harness::Harness::Claude {
        let mut args = command.iter().skip(1);
        while let Some(arg) = args.next() {
            if arg == "--settings" {
                let path = args.next()?;
                // the generated reviewer settings configure only the sandbox.
                if env.get(REVIEW_SETTINGS_ENV) != Some(path) {
                    return None;
                }
                let settings: serde_json::Value =
                    serde_json::from_slice(&fs::read(path).ok()?).ok()?;
                if !settings
                    .as_object()
                    .is_some_and(|map| map.len() == 1 && map.contains_key("sandbox"))
                {
                    return None;
                }
            } else if arg.starts_with("--settings=")
                || arg == "--setting-sources"
                || arg.starts_with("--setting-sources=")
            {
                return None;
            }
        }
    } else if harness == crate::harness::Harness::Agy {
        if command.iter().any(|arg| {
            matches!(arg.as_str(), "--settings" | "--config" | "--profile")
                || arg.starts_with("--settings=")
                || arg.starts_with("--config=")
                || arg.starts_with("--profile=")
        }) || ["AGY_MODEL", "GEMINI_MODEL", "GOOGLE_GEMINI_BASE_URL"]
            .iter()
            .any(|key| env.contains_key(*key) || std::env::var_os(key).is_some())
        {
            return None;
        }
    } else {
        return None;
    }
    let mut model_env = BTreeMap::new();
    if harness == crate::harness::Harness::Claude {
        let route_key = |key: &str| {
            key == "ANTHROPIC_BASE_URL"
                || key == "ANTHROPIC_MODEL"
                || (key.starts_with("ANTHROPIC_DEFAULT_") && key.ends_with("_MODEL"))
                || key.starts_with("CLAUDE_CODE_USE_")
        };
        for (key, value) in std::env::vars() {
            if route_key(&key) && !session::PROVIDER_ENV_KEYS.contains(&key.as_str()) {
                model_env.insert(key, value);
            }
        }
        for (key, value) in env {
            if route_key(key) || key == "CLAUDE_CONFIG_DIR" {
                if value.starts_with('!') {
                    return None;
                }
                model_env.insert(
                    key.clone(),
                    crate::commands::resume::resolve_env_value(value)?,
                );
            }
        }
        if model_env.iter().any(|(key, value)| {
            (key == "ANTHROPIC_BASE_URL" && !crate::session::is_anthropic_base_url(value))
                || (key.starts_with("CLAUDE_CODE_USE_") && !value.is_empty() && value != "0")
        }) {
            return None;
        }
        {
            let home = model_env
                .get("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
                .or_else(|| {
                    crate::paths::login_home_dir()
                        .ok()
                        .map(|home| home.join(".claude"))
                })?;
            let mut settings = vec![home.join("settings.json")];
            for dir in cwd.ancestors() {
                settings.push(dir.join(".claude/settings.json"));
                settings.push(dir.join(".claude/settings.local.json"));
            }
            for path in settings {
                let bytes = match fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return None,
                };
                let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
                if let Some(vars) = json.get("env").and_then(serde_json::Value::as_object) {
                    for (key, value) in vars {
                        if key == "ANTHROPIC_BASE_URL" {
                            let value = value.as_str()?;
                            if !value.is_empty() && !crate::session::is_anthropic_base_url(value) {
                                return None;
                            }
                        } else if key.starts_with("CLAUDE_CODE_USE_") {
                            let value = value.as_str()?;
                            if !value.is_empty() && value != "0" {
                                return None;
                            }
                        }
                    }
                }
            }
        }
    }
    let models = crate::launch_plan::effective_serving_models(command, &model_env).ok()?;
    let mut groups = models
        .iter()
        .map(|model| engine.model_permission_groups.get(model));
    let first = groups.next()??;
    let permission = crate::launch_plan::group_permission(snapshot, Some(first))?;
    let mut floor_group = engine
        .model_permission_floor_groups
        .contains(first)
        .then_some(first.as_str());
    for group in groups {
        let group = group?;
        if crate::launch_plan::group_permission(snapshot, Some(group)) != Some(permission) {
            return None;
        }
        if group != first {
            floor_group = None;
        }
    }
    Some((permission, floor_group))
}

#[derive(Serialize)]
struct SpawnDryRun<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_target: Option<&'a str>,
    machine: &'a str,
    placement: &'a crate::placement::PlacementDecision,
    route: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<&'a str>,
    cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runner: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection: Option<&'a crate::model_selection::SelectionReport>,
    /// candidates the group or agent passed over on this machine, and why
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped_runners: Vec<SpawnDryRunSkip<'a>>,
    command: &'a [String],
    env: &'a std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<&'a LaunchAccountMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<SpawnDryRunTask>,
    /// First line of the prompt this launch delivers. A plan with no prompt and
    /// no task boots a worker to an empty input, which is the whole failure a
    /// piped brief used to cause silently.
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
    sidecars_off: bool,
    /// Coalescing window for inbound agent messages, in ms. Absent when the
    /// spawned session takes every message as it arrives.
    #[serde(skip_serializing_if = "Option::is_none")]
    throttle_interval_ms: Option<u64>,
    compact_at: Option<u64>,
    compaction_support: String,
    /// If authorization or delegation refused the launch, the refusal reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    refusal: Option<String>,
    /// Load that would hold a real launch back right now; the plan resolves.
    #[serde(skip_serializing_if = "Option::is_none")]
    admission: Option<String>,
}

#[derive(Serialize)]
struct SpawnDryRunSkip<'a> {
    runner: &'a str,
    account: Option<&'a str>,
    reason: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SpawnDryRunTask {
    pub id: String,
    pub title: String,
    pub status: String,
}

pub(crate) fn preview_spawn_task(
    cwd: &Path,
    task: Option<&str>,
) -> Result<Option<SpawnDryRunTask>> {
    let Some(task_id) = task.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    // a preview is a read: the read locator and merged read loader never
    // reconcile a found lane's writers the way the launch resolver does.
    let (dir, resolved_id) = crate::tasks::locate_for_read(cwd, task_id)
        .with_context(|| format!("resolve task `{task_id}` for spawn cwd {}", cwd.display()))?;
    let record = crate::tasks::load_record_for_read(&dir, &resolved_id)
        .with_context(|| format!("load task `{task_id}` from {}", dir.display()))?;
    Ok(Some(SpawnDryRunTask {
        id: record.id,
        title: record.title,
        status: record.status.as_str().to_string(),
    }))
}

pub(crate) fn shell_words(words: &[String]) -> String {
    words
        .iter()
        .map(|word| {
            if !word.is_empty()
                && word
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "-_./:=@".contains(ch))
            {
                word.clone()
            } else {
                format!("'{}'", word.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn current_exe() -> PathBuf {
    crate::paths::running_binary().unwrap_or_else(|_| PathBuf::from(crate::paths::BINARY_NAME))
}

pub(crate) fn apply_spawn_wrapper_bypass_env(cmd: &mut Command) {
    if let Some(path) = crate::headless_cli::path_without_wrappers() {
        cmd.env("PATH", path);
    }
    cmd.env(crate::headless_cli::NO_WRAP_ENV, "1");
}

fn spawn_cwd(request: &SpawnRequest) -> Result<PathBuf> {
    validate_spawn_cwd(request.cwd.as_deref())
}

/// Shared by local and federated launch and preview.
pub(crate) fn validate_spawn_cwd(cwd: Option<&Path>) -> Result<PathBuf> {
    let cwd = cwd
        .context("run requires `cwd`; pass the project/repo directory the agent should work in")?;
    if let Ok(policy) = crate::windows::configured_local_policy() {
        let stalled = crate::storage_admission::read(&policy);
        if !stalled.is_empty() {
            let absolute = std::path::absolute(cwd)?;
            if let Some(reason) = crate::storage_admission::cwd_refusal(&stalled, &absolute) {
                bail!("{reason}");
            }
            let resolved = fs::canonicalize(&absolute).unwrap_or(absolute);
            if let Some(volume) = stalled.iter().find(|volume| {
                let root = Path::new(&volume.path);
                resolved.starts_with(root)
                    || fs::canonicalize(root).is_ok_and(|root| resolved.starts_with(root))
            }) {
                bail!(
                    "cwd {} resolves onto stalled external volume {}",
                    cwd.display(),
                    volume.path
                );
            }
        }
    }
    if !cwd.is_dir() {
        bail!("run cwd `{}` is not a valid directory", cwd.display());
    }
    Ok(cwd.to_path_buf())
}

pub fn resolve_project_cwd_for_machine(target_machine: &str, local_cwd: &Path) -> Result<PathBuf> {
    if is_local_machine(target_machine) {
        return Ok(local_cwd.to_path_buf());
    }

    let local_project = crate::projects::ProjectRecord::derive(local_cwd, None);
    let local_git_root = local_project.git_root.as_deref().map(Path::new);
    let relative_path = local_git_root.and_then(|root| local_cwd.strip_prefix(root).ok());

    // 1. Try reading from cached placement ranking
    if let Ok(cache_path) = paths::placement_cache_path()
        && let Ok(raw) = std::fs::read(&cache_path)
        && let Ok(cache) =
            serde_json::from_slice::<tm_machine::machine::CachedPlacementRanking>(&raw)
        && let Some(candidate) = cache.candidates.iter().find(|c| {
            c.machine_id.eq_ignore_ascii_case(target_machine)
                || c.label.eq_ignore_ascii_case(target_machine)
        })
    {
        // First: match by root_commit
        if let Some(local_root) = &local_project.root_commit
            && let Some(proj) = candidate
                .projects
                .iter()
                .find(|p| p.root_commit.as_ref() == Some(local_root))
        {
            let peer_root = Path::new(proj.git_root.as_deref().unwrap_or(&proj.cwd));
            return Ok(relative_path
                .map(|p| peer_root.join(p))
                .unwrap_or_else(|| peer_root.to_path_buf()));
        }
        // Second: match by project name
        if let Some(proj) = candidate
            .projects
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(&local_project.name))
        {
            let peer_root = Path::new(proj.git_root.as_deref().unwrap_or(&proj.cwd));
            return Ok(relative_path
                .map(|p| peer_root.join(p))
                .unwrap_or_else(|| peer_root.to_path_buf()));
        }
    }

    Ok(local_cwd.to_path_buf())
}

fn remote_spawn_cwd(request: &SpawnRequest) -> Result<PathBuf> {
    let cwd = request.cwd.clone().context(
        "remote run requires target-machine `cwd`; pass the project/repo directory on the peer",
    )?;
    if cwd.as_os_str().is_empty() {
        bail!("remote run cwd must not be empty");
    }
    Ok(cwd)
}

pub(crate) fn apply_spawn_provider_env(
    cmd: &mut Command,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    // launch metadata belongs to the child being resolved, never its parent.
    // inline commands omit runner attribution and must not inherit any.
    for key in LAUNCH_METADATA_ENV_KEYS {
        cmd.env_remove(key);
    }
    for key in session::PROVIDER_ENV_KEYS {
        cmd.env_remove(key);
    }
    cmd.env_remove(EXPLICIT_PROVIDER_ENV_MARKER);

    let mut has_explicit_provider_env = false;
    for (key, value) in env {
        if session::PROVIDER_ENV_KEYS.contains(&key.as_str()) {
            has_explicit_provider_env = true;
        }
        if let Some(mut resolved) = crate::commands::resume::resolve_env_value(value) {
            if key == "CLAUDE_CONFIG_DIR" {
                resolved = crate::config::resolve_claude_config_dir_path(&resolved)?;
            } else if key == "CODEX_HOME" {
                resolved = crate::config::resolve_codex_home_path(&resolved)?;
            }
            cmd.env(key, resolved);
        }
    }
    if has_explicit_provider_env {
        cmd.env(EXPLICIT_PROVIDER_ENV_MARKER, "1");
    }
    Ok(())
}

pub(crate) fn apply_spawn_launch_account_env(
    cmd: &mut Command,
    account: Option<&LaunchAccountMetadata>,
) -> Result<()> {
    cmd.env_remove(crate::accounts::LAUNCH_ACCOUNT_ENV);
    if let Some(account) = account {
        let (key, value) = crate::accounts::metadata_env(account)?;
        cmd.env(key, value);
    }
    Ok(())
}

fn spawn_stderr_path(scope: &str, launch_id: &str) -> Result<PathBuf> {
    let dir = paths::scope_logs_dir(scope)?;
    fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    Ok(dir.join(format!(
        "spawn-{}-{launch_id}.stderr.log",
        std::process::id()
    )))
}

fn finalize_spawn_stderr_path(scope: &str, path: &std::path::Path, id: &str) {
    if paths::validate_session_id(id).is_err() {
        return;
    }
    let Ok(dir) = paths::scope_logs_dir(scope) else {
        return;
    };
    let final_path = dir.join(format!("{id}.run.log"));
    let _ = fs::rename(path, final_path);
}

/// stage an idle start's deferred first prompt where the wrapper finds it on
/// the first submitted send. written before the session is waited on, so by
/// the time any sender learns the id the context is already durable.
fn write_pending_context(id: &str, prompt: &str) -> Result<()> {
    let path = paths::pending_context_path(id)?;
    OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(prompt.as_bytes()))
        .with_context(|| format!("write pending context {}", path.display()))
}

fn session_wrapper_args(
    request: &SpawnRequest,
    parent_id: Option<&str>,
    spawner_id: Option<&str>,
    startup_prompt_pending: bool,
    session_id: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["_session".to_string()];
    if let Some(id) = session_id {
        args.push("--session-id".to_string());
        args.push(id.to_string());
    }
    if let Some(agent) = request.agent.as_deref() {
        args.push("--profile".to_string());
        args.push(agent.to_string());
    }
    if let Some(permissions) = request.permissions.as_deref() {
        args.push("--permissions".to_string());
        args.push(permissions.to_string());
    }
    if let Some(dir) = &request.cwd {
        args.push("--cwd".to_string());
        args.push(dir.to_string_lossy().to_string());
    }
    if let Some(config_context) = request.env.get(CONFIG_CONTEXT_ENV) {
        args.push("--config-cwd".to_string());
        args.push(config_context.clone());
    }
    if let Some(config_revision) = request.env.get("TM_CONFIG_REVISION") {
        args.push("--config-revision".to_string());
        args.push(config_revision.clone());
    }
    // record the spawning session as this worker's parent so ending the parent
    // (Ctrl+C / close / `tm stop`) cascades down and ends this sub-agent.
    if let Some(parent) = parent_id.filter(|p| !p.is_empty()) {
        args.push("--parent-id".to_string());
        args.push(parent.to_string());
    }
    if let Some(spawner) = spawner_id.filter(|id| !id.is_empty()) {
        args.push("--spawner-id".to_string());
        args.push(spawner.to_string());
    }
    if let Some(adopt) = request
        .adopt_session_id
        .as_deref()
        .filter(|id| !id.is_empty())
    {
        args.push("--adopt-session-id".to_string());
        args.push(adopt.to_string());
    }
    if let Some(slug) = request.slug.as_deref().filter(|n| !n.is_empty()) {
        args.push("--slug".to_string());
        args.push(slug.to_string());
    }
    if request.sidecars_off {
        args.push("--no-sidecars".to_string());
    }
    if let Some(interval_ms) = request.throttle_interval_ms {
        args.push("--throttle".to_string());
        args.push(format!("{}s", interval_ms.div_ceil(1000)));
    }
    if startup_prompt_pending {
        args.push("--startup-prompt-pending".to_string());
    }
    if request.finish_notice_muted {
        args.push("--no-finish-notice".to_string());
    }
    if let Some(authority) = &request.tier_authority {
        args.push("--tier-authority".to_string());
        args.push(authority.clone());
    }
    if let Some(token) = request.launch_token.as_deref().filter(|t| !t.is_empty()) {
        args.push("--launch-token".to_string());
        args.push(token.to_string());
    }
    if is_embedded_execution(&request.env) {
        args.push("--embedded-engine".to_string());
        args.push(
            request
                .env
                .get(RUNNER_EXECUTION_ENV)
                .and_then(|value| value.strip_prefix("embedded:"))
                .expect("embedded execution has an engine")
                .to_string(),
        );
        if let Some(provider) = request.env.get(PROVIDER_ROUTE_ENV) {
            args.push("--provider-route".to_string());
            args.push(provider.clone());
        }
    }
    append_artifact_override_args(&mut args, &request.artifact_overrides);
    args.extend(request.command.clone());
    args
}

fn is_embedded_execution(env: &BTreeMap<String, String>) -> bool {
    env.get(RUNNER_EXECUTION_ENV)
        .is_some_and(|value| value.starts_with("embedded:"))
}

fn append_artifact_override_args(
    args: &mut Vec<String>,
    overrides: &crate::config::ArtifactConfigOverrides,
) {
    if let Some(profile) = &overrides.profile {
        args.push("--artifact-profile".to_string());
        args.push(profile.clone());
    }
    if let Some(destination) = &overrides.destination {
        args.push("--artifact-destination".to_string());
        args.push(destination.clone());
    }
    if matches!(overrides.capture_provider_raw, Some(true)) {
        args.push("--artifact-capture-provider-raw".to_string());
    }
    push_sync_arg(
        args,
        "--artifact-sync-transformed",
        overrides.sync_transformed.as_ref(),
    );
    push_sync_arg(
        args,
        "--artifact-sync-terminal",
        overrides.sync_terminal.as_ref(),
    );
    push_sync_arg(
        args,
        "--artifact-sync-provider-raw",
        overrides.sync_provider_raw.as_ref(),
    );
    push_sync_arg(
        args,
        "--artifact-sync-summaries",
        overrides.sync_summaries.as_ref(),
    );
}

fn push_sync_arg(
    args: &mut Vec<String>,
    flag: &str,
    mode: Option<&crate::config::ArtifactSyncMode>,
) {
    let Some(mode) = mode else {
        return;
    };
    args.push(flag.to_string());
    args.push(
        match mode {
            crate::config::ArtifactSyncMode::Off => "off",
            crate::config::ArtifactSyncMode::Final => "final",
            crate::config::ArtifactSyncMode::Debounced => "debounced",
        }
        .to_string(),
    );
}

#[derive(Debug, Clone)]
pub(crate) struct SilenceTimeout {
    pub(crate) elapsed: Duration,
    pub(crate) silent: Duration,
    pub(crate) phase: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SilenceWatcher {
    started: Instant,
    last_progress: Instant,
    silence: Duration,
    phase: String,
}

impl SilenceWatcher {
    pub(crate) fn new(silence: Duration, initial_phase: impl Into<String>) -> Self {
        Self::new_at(silence, initial_phase, Instant::now())
    }

    fn new_at(silence: Duration, initial_phase: impl Into<String>, now: Instant) -> Self {
        Self {
            started: now,
            last_progress: now,
            silence,
            phase: initial_phase.into(),
        }
    }

    pub(crate) fn advance(&mut self) {
        self.last_progress = Instant::now();
    }

    pub(crate) fn set_phase(&mut self, phase: impl Into<String>) {
        self.phase = phase.into();
    }

    pub(crate) fn check_timeout(
        &self,
        allowed_silence: Option<Duration>,
    ) -> Result<(), SilenceTimeout> {
        self.check_timeout_at(allowed_silence, Instant::now())
    }

    fn check_silence_at(
        &self,
        allowed_silence: Option<Duration>,
        now: Instant,
    ) -> Result<(), SilenceTimeout> {
        let allowed = allowed_silence.unwrap_or(self.silence);
        let silent = now.duration_since(self.last_progress);
        if silent > allowed {
            return Err(SilenceTimeout {
                elapsed: now.duration_since(self.started),
                silent,
                phase: self.phase.clone(),
            });
        }
        Ok(())
    }

    fn check_timeout_at(
        &self,
        allowed_silence: Option<Duration>,
        now: Instant,
    ) -> Result<(), SilenceTimeout> {
        self.check_silence_at(allowed_silence, now)?;
        let silent = now.duration_since(self.last_progress);
        let elapsed = now.duration_since(self.started);
        if elapsed > SESSION_START_CEILING {
            return Err(SilenceTimeout {
                elapsed,
                silent,
                phase: self.phase.clone(),
            });
        }
        Ok(())
    }
}

/// How long the wrapper held each announced startup phase. Phase lines carry
/// no time, so a launch that succeeds late would otherwise keep nothing that
/// names the step it waited in. A phase is held from the poll that first saw
/// it to the poll that saw the next one.
struct PhaseClock {
    started: Instant,
    phase: String,
    since: Instant,
    longest: Duration,
    longest_phase: String,
}

/// a launch slower than this logs the phase it waited longest in.
const SLOW_SESSION_START: Duration = Duration::from_secs(5);

impl PhaseClock {
    fn new(started: Instant) -> Self {
        Self {
            started,
            phase: "starting".to_string(),
            since: started,
            longest: Duration::ZERO,
            longest_phase: String::new(),
        }
    }

    fn observe(&mut self, phase: &str, at: Instant) {
        if phase == self.phase {
            return;
        }
        let held = at.duration_since(self.since);
        if held > self.longest {
            self.longest = held;
            self.longest_phase = std::mem::take(&mut self.phase);
        }
        self.phase = phase.to_string();
        self.since = at;
    }

    fn warn_if_slow(&mut self, phase: &str, at: Instant) {
        self.observe(phase, at);
        let elapsed = at.duration_since(self.started);
        if elapsed < SLOW_SESSION_START {
            return;
        }
        // the phase still held when the handshake arrived counts too.
        let last = at.duration_since(self.since);
        let (longest, longest_phase) = if last > self.longest {
            (last, self.phase.as_str())
        } else {
            (self.longest, self.longest_phase.as_str())
        };
        tracing::warn!(
            elapsed_ms = elapsed.as_millis() as u64,
            longest_phase,
            longest_ms = longest.as_millis() as u64,
            "session startup was slow"
        );
    }
}

pub(crate) fn parse_session_phase_line(line: &str) -> Option<&str> {
    let rest = crate::diag::strip_message_prefix(line)?.strip_prefix(" phase ")?;
    let phase = rest.trim();
    if phase.is_empty() { None } else { Some(phase) }
}

/// Poll the child's stderr log until it prints the current or legacy session
/// handshake, `<prefix> session <id> ...`.
fn parse_session_id(
    child: &mut Child,
    stderr_path: &std::path::Path,
    silence: Duration,
    on_identity: impl FnMut(&str),
) -> Result<String> {
    let mut output = child.stdout.take();
    parse_session_id_with_clock(
        child,
        stderr_path,
        silence,
        Instant::now,
        on_identity,
        || {
            let interval = Duration::from_millis(50).min(silence);
            let Some(pipe) = output.as_mut() else {
                std::thread::sleep(interval);
                return Ok(());
            };
            let mut fd = libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            match unsafe { libc::poll(&mut fd, 1, interval.as_millis().max(1) as i32) } {
                -1 => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error).context("wait for session pipe");
                    }
                }
                0 => {}
                _ => {
                    if pipe.read(&mut [0; 256]).context("read session pipe")? == 0 {
                        output = None;
                    }
                }
            }
            Ok(())
        },
    )
}

fn parse_session_id_with_clock(
    child: &mut Child,
    stderr_path: &std::path::Path,
    silence: Duration,
    now: impl Fn() -> Instant,
    mut on_identity: impl FnMut(&str),
    mut wait: impl FnMut() -> Result<()>,
) -> Result<String> {
    let mut watcher = SilenceWatcher::new_at(silence, "starting", now());
    let mut stderr_len = 0;
    let mut held = PhaseClock::new(watcher.started);
    let mut identified = false;
    loop {
        let len = fs::metadata(stderr_path).map_or(0, |meta| meta.len());
        if len > stderr_len {
            stderr_len = len;
            watcher.last_progress = now();
        }
        if let Ok(bytes) = fs::read(stderr_path) {
            let contents = String::from_utf8_lossy(&bytes);
            for line in contents
                .split_inclusive('\n')
                .filter_map(|line| line.strip_suffix('\n'))
            {
                if !identified
                    && let Some(id) = crate::diag::strip_message_prefix(line)
                        .and_then(|rest| rest.strip_prefix(" identity "))
                    && paths::validate_session_id(id).is_ok()
                {
                    on_identity(id);
                    identified = true;
                }
                if let Some(phase) = parse_session_phase_line(line) {
                    watcher.set_phase(phase);
                }
                if let Some(id) = parse_session_id_line(line) {
                    held.warn_if_slow(&watcher.phase, now());
                    return Ok(id);
                }
            }
        }
        held.observe(&watcher.phase, now());
        if let Some(status) = child.try_wait().context("poll spawned agent")? {
            let log = read_spawn_stderr(stderr_path);
            // the handshake can arrive between the first log read and exit.
            if let Some(id) = log.lines().find_map(parse_session_id_line) {
                if let Some(phase) = log.lines().filter_map(parse_session_phase_line).next_back() {
                    watcher.set_phase(phase);
                }
                held.warn_if_slow(&watcher.phase, now());
                return Ok(id);
            }
            if !status.success()
                && let Some(refusal) = log
                    .lines()
                    .find_map(crate::config_engine::ConfigRevisionChanged::from_startup_diagnostic)
            {
                return Err(refusal.into());
            }
            bail!(
                "spawned agent exited before announcing its session id ({status}); {}",
                spawn_stderr_diagnostics(stderr_path, &log)
            );
        }
        // identity has no harness readiness deadline: filesystem phases can
        // keep advancing for longer than the harness startup ceiling under load.
        if let Err(timeout) = watcher.check_silence_at(None, now()) {
            let log = read_spawn_stderr(stderr_path);
            bail!(
                "did not see `{} session ...` from the child after {:?} ({:?} without progress in phase `{}`); {}",
                crate::diag::MESSAGE_PREFIX,
                timeout.elapsed,
                timeout.silent,
                timeout.phase,
                spawn_stderr_diagnostics(stderr_path, &log),
            );
        }
        wait()?;
    }
}

fn wait_for_session_ready(
    child: &mut Child,
    stderr_path: &Path,
    silence: Duration,
    on_identity: impl FnMut(&str),
) -> Result<String> {
    let result = parse_session_id(child, stderr_path, silence, on_identity);
    if let Err(error) = &result {
        // the wrapper leads a fresh session; config helpers and a harness
        // started before the handshake belong to that same owned group.
        crate::session_resources::end_owned_group(child);
        if let Ok(mut log) = OpenOptions::new().append(true).open(stderr_path) {
            let _ = writeln!(log, "startup aborted: {error:#}");
        }
    }
    result
}

fn read_spawn_stderr(path: &std::path::Path) -> String {
    match fs::read(path) {
        Ok(bytes) if bytes.is_empty() => format!("child wrote no stderr to {}", path.display()),
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => format!("could not read child stderr {}: {error}", path.display()),
    }
}

/// render only a bounded tail; semantic handshake and refusal scans use the
/// complete log above, and the original bytes stay in the retained file.
fn spawn_stderr_diagnostics(path: &Path, log: &str) -> String {
    const TAIL_BYTES: usize = 4096;
    let mut start = log.len().saturating_sub(TAIL_BYTES);
    while !log.is_char_boundary(start) {
        start += 1;
    }
    let omitted = if start == 0 {
        String::new()
    } else {
        format!("[omitted {start} bytes; showing stderr tail]\n")
    };
    // the retained path goes last: cloud acknowledgements keep only the head
    // and tail of a long error, and the path must survive that cut.
    format!(
        "stderr:\n{omitted}{}\nfull child stderr: {}",
        log[start..].trim_end(),
        path.display(),
    )
}

fn parse_session_id_line(line: &str) -> Option<String> {
    let rest = crate::diag::strip_message_prefix(line)?.strip_prefix(" session ")?;
    rest.split_whitespace().next().map(str::to_string)
}

fn find_session_run_log(id: &str) -> Option<PathBuf> {
    if let Ok(record) = session::load_record(id)
        && let Ok(dir) = paths::scope_logs_dir(&record.scope)
    {
        let path = dir.join(format!("{id}.run.log"));
        if path.exists() {
            return Some(path);
        }
    }
    let scopes_dir = paths::scopes_dir().ok()?;
    let entries = fs::read_dir(scopes_dir).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join("logs").join(format!("{id}.run.log"));
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// block until a freshly spawned session has reached its idle prompt and its
/// selected delivery transport can receive input.
/// Wait until `id` accepts input. `silence` bounds how long the harness may go
/// without printing while it boots, not the boot itself: a loaded machine
/// booting Opus takes longer, and stopping it mid-boot only makes the caller
/// start the same thing again. [`SESSION_START_CEILING`] catches a harness that
/// keeps drawing without ever reaching its composer.
pub(crate) fn wait_for_ready(id: &str, silence: Duration) -> Result<SessionRecord> {
    // 0 disables the launch gate: every terminal record bails, as before.
    wait_for_ready_since(id, silence, 0)
}

/// whether a terminal record observed while waiting for a launch stamped
/// `launched_at_ms` belongs to that launch. an exit stamped before the launch
/// began is the previous attempt's state, not this launch failing; a missing
/// stamp reads as fresh so undated terminal records still fail fast.
fn exit_is_fresh(exited_at_ms: Option<u64>, launched_at_ms: u64) -> bool {
    exited_at_ms.unwrap_or(u64::MAX) >= launched_at_ms
}

/// whether the session's delivery transport is up. a lookup failure (the
/// control socket is not bound yet while the wrapper is still booting) reads
/// as not-ready rather than failing the wait: the silence timeout bounds it
/// either way, and failing fast here reports a healthy boot as dead.
fn transport_is_ready(record: &SessionRecord) -> bool {
    matches!(
        crate::control::delivery_transport(record),
        Ok(transport) if transport != crate::control::DeliveryTransport::Starting
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupModal {
    AgyVerbosity,
    MuseTrust,
    MuseUpdate,
}

impl StartupModal {
    fn on_screen(harness: crate::harness::Harness, screen: &str) -> Option<Self> {
        use crate::harness::Harness;
        let screen = screen.to_ascii_lowercase();
        match harness {
            Harness::Agy
                if screen.contains("verbosity now defaults to medium")
                    && screen.contains("esc to dismiss") =>
            {
                Some(Self::AgyVerbosity)
            }
            Harness::Muse
                if screen.contains("do you trust this workspace?")
                    && screen.contains("trust and continue") =>
            {
                Some(Self::MuseTrust)
            }
            Harness::Muse
                if screen.contains("update available") && screen.contains("esc to dismiss") =>
            {
                Some(Self::MuseUpdate)
            }
            _ => None,
        }
    }

    fn dismissal(self) -> &'static [u8] {
        match self {
            Self::MuseTrust => b"\r",
            Self::AgyVerbosity | Self::MuseUpdate => b"\x1b",
        }
    }
}

fn startup_composer_is_ready(harness: crate::harness::Harness, screen: &str) -> bool {
    StartupModal::on_screen(harness, screen).is_none() && harness.is_prompt_ready(screen)
}

/// a modal still on the current screen this long after its key missed it:
/// agy draws its notice before it reads input, and drops a key sent then.
const STARTUP_MODAL_REDISMISS: Duration = Duration::from_secs(2);

fn prepare_startup_composer(
    record: &SessionRecord,
    dismissed: &mut Vec<(StartupModal, Instant)>,
) -> Result<bool> {
    // opencode paints boot text and a cycling model footer before its input
    // box is live; the durable record can already read idle off that early
    // output, so startup waits on the current screen like agy and muse do.
    // injecting earlier parks the first prompt in a composer that never
    // submits it (m70253/m70237/m70236, zero turns).
    if session::uses_acp_input(record)
        || !matches!(
            record.harness,
            crate::harness::Harness::Agy
                | crate::harness::Harness::Muse
                | crate::harness::Harness::OpenCode
        )
    {
        return Ok(true);
    }
    // use the wrapper's current screen, never the append-only PTY tail:
    // erased notices remain in that tail and would intercept every ready check.
    let mut stream = crate::control::open_term_attach(
        &record.socket_path,
        false,
        crate::control::TermLiveMode::Raw,
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let Some(crate::control::TermAttachFrame::State { ansi, .. }) =
        crate::control::read_term_attach_frame(&mut stream)?
    else {
        bail!(
            "startup terminal attachment for {} has no screen baseline",
            record.id
        );
    };
    drop(stream);
    let screen = crate::ansi::strip(&String::from_utf8_lossy(&ansi));
    if let Some(modal) = StartupModal::on_screen(record.harness, &screen) {
        // send, then require the screen to show the composer. a key again
        // within a lagging repaint could cancel or submit a turn, so Escape
        // repeats only once the modal has outlasted STARTUP_MODAL_REDISMISS,
        // and Enter never repeats.
        let sent = dismissed.iter_mut().find(|(sent, _)| *sent == modal);
        let send = match &sent {
            None => true,
            Some((_, at)) => {
                modal.dismissal() == b"\x1b" && at.elapsed() >= STARTUP_MODAL_REDISMISS
            }
        };
        if send {
            crate::control::term_input(
                &record.socket_path,
                base64::engine::general_purpose::STANDARD.encode(modal.dismissal()),
            )?;
            match sent {
                Some((_, at)) => *at = Instant::now(),
                None => dismissed.push((modal, Instant::now())),
            }
        }
        return Ok(false);
    }
    Ok(startup_composer_is_ready(record.harness, &screen))
}

/// wait until `id` accepts input. `launched_at_ms` is the stamp of the launch
/// this wait belongs to: a terminal record stamped before it is the previous
/// attempt's state (resume relaunches onto the closed session's id while the
/// new wrapper is still booting), so it is ignored rather than reported as
/// this launch exiting before readiness. a missing stamp reads as new, so an
/// undated terminal record still fails fast instead of hanging the wait.
/// a ready record must also belong to this launch, never its predecessor.
pub(crate) fn wait_for_ready_since(
    id: &str,
    silence: Duration,
    launched_at_ms: u64,
) -> Result<SessionRecord> {
    wait_for_startup_since(id, silence, launched_at_ms, false)
}

fn startup_output_len(record: &SessionRecord, launched_at_ms: u64) -> u64 {
    if record.started_at_ms < launched_at_ms {
        return 0;
    }
    crate::transcript::logical_bounds(&record.pty_log_path).map_or(0, |(_, head)| {
        head.saturating_sub(record.pty_attempt_start_offset)
    })
}

fn wait_for_startup_since(
    id: &str,
    silence: Duration,
    launched_at_ms: u64,
    accept_command_outcome: bool,
) -> Result<SessionRecord> {
    let mut watcher = SilenceWatcher::new(silence, "booting");
    let mut output_len = 0;
    let mut run_log_len = 0;
    let mut loading_screen = false;
    let mut dismissed = Vec::new();
    loop {
        if let Ok(mut record) = session::load_record(id) {
            let len = startup_output_len(&record, launched_at_ms);
            if len > output_len {
                output_len = len;
                watcher.advance();
            }
            if record.state == crate::state::State::Exited
                && exit_is_fresh(record.exited_at_ms, launched_at_ms)
            {
                // completion confirms launch, not command success: the output
                // reader still returns the wrapper's actual exit status.
                if accept_command_outcome && command_has_final_outcome(&record, launched_at_ms) {
                    return Ok(record);
                }
                let diagnostic = startup_diagnostic(id)
                    .map(|d| format!("; startup output:\n{d}"))
                    .unwrap_or_default();
                bail!(
                    "spawned session `{id}` exited before it became ready for input \
                     (record exit {:?}, launch {launched_at_ms}){diagnostic}",
                    record.exited_at_ms
                );
            }
            let tail = crate::pty::read_attempt_pty_tail_stripped(
                &record.pty_log_path,
                record.pty_attempt_start_offset,
                16 * 1024,
            );
            loading_screen =
                record.started_at_ms >= launched_at_ms && record.harness.is_loading_screen(&tail);
            if record.started_at_ms >= launched_at_ms
                && let Some(auth_or_startup) = crate::pty::detect_auth_or_startup_failure(
                    record.harness,
                    &tail,
                    &crate::pty::typed_segments(&record.events_path),
                )
            {
                bail!("spawned session `{id}` failed auth or startup: {auth_or_startup}");
            }
            // the durable record can lag its event tail. enrich the same
            // readiness marker used by safe send so every spawn-time caller
            // waits on one contract.
            session::enrich_delivery_state_from_events(&mut record);
            let live = session::is_record_live_fresh(&record);
            if record.started_at_ms >= launched_at_ms && live && transport_is_ready(&record) {
                let composer_ready = prepare_startup_composer(&record, &mut dismissed)?;
                if composer_ready && crate::delivery::is_send_ready(&record, live) {
                    return Ok(record);
                }
            }
        }
        if let Some(run_log_path) = find_session_run_log(id) {
            let len = fs::metadata(&run_log_path).map_or(0, |meta| meta.len());
            if len > run_log_len {
                run_log_len = len;
                watcher.advance();
            }
            if let Ok(contents) = fs::read_to_string(&run_log_path) {
                for line in contents.lines() {
                    if let Some(phase) = parse_session_phase_line(line) {
                        watcher.set_phase(phase);
                    }
                }
            }
        }
        // before its first screen a harness is silent on purpose (claude waits
        // on its bootstrap requests), and a loaded machine stretches that past
        // `silence`: primary-64 lost four claude starts at 10s with only the
        // cursor-show escape in the pty. a first screen is kilobytes, so a few
        // bytes of escapes do not count as drawn. a screen the harness holds
        // while it signs in and loads is the same quiet phase.
        let allowed = if output_len > FIRST_DRAW_BYTES && !loading_screen {
            silence
        } else {
            silence.max(SESSION_FIRST_DRAW_TIMEOUT)
        };
        if let Err(timeout) = watcher.check_timeout(Some(allowed)) {
            // probe only once the start has failed: on a saturated Mac the
            // probe itself can miss its bound while the harness still loads.
            if keychain_blocked() {
                bail!(
                    "spawned session `{id}` cannot start: this Mac's login keychain is not \
                     answering, so TLS stalls for every agent CLI here; a keychain or permission \
                     dialog (SecurityAgent) is likely waiting on its screen. answer it or restart \
                     the Mac; its prompt was not delivered"
                );
            }
            let diagnostic = startup_diagnostic(id)
                .map(|tail| format!("; startup output:\n{tail}"))
                .unwrap_or_default();
            bail!(
                "spawned session `{id}` did not become ready for input after {:?} ({:?} without \
                 new output in phase `{}`); its prompt was not delivered{diagnostic}",
                timeout.elapsed,
                timeout.silent,
                timeout.phase,
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// whether the macOS login keychain has stopped answering. a pending keychain
/// or permission dialog blocks securityd, trustd then stalls every TLS
/// handshake, and each agent CLI hangs silently until the ready bound (every
/// primary-128 start aborted at 60s while healthy Macs answer this in ~20ms).
#[cfg(target_os = "macos")]
fn keychain_blocked() -> bool {
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let mut command = std::process::Command::new("security");
    command
        .arg("show-keychain-info")
        .arg(Path::new(&home).join("Library/Keychains/login.keychain-db"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    crate::session_resources::run_command_with_timeout(command, Duration::from_secs(3))
        .is_err_and(|error| error.to_string().contains("timed out"))
}

#[cfg(not(target_os = "macos"))]
fn keychain_blocked() -> bool {
    false
}

fn startup_diagnostic(id: &str) -> Option<String> {
    if let Some(codex_diag) = codex_app_server_startup_diagnostic(id) {
        return Some(codex_diag);
    }
    if let Ok(record) = session::load_record(id) {
        let tail = crate::pty::read_attempt_pty_tail_stripped(
            &record.pty_log_path,
            record.pty_attempt_start_offset,
            16 * 1024,
        );
        let mut lines = tail
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .rev()
            .take(12)
            .map(str::to_string)
            .collect::<Vec<_>>();
        lines.reverse();
        if !lines.is_empty() {
            return Some(lines.join("\n"));
        }
    }
    if let Some(run_log) = find_session_run_log(id)
        && let Ok(content) = fs::read_to_string(run_log)
    {
        let mut lines = content
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .rev()
            .take(12)
            .map(str::to_string)
            .collect::<Vec<_>>();
        lines.reverse();
        if !lines.is_empty() {
            return Some(lines.join("\n"));
        }
    }
    None
}

fn codex_app_server_startup_diagnostic(id: &str) -> Option<String> {
    let record = session::load_record(id).ok()?;
    if record.harness != crate::harness::Harness::Codex {
        return None;
    }
    let path = paths::codex_app_server_log_path(&record.scope, id).ok()?;
    let contents = fs::read_to_string(path).ok()?;
    let stripped = crate::ansi::strip(&contents);
    let mut lines = stripped
        .lines()
        .rev()
        .take(12)
        .map(str::to_string)
        .collect::<Vec<_>>();
    lines.reverse();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// require harness evidence that the injected first prompt became a real user
/// turn. later exact native work also confirms startup when the turn-start
/// row predates the submission clock. if the paste is still parked in the
/// composer, retry one discrete Enter, then fail the spawn instead of
/// returning a misleading live worker.
///
/// the evidence includes the harness's own user-message, turn-start and exact
/// work rows, plus the harness PTY turn marker where one exists
/// (`Harness::shows_turn_started`). that is the wrong question to ask a
/// transport that answers for itself. Codex's app-server replies to `turn/start`
/// with the id of the turn it opened, and `control::send` returns ok only on
/// that reply, so for [`crate::control::DeliveryTransport::CodexAppServer`] the
/// delivery already proved the turn started and there is no composer for a paste
/// to sit in. if its reply fails, the caller requires native turn evidence
/// before reaching this confirmation. its `user_message` row arrives later,
/// out of Codex's rollout JSONL, which Codex does not write until the turn is
/// under way: 2.3 to 3.7s after session creation across the 25 most recent local
/// rollouts, and 16.9s
/// for session p24908 on a loaded machine. Polling for that row here proved
/// nothing and killed live turns. p24908's own rollout recorded
/// `turn_aborted {reason: interrupted, duration_ms: 3230}` when this gate gave
/// up and stopped a session Codex had been running for three seconds.
pub(crate) fn confirm_spawn_prompt_submission(
    record: &SessionRecord,
    transport: crate::control::DeliveryTransport,
    prompt: &str,
    since_ms: u64,
    silence: Duration,
) -> Result<()> {
    if transport == crate::control::DeliveryTransport::CodexAppServer {
        check_for_spawn_failure(record, since_ms)?;
        return Ok(());
    }

    let started = Instant::now();
    if wait_for_spawn_prompt_event(
        record,
        prompt,
        since_ms,
        silence.min(Duration::from_secs(5)),
    )? {
        return Ok(());
    }

    let socket = session::live_socket_path(&record.id)?;
    crate::control::term_input(
        &socket,
        base64::engine::general_purpose::STANDARD.encode(b"\r"),
    )
    .with_context(|| format!("retry first-prompt submit Enter for {}", record.id))?;

    // bounded like the ready wait: a loaded machine can take well past 10s to
    // show a turn, and it is still printing while it does.
    let output_len = || fs::metadata(&record.pty_log_path).map_or(0, |meta| meta.len());
    let mut seen_len = output_len();
    let mut last_output = Instant::now();
    loop {
        if wait_for_spawn_prompt_event(record, prompt, since_ms, Duration::from_secs(1))? {
            return Ok(());
        }
        let len = output_len();
        if len > seen_len {
            seen_len = len;
            last_output = Instant::now();
        }
        if last_output.elapsed() > silence || started.elapsed() > SESSION_START_CEILING {
            break;
        }
    }

    bail!(
        "spawned session `{}` never started a turn for its first prompt: the {} harness \
         recorded no turn start, matching user message, or native work after the paste and a bounded Enter \
         retry. the paste went to the PTY, so the usual cause is that something other than \
         the composer had the keyboard at that moment (a workspace-trust or update modal on \
         the startup screen eats the text and its first newline answers the modal). read \
         {} to see what was on screen when the prompt was sent.",
        record.id,
        record.harness.as_str(),
        record.pty_log_path.display()
    )
}

fn wait_for_spawn_prompt_event(
    record: &SessionRecord,
    prompt: &str,
    since_ms: u64,
    timeout: Duration,
) -> Result<bool> {
    let started = Instant::now();
    loop {
        if crate::events::turn_progress_or_user_message_seen_since(
            &record.events_path,
            record.harness,
            prompt,
            since_ms,
        ) {
            check_for_spawn_failure(record, since_ms)?;
            return Ok(true);
        }
        // agy writes its first session-log step rows seconds after the turn
        // visibly starts generating on a cold start, so the PTY marker counts
        // as turn-start evidence too. without it the gate stops a live worker.
        if crate::pty::attempt_shows_turn_started(record, 0) {
            check_for_spawn_failure(record, since_ms)?;
            return Ok(true);
        }
        check_for_spawn_failure(record, since_ms)?;
        if started.elapsed() >= timeout {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn check_for_spawn_failure(record: &SessionRecord, since_ms: u64) -> Result<()> {
    if let Ok(events) = crate::events::read_all(&record.events_path) {
        for event in events.iter().rev() {
            if event.ts_ms() < since_ms {
                break;
            }
            if let crate::events::Event::Activity {
                activity: crate::activity::Activity::AccountQuotaRefusal { message },
                ..
            } = event
            {
                bail!("session `{}` was refused for quota: {message}", record.id);
            }
            if let crate::events::Event::TurnEnd {
                status: crate::events::TurnStatus::Errored,
                ..
            } = event
            {
                bail!(
                    "session `{}` turn failed with error before confirming prompt submission",
                    record.id
                );
            }
        }
    }
    let tail = crate::pty::read_attempt_pty_tail_stripped(
        &record.pty_log_path,
        record.pty_attempt_start_offset,
        16 * 1024,
    );
    if let Some(auth_or_startup) = crate::pty::detect_auth_or_startup_failure(
        record.harness,
        &tail,
        &crate::pty::typed_segments(&record.events_path),
    ) {
        bail!(
            "session `{}` failed auth or startup: {auth_or_startup}",
            record.id
        );
    }
    if let Ok(live_record) = session::load_record(&record.id) {
        if live_record.state == crate::state::State::Exited || live_record.exit_code.is_some() {
            let reason = live_record
                .exit_reason
                .unwrap_or_else(|| format!("exited with code {:?}", live_record.exit_code));
            bail!("session `{}` exited early: {reason}", record.id);
        }
        if let Some(reason) = &live_record.exit_reason {
            bail!("session `{}` exited early: {reason}", record.id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn state_workspace_role_reconciles_generated_bytes_and_preserves_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let role = "You are disk, the on-demand disk agent.";
        let path = dir.path().join(STATE_WORKSPACE_ROLE_FILE);
        let marker = dir.path().join(STATE_WORKSPACE_ROLE_MARKER);
        let foreign = "hand-written workspace note\n";

        // the old writer left raw role bytes with no marker; a launch on
        // another runner retires them instead of loading an older role.
        std::fs::write(&path, role).unwrap();
        sync_state_workspace_role(dir.path(), role, crate::harness::Harness::Claude).unwrap();
        assert!(!path.exists());

        // agy writes the role and records exactly what it wrote; the next
        // launch on another runner retires that generated file and marker.
        sync_state_workspace_role(dir.path(), role, crate::harness::Harness::Agy).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), role.as_bytes());
        assert!(marker.exists());
        sync_state_workspace_role(dir.path(), role, crate::harness::Harness::Codex).unwrap();
        assert!(!path.exists());
        assert!(!marker.exists());

        // a hand-written file is left alone by any runner, and a launch that
        // needs the file there refuses rather than replace the author's bytes.
        std::fs::write(&path, foreign).unwrap();
        sync_state_workspace_role(dir.path(), role, crate::harness::Harness::Claude).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), foreign);
        let refusal =
            sync_state_workspace_role(dir.path(), role, crate::harness::Harness::Agy).unwrap_err();
        assert!(refusal.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), foreign);

        // editing a generated file hands it to its author: the stale marker
        // no longer proves Team Machine wrote what is there now.
        std::fs::remove_file(&path).unwrap();
        sync_state_workspace_role(dir.path(), role, crate::harness::Harness::Agy).unwrap();
        std::fs::write(&path, foreign).unwrap();
        sync_state_workspace_role(dir.path(), role, crate::harness::Harness::Claude).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), foreign);
    }

    #[test]
    fn waited_cleanup_preserves_receipts_and_stays_bounded() {
        {
            let started = Instant::now();
            let mut calls = 0;
            let budget = Duration::from_millis(30);
            let error = stop_waited_session_with_budget("p901030", budget, |remaining| {
                calls += 1;
                assert!(remaining <= budget);
                std::thread::sleep(remaining);
                Err(anyhow::Error::new(crate::fleet::FleetError::new(
                    crate::fleet::FleetErrorCode::DeadlineExceeded,
                    "owner unavailable",
                )))
            })
            .unwrap_err();
            assert_eq!(
                calls, 1,
                "an exhausted cleanup budget cannot start another stop"
            );
            assert!(started.elapsed() < Duration::from_secs(1));
            let message = error.to_string();
            for expected in [
                "cleanup unconfirmed",
                "tm stop p901030",
                "tm show record p901030",
                "tm show tail p901030 --full",
            ] {
                assert!(message.contains(expected), "{message}");
            }
            assert!(!crate::is_broken_pipe(&error));
        }

        {
            stop_waited_session_with_budget("p901030", Duration::from_secs(1), |_| Ok(())).unwrap();
            let mut calls = 0;
            let error = stop_waited_session_with_budget("p901030", Duration::from_secs(1), |_| {
                calls += 1;
                Err(anyhow::anyhow!("permission denied"))
            })
            .unwrap_err();
            assert_eq!(calls, 1);
            assert!(error.to_string().contains("permission denied"));
            assert!(error.to_string().contains("cleanup unconfirmed"));
        }
    }

    fn waited_route_listener() -> std::net::TcpListener {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        crate::federation::Network {
            network_id: "net-test".into(),
            name: "test".into(),
            coordinator_url: format!("http://{}", listener.local_addr().unwrap()),
            machine_token: "token".to_string().into(),
            joined_at_ms: 1,
            trust_fingerprint: "fingerprint".into(),
            encryption_enrollment: None,
            coordinator_lan_urls: Vec::new(),
        }
        .persist()
        .unwrap();
        listener
    }

    #[test]
    fn waited_silent_route_expires_with_transport_cause() {
        use std::io::{Read, Write};

        let (_guard, _temporary) = crate::test_env::EnvGuard::temp_state_home();
        let listener = waited_route_listener();
        let server = std::thread::spawn(move || {
            let (mut health, _) =
                crate::test_loopback::accept_http_request(&listener, "GET /health ");
            write!(
                health,
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let (mut stream, _) = crate::test_loopback::accept_http_request(
                &listener,
                "GET /api/sessions/p901030/transcript?since=0&stderr_since=0&raw=true ",
            );
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let _ = stream.read(&mut [0; 1]);
        });
        let started = Instant::now();
        let error = wait_for_session_output(
            "p901030",
            Some("mc-fixture"),
            Some(Duration::from_millis(300)),
            true,
            started,
            true,
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(900));
        let message = format!("{error:#}");
        assert!(message.contains("timed out"), "{message}");
        assert!(message.contains("completion is unconfirmed"), "{message}");
        assert!(message.contains("no stop requested"), "{message}");
        server.join().unwrap();
    }

    #[test]
    fn waited_output_keeps_wire_compatibility_and_terminal_bytes() {
        {
            use std::io::{Read, Write};

            let (_guard, _temporary) = crate::test_env::EnvGuard::temp_state_home();
            let listener = waited_route_listener();
            let server = std::thread::spawn(move || {
                let (mut health, _) =
                    crate::test_loopback::accept_http_request(&listener, "GET /health ");
                write!(
                    health,
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                let (mut first, _) = crate::test_loopback::accept_http_request(
                    &listener,
                    "GET /api/sessions/p901030/transcript?since=0&stderr_since=0&raw=true ",
                );
                let body = r#"{"lines":[],"raw":{"machine_id":"mc-fixture","state":"running","live":true,"exit_code":null,"exit_reason":null,"next":3,"head":3,"retained_start_offset":0,"history_truncated":false,"text":"abc","bytes_b64":"YWJj","stderr":{"next":2,"head":2,"retained_start_offset":0,"history_truncated":false,"text":"xy","bytes_b64":"eHk="}}}"#;
                write!(
                    first,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
                let (mut second, _) = crate::test_loopback::accept_http_request(
                    &listener,
                    "GET /api/sessions/p901030/transcript?since=3&stderr_since=2&raw=true ",
                );
                second
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let _ = second.read(&mut [0; 1]);
                let (mut lookup, _) = crate::test_loopback::accept_http_request(
                    &listener,
                    "GET /api/sessions/p901030 ",
                );
                let lookup_received = Instant::now();
                let record = serde_json::json!({
                    "id": "p901030",
                    "machine_id": "mc-fixture",
                    "state": "exited",
                    "exit_code": 7,
                })
                .to_string();
                write!(
                lookup,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                record.len(),
                record
            )
            .unwrap();
                lookup_received
            });
            let started = Instant::now();
            let timeout = Duration::from_millis(500);
            let error = wait_for_session_output(
                "p901030",
                Some("mc-fixture"),
                Some(timeout),
                true,
                started,
                true,
            )
            .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("exited with code 7"), "{message}");
            assert!(message.contains("output was not read"), "{message}");
            assert!(server.join().unwrap() < started + timeout);
        }

        {
            let record = |command: &[&str]| {
                serde_json::from_value::<SessionRecord>(json!({
                    "id": "ab-script-argv", "pid": 0,
                    "command": command,
                    "cwd": "/tmp", "scope": "project", "harness": "shell",
                    "started_at_ms": 1, "runner_mode": "terminal",
                }))
                .expect("record")
            };
            // a script executes its argv; the launch brief is never its stdin.
            for command in [
                vec!["/bin/bash", "-O", "extglob", "-lc", "printf ok"],
                vec!["/bin/bash", "-o", "pipefail", "-c", "make"],
                vec!["/bin/sh", "-lc", "cleanup"],
                vec!["/bin/bash", "scripts/run.sh"],
                vec!["/bin/bash", "-O", "extglob", "scripts/run.sh"],
                vec!["/bin/bash", "--", "scripts/run.sh"],
                vec!["/bin/bash", "-s", "-c", "make"],
                vec!["/bin/fish", "-s", "sentinel"],
            ] {
                assert!(
                    shell_script_runs_from_argv(&record(&command)),
                    "{command:?} runs its script from argv"
                );
            }
            // an interactive shell has no script; its first prompt still injects.
            for command in [
                vec!["/bin/bash"],
                vec!["/bin/bash", "-l"],
                vec!["/bin/bash", "-i"],
                vec!["/bin/zsh", "-f"],
                vec!["/bin/bash", "-O", "extglob"],
                vec!["/bin/bash", "--noprofile", "--norc", "-eo", "pipefail"],
                vec!["/bin/bash", "-s"],
                vec!["/bin/bash", "-s", "sentinel"],
                vec!["/bin/bash", "-s", "--", "sentinel"],
                vec!["/bin/bash", "-ls", "sentinel"],
                vec!["/bin/bash", "-O", "extglob", "-s", "sentinel"],
                vec!["/bin/sh", "-s", "sentinel"],
                vec!["/bin/zsh", "-s", "--", "sentinel"],
                vec!["/bin/dash", "-s", "sentinel"],
            ] {
                assert!(
                    !shell_script_runs_from_argv(&record(&command)),
                    "{command:?} is interactive"
                );
            }
            // an empty argv runs nothing from argv; behavior unchanged.
            assert!(!shell_script_runs_from_argv(&record(&[])));
            // only a terminal shell consults argv at all.
            let mut other = record(&["/bin/bash", "-lc", "make"]);
            other.harness = crate::harness::Harness::Other;
            assert!(!shell_script_runs_from_argv(&other));
            let mut inline = record(&["/bin/bash", "-lc", "make"]);
            inline.runner_mode = None;
            assert!(!shell_script_runs_from_argv(&inline));
        }

        {
            use std::io::{BufRead, BufReader};
            use std::os::unix::net::UnixListener;
            use std::sync::atomic::{AtomicBool, Ordering};

            crate::test_env::with_temp_team_machine_home(|home| {
                let id = "ab-shell-prompt-terminal";
                // load_record normalizes paths to canonical locations, so the fake
                // socket and pty log must live there, not at custom temp paths.
                let socket = paths::socket_path(id).expect("canonical socket");
                let pty_log = paths::pty_log_path("project", id).expect("canonical pty log");
                if let Some(parent) = socket.parent() {
                    fs::create_dir_all(parent).expect("socket dir");
                }
                if let Some(parent) = pty_log.parent() {
                    fs::create_dir_all(parent).expect("pty dir");
                }
                fs::write(&pty_log, b"").expect("pty log");
                let mut record: SessionRecord = serde_json::from_value(json!({
                    "id": id, "pid": 0, "command": ["/bin/sh", "-c", "read line; echo $line"],
                    "cwd": home, "scope": "project", "harness": "shell",
                    "started_at_ms": 1, "socket_path": socket,
                    "pty_log_path": pty_log,
                    "events_path": paths::events_path("project", id).expect("events path"),
                    "summary_path": paths::summary_path("project", id).expect("summary path")
                }))
                .expect("record");
                record.state = crate::state::State::Idle;
                record.input_ready_at_ms = Some(crate::session::now_ms());
                session::write_record(&record).expect("write record");

                let prompt = "echo SHELL-PROMPT-DELIVERED-12345";
                let marker = paths::startup_prompt_marker_path(id).expect("marker path");
                if let Some(parent) = marker.parent() {
                    fs::create_dir_all(parent).expect("marker dir");
                }
                fs::write(&marker, "gate").expect("gate");
                let delivery_file =
                    marker.with_file_name(format!("{id}.spawn-delivery-0000000000000000"));
                fs::write(
                    &delivery_file,
                    serde_json::to_vec(&json!({
                        "id": id,
                        "prompt": prompt,
                        "launched_at_ms": 1,
                    }))
                    .expect("delivery json"),
                )
                .expect("delivery file");

                let captured: Arc<Mutex<Vec<(String, Vec<u8>)>>> = Arc::new(Mutex::new(Vec::new()));
                let stop = Arc::new(AtomicBool::new(false));
                let listener = UnixListener::bind(&socket).expect("bind fake shell socket");
                listener.set_nonblocking(true).expect("nonblocking");
                let worker = std::thread::spawn({
                    let captured = Arc::clone(&captured);
                    let stop = Arc::clone(&stop);
                    move || {
                        while !stop.load(Ordering::SeqCst) {
                            match listener.accept() {
                                Ok((mut stream, _)) => {
                                    stream.set_nonblocking(false).ok();
                                    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                                    let mut line = String::new();
                                    if BufReader::new(stream.try_clone().expect("clone"))
                                        .read_line(&mut line)
                                        .is_ok()
                                    {
                                        let value: serde_json::Value =
                                            serde_json::from_str(line.trim()).unwrap_or_default();
                                        let kind = value.get("kind").and_then(|k| k.as_str());
                                        match kind {
                                            Some("send") => {
                                                let _ = stream.write_all(
                                                b"error:shell sessions do not accept chat messages; use explicit terminal input\n",
                                            );
                                            }
                                            _ => {
                                                // bytes-carrying requests are the
                                                // delivery; empty liveness probes
                                                // stay invisible, as before.
                                                let b64 = value
                                                    .get("bytes_b64")
                                                    .and_then(|v| v.as_str())
                                                    .unwrap_or("");
                                                if !b64.is_empty()
                                                    && let Ok(bytes) =
                                                        base64::engine::general_purpose::STANDARD
                                                            .decode(b64)
                                                {
                                                    captured.lock().expect("capture").push((
                                                        kind.unwrap_or("").to_string(),
                                                        bytes,
                                                    ));
                                                }
                                                let _ = stream.write_all(b"ok\n");
                                            }
                                        }
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                                Err(_) => break,
                            }
                        }
                    }
                });

                let result = run_spawn_delivery(id, &delivery_file);
                stop.store(true, Ordering::SeqCst);
                worker.join().expect("listener thread");

                result.expect("shell spawn prompt must be delivered without chat refusal");
                assert!(!delivery_file.exists(), "delivery file is consumed");
                assert!(!marker.exists(), "delivery gate is released");
                let requests = captured.lock().expect("captured").clone();
                // one lossless request loads the complete script exactly once.
                // the old path sent two plain requests (body, CR) through
                // canonical mode, which truncates long lines.
                assert_eq!(
                    requests.len(),
                    1,
                    "shell delivery sends exactly one terminal request: {requests:?}"
                );
                assert_eq!(
                    requests[0].0, "term_input_lossless",
                    "shell delivery uses the lossless transport: {requests:?}"
                );
                let executed = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg(std::str::from_utf8(&requests[0].1).expect("terminal command"))
                    .output()
                    .expect("execute terminal input");
                assert!(executed.status.success(), "{executed:?}");
                assert_eq!(executed.stdout, b"SHELL-PROMPT-DELIVERED-12345\n");
                let repeated = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg(std::str::from_utf8(&requests[0].1).expect("terminal command"))
                    .output()
                    .expect("repeat terminal input");
                assert!(
                    !repeated.status.success(),
                    "consumed scripts cannot execute twice"
                );
                assert!(
                    repeated.stdout.is_empty(),
                    "a failed read cannot execute partial input"
                );
            });
        }

        {
            // what ONLCR made of `\x89a\nb\r\nc\r`, split mid CR LF.
            let mut newlines = super::PtyNewlines::default();
            let mut out = newlines.push(b"\x89a\r");
            out.extend(newlines.push(b"\nb\r\r"));
            out.extend(newlines.push(b"\nc\r"));
            out.extend(newlines.finish());
            assert_eq!(out, b"\x89a\nb\r\nc\r");
        }

        {
            // mixed-fleet compat: an old daemon's page has no bytes_b64.
            let output: crate::transcript::CommandOutput = serde_json::from_value(json!({
                "machine_id": null,
                "state": "exited",
                "live": false,
                "exit_code": 0,
                "exit_reason": null,
                "next": 3,
                "head": 3,
                "retained_start_offset": 0,
                "history_truncated": false,
                "text": "hi\n"
            }))
            .expect("old page deserializes");
            assert_eq!(output.bytes_b64, "");
            assert!(!output.pty_raw_output);
        }

        {
            let mut newlines = super::PtyNewlines::default();
            let mut stripper = crate::ansi::Stripper::default();
            // a poll that lands between CR and LF delivers an empty page; the
            // held CR waits for the next page's first byte instead of dropping.
            let first = waited_page(b"\xff\r", "", false);
            let poll_gap = waited_page(b"", "", false);
            let rest = waited_page(b"X", "", false);
            let mut out = super::render_waited_page(&first, &mut newlines, &mut stripper);
            out.extend(super::render_waited_page(
                &poll_gap,
                &mut newlines,
                &mut stripper,
            ));
            out.extend(super::render_waited_page(
                &rest,
                &mut newlines,
                &mut stripper,
            ));
            assert_eq!(out, b"\xff\rX");

            // old daemons omit bytes_b64: their pages still strip and normalize.
            let mut newlines = super::PtyNewlines::default();
            let mut stripper = crate::ansi::Stripper::default();
            let mut page = waited_page(b"", "\x1b[31mred\x1b[0m\r\n", false);
            page.bytes_b64.clear();
            assert_eq!(
                super::render_waited_page(&page, &mut newlines, &mut stripper),
                b"red\n"
            );
        }
    }

    #[test]
    fn launch_tokens_preserve_identity_when_replies_or_machines_fail() {
        {
            use std::sync::atomic::{AtomicUsize, Ordering};
            let _home = crate::machine::TempStateHome::new();
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let url = format!("http://{}/spawn", listener.local_addr().unwrap());
            let daemon = std::thread::spawn(move || {
                let (stream, _) =
                    crate::test_loopback::accept_http_request(&listener, "POST /spawn ");
                // accepting the launch and losing its response says nothing about
                // whether the peer's worker has started. never submit it twice.
                drop(stream);
            });
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            let error = super::finish_remote_launch_ack(
                "alpha-32",
                "lt-lost-transport",
                None,
                false,
                move |timeout| -> Result<serde_json::Value> {
                    observed.fetch_add(1, Ordering::SeqCst);
                    reqwest::blocking::Client::builder()
                        .no_proxy()
                        .timeout(timeout)
                        .build()?
                        .post(url)
                        .json(&json!({"launch_token": "lt-lost-transport"}))
                        .send()?;
                    Ok(serde_json::Value::Null)
                },
            )
            .expect_err("the daemon dropped its spawn reply");
            daemon.join().unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                1,
                "no duplicate launch submission"
            );
            let receipt = error
                .downcast_ref::<crate::launch_receipt::PendingLaunchReceipt>()
                .expect("an unknown launch retains the canonical typed receipt");
            assert_eq!(receipt.launch_token, "lt-lost-transport");
            assert_eq!(receipt.machine, "alpha-32");
            assert!(receipt.pending);
            assert_eq!(receipt.resolve, "tm show lt-lost-transport");
            let rendered: serde_json::Value = serde_json::from_str(&render_pending_receipt(
                receipt,
                true,
                &SpawnRequest::default(),
            ))
            .unwrap();
            assert_eq!(rendered["launch_token"], "lt-lost-transport");
            assert_eq!(rendered["pending"], true);
        }

        {
            // the clock expired before the acknowledgement landed: no machine
            // lookup, read or stop is attempted, and the receipt leaves the
            // possibly finished command running with its recovery commands.
            let launched_at = Instant::now()
                .checked_sub(Duration::from_secs(5))
                .expect("monotonic clock far enough from its origin");
            let error = wait_for_session_output(
                "p901031",
                Some("unreachable-machine"),
                Some(Duration::from_secs(1)),
                true,
                launched_at,
                false,
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("no stop requested"), "{error}");
            assert!(error.contains("tm show tail p901031 --full"), "{error}");
            assert!(!error.contains("before any output"), "{error}");
        }

        {
            let details = super::StartedDetails {
                runner: Some("agy".into()),
                slug: Some("swift-build-time".into()),
                shell: Some("ubuntu@builder-2".into()),
                placed_shell: false,
            };
            let parsed: serde_json::Value = serde_json::from_str(&render_detached_receipt(
                "p1",
                Some("mc-1"),
                &details,
                true,
                false,
                &[],
            ))
            .expect("json receipt parses");
            assert_eq!(parsed["id"], json!("p1"));
            assert_eq!(parsed["machine"], json!("mc-1"));
            assert_eq!(parsed["slug"], json!("swift-build-time"));
            assert_eq!(parsed["shell"], json!("ubuntu@builder-2"));
            assert_eq!(
                render_detached_receipt("p1", Some("mc-1"), &details, false, true, &[]),
                "p1"
            );
            // no prompt, env, or account data travels in the receipt.
            assert!(parsed.get("prompt").is_none());
            assert!(parsed.get("env").is_none());
            assert!(parsed.get("account").is_none());
            let unknown: serde_json::Value = serde_json::from_str(&render_detached_receipt(
                "p1",
                None,
                &super::StartedDetails::default(),
                true,
                false,
                &[],
            ))
            .expect("json receipt parses");
            assert_eq!(unknown["id"], json!("p1"));
            assert!(unknown.get("machine").is_none());
        }

        {
            // settled startup failures may move to the next candidate.
            for error in [
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "create managed worktree jail /Volumes/External/worktrees: Permission denied (os error 13)",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "harness startup timed out",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "did not see `[team-machine] session ...` from the child after 20s \
                 (20s without progress in phase `config_directory /blocked/agents`)",
                ),
                anyhow::anyhow!(
                    "spawned session `r-failed` failed to start: harness startup timed out"
                ),
                anyhow::anyhow!(
                    "the spawn failed on `alpha-24`: harness startup timed out; nothing is \
                 running there, so a fresh retry is safe"
                ),
            ] {
                assert!(
                    super::is_confirmed_startup_failure(&error),
                    "a settled startup failure retries: {error:#}"
                );
            }
            // caller-fixable refusals and unknown outcomes never auto-retry.
            for error in [
                anyhow::anyhow!("account `work` is signed out on stowe-64"),
                anyhow::anyhow!("task `t-1` is claimed by another session"),
                anyhow::anyhow!(
                    "spawn on `stowe-64` is still starting past the reconcile window \
                 (launch token `lt-1`); the target is still preparing, so do not relaunch"
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    502,
                    "remote request timed out",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    502,
                    "create managed worktree jail: reply was lost",
                ),
            ] {
                assert!(
                    !super::is_confirmed_startup_failure(&error),
                    "never auto-retry: {error:#}"
                );
            }
        }

        {
            // resume relaunches onto the closed session's id: the previous
            // attempt's terminal record must not read as the new launch exiting.
            assert!(!exit_is_fresh(Some(100), 200));
            assert!(exit_is_fresh(Some(200), 200));
            assert!(exit_is_fresh(Some(300), 200));
            // an undated terminal record still fails fast instead of hanging.
            assert!(exit_is_fresh(None, 200));
            // the legacy wait stamps 0, so every terminal record still bails.
            assert!(exit_is_fresh(Some(0), 0));
            assert!(exit_is_fresh(None, 0));
        }

        {
            for refused in [false, true] {
                let _home = crate::machine::TempStateHome::new();
                let cwd = tempfile::tempdir().unwrap();
                let mut spawn = request();
                spawn.cwd = Some(cwd.path().to_path_buf());
                spawn.launch_token = Some("lt-remote-receipt".into());
                spawn.worktree = Some("owned-worktree".into());
                let daemon = lost_reply_daemon(
                    "POST /api/machines/alpha-32/spawn ",
                    move |token, mut connection| {
                        assert_eq!(token, "lt-remote-receipt");
                        if refused {
                            use std::io::Write;
                            let body = r#"{"error":"target refused the account"}"#;
                            write!(connection, "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                        }
                        // the other case drops an accepted request's reply.
                    },
                );
                let error = spawn_remote("alpha-32", &spawn).expect_err("no started reply");
                daemon.join().unwrap();
                let remembered = crate::launch_receipt::recall("lt-remote-receipt").unwrap();
                if refused {
                    assert!(
                        error
                            .downcast_ref::<crate::launch_receipt::PendingLaunchReceipt>()
                            .is_none()
                    );
                    assert!(remembered.is_none(), "a confirmed refusal is not pending");
                    assert!(format!("{error:#}").contains("target refused the account"));
                } else {
                    let receipt = error
                        .downcast_ref::<crate::launch_receipt::PendingLaunchReceipt>()
                        .expect("typed pending launch");
                    assert_eq!(receipt.launch_token, "lt-remote-receipt");
                    assert_eq!(receipt.machine, "alpha-32");
                    assert_eq!(receipt.worktree.as_deref(), Some("owned-worktree"));
                    let remembered = remembered.expect("lost reply is remembered");
                    assert_eq!(remembered.launch_token, receipt.launch_token);
                    assert_eq!(remembered.machine, receipt.machine);
                    assert_eq!(remembered.worktree, receipt.worktree);
                    assert!(
                        remembered.written_at_ms.is_some(),
                        "the saved copy bounds delivery"
                    );
                    let rendered: serde_json::Value = serde_json::from_str(
                        &render_pending_receipt(receipt, true, &SpawnRequest::default()),
                    )
                    .unwrap();
                    assert_eq!(rendered["pending"], true);
                    assert_eq!(rendered["launch_token"], "lt-remote-receipt");
                    assert_eq!(rendered["machine"], "alpha-32");
                    assert_eq!(rendered["worktree"], "owned-worktree");
                    assert!(rendered.get("session_id").is_none());
                    assert!(
                        crate::launch_attempt::peek("lt-remote-receipt")
                            .unwrap()
                            .is_none(),
                        "the caller must not mint a target attempt"
                    );
                }
            }
        }

        {
            use std::io::Write;
            let _home = crate::machine::TempStateHome::new();
            let cwd = tempfile::tempdir().unwrap();
            let mut spawn = request();
            spawn.cwd = Some(cwd.path().to_path_buf());
            let daemon = lost_reply_daemon("POST /api/spawn ", move |token, mut connection| {
                let mut record: SessionRecord = serde_json::from_value(json!({
                "id": "p-pending-retry", "pid": std::process::id(),
                "command": ["codex"], "cwd": "/tmp", "scope": "project", "harness": "codex",
                "started_at_ms": crate::session::now_ms(),
                "socket_path": "/tmp/pending-retry.sock", "pty_log_path": "/tmp/pending-retry.pty",
                "events_path": "/tmp/pending-retry.events", "summary_path": "/tmp/pending-retry.md",
                "startup_failed": true, "exit_reason": "first prompt was refused"
            }))
            .unwrap();
                record.launch_token = Some(token);
                session::write_record(&record).unwrap();
                let delivery = paths::startup_prompt_marker_path(&record.id)
                    .unwrap()
                    .with_extension("spawn-delivery-0000000000000001");
                fs::write(&delivery, "pending").unwrap();
                let body = json!({"session_id": record.id, "pending": true}).to_string();
                write!(connection, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                // the delivery owner releases its file only after failure cleanup.
                fs::remove_file(delivery).unwrap();
            });
            let result = spawn_local_daemon(&spawn);
            daemon.join().unwrap();
            let error = result.expect_err("a started identity cannot hide first-delivery failure");
            assert!(
                error.to_string().contains("first prompt was refused"),
                "{error:#}"
            );
        }

        {
            for (failure, pending_http) in [
                (None, false),
                (
                    Some("task is claimed by p-other; its old request timed out"),
                    false,
                ),
                (
                    Some("task is claimed by p-other; its old request timed out"),
                    true,
                ),
            ] {
                let _home = crate::machine::TempStateHome::new();
                let cwd = tempfile::tempdir().unwrap();
                let mut spawn = request();
                spawn.cwd = Some(cwd.path().to_path_buf());
                let (token_tx, token_rx) = std::sync::mpsc::channel();
                let daemon = lost_reply_daemon("POST /api/spawn ", move |token, mut connection| {
                    if let Some(failure) = failure {
                        crate::launch_attempt::begin(&token)
                            .unwrap()
                            .finish(&Err(anyhow::anyhow!(failure)));
                    }
                    if pending_http {
                        let error = crate::fleet::FleetError::new(
                            crate::fleet::FleetErrorCode::DeadlineExceeded,
                            "launch is still preparing",
                        )
                        .with_data(json!({"pending_launch_token": token}));
                        let body = serde_json::to_string(&crate::fleet::ErrorEnvelope {
                            version: crate::fleet::VERSION,
                            error: &error,
                        })
                        .unwrap();
                        write!(connection, "HTTP/1.1 504 Gateway Timeout\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                    }
                    drop(connection);
                    token_tx.send(token).unwrap();
                });
                let error = spawn_local_daemon(&spawn).expect_err("the reply was lost");
                daemon.join().unwrap();
                let token = token_rx.recv().unwrap();
                let expected = failure.unwrap_or("can no longer start");
                assert!(format!("{error:#}").contains(expected), "{error:#}");
                assert!(
                    !is_spawn_in_progress_error(&error),
                    "a terminal receipt overrides the disconnected transport: {error:#}"
                );
                assert!(
                    !is_confirmed_startup_failure(&error),
                    "a task refusal or absent request must not retry another machine: {error:#}"
                );
                // a delayed or repeated request must never launch under this token.
                assert!(crate::launch_attempt::begin(&token).is_err());
            }
        }

        {
            crate::test_env::with_temp_team_machine_home(|home| {
                let record: SessionRecord = serde_json::from_value(json!({
                    "id": "ab-pending-delivery", "pid": std::process::id(),
                    "command": ["codex"], "cwd": home, "scope": "project", "harness": "codex",
                    "started_at_ms": crate::session::now_ms(),
                    "socket_path": paths::socket_path("ab-pending-delivery").unwrap(),
                    "pty_log_path": home.join("pty"), "events_path": home.join("events"),
                    "summary_path": home.join("summary.md")
                }))
                .unwrap();
                session::write_record(&record).unwrap();
                let delivery = paths::startup_prompt_marker_path(&record.id)
                    .unwrap()
                    .with_extension("spawn-delivery-0000000000000001");
                fs::write(&delivery, "{}").unwrap();
                assert!(session::spawn_delivery_pending(&record.id).unwrap());
                let result = wait_for_pending_spawn(
                    &record.id,
                    Duration::from_millis(40),
                    Duration::from_millis(40),
                    0,
                );
                assert!(
                    result.is_err(),
                    "registration before delivery cannot confirm a launch: {result:?}"
                );
                let error = result.unwrap_err();
                assert!(
                    is_spawn_in_progress_error(&error),
                    "a known session awaiting delivery must not become a refusal: {error:#}"
                );
                let message = format!("{error:#}");
                assert!(message.contains(&record.id), "{message}");
                assert!(
                    message.contains(&format!("tm show {}", record.id)),
                    "{message}"
                );
                assert!(message.contains("do not relaunch"), "{message}");
                session::mutate_record(&record.id, |record| {
                    record.exit_reason = Some("first prompt was refused".into());
                })
                .unwrap();
                // a failure is recorded before stop completes. while its delivery
                // owner remains, that record must not invite a replacement.
                let error = wait_for_pending_spawn(
                    &record.id,
                    Duration::from_millis(40),
                    Duration::from_millis(40),
                    0,
                )
                .unwrap_err();
                assert!(is_spawn_in_progress_error(&error), "{error:#}");
                assert!(!is_confirmed_startup_failure(&error), "{error:#}");
                fs::remove_file(&delivery).unwrap();
                let error = wait_for_pending_spawn(
                    &record.id,
                    Duration::from_millis(40),
                    Duration::from_millis(40),
                    0,
                )
                .unwrap_err();
                assert!(error.to_string().contains("first prompt was refused"));
                session::mutate_record(&record.id, |record| record.exit_reason = None).unwrap();
                assert_eq!(
                    wait_for_pending_spawn(
                        &record.id,
                        Duration::from_millis(40),
                        Duration::from_millis(40),
                        0
                    )
                    .unwrap(),
                    record.id
                );
                // a live session still owned by its delivery worker outlasts the
                // registration grace instead of reading as unconfirmed.
                fs::write(&delivery, "{}").unwrap();
                let delivered = std::thread::spawn({
                    let delivery = delivery.clone();
                    move || {
                        std::thread::sleep(Duration::from_millis(200));
                        fs::remove_file(delivery).unwrap();
                    }
                });
                assert_eq!(
                    wait_for_pending_spawn(
                        &record.id,
                        Duration::from_millis(40),
                        Duration::from_secs(10),
                        0
                    )
                    .unwrap(),
                    record.id
                );
                delivered.join().unwrap();
            });
        }

        {
            let pollable = anyhow::Error::new(
                crate::fleet::FleetError::new(
                    crate::fleet::FleetErrorCode::DeadlineExceeded,
                    "still starting",
                )
                .with_data(json!({ "pending_session_id": "p-pending1" })),
            );
            assert_eq!(pending_spawn_id(&pollable).as_deref(), Some("p-pending1"));

            let wrong_code = anyhow::Error::new(
                crate::fleet::FleetError::new(crate::fleet::FleetErrorCode::BadRequest, "nope")
                    .with_data(json!({ "pending_session_id": "p-pending1" })),
            );
            assert!(pending_spawn_id(&wrong_code).is_none());

            let no_data = anyhow::Error::new(crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::DeadlineExceeded,
                "still starting",
            ));
            assert!(pending_spawn_id(&no_data).is_none());

            let bad_id = anyhow::Error::new(
                crate::fleet::FleetError::new(
                    crate::fleet::FleetErrorCode::DeadlineExceeded,
                    "still starting",
                )
                .with_data(json!({ "pending_session_id": "../escape" })),
            );
            assert!(pending_spawn_id(&bad_id).is_none());

            let plain: anyhow::Error = anyhow::anyhow!("daemon rejected request (504): gone");
            assert!(pending_spawn_id(&plain).is_none());
        }

        {
            use std::io::{Read, Write};

            let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let info = crate::serve::ServeInfo {
                pid: std::process::id(),
                addr: address.to_string(),
                token: Some("local-daemon-token".into()),
                isolated: false,
            };
            fs::write(
                paths::serve_info_path().unwrap(),
                serde_json::to_vec(&info).unwrap(),
            )
            .unwrap();
            // a paired participant launches through the coordinator's peer links
            // while reading output locally; the coordinator records the owner
            // binding before it acknowledges the launch.
            crate::federation::Network {
                network_id: "net-test".into(),
                name: "test".into(),
                coordinator_url: format!("http://{address}"),
                machine_token: "coordinator-token".to_string().into(),
                joined_at_ms: 1,
                trust_fingerprint: "fingerprint".into(),
                encryption_enrollment: None,
                coordinator_lan_urls: Vec::new(),
            }
            .persist()
            .unwrap();
            let daemon = std::thread::spawn(move || {
                let mut requests = Vec::new();
                loop {
                    let (mut stream, mut bytes) =
                        crate::test_loopback::accept_http_request(&listener, "");
                    let headers = String::from_utf8_lossy(&bytes).to_string();
                    if !headers.starts_with("GET /health ")
                        && !headers.starts_with("POST /api/machines/peer/spawn ")
                    {
                        continue;
                    }
                    let end = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    let length: usize = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(str::trim)
                                .map(str::to_owned)
                        })
                        .map(|value| value.parse().unwrap())
                        .unwrap_or(0);
                    while bytes.len() < end + length {
                        let mut chunk = [0; 4096];
                        let count = stream.read(&mut chunk).unwrap();
                        assert!(count > 0);
                        bytes.extend_from_slice(&chunk[..count]);
                    }
                    requests.push(headers.clone());
                    let body = if headers.starts_with("GET /health ") {
                        "{}"
                    } else {
                        r#"{"session_id":"r99999"}"#
                    };
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                    if headers.starts_with("POST ") {
                        return requests;
                    }
                }
            });
            assert_eq!(spawn_remote("peer", &request()).unwrap(), "r99999");
            let requests = daemon.join().unwrap();
            assert_eq!(
                requests.len(),
                2,
                "launch must go through the paired coordinator (health probe + spawn)"
            );
            assert!(requests[0].starts_with("GET /health "));
            assert!(requests[1].starts_with("POST /api/machines/peer/spawn "));
            // the coordinator route authenticates with machine credentials, not
            // the local daemon's bearer token.
            assert!(
                requests[1]
                    .to_ascii_lowercase()
                    .contains("x-team-machine-machine-id:")
            );
        }
    }

    #[test]
    fn claude_startup_reconciles_a_failed_send_against_native_work() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::{UnixListener, UnixStream};

        crate::test_env::with_temp_team_machine_home(|home| {
            let id = "ab-claude-started";
            let socket = paths::socket_path(id).unwrap();
            let events = paths::events_path("project", id).unwrap();
            let record: SessionRecord = serde_json::from_value(json!({
                "id": id, "pid": 0, "command": ["claude"],
                "cwd": home, "scope": "project", "harness": "claude",
                "state": "idle", "input_ready_at_ms": 1, "started_at_ms": 1,
                "socket_path": socket,
                "pty_log_path": paths::pty_log_path("project", id).unwrap(),
                "events_path": events,
                "summary_path": paths::summary_path("project", id).unwrap()
            }))
            .unwrap();
            session::write_record(&record).unwrap();
            let log = crate::events::EventLog::create(events).unwrap();
            let listener = UnixListener::bind(&socket).unwrap();
            let wrapper = std::thread::spawn(move || {
                let mut sends = 0;
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut line = String::new();
                    BufReader::new(stream.try_clone().unwrap())
                        .read_line(&mut line)
                        .unwrap();
                    if line.is_empty() {
                        continue; // liveness probe
                    }
                    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                    match request["kind"].as_str().unwrap() {
                        "term_input" if request["bytes_b64"] == "" => {
                            stream.write_all(b"ok\n").unwrap();
                        }
                        "send" => {
                            sends += 1;
                            log.write(&crate::events::Event::Activity {
                                ts_ms: crate::events::now_ms(),
                                turn_id: None,
                                source: "claude_hooks".into(),
                                confidence: crate::events::Confidence::Exact,
                                activity: crate::activity::Activity::ToolCall {
                                    call_id: None,
                                    tool: "Bash".into(),
                                    args_preview: "git status -sb".into(),
                                    status: crate::activity::ToolStatus::Running,
                                    result: None,
                                },
                            })
                            .unwrap();
                            stream.write_all(b"parked_unsubmitted: submit confirmation missed the active turn\n").unwrap();
                        }
                        "probe_done" => break,
                        other => panic!("active startup must not receive {other}"),
                    }
                }
                sends
            });
            let marker = paths::startup_prompt_marker_path(id).unwrap();
            fs::write(&marker, "gate").unwrap();
            let delivery = marker.with_file_name(format!("{id}.spawn-delivery-0000000000000000"));
            fs::write(
                &delivery,
                serde_json::to_vec(&json!({
                    "id": id, "prompt": "investigate startup", "launched_at_ms": 1
                }))
                .unwrap(),
            )
            .unwrap();

            let result = run_spawn_delivery(id, &delivery);
            if let Ok(mut stream) = UnixStream::connect(&socket) {
                stream.write_all(b"{\"kind\":\"probe_done\"}\n").unwrap();
            }
            assert_eq!(wrapper.join().unwrap(), 1, "prompt is sent only once");
            assert_eq!(result.unwrap(), 0);
            assert!(!marker.exists(), "successful startup releases the gate");
            assert!(!delivery.exists(), "delivery owner is released");
            let record = session::load_record(id).unwrap();
            assert!(!record.startup_failed);
            assert!(record.exit_reason.is_none());
        });
    }

    #[test]
    fn startup_completion_keeps_the_producers_delivery_outcome() {
        {
            use std::io::Write;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("pty.log");
            fs::write(&path, vec![b'x'; 2048]).unwrap();
            let mut record: SessionRecord = serde_json::from_value(json!({
                "id": "resume-fixture", "pid": 0, "command": ["claude"],
                "cwd": dir.path(), "scope": "project", "harness": "claude",
                "started_at_ms": 1, "state": "exited",
                "socket_path": dir.path().join("socket"), "pty_log_path": path,
                "events_path": dir.path().join("events"), "summary_path": dir.path().join("summary")
            }))
            .unwrap();
            assert_eq!(startup_output_len(&record, 2), 0);
            record.started_at_ms = 2;
            record.pty_attempt_start_offset = 2048;
            assert_eq!(startup_output_len(&record, 2), 0);
            fs::OpenOptions::new()
                .append(true)
                .open(&record.pty_log_path)
                .unwrap()
                .write_all(b"new")
                .unwrap();
            assert_eq!(startup_output_len(&record, 2), 3);
        }

        {
            crate::test_env::with_temp_team_machine_home(|home| {
                let id = "ab-finished-before-confirm";
                let finished_at_ms = crate::events::now_ms();
                let record: SessionRecord = serde_json::from_value(json!({
                    "id": id, "pid": 0, "command": ["codex"],
                    "cwd": home, "scope": "project", "harness": "codex",
                    "started_at_ms": 1, "state": "exited", "exited_at_ms": 2,
                    "exit_code": 0, "finished_at_ms": finished_at_ms,
                    "socket_path": paths::socket_path(id).unwrap(),
                    "pty_log_path": home.join("pty"), "events_path": home.join("events"),
                    "summary_path": home.join("summary.md")
                }))
                .unwrap();
                session::write_record(&record).unwrap();
                let file = paths::startup_prompt_marker_path(id)
                    .unwrap()
                    .with_extension("spawn-delivery-finished-fixture");
                let payload = serde_json::to_vec(&SpawnDelivery {
                    id: id.into(),
                    prompt: Some("exact pending brief".into()),
                    actor: None,
                    launched_at_ms: 1,
                    task: None,
                })
                .unwrap();
                fs::write(&file, &payload).unwrap();
                assert!(run_spawn_delivery(id, &file).is_err());
                let after = session::load_record(id).unwrap();
                assert!(!after.startup_failed);
                assert!(after.exit_reason.is_none());
                assert_eq!(after.exit_code, Some(0));
                assert_eq!(after.finished_at_ms, Some(finished_at_ms));
                assert!(!file.exists());
                assert!(
                    fs::read_to_string(paths::events_path("project", id).unwrap())
                        .unwrap()
                        .contains("\"first_prompt_delivered\":false")
                );
            });
        }

        {
            crate::test_env::with_temp_team_machine_home(|_| {
                let original = "ab-other-startup";
                let file = paths::startup_prompt_marker_path(original)
                    .unwrap()
                    .with_extension("spawn-delivery-identity-fixture");
                fs::write(&file, "original payload").unwrap();
                assert!(run_spawn_delivery("ab-wrong-startup", &file).is_err());
                assert_eq!(fs::read_to_string(&file).unwrap(), "original payload");
                assert!(initial_delivery_pending(original).unwrap());
            });
        }

        {
            crate::test_env::with_temp_team_machine_home(|home| {
                let mut record: SessionRecord = serde_json::from_value(json!({
                    "id": "ab-raw-shell", "pid": 0, "command": ["/bin/zsh", "-l", "job.sh"],
                    "cwd": home, "scope": "project", "harness": "shell",
                    "started_at_ms": 1, "socket_path": home.join("gone.sock"),
                    "pty_log_path": home.join("pty"), "events_path": home.join("events"),
                    "summary_path": home.join("summary.md")
                }))
                .expect("record");
                session::write_record(&record).expect("live record");
                let ready = record.clone();
                // the script finished and the wrapper published its code before
                // the delivery worker reached the closed control socket.
                crate::session::publish_exit_code(&record.id, 0).expect("publish code");
                let marker = paths::startup_prompt_marker_path(&record.id).unwrap();
                fs::write(&marker, "gate").unwrap();

                record_delivery_error(
                    &record.id,
                    Some(&ready),
                    None,
                    "inject first prompt into ab-raw-shell: control socket closed",
                )
                .expect("an undelivered prompt is recorded");

                let after = session::load_record(&record.id).unwrap();
                assert_eq!(after.exit_code, Some(0));
                assert_eq!(after.exit_reason, None);
                assert!(!marker.exists(), "the delivery gate is released");
                let events = fs::read_to_string(home.join("events")).unwrap();
                assert!(events.contains("\"first_prompt_delivered\":false"));

                // an agent harness that ends before its brief lands did fail to start.
                record.harness = crate::harness::Harness::Claude;
                assert!(!command_finished_before_prompt(&record));
            });
        }

        {
            use std::io::{BufRead, BufReader};
            crate::test_env::with_temp_team_machine_home(|home| {
                let socket = home.join("closing.sock");
                let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
                let record: SessionRecord = serde_json::from_value(json!({
                    "id": "ab-closing-shell", "pid": 0, "command": ["/bin/sh", "-c", "true"],
                    "cwd": home, "scope": "project", "harness": "shell",
                    "started_at_ms": 1, "socket_path": socket,
                    "pty_log_path": home.join("pty"), "events_path": home.join("events"),
                    "summary_path": home.join("summary.md")
                }))
                .expect("record");
                session::write_record(&record).expect("live record");
                crate::session::publish_exit_code(&record.id, 0).expect("publish code");
                let marker = paths::startup_prompt_marker_path(&record.id).unwrap();
                fs::write(&marker, "gate").unwrap();
                // the wrapper still answers while it tears down, then goes away.
                let closing = std::thread::spawn({
                    let socket = socket.clone();
                    move || {
                        listener.set_nonblocking(true).unwrap();
                        let until = Instant::now() + Duration::from_millis(400);
                        while Instant::now() < until {
                            if let Ok((mut stream, _)) = listener.accept() {
                                stream.set_nonblocking(false).unwrap();
                                let mut line = String::new();
                                let _ = BufReader::new(stream.try_clone().unwrap())
                                    .read_line(&mut line);
                                let _ = stream.write_all(b"ok\n");
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        drop(listener);
                        fs::remove_file(&socket).unwrap();
                    }
                });
                assert!(
                    session::is_record_live(&record),
                    "the wrapper answers at first"
                );

                record_delivery_error(
                &record.id,
                Some(&record),
                None,
                "inject first prompt into ab-closing-shell: target control socket closed without confirming delivery",
            )
            .expect("an undelivered prompt is recorded");
                closing.join().unwrap();

                let after = session::load_record(&record.id).unwrap();
                assert_eq!(after.exit_code, Some(0));
                assert_eq!(after.exit_reason, None);
                assert!(!marker.exists(), "the delivery gate is released");
            });
        }

        {
            use crate::harness::Harness;
            let agy = "Verbosity now defaults to medium\nesc to dismiss\n>\n? for shortcuts Gemini 3.8 Flash · high";
            assert!(!startup_composer_is_ready(Harness::Agy, agy));
            let muse = "Update available\n❯ Dismiss\nesc to dismiss";
            assert!(!startup_composer_is_ready(Harness::Muse, muse));
            assert!(startup_composer_is_ready(Harness::Muse, "❯"));
            assert!(startup_composer_is_ready(
                Harness::Agy,
                "? for shortcuts Gemini · high\n>"
            ));
            // notices from other providers and ordinary text do not grant a keypress.
            assert!(StartupModal::on_screen(Harness::Claude, agy).is_none());
            assert!(StartupModal::on_screen(Harness::Muse, "Muse Code updated 1 -> 2").is_none());
            assert!(StartupModal::on_screen(Harness::Muse, "Update available").is_none());
            assert!(StartupModal::on_screen(Harness::Agy, "esc to dismiss").is_none());
            // m70253: boot header and cycling model footer paint before the input
            // box is live; only the composer placeholder counts.
            assert!(!startup_composer_is_ready(
                Harness::OpenCode,
                "example-app-landing-runtime-membership  shift+tab agents  ctrl+p commands\n2.0.11"
            ));
            assert!(!startup_composer_is_ready(
                Harness::OpenCode,
                "Build auto·Flint 40B Free OpenCode\ncontrast-l…"
            ));
            assert!(startup_composer_is_ready(
                Harness::OpenCode,
                "Ask anything… \"Fix broken tests\"\nDeepSeek Flash API"
            ));
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let stderr_path = dir.path().join("startup.log");
            let receipt = serde_json::json!({"expected": "old", "found": "new"});
            std::fs::write(
            &stderr_path,
            format!("[team-machine] identity s-candidate\n[team-machine] config_revision_changed {receipt}\nTeam Machine: configuration changed\n"),
        )
        .unwrap();
            let mut child = Command::new("/bin/sh")
                .args(["-c", "exit 1"])
                .spawn()
                .unwrap();
            child.wait().unwrap();
            let mut original = request();
            original.prompt_override = Some("repair the retained launch".to_string());
            original.slug = Some("revision-race-worker".to_string());
            let resolves = std::cell::Cell::new(0);
            let mut candidate_id = None;
            let mut launches = 0;
            let launched = relaunch_on_revision_change(
                original.clone(),
                || {
                    resolves.set(resolves.get() + 1);
                    Ok(original.clone())
                },
                |candidate| {
                    assert_eq!(candidate.prompt_override, original.prompt_override);
                    assert_eq!(candidate.slug, original.slug);
                    launches += 1;
                    if launches == 1 {
                        parse_session_id(&mut child, &stderr_path, Duration::from_secs(5), |id| {
                            candidate_id = Some(id.to_owned());
                        })
                    } else {
                        Ok("s-recovered".to_string())
                    }
                },
            )
            .expect("a child revision refusal retains the typed retry contract");
            assert_eq!(launched, "s-recovered");
            assert_eq!(candidate_id.as_deref(), Some("s-candidate"));
            assert_eq!(resolves.get(), 1);
            assert_eq!(launches, 2);
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let stderr_path = dir.path().join("startup.log");
            let refusal = crate::config_engine::ConfigRevisionChanged {
                expected: "old".to_string(),
                found: "new".to_string(),
            };
            let diagnostic = format!("[team-machine] {}", refusal.startup_diagnostic());
            let decoded =
                crate::config_engine::ConfigRevisionChanged::from_startup_diagnostic(&diagnostic)
                    .expect("the child diagnostic retains both revisions");
            assert_eq!(decoded.expected, refusal.expected);
            assert_eq!(decoded.found, refusal.found);
            for (log, exit, announced) in [
                (
                    format!(
                        "{diagnostic}\n[team-machine] session s-started (scope=test)\n{}",
                        "phase noise\n".repeat(1000)
                    ),
                    "1",
                    true,
                ),
                (
                    "[team-machine] config_revision_changed malformed\n".to_string(),
                    "1",
                    false,
                ),
                (format!("{diagnostic}\n"), "0", false),
                (
                    format!("{diagnostic}\n{}", "phase noise\n".repeat(1000)),
                    "1",
                    false,
                ),
            ] {
                std::fs::write(&stderr_path, &log).unwrap();
                let mut child = Command::new("/bin/sh")
                    .args(["-c", &format!("exit {exit}")])
                    .spawn()
                    .unwrap();
                child.wait().unwrap();
                let result =
                    parse_session_id(&mut child, &stderr_path, Duration::from_secs(5), |_| {});
                if announced {
                    assert_eq!(result.unwrap(), "s-started");
                } else {
                    let error = result.unwrap_err();
                    let typed = error.downcast_ref::<crate::config_engine::ConfigRevisionChanged>();
                    assert_eq!(typed.is_some(), exit == "1" && log.starts_with(&diagnostic));
                }
            }
        }
    }

    #[test]
    fn startup_delivery_releases_only_after_the_failure_outcome_is_durable() {
        for event_write_fails in [false, true] {
            crate::test_env::with_temp_team_machine_home(|home| {
                let id = "ab-recorded-startup";
                let record: SessionRecord = serde_json::from_value(json!({
                    "id": id, "pid": 0, "command": ["codex"],
                    "cwd": home, "scope": "project", "harness": "codex",
                    "started_at_ms": 1, "state": "exited", "exited_at_ms": null,
                    "exit_code": 17,
                    "socket_path": paths::socket_path(id).unwrap(),
                    "pty_log_path": home.join("pty"), "events_path": home.join("events"),
                    "summary_path": home.join("summary.md")
                }))
                .unwrap();
                session::write_record(&record).unwrap();
                let file = paths::startup_prompt_marker_path(id)
                    .unwrap()
                    .with_extension("spawn-delivery-durable-fixture");
                let payload = serde_json::to_vec(&SpawnDelivery {
                    id: id.into(),
                    prompt: Some("exact pending brief".into()),
                    actor: None,
                    launched_at_ms: 1,
                    task: None,
                })
                .unwrap();
                fs::write(&file, &payload).unwrap();
                let events = paths::events_path("project", id).unwrap();
                if event_write_fails {
                    fs::create_dir_all(&events).unwrap();
                }
                assert!(run_spawn_delivery(id, &file).is_err());
                let after = session::load_record(id).unwrap();
                assert!(after.startup_failed);
                assert!(
                    after
                        .exit_reason
                        .as_deref()
                        .unwrap()
                        .contains("exited before it became ready")
                );
                assert_eq!(initial_delivery_pending(id).unwrap(), event_write_fails);
                if event_write_fails {
                    assert_eq!(fs::read(&file).unwrap(), payload);
                } else {
                    assert!(!file.exists());
                    assert!(
                        fs::read_to_string(events)
                            .unwrap()
                            .contains("\"startup_failure\":true")
                    );
                }
                let error = wait_for_initial_delivery_since(id, 1).unwrap_err();
                assert!(
                    format!("{error:#}").contains("exited before it became ready"),
                    "{error:#}"
                );
            });
        }
    }

    #[test]
    fn placement_retry_fences_in_progress_launches_and_retries_capacity_refusals() {
        {
            use super::PlacementRetryKind;
            for error in [
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "prepare managed worktree `slug` for tm run from /Users/alex/team-machine: cannot estimate worktree checkout: git [\"ls-tree\", \"-r\", \"-t\", \"-l\", \"-z\", \"abc\"] failed: fatal: not a tree object",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "a quiet measurement window is running",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "machine launch admission refused: launch on mac-7: a quiet measurement window is running",
                ),
            ] {
                assert_eq!(
                    super::placement_retry_kind(&error),
                    Some(PlacementRetryKind::MachineRefusal),
                    "machine 422 should fail over: {error:#}"
                );
            }
            assert_eq!(
                super::placement_retry_kind(
                    &crate::commands::federated::daemon_rejection_for_test(
                        422,
                        "harness startup timed out",
                    )
                ),
                Some(PlacementRetryKind::StartupFailure),
            );
            for error in [
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "account `work` is signed out on stowe-64",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "task `t-1` is claimed by another session",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "unknown profile `missing-agent`",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "caller provided an unsupported option",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "prepare managed worktree `slug` for tm run: branch `tm/slug` already exists",
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    502,
                    "remote request timed out",
                ),
                anyhow::anyhow!(
                    "spawn on `stowe-64` is still starting past the reconcile window (launch token `lt-1`); the target is still preparing, so do not relaunch"
                ),
            ] {
                assert_eq!(
                    super::placement_retry_kind(&error),
                    None,
                    "must never auto-retry: {error:#}"
                );
            }
        }

        {
            use super::{FollowLaunchOutcome, PlacementRetryKind};
            use crate::launch_receipt::LaunchVerdict;

            let mut calls = 0;
            let outcome = super::follow_unresolved_launch(
                "lt-1",
                "mac-3",
                Duration::from_secs(5),
                Duration::from_millis(1),
                Instant::now(),
                |_, _, _| {
                    calls += 1;
                    if calls == 1 {
                        LaunchVerdict::Pending
                    } else {
                        LaunchVerdict::Session("s-ok".into())
                    }
                },
            );
            match outcome {
                FollowLaunchOutcome::Session(id) => assert_eq!(id, "s-ok"),
                _ => panic!("expected Session"),
            }

            let machine_failure = super::follow_unresolved_launch(
                "lt-2",
                "mac-7",
                Duration::from_secs(5),
                Duration::from_millis(1),
                Instant::now(),
                |_, _, _| {
                    LaunchVerdict::Failed(
                    "prepare managed worktree `slug`: cannot estimate worktree checkout: fatal: not a tree object"
                        .into(),
                )
                },
            );
            match machine_failure {
                FollowLaunchOutcome::SettledFailure(err) => {
                    assert_eq!(
                        super::placement_retry_kind(&err),
                        Some(PlacementRetryKind::MachineRefusal)
                    );
                }
                _ => panic!("expected SettledFailure"),
            }

            let caller_failure = super::follow_unresolved_launch(
                "lt-3",
                "mac-7",
                Duration::from_secs(5),
                Duration::from_millis(1),
                Instant::now(),
                |_, _, _| LaunchVerdict::Failed("account `work` is signed out".into()),
            );
            match caller_failure {
                FollowLaunchOutcome::SettledFailure(err) => {
                    assert_eq!(super::placement_retry_kind(&err), None);
                }
                _ => panic!("expected SettledFailure"),
            }

            let timed_out = super::follow_unresolved_launch(
                "lt-4",
                "mac-7",
                Duration::ZERO,
                Duration::from_millis(1),
                Instant::now(),
                |_, _, _| LaunchVerdict::Pending,
            );
            assert!(matches!(timed_out, FollowLaunchOutcome::TimedOut));
        }
    }

    #[test]
    fn detached_remote_worktree_requests_accepted_receipt_even_without_quiet() {
        let mut req = request();
        req.worktree = Some("slug".into());
        req.wait = false;
        req.quiet = false;
        assert!(super::accept_detached_worktree_launch(&req));
        assert!(!super::early_worktree_receipt(&req));

        req.quiet = true;
        assert!(super::accept_detached_worktree_launch(&req));
        assert!(super::early_worktree_receipt(&req));

        req.wait = true;
        assert!(!super::accept_detached_worktree_launch(&req));
        assert!(!super::early_worktree_receipt(&req));

        req.launch = LaunchSpec {
            worktree: Some("slug".into()),
            ..Default::default()
        };
        req.wait = false;
        req.quiet = false;
        assert!(req.is_raw_command());
        assert!(!super::accept_detached_worktree_launch(&req));
        req.quiet = true;
        assert!(super::accept_detached_worktree_launch(&req));
    }

    fn waited_page(bytes: &[u8], text: &str, raw_output: bool) -> crate::transcript::CommandOutput {
        use base64::Engine as _;
        crate::transcript::CommandOutput {
            machine_id: None,
            state: crate::state::State::Exited,
            live: false,
            exit_code: Some(0),
            exit_reason: None,
            next: bytes.len() as u64,
            head: bytes.len() as u64,
            retained_start_offset: 0,
            history_truncated: false,
            text: text.to_string(),
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
            delivery_pending: false,
            capture_incomplete: false,
            pty_raw_output: raw_output,
            stderr: None,
        }
    }

    /// A loopback daemon that reads one `/api/spawn` request, hands its
    /// launch token and connection to `serve`, which hangs up without
    /// replying: the lost reply a timed-out local spawn sees.
    fn lost_reply_daemon(
        request_line: &'static str,
        serve: impl FnOnce(String, std::net::TcpStream) + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        use std::io::Read;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let info = crate::serve::ServeInfo {
            pid: std::process::id(),
            addr: listener.local_addr().unwrap().to_string(),
            token: None,
            isolated: false,
        };
        fs::write(
            paths::serve_info_path().unwrap(),
            serde_json::to_vec(&info).unwrap(),
        )
        .unwrap();
        std::thread::spawn(move || {
            // a waited exec reads the fleet view before it submits; list every peer online.
            let (mut stream, mut request) = loop {
                let (mut stream, request) =
                    crate::test_loopback::accept_http_request(&listener, "");
                if request.starts_with(request_line.as_bytes()) {
                    break (stream, request);
                }
                if request.starts_with(b"GET /api/machines ") {
                    use std::io::Write;
                    let body = serde_json::json!([{
                        "machine_id": "mc-pending-peer",
                        "label": "pending-peer",
                        "online": true,
                        "role": "peer",
                    }])
                    .to_string();
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            };
            let head_end = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let head = String::from_utf8_lossy(&request[..head_end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut chunk = [0u8; 4096];
            while request.len() < head_end + length {
                let read = stream.read(&mut chunk).unwrap();
                request.extend_from_slice(&chunk[..read]);
            }
            let body: serde_json::Value =
                serde_json::from_slice(&request[head_end..head_end + length]).unwrap();
            let token = body["launch_token"]
                .as_str()
                .expect("local spawn carries a launch token")
                .to_string();
            serve(token, stream);
        })
    }

    #[test]
    fn local_spawn_with_a_lost_reply_resolves_the_attempt_that_kept_preparing() {
        let _home = crate::machine::TempStateHome::new();
        let cwd = tempfile::tempdir().unwrap();
        let mut spawn = request();
        spawn.cwd = Some(cwd.path().to_path_buf());
        let (socket_tx, socket_rx) = std::sync::mpsc::channel();
        let daemon = lost_reply_daemon("POST /api/spawn ", move |token, connection| {
            // the daemon recorded the attempt, then kept preparing after the
            // caller lost its reply; the session appears only afterwards.
            let attempt = crate::launch_attempt::begin(&token).unwrap();
            drop(connection);
            std::thread::sleep(Duration::from_millis(300));
            let mut record: session::SessionRecord = serde_json::from_value(json!({
                "id": "p-lostreply1", "pid": 1, "command": ["codex"],
                "cwd": "/tmp", "scope": "project", "harness": "codex",
                "started_at_ms": 1, "socket_path": "/tmp/lost.sock",
                "pty_log_path": "/tmp/lost.pty", "events_path": "/tmp/lost.events",
                "summary_path": "/tmp/lost.md"
            }))
            .unwrap();
            record.launch_token = Some(token);
            record.socket_path = paths::socket_path(&record.id).unwrap();
            let socket = std::os::unix::net::UnixListener::bind(&record.socket_path).unwrap();
            assert!(session::is_record_live(&record), "fixture must be live");
            // the channel retains the socket until the caller resolves the reply.
            socket_tx.send(socket).unwrap();
            session::write_record(&record).unwrap();
            attempt.finish(&Ok(record.id));
        });
        assert_eq!(spawn_local_daemon(&spawn).unwrap(), "p-lostreply1");
        let _socket = socket_rx.recv().unwrap();
        daemon.join().unwrap();
    }

    #[test]
    fn startup_cleanup_confirms_once_the_stopped_wrapper_finishes_teardown() {
        crate::test_env::with_temp_team_machine_home(|home| {
            let record: SessionRecord = serde_json::from_value(json!({
                "id": "ab-teardown", "pid": 0,
                "command": ["codex"], "cwd": home, "scope": "project", "harness": "codex",
                "started_at_ms": crate::session::now_ms(),
                "socket_path": paths::socket_path("ab-teardown").unwrap(),
                "pty_log_path": home.join("pty"), "events_path": home.join("events"),
                "summary_path": home.join("summary.md")
            }))
            .unwrap();
            session::write_record(&record).unwrap();
            // the wrapper outlives the stop that already hung up its leader
            let mut wrapper = Command::new("sleep").arg("0.5").spawn().unwrap();
            let wrapper_pid = wrapper.id();
            session::mutate_record(&record.id, |record| record.wrapper_pid = Some(wrapper_pid))
                .unwrap();
            let reaper = std::thread::spawn(move || wrapper.wait());
            ensure_spawn_cleanup_complete(&record.id)
                .expect("a wrapper that is exiting must not read as live cleanup");
            reaper.join().unwrap().unwrap();
        });
    }

    fn request() -> SpawnRequest {
        SpawnRequest {
            launch: LaunchSpec {
                agent: Some("global:reviewer".to_string()),
                runner: Some("codex-review".to_string()),
                ..Default::default()
            },
            finish_notice_muted: false,
            cwd: Some(PathBuf::from("/tmp")),
            target_cwd: None,
            cwd_implicit: false,
            exec_explicit_cwd: false,
            machine: None,
            here: false,
            parent_id: None,
            adopt_session_id: None,
            kept_brief: None,
            command: vec!["codex".to_string()],
            inline_mode: None,
            inline_capture_provider_raw: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            lifecycle_managed: false,
            dry_run: false,
            json: false,
            quiet: false,
            env: BTreeMap::new(),
            stdin_b64: None,
            pty_raw_output: false,
            idle: false,
            tier_via_named_agent: false,
            wait: false,
            wait_timeout: None,
            launch_account: None,
            spawner_id: None,
            privilege_origin: None,
            launch_token: None,
        }
    }

    #[test]
    fn in_place_handoff_attaches_with_an_exited_spawner_and_older_lock() {
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        let repo = home.join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
        };
        git(&["init", "-q", "-b", "main"]);
        crate::test_env::isolate_git_hooks(&repo);
        git(&[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ]);
        std::fs::write(
            home.join("config/engine.yaml"),
            serde_json::to_vec(&json!({ "schema": 1, "projects": { "roots": [&repo] } })).unwrap(),
        )
        .unwrap();
        let path = home.join("handoff");
        git(&["worktree", "add", "-q", "--detach", path.to_str().unwrap()]);
        let service = crate::commands::worktree::open_service(&repo).unwrap();
        let managed = service.existing_worktree_source(&path).unwrap();
        service.persist_managed(&managed).unwrap();
        crate::worktree_lifecycle::attach_session(&path, "s310972").unwrap();

        let mut replacement = request();
        replacement.in_place = true;
        replacement.spawner_id = Some("b103179".into());
        replacement
            .attach_worktree(&path, "s312675", Some("s311253"))
            .unwrap();

        assert_eq!(
            service
                .inspect_worktree(&managed.managed_worktree_id)
                .unwrap()
                .attached_sessions,
            ["s310972", "s312675"]
        );
    }

    #[test]
    fn launch_inputs_omit_ambient_authority_and_secret_values() {
        {
            let mut spawn = request();
            spawn.agent = None;
            assert!(spawn.allows_signed_out_login());
            spawn.group = Some("fallback".into());
            assert!(!spawn.allows_signed_out_login());
            spawn.group = None;
            spawn.idle = true;
            assert!(!spawn.allows_signed_out_login());
            spawn.idle = false;
            spawn.adopt_session_id = Some("prior".into());
            assert!(!spawn.allows_signed_out_login());
            spawn.adopt_session_id = None;
            spawn
                .env
                .insert(crate::agent_holder::SUCCEEDS_ENV.into(), "prior".into());
            assert!(!spawn.allows_signed_out_login());
        }

        {
            // git and project discovery must not inherit another fixture's PATH.
            let _env = crate::test_env::EnvGuard::new();
            // t-mv1bzi5o-7pj0: an explicit exec --cwd names a peer path, so no
            // sender-local Git identity may travel — even when the named path
            // happens to exist inside a sender repo. Implicit exec and ordinary
            // run keep deriving it.
            let dir = tempfile::tempdir().expect("tempdir");
            let sub = dir.path().join("only-on-sender");
            std::fs::create_dir_all(&sub).unwrap();
            let git = |args: &[&str]| {
                let status = std::process::Command::new("git")
                    .args([
                        "-c",
                        "user.name=t",
                        "-c",
                        "user.email=t@t",
                        "-c",
                        "commit.gpgsign=false",
                    ])
                    .args(args)
                    .current_dir(dir.path())
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?}");
            };
            git(&["init", "-q"]);
            git(&["commit", "-q", "--allow-empty", "-m", "root"]);
            let mut spawn = request();
            spawn.cwd = Some(sub.clone());
            spawn.exec_explicit_cwd = true;
            assert!(
                spawn.project_identity().is_none(),
                "an explicit exec cwd must not derive a sender identity"
            );
            spawn.exec_explicit_cwd = false;
            let identity = spawn
                .project_identity()
                .expect("an ordinary cwd keeps its identity");
            assert_eq!(identity.relpath, "only-on-sender");
            let actor = preview_actor(vec![]);
            spawn.exec_explicit_cwd = true;
            let plan =
                SpawnPreviewRequest::from_request(&spawn, sub.clone(), spawn.project_identity())
                    .expect("plan builds");
            assert!(plan.exec_explicit_cwd);
            assert!(plan.project.is_none());
            assert!(plan.into_spec(actor).exec_explicit_cwd);
        }

        // A `!`-indirected option resolves a secret by running a command on the
        // launching machine. It must be rejected before any URL is built, not
        // silently dropped.
        {
            let dir = tempfile::tempdir().unwrap();
            let mut spawn = request();
            spawn.options.insert(
                "model".into(),
                crate::config_engine::OptionValue::String("!echo secret".into()),
            );
            let error = SpawnPreviewRequest::from_request(&spawn, PathBuf::from(dir.path()), None)
                .expect_err("a command-indirected option must fail the preview");
            assert!(
                format!("{error:#}").contains("command indirection"),
                "{error:#}"
            );
        }

        // Only declared public selectors (enum choices, booleans) may travel in the
        // preview request. A free-form string — secret or not — is refused before
        // serialization, and an unknown key is refused rather than dropped.
        {
            use crate::config_engine::{
                OptionValue, RunnerOptionChoice, RunnerOptionKind, RunnerOptionSchema,
            };
            let schema = BTreeMap::from([
                (
                    "effort".to_string(),
                    RunnerOptionSchema {
                        kind: RunnerOptionKind::Enum,
                        label: "Effort".to_string(),
                        values: vec![RunnerOptionChoice {
                            contributor: false,
                            tags: Vec::new(),
                            compact_at: None,
                            value: OptionValue::String("high".to_string()),
                            label: "High".to_string(),
                            description: None,
                            compatible_with: BTreeMap::new(),
                        }],
                    },
                ),
                (
                    "fast".to_string(),
                    RunnerOptionSchema {
                        kind: RunnerOptionKind::Boolean,
                        label: "Fast".to_string(),
                        values: Vec::new(),
                    },
                ),
                (
                    "model".to_string(),
                    RunnerOptionSchema {
                        kind: RunnerOptionKind::String,
                        label: "Model".to_string(),
                        values: Vec::new(),
                    },
                ),
            ]);
            validate_preview_options(
                &BTreeMap::from([
                    (
                        "effort".to_string(),
                        OptionValue::String("high".to_string()),
                    ),
                    ("fast".to_string(), OptionValue::Boolean(true)),
                ]),
                Some(&schema),
            )
            .expect("declared enum and boolean selectors must be admitted");

            let error = validate_preview_options(
                &BTreeMap::from([(
                    "model".to_string(),
                    OptionValue::String("sk-live-secret".to_string()),
                )]),
                Some(&schema),
            )
            .expect_err("an arbitrary string option must be refused");
            assert!(
                format!("{error:#}").contains("free-form string"),
                "{error:#}"
            );

            assert!(
                validate_preview_options(
                    &BTreeMap::from([("nope".to_string(), OptionValue::Boolean(true))]),
                    Some(&schema),
                )
                .is_err(),
                "an option with no declared schema must be refused"
            );
            assert!(
                validate_preview_options(
                    &BTreeMap::from([(
                        "effort".to_string(),
                        OptionValue::String("low".to_string())
                    )]),
                    Some(&schema),
                )
                .is_err(),
                "an enum value outside the declared choices must be refused"
            );
        }

        {
            let mut scrubbed = Command::new("tm");
            apply_spawn_provider_env(&mut scrubbed, &BTreeMap::new()).unwrap();
            assert_eq!(env_value(&scrubbed, "TM_LAUNCH_RECEIPT"), Some(None));
            assert_eq!(env_value(&scrubbed, "TM_RUNNER"), Some(None));
            assert_eq!(env_value(&scrubbed, "ANTHROPIC_BASE_URL"), Some(None));
            assert_eq!(env_value(&scrubbed, "ANTHROPIC_AUTH_TOKEN"), Some(None));
            assert_eq!(
                env_value(&scrubbed, EXPLICIT_PROVIDER_ENV_MARKER),
                Some(None)
            );

            let explicit = BTreeMap::from([
                (
                    "ANTHROPIC_BASE_URL".to_string(),
                    "https://api.deepseek.com/anthropic".to_string(),
                ),
                (
                    "TM_LAUNCH_RECEIPT".to_string(),
                    r#"{"machine_id":"mc-current"}"#.to_string(),
                ),
                ("TM_RUNNER".to_string(), "current".to_string()),
                (
                    "CLAUDE_CODE_AUTO_COMPACT_WINDOW".to_string(),
                    "620000".to_string(),
                ),
                ("OTHER_ENV".to_string(), "kept".to_string()),
            ]);
            let mut configured = Command::new("tm");
            apply_spawn_provider_env(&mut configured, &explicit).unwrap();
            assert_eq!(
                env_value(&configured, "ANTHROPIC_BASE_URL"),
                Some(Some("https://api.deepseek.com/anthropic".to_string()))
            );
            assert_eq!(
                env_value(&configured, EXPLICIT_PROVIDER_ENV_MARKER),
                Some(Some("1".to_string()))
            );
            assert_eq!(
                env_value(&configured, "TM_LAUNCH_RECEIPT"),
                Some(Some(r#"{"machine_id":"mc-current"}"#.to_string()))
            );
            assert_eq!(
                env_value(&configured, "TM_RUNNER"),
                Some(Some("current".to_string()))
            );
            assert_eq!(
                env_value(&configured, "OTHER_ENV"),
                Some(Some("kept".to_string()))
            );
            assert_eq!(
                env_value(&configured, "CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
                Some(Some("620000".to_string()))
            );
        }

        {
            let mut spawn = request();
            spawn.command = vec![
                "codex".to_string(),
                "--dangerously-bypass-approvals-and-sandbox".to_string(),
            ];

            apply_codex_read_only(&mut spawn);

            assert!(
                spawn
                    .command
                    .windows(2)
                    .any(|pair| pair[0] == "--sandbox" && pair[1] == "read-only")
            );
            assert!(
                spawn
                    .command
                    .windows(2)
                    .any(|pair| { pair[0] == "--ask-for-approval" && pair[1] == "never" })
            );
            assert!(
                !spawn
                    .command
                    .iter()
                    .any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox")
            );
        }
    }

    #[test]
    fn spawn_receipts_distinguish_pending_launches_and_refusals() {
        {
            let decision = crate::placement::PlacementDecision {
                chosen_machine_id: Some("stowe-64".to_string()),
                candidates: vec![
                    crate::placement::RankedCandidate {
                        machine_id: "stowe-64".to_string(),
                        label: "stowe-64".to_string(),
                        eligible: true,
                        score: None,
                        target_cwd: None,
                        execution_target: None,
                        group_tier: None,
                        load_per_core: None,
                        operating_system: None,
                        reason: "best".to_string(),
                    },
                    crate::placement::RankedCandidate {
                        machine_id: "primary-64".to_string(),
                        label: "primary-64".to_string(),
                        eligible: true,
                        score: None,
                        target_cwd: None,
                        execution_target: None,
                        group_tier: None,
                        load_per_core: None,
                        operating_system: None,
                        reason: "second".to_string(),
                    },
                ],
            };
            for message in [
                "spawn on `stowe-64` is still starting past the reconcile window (launch token `lt-1`); the target is still preparing, so do not relaunch",
                "launch lt-1 is still starting on the daemon; its outcome is recorded under that token, do not relaunch",
                "spawn reply from `stowe-64` was lost and launch token `lt-1` could not be confirmed there",
                "remote request timed out",
            ] {
                let formatted = format!(
                    "{:#}",
                    super::placement_spawn_error(
                        "stowe-64",
                        &decision,
                        anyhow::anyhow!("{message}")
                    )
                );
                assert!(
                    formatted.contains("still starting"),
                    "in-progress must read as starting: {formatted}"
                );
                assert!(
                    !formatted.contains("refused"),
                    "in-progress must never read as refused: {formatted}"
                );
                assert!(
                    !formatted.contains("next-best"),
                    "in-progress must never suggest another machine: {formatted}"
                );
            }
            let refused = format!(
                "{:#}",
                super::placement_spawn_error(
                    "stowe-64",
                    &decision,
                    anyhow::anyhow!("account `work` is signed out on stowe-64")
                )
            );
            assert!(
                refused.contains("refused the spawn"),
                "a definitive refusal keeps its verdict: {refused}"
            );
            assert!(
                refused.contains("next-best candidate: primary-64 (primary-64)"),
                "a definitive refusal still names the next-best: {refused}"
            );
        }

        // Settled failures name their cause with the same words an in-progress
        // launch uses (`timed out`, `reply was lost`). The outer verdict stays a
        // refusal: rewriting it as "still starting" strands a retry that is safe
        // (t-mv796ixb-ext0).
        {
            let decision = crate::placement::PlacementDecision {
                chosen_machine_id: Some("stowe-64".to_string()),
                candidates: vec![
                    crate::placement::RankedCandidate {
                        machine_id: "stowe-64".to_string(),
                        label: "stowe-64".to_string(),
                        eligible: true,
                        score: None,
                        target_cwd: None,
                        execution_target: None,
                        group_tier: None,
                        load_per_core: None,
                        operating_system: None,
                        reason: "best".to_string(),
                    },
                    crate::placement::RankedCandidate {
                        machine_id: "primary-64".to_string(),
                        label: "primary-64".to_string(),
                        eligible: true,
                        score: None,
                        target_cwd: None,
                        execution_target: None,
                        group_tier: None,
                        load_per_core: None,
                        operating_system: None,
                        reason: "second".to_string(),
                    },
                ],
            };
            let mut errors = vec![
                anyhow::anyhow!(
                    "the spawn failed on `stowe-64`: harness startup timed out; nothing is running there, so a fresh retry is safe"
                ),
                anyhow::anyhow!(
                    "the spawn never reached `stowe-64`: its reply was lost and no session there carries launch token `lt-1`, so a retry is safe"
                ),
                anyhow::anyhow!(
                    "spawned session `r-failed` failed to start: harness startup timed out"
                ),
                crate::commands::federated::daemon_rejection_for_test(
                    422,
                    "harness startup timed out",
                ),
            ];
            // a gateway timeout is still unknown, so it must keep reading as starting.
            let gateway = crate::commands::federated::daemon_rejection_for_test(
                502,
                "remote request timed out",
            );
            for error in errors.drain(..) {
                let formatted = format!(
                    "{:#}",
                    super::placement_spawn_error("stowe-64", &decision, error)
                );
                assert!(
                    formatted.contains("refused the spawn"),
                    "a settled failure stays a refusal: {formatted}"
                );
                assert!(
                    !formatted.contains("is still starting"),
                    "a settled failure must not read as still starting: {formatted}"
                );
                assert!(
                    formatted.contains("next-best candidate: primary-64"),
                    "a settled failure may name another machine: {formatted}"
                );
            }
            let formatted = format!(
                "{:#}",
                super::placement_spawn_error("stowe-64", &decision, gateway)
            );
            assert!(
                formatted.contains("is still starting"),
                "a gateway timeout is still in progress: {formatted}"
            );
            assert!(
                !formatted.contains("refused the spawn"),
                "a gateway timeout must not read as a refusal: {formatted}"
            );
        }
    }

    #[test]
    fn peer_launch_routes_and_publishes_only_the_bound_target() {
        {
            let mut launch = request();
            launch.machine = Some("alpha-32".to_string());
            launch.parent_id = None;
            launch.spawner_id = None;
            // a human picked this machine by hand
            assert_eq!(explicit_machine_to_validate(&launch), None);
            // a detached coordinator launch has a spawner and no parent
            launch.spawner_id = Some("coordinator".to_string());
            assert_eq!(
                explicit_machine_to_validate(&launch).as_deref(),
                Some("alpha-32")
            );
            launch.parent_id = Some("lead".to_string());
            assert_eq!(
                explicit_machine_to_validate(&launch).as_deref(),
                Some("alpha-32")
            );
            launch.machine = None;
            assert_eq!(explicit_machine_to_validate(&launch), None);
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let repo = crate::global_context::context_repo().unwrap();
            std::fs::create_dir_all(repo.join("skills")).unwrap();
            for cwd in [repo.clone(), repo.join("skills")] {
                assert_eq!(validate_spawn_cwd(Some(cwd.as_path())).unwrap(), cwd);
            }
        }

        {
            use std::io::{Read, Write};

            let (_home, _local, coordinator) = paired_participant_fixture();
            let server = std::thread::spawn(move || {
                let mut tokens = Vec::new();
                for (path, status, body) in [
                    ("GET /health ", 200, "{}"),
                    ("GET /api/machines ", 200, "[]"),
                    ("GET /health ", 200, "{}"),
                    (
                        "POST /api/machines/mc-fixture/spawn ",
                        422,
                        "the spawn never reached `mc-fixture`: its reply was lost and no session there carries the launch token, so a retry is safe",
                    ),
                    ("GET /health ", 200, "{}"),
                    (
                        "POST /api/machines/mc-fixture/spawn ",
                        200,
                        r#"{"pending":true,"preparing":true}"#,
                    ),
                    ("GET /health ", 200, "{}"),
                    (
                        "POST /api/machines/mc-fixture/launch-lookup ",
                        200,
                        r#"{"pending":true}"#,
                    ),
                    ("GET /health ", 200, "{}"),
                    (
                        "POST /api/machines/mc-fixture/launch-lookup ",
                        200,
                        r#"{"session_id":"r99999"}"#,
                    ),
                    ("GET /health ", 200, "{}"),
                    (
                        "GET /api/sessions/r99999/transcript?since=0&stderr_since=0&raw=true ",
                        200,
                        r#"{"lines":[],"raw":{"machine_id":"mc-fixture","state":"exited","live":false,"exit_code":23,"exit_reason":null,"next":0,"head":0,"retained_start_offset":0,"history_truncated":false,"text":"","bytes_b64":""}}"#,
                    ),
                ] {
                    let (mut stream, mut request) =
                        crate::test_loopback::accept_http_request(&coordinator, path);
                    if path.starts_with("POST") {
                        let end = request
                            .windows(4)
                            .position(|line| line == b"\r\n\r\n")
                            .unwrap()
                            + 4;
                        let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length: usize = headers
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:").map(str::trim))
                            .unwrap()
                            .parse()
                            .unwrap();
                        let received = request.len();
                        request.resize(end + length, 0);
                        stream.read_exact(&mut request[received..]).unwrap();
                        let payload: serde_json::Value =
                            serde_json::from_slice(&request[end..]).unwrap();
                        if path.contains("launch-lookup") {
                            assert_eq!(payload["settle"], false);
                        }
                        tokens.push(payload["launch_token"].as_str().unwrap().to_string());
                    }
                    write!(stream, "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
                tokens
            });
            let mut spawn = request();
            spawn.agent = None;
            spawn.runner = None;
            spawn.machine = Some("mc-fixture".into());
            spawn.command = vec!["true".into()];
            spawn.stdin_b64 = Some(String::new());
            spawn.wait = true;
            spawn.wait_timeout = Some(Duration::from_secs(3));
            assert_eq!(run_peer_exec(spawn).unwrap(), 23);
            let tokens = server.join().unwrap();
            assert_ne!(tokens[0], tokens[1]);
            assert_eq!(
                &tokens[1..],
                &[tokens[1].clone(), tokens[1].clone(), tokens[1].clone()]
            );
            assert!(crate::launch_receipt::recall(&tokens[0]).unwrap().is_none());
            assert_eq!(
                crate::launch_receipt::recall(&tokens[1])
                    .unwrap()
                    .unwrap()
                    .session_id
                    .as_deref(),
                Some("r99999")
            );
        }

        {
            use std::io::Write;

            let (_home, local, coordinator) = paired_participant_fixture();
            let server = std::thread::spawn(move || {
                for _ in 0..2 {
                    let (stream, _) =
                        crate::test_loopback::accept_http_request(&coordinator, "GET /health ");
                    drop(stream);
                    let (mut stream, _) = crate::test_loopback::accept_http_request(
                        &local,
                        "GET /api/fleet/coordinator-reconnect?since_ns=",
                    );
                    let body = r#"{"reconnected":false}"#;
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            });
            let mut spawn = request();
            spawn.agent = None;
            spawn.runner = None;
            spawn.machine = Some("peer".into());
            spawn.command = vec!["true".into()];
            spawn.launch_token = Some("lt-route-unavailable".into());
            assert_eq!(run(spawn).unwrap(), EXIT_LAUNCH_NOT_STARTED);
            server.join().unwrap();
            assert!(
                crate::launch_receipt::recall("lt-route-unavailable")
                    .unwrap()
                    .is_none()
            );
        }

        {
            use std::io::{Read, Write};

            let (_home, local, coordinator) = paired_participant_fixture();

            let server = std::thread::spawn(move || {
                // the coordinator is unavailable when the participant selects a
                // route; the local waiter then reports its signed reconnection.
                let (stream, _) =
                    crate::test_loopback::accept_http_request(&coordinator, "GET /health ");
                drop(stream);
                let (mut stream, _) = crate::test_loopback::accept_http_request(
                    &local,
                    "GET /api/fleet/coordinator-reconnect?since_ns=",
                );
                let body = r#"{"reconnected":true}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                let (mut stream, _) =
                    crate::test_loopback::accept_http_request(&coordinator, "GET /health ");
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                )
                .unwrap();
                let (mut stream, mut request) = crate::test_loopback::accept_http_request(
                    &coordinator,
                    "POST /api/machines/ovh-dedicated-1/spawn ",
                );
                let headers = String::from_utf8_lossy(&request).to_ascii_lowercase();
                assert!(headers.contains("x-team-machine-machine-id:"));
                let end = request
                    .windows(4)
                    .position(|bytes| bytes == b"\r\n\r\n")
                    .unwrap()
                    + 4;
                let length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                while request.len() < end + length {
                    let mut chunk = [0; 4096];
                    let count = stream.read(&mut chunk).unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&chunk[..count]);
                }
                let body = r#"{"session_id":"r99999"}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
            assert_eq!(
                spawn_remote("ovh-dedicated-1", &request()).unwrap(),
                "r99999"
            );
            server.join().unwrap();
        }

        {
            use std::io::Write;

            let (_home, _local, coordinator) = paired_participant_fixture();
            let mut exec = request();
            exec.agent = None;
            exec.runner = None;
            exec.machine = Some("mc-mini".into());
            exec.command = vec!["true".into()];
            exec.wait = true;
            assert!(exec.is_raw_command());

            let answer = |listener: &std::net::TcpListener,
                          version_status: &str,
                          version_body: &str| {
                let (mut health, _) =
                    crate::test_loopback::accept_http_request(listener, "GET /health ");
                write!(
                    health,
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                )
                .unwrap();
                let machines = r#"[{"machine_id":"mc-mini","label":"desktop-16","online":false,"restarting":false,"last_seen_ms":0,"role":"peer"}]"#;
                let (mut list, list_req) =
                    crate::test_loopback::accept_http_request(listener, "GET /api/machines ");
                assert!(
                    String::from_utf8_lossy(&list_req)
                        .to_ascii_lowercase()
                        .contains("x-team-machine-machine-id:")
                );
                write!(
                list,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{machines}",
                machines.len()
            )
            .unwrap();
                let (mut ver, ver_req) =
                    crate::test_loopback::accept_http_request(listener, "GET /api/version ");
                assert!(
                    String::from_utf8_lossy(&ver_req)
                        .to_ascii_lowercase()
                        .contains("x-team-machine-machine-id:")
                );
                write!(
                ver,
                "HTTP/1.1 {version_status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{version_body}",
                version_body.len()
            )
            .unwrap();
            };

            let server = std::thread::spawn(move || {
                answer(&coordinator, "200 OK", r#"{"uptime_ms":17800}"#);
                answer(
                    &coordinator,
                    "401 Unauthorized",
                    r#"{"error":"missing bearer token"}"#,
                );
                answer(&coordinator, "200 OK", r#"{"uptime_ms":120000}"#);
            });

            refuse_offline_exec_peer(&exec, Instant::now())
                .expect("rebooting coordinator waits for peer reconnect");
            refuse_offline_exec_peer(&exec, Instant::now())
                .expect("unreadable coordinator uptime does not claim peer is offline");
            let err = refuse_offline_exec_peer(&exec, Instant::now())
                .expect_err("settled coordinator refuses offline peer up front");
            assert!(err.to_string().contains("--machine desktop-16 is offline"));
            server.join().unwrap();
        }
    }

    fn preview_actor(grants: Vec<crate::authorization::ActorGrant>) -> crate::authorization::Actor {
        crate::authorization::Actor {
            reply_source_session: None,
            claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind: crate::authorization::ActorKind::LocalCli,
            id: "local-cli".into(),
            grants,
            issued_at_ms: crate::session::now_ms(),
            expires_at_ms: crate::session::now_ms() + 60_000,
            machine_id: crate::machine::this_machine_id(),
            project_id: None,
            parent_id: None,
            team_run_id: None,
        }
    }

    /// `spawn_parenting` belongs to the spawner, so an `independent` operator
    /// leaves its workers at top level and an `owned` agent adopts them, no
    /// matter which agent is being launched. Reading it off the requested agent
    /// instead reverses both, which silently makes every worker a child of the
    /// long-lived operator that launched it.
    /// The two halves of the rule compose the way the call sites compose them.
    ///
    /// `spawner_detaches_what_it_launches` and `spawn_parent_id` are each
    /// covered on their own, and both stay green if the `!` joining them is
    /// dropped at either call site, which is exactly the regression this pair
    /// exists to catch.
    #[cfg(unix)]
    #[test]
    fn an_independent_spawner_composes_to_no_parent() {
        let mut guard = crate::test_env::EnvGuard::new();
        let home = tempfile::tempdir().expect("isolated state");
        // safety: EnvGuard serializes process-wide environment mutation.
        guard.set_var("TM_HOME", home.path());
        guard.set_var("TM_SESSION", "operator");
        guard.remove_var("TM_AGENT");
        let home = home.path();
        for (path, body) in [
            (
                "config/permissions/session.yaml",
                "schema: 1\ngrants: []\n".to_string(),
            ),
            (
                "config/runners/shell.yaml",
                "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Shell\n".to_string(),
            ),
            (
                "config/profiles/operator/profile.md",
                agent_fixture("independent", "Operator"),
            ),
            ("config/profiles/worker/profile.md", agent_fixture("owned", "Worker")),
        ] {
            let path = home.join(path);
            std::fs::create_dir_all(path.parent().expect("fixture parent")).expect("fixture dir");
            std::fs::write(path, body).expect("write fixture");
        }

        std::fs::create_dir_all(home.join("sessions")).expect("sessions dir");
        let socket = home.join("sessions/operator.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("live socket");
        let mut operator: crate::session::SessionRecord =
            serde_json::from_value(serde_json::json!({
                "id": "operator",
                "pid": std::process::id(),
                "command": ["sh"],
                "cwd": home.to_string_lossy(),
                "config_context": home.to_string_lossy(),
                "scope": "operator",
                "harness": "shell",
                "state": "running",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "headless": true,
                "socket_path": socket.to_string_lossy(),
                "pty_log_path": home.join("operator.log").to_string_lossy(),
                "events_path": home.join("operator.events").to_string_lossy(),
                "summary_path": home.join("operator.summary").to_string_lossy(),
                "kind": "worker",
            }))
            .expect("operator record");
        operator.agent = Some("global:operator".to_string());
        crate::session::write_record(&operator).expect("operator record");

        assert_eq!(
            spawn_parent_id(
                None,
                !spawner_detaches_what_it_launches(),
                crate::authorization::current_session(),
            ),
            None,
            "an independent spawner's worker must be left at top level"
        );

        // `tm exec` creates a one-shot command session between the operator
        // and the worker it launches. It cannot carry the operator's agent
        // binding, so its spawn policy must follow its logical owner too.
        let mut command = operator.clone();
        command.id = "exec-command".to_string();
        command.agent = None;
        command.permissions = Some("global:session".to_string());
        command.parent_id = Some("operator".to_string());
        command.socket_path = home.join("sessions/exec-command.sock");
        command.pty_log_path = home.join("exec-command.log");
        command.events_path = home.join("exec-command.events");
        command.summary_path = home.join("exec-command.summary");
        crate::session::write_record(&command).expect("command record");
        guard.set_var("TM_SESSION", "exec-command");
        assert_eq!(
            spawn_parent_id(
                None,
                !spawner_detaches_what_it_launches(),
                implicit_spawn_parent(),
            ),
            None,
            "a one-shot command launched by an independent operator must keep its workers at the root"
        );

        operator.agent = Some("global:worker".to_string());
        crate::session::write_record(&operator).expect("worker record");
        assert_eq!(
            spawn_parent_id(
                None,
                !spawner_detaches_what_it_launches(),
                implicit_spawn_parent(),
            ),
            Some("operator".to_string()),
            "an owned spawner must adopt what it launches"
        );

        guard.set_var("TM_SESSION", "operator");
        assert_eq!(
            spawn_parent_id(
                None,
                !spawner_detaches_what_it_launches(),
                crate::authorization::current_session(),
            ),
            Some("operator".to_string()),
            "an owned spawner must parent its direct workers"
        );

        // a plain command session, as tm exec runs, hands its spawn to its own parent.
        operator.agent = None;
        operator.parent_id = Some("caller".to_string());
        crate::session::write_record(&operator).expect("command record");
        assert_eq!(
            implicit_spawn_parent_of("operator".to_string()),
            Some("caller".to_string()),
            "a worker launched inside tm exec must outlive the exec"
        );
    }

    #[cfg(unix)]
    fn agent_fixture(parenting: &str, label: &str) -> String {
        format!(
            "---\nschema: 1\npermissions: global:session\nrunner: shell\nspawn_parenting: {parenting}\nlifecycle:\n  activation: manual\n  placement: machine\n  restart: never\n  auto_reap: false\n  project_activity: false\nworkspace:\n  kind: state\npresentation:\n  label: {label}\n---\nWork.\n"
        )
    }

    fn sample_task_record() -> crate::tasks::TaskRecord {
        crate::tasks::TaskRecord {
            id: "t-test-1".to_string(),
            title: "Wire task context into spawn".to_string(),
            status: crate::tasks::TaskStatus::Open,
            body: "Acceptance: spawned worker sees task context.".to_string(),
            active_form: None,
            owner_status: None,
            placement: None,
            assignees: Vec::new(),
            labels: vec!["rust".to_string()],
            priority: Some(3),
            parent_id: None,
            project: None,
            origin_project: None,
            backend: "file".to_string(),
            claimed_by: None,
            claimed_at: None,
            claimed_by_machine: None,
            sessions: Vec::new(),
            commits: Vec::new(),
            recovery_ref: None,
            evidence: crate::tasks::TaskEvidence::default(),
            created_at: 1,
            updated_at: 1,
            links: Vec::new(),
            extra: BTreeMap::new(),
            field_marks: BTreeMap::new(),
        }
    }

    #[test]
    fn spawned_tasks_resolve_the_project_and_materialize_on_the_owner() {
        {
            // TempStateHome holds the env lock and points TM_HOME at a
            // temporary directory, so this cannot write the developer's real one.
            let _home = crate::machine::TempStateHome::new();
            let project = tempfile::tempdir().expect("project");

            let dir = crate::tasks::project_dir_for_cwd(project.path());
            let task = crate::tasks::create(
                &dir,
                None,
                crate::tasks::TaskPatch {
                    title: Some("Project task".to_string()),
                    ..Default::default()
                },
            )
            .expect("create task");

            let context = resolve_spawn_task(project.path(), Some(&task.id))
                .expect("resolve task")
                .expect("task context");

            assert_eq!(context.record.id, task.id);
            assert_eq!(
                fs::canonicalize(&context.dir).unwrap(),
                fs::canonicalize(&dir).unwrap()
            );
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let peer_cwd = tempfile::tempdir().expect("peer cwd");
            let record = sample_task_record();
            let carried = crate::tasks::to_file_string(&record).expect("serialize task");
            // the peer lane is empty: the carried copy lands through the normal
            // record path, so the spawn resolves and claims it.
            ensure_spawn_task_visible(peer_cwd.path(), &record.id, &carried).expect("materialize");
            let context = resolve_spawn_task(peer_cwd.path(), Some(&record.id))
                .expect("resolve task")
                .expect("task context");
            assert_eq!(context.record.title, record.title);
            // a record the lane already holds wins over the carried copy.
            let mut newer = record.clone();
            newer.title = "Spawner-newer title".to_string();
            let carried_newer = crate::tasks::to_file_string(&newer).expect("serialize task");
            ensure_spawn_task_visible(peer_cwd.path(), &record.id, &carried_newer).expect("no-op");
            let context = resolve_spawn_task(peer_cwd.path(), Some(&record.id))
                .expect("resolve task")
                .expect("task context");
            assert_eq!(context.record.title, record.title);
            // an id mismatch fails loudly instead of claiming the wrong task.
            assert!(ensure_spawn_task_visible(peer_cwd.path(), "t-other", &carried).is_err());
        }
    }

    #[test]
    fn peer_preview_requires_caller_task_publication_before_target_lookup() {
        check_peer_preview_task_publication(true);
        check_peer_preview_task_publication(false);
    }

    fn check_peer_preview_task_publication(remote_available: bool) {
        use std::io::{Read, Write};
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        std::fs::write(
            home.join("config/engine.yaml"),
            "schema: 1\ntasks: {store: git}\n",
        )
        .unwrap();
        let project = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let mut command = Command::new("git");
            command.current_dir(cwd).args(args).output().unwrap()
        };
        assert!(git(project.path(), &["init", "-q"]).status.success());
        crate::test_env::isolate_git_hooks(project.path());
        assert!(
            git(
                project.path(),
                &[
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "fixture"
                ]
            )
            .status
            .success()
        );
        assert!(
            git(remote.path(), &["init", "-q", "--bare"])
                .status
                .success()
        );
        // creation has no remote yet, so no detached publisher can race the precondition.
        let dir = crate::tasks::project_dir_for_cwd(project.path());
        let task = crate::tasks::create(
            &dir,
            None,
            crate::tasks::TaskPatch {
                title: Some("New caller task".into()),
                body: Some("private task body stays outside the selector-only preview".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            git(
                project.path(),
                &["remote", "add", "origin", remote.path().to_str().unwrap()]
            )
            .status
            .success()
        );
        let dir = crate::tasks::project_dir_for_cwd(project.path());
        let task_ref = format!("refs/team-machine/tasks/{}", task.id);
        assert!(
            !git(remote.path(), &["rev-parse", "--verify", &task_ref])
                .status
                .success()
        );
        assert!(crate::tasks::task_publication_pending(&dir, &task.id));
        if !remote_available {
            // publication must fail before requiring a daemon or contacting a peer.
            assert!(
                git(
                    project.path(),
                    &[
                        "remote",
                        "set-url",
                        "origin",
                        remote.path().join("missing.git").to_str().unwrap()
                    ]
                )
                .status
                .success()
            );
            crate::tasks::project_dir_for_cwd(project.path());
            let mut spawn = request();
            spawn.cwd = Some(project.path().to_path_buf());
            spawn.task = Some(task.id.clone());
            let error = preview_remote_spawn("peer", &spawn).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("publish caller task before peer preview"),
                "{error:#}"
            );
            assert!(crate::tasks::task_publication_pending(&dir, &task.id));
            let after = crate::tasks::load_record(&dir, &task.id).unwrap();
            assert_eq!(after.status, crate::tasks::TaskStatus::Open);
            assert!(after.claimed_by.is_none());
            assert_eq!(after.body, task.body);
            return;
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let info = crate::serve::ServeInfo {
            pid: std::process::id(),
            addr: listener.local_addr().unwrap().to_string(),
            token: None,
            isolated: false,
        };
        // use the canonical path even if the state-home layout changes.
        fs::write(
            paths::serve_info_path().unwrap(),
            serde_json::to_vec(&info).unwrap(),
        )
        .unwrap();
        let remote_path = remote.path().to_path_buf();
        let expected_id = task.id.clone();
        let daemon = std::thread::spawn(move || {
            let (mut stream, mut bytes) =
                crate::test_loopback::accept_http_request(&listener, "POST /api/spawn-preview ");
            let end = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while bytes.len() < end + length {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
            }
            let body: serde_json::Value =
                serde_json::from_slice(&bytes[end..end + length]).unwrap();
            assert_eq!(body["plan"]["task"], expected_id);
            assert!(body["plan"].get("task_record").is_none());
            assert!(!String::from_utf8_lossy(&bytes).contains("private task body"));
            let mut command = Command::new("git");
            let published = command
                .current_dir(&remote_path)
                .args(["show", &task_ref])
                .output()
                .unwrap()
                .status
                .success();
            let outcome = SpawnPreviewOutcome {
                cwd: "/peer/project".into(),
                refusal: (!published).then(|| "no such task on target".into()),
                ..Default::default()
            };
            let body = serde_json::to_string(&outcome).unwrap();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        let mut spawn = request();
        spawn.cwd = Some(project.path().to_path_buf());
        spawn.task = Some(task.id.clone());
        let result = preview_remote_spawn("peer", &spawn);
        daemon.join().unwrap();
        let preview = result.unwrap();
        assert!(preview.refusal.is_none(), "{:?}", preview.refusal);
        let after = crate::tasks::load_record(&dir, &task.id).unwrap();
        assert_eq!(after.status, crate::tasks::TaskStatus::Open);
        assert!(after.claimed_by.is_none());
        assert_eq!(after.body, task.body);
        assert!(!crate::tasks::task_publication_pending(&dir, &task.id));
    }

    /// a participant whose daemon and paired coordinator are loopback fixtures.
    fn paired_participant_fixture() -> (impl Sized, std::net::TcpListener, std::net::TcpListener) {
        let home = crate::test_env::EnvGuard::isolated_home();
        let local = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let coordinator = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let info = crate::serve::ServeInfo {
            pid: std::process::id(),
            addr: local.local_addr().unwrap().to_string(),
            token: Some("local-daemon-token".into()),
            isolated: false,
        };
        fs::write(
            paths::serve_info_path().unwrap(),
            serde_json::to_vec(&info).unwrap(),
        )
        .unwrap();
        crate::federation::Network {
            network_id: "net-test".into(),
            name: "test".into(),
            coordinator_url: format!("http://{}", coordinator.local_addr().unwrap()),
            machine_token: "coordinator-token".to_string().into(),
            joined_at_ms: 1,
            trust_fingerprint: "fingerprint".into(),
            encryption_enrollment: None,
            coordinator_lan_urls: Vec::new(),
        }
        .persist()
        .unwrap();
        (home, local, coordinator)
    }

    #[test]
    fn remote_spawn_forwards_task_claims_to_the_peer() {
        {
            let mut spawn = request();
            spawn.cwd = Some(PathBuf::from("/Users/peer/project"));
            spawn.task = Some("t-test-1".to_string());

            // no daemon serves the spawn in the test env, so this fails at
            // network access — past task handling. the point is the failure is
            // not a task rejection: the claim rides the POST body and the peer
            // resolves it in its own lane.
            let error = spawn_remote("peer", &spawn).expect_err("no daemon serves the spawn");
            assert!(
                !error.to_string().contains("--task"),
                "task claims forward to the peer instead of failing locally: {error}"
            );
        }

        {
            use std::io::Read;
            use std::os::unix::process::CommandExt;

            let dir = tempfile::tempdir().unwrap();
            let stderr_path = dir.path().join("startup.log");
            let stderr = std::fs::File::create(&stderr_path).unwrap();
            let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & printf '[team-machine] phase config_directory /blocked/agents\\n' >&2; wait"])
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .unwrap();
            let mut stdout = child.stdout.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let reader = std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let result = stdout.read_to_end(&mut bytes);
                let _ = tx.send(result);
            });
            let error = wait_for_session_ready(
                &mut child,
                &stderr_path,
                Duration::from_millis(100),
                |_| {},
            )
            .unwrap_err();
            // clean the fixture group even when the regression leaves a child alive.
            let closed = rx.recv_timeout(Duration::from_secs(1));
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            reader.join().unwrap();
            closed
                .expect("failed startup left a descendant holding stdout")
                .unwrap();
            assert!(child.try_wait().unwrap().is_some());
            let log = std::fs::read_to_string(stderr_path).unwrap();
            assert!(log.contains("startup aborted:"), "{log}");
            assert!(
                error
                    .to_string()
                    .contains("config_directory /blocked/agents")
            );
        }

        {
            use crate::config_engine::{AgentDefinition, AgentRecord, ConfigScope, Sourced};

            let make_agent = |id: &str, parent: Option<&str>| {
                let parent_field = parent
                    .map(|parent| format!(r#""parent":"{parent}","#))
                    .unwrap_or_default();
                let yaml = format!(
                    r#"{{"schema":1,"permissions":"default",{parent_field}"spawn_parenting":"owned","lifecycle":{{"activation":"manual","placement":"project","restart":"never","auto_reap":false,"project_activity":false}},"workspace":{{"kind":"project"}},"presentation":{{"label":"{id}"}}}}"#,
                );
                let definition: AgentDefinition =
                    serde_yaml::from_str(&yaml).expect("valid test agent yaml");
                let qualified_id = format!("global:{id}");
                Sourced {
                    id: id.to_string(),
                    qualified_id,
                    scope: ConfigScope::Global,
                    path: PathBuf::from(format!("/tmp/{id}.md")),
                    value: AgentRecord {
                        definition,
                        prompt: String::new(),
                    },
                }
            };

            let coordinator = make_agent("coordinator", None);
            let system_brain = make_agent("system-brain", Some("coordinator"));
            let fleet_sync = make_agent("fleet-sync", Some("system-brain"));
            let cycle_a = make_agent("cycle-a", Some("cycle-b"));
            let cycle_b = make_agent("cycle-b", Some("cycle-a"));

            let mut agents = std::collections::BTreeMap::new();
            for record in [&coordinator, &system_brain, &fleet_sync, &cycle_a, &cycle_b] {
                agents.insert(record.id.clone(), record.clone());
            }

            // 1. Live immediate parent attaches directly without falling back.
            let direct = resolve_declared_agent_parent_with(
                &fleet_sync,
                None,
                |name| agents.get(name),
                |name| {
                    Ok(match name {
                        "system-brain" => Some("sb-1".to_string()),
                        "coordinator" => Some("coord-1".to_string()),
                        _ => None,
                    })
                },
            )
            .expect("direct lookup");
            assert_eq!(direct.as_deref(), Some("sb-1"));

            // 2. Offline immediate parent falls back up the declared parent chain to a live grandparent.
            let fallback = resolve_declared_agent_parent_with(
                &fleet_sync,
                None,
                |name| agents.get(name),
                |name| {
                    Ok(match name {
                        "coordinator" => Some("coord-1".to_string()),
                        _ => None,
                    })
                },
            )
            .expect("fallback lookup");
            assert_eq!(fallback.as_deref(), Some("coord-1"));

            let adopted = resolve_declared_agent_parent_with(
                &fleet_sync,
                Some("sb-1"),
                |name| agents.get(name),
                |name| {
                    Ok(Some(
                        if name == "system-brain" {
                            "sb-1"
                        } else {
                            "coord-1"
                        }
                        .into(),
                    ))
                },
            )
            .unwrap();
            assert_eq!(adopted.as_deref(), Some("coord-1"));

            // 3. Cycle in declared parents terminates cleanly without looping.
            let mut seen = Vec::new();
            let cycle = resolve_declared_agent_parent_with(
                &cycle_a,
                None,
                |name| agents.get(name),
                |name| {
                    seen.push(name.to_string());
                    Ok(None)
                },
            )
            .expect("cycle lookup");
            assert_eq!(cycle, None);
            assert_eq!(seen, vec!["cycle-b".to_string()]);

            let global = make_agent("shared", Some("middle"));
            let middle = make_agent("middle", Some("shared"));
            let mut project = make_agent("shared", None);
            project.scope = ConfigScope::Project;
            project.qualified_id = "project:shared".into();
            let shadow = resolve_declared_agent_parent_with(
                &global,
                None,
                |name| match name {
                    "middle" => Some(&middle),
                    "shared" => Some(&project),
                    _ => None,
                },
                |name| Ok((name == "shared").then(|| "project-parent".into())),
            )
            .unwrap();
            assert_eq!(shadow.as_deref(), Some("project-parent"));
        }
    }

    /// a release published from another machine reaches this one only when its
    /// lane next fetches, so a held-task refusal must be confirmed against
    /// origin: the handoff's claim fetches, and refusing from the stale copy
    /// first turned a published release into a 422.
    #[test]
    fn held_spawn_task_is_confirmed_against_origin_before_refusing() {
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        std::fs::write(
            home.join("config/engine.yaml"),
            "schema: 1\ntasks: {store: git}\n",
        )
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let output = Command::new("git")
                .current_dir(cwd)
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
        };
        let (source, remote, clone) = (
            temp.path().join("source"),
            temp.path().join("remote.git"),
            temp.path().join("clone"),
        );
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q", "-b", "main"]);
        crate::test_env::isolate_git_hooks(&source);
        git(&source, &["commit", "--allow-empty", "-qm", "fixture"]);
        git(
            temp.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        git(
            &source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&source, &["push", "-qu", "origin", "HEAD:refs/heads/main"]);
        git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(
            temp.path(),
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );

        // machine A creates, publishes and claims; machine B first sees it held.
        let dir_a = crate::tasks::project_dir_for_cwd(&source);
        let task = crate::tasks::create(
            &dir_a,
            None,
            crate::tasks::TaskPatch {
                title: Some("Held task".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let commit = "4bf472ebdf5045b361ddca8f7ee3c1163ed139d6";
        crate::tasks::link_commit(&dir_a, &task.id, commit).unwrap();
        crate::tasks::publish(&dir_a, &task.id).unwrap();
        crate::tasks::claim_unheld(&dir_a, &task.id, "s-holder", None).unwrap();
        let seen = resolve_spawn_task(&clone, Some(&task.id)).unwrap().unwrap();
        let refusal = refuse_held_spawn_task(Some(&seen)).unwrap_err();
        assert!(
            refusal.to_string().contains("claimed by s-holder"),
            "{refusal:#}"
        );

        // A releases and origin takes it; B's lane has not fetched since.
        crate::tasks::release(&dir_a, &task.id).unwrap();
        crate::tasks::publish(&dir_a, &task.id).unwrap();
        let stale = resolve_spawn_task(&clone, Some(&task.id)).unwrap().unwrap();
        refuse_held_spawn_task(Some(&stale)).expect("origin shows the release");
        let successor = crate::tasks::claim_unheld(&stale.dir, &task.id, "s-next", None).unwrap();
        assert_eq!(successor.claimed_by.as_deref(), Some("s-next"));
        assert_eq!(successor.commits, [commit]);
    }

    fn env_value(command: &Command, key: &str) -> Option<Option<String>> {
        command
            .get_envs()
            .find(|(candidate, _)| candidate.to_string_lossy() == key)
            .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
    }

    #[cfg(unix)]
    #[test]
    fn spawned_child_scrubs_ambient_privilege_origin_unless_attested() {
        let mut guard = crate::test_env::EnvGuard::new();
        // a stale or forged ambient origin must not reach the child when the
        // resolved request carries no attestation; the explicit attested stamp
        // must survive and replace it. synthetic probe values only.
        let ambient = r#"{"session":"probe-ambient-stale","model":"synthetic-test"}"#;
        let attested = crate::policy::PrivilegeOrigin {
            session: "probe-attested".to_string(),
            model: Some("synthetic-test".to_string()),
            effort: None,
            runner: None,
        };
        let attested_json = serde_json::to_string(&attested).expect("serialize probe origin");
        guard.set_var(crate::policy::PRIVILEGE_ORIGIN_ENV, ambient);
        guard.set_var("TM_TEST_UNRELATED_KEEP", "kept");
        guard.set_var("TM_LAUNCH_RECEIPT", r#"{"machine_id":"probe-ambient"}"#);
        guard.set_var(
            "ANTHROPIC_BASE_URL",
            "https://probe-ambient.invalid/anthropic",
        );

        fn child_env(env: &BTreeMap<String, String>) -> String {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", "env"]);
            apply_spawn_provider_env(&mut cmd, env).expect("apply spawn env");
            let output = cmd.output().expect("run env-printing child");
            assert!(output.status.success(), "env child failed: {output:?}");
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        fn has_line(output: &str, prefix: &str) -> bool {
            output.lines().any(|line| line.starts_with(prefix))
        }

        // no attestation: the ambient origin, receipt, and provider values are
        // scrubbed while unrelated ambient env still reaches the child.
        let scrubbed = child_env(&BTreeMap::new());
        assert!(
            !has_line(&scrubbed, "TM_PRIVILEGE_ORIGIN="),
            "ambient origin leaked to child:\n{scrubbed}"
        );
        assert!(
            !has_line(&scrubbed, "TM_LAUNCH_RECEIPT="),
            "ambient receipt leaked to child:\n{scrubbed}"
        );
        assert!(
            !has_line(&scrubbed, "ANTHROPIC_BASE_URL="),
            "ambient provider env leaked to child:\n{scrubbed}"
        );
        assert!(
            !has_line(&scrubbed, "TM_EXPLICIT_PROVIDER_ENV="),
            "marker set without explicit provider env:\n{scrubbed}"
        );
        assert!(
            scrubbed
                .lines()
                .any(|line| line == "TM_TEST_UNRELATED_KEEP=kept"),
            "unrelated ambient env lost:\n{scrubbed}"
        );

        // explicit attested stamp: survives the scrub and replaces ambient.
        let stamped = child_env(&BTreeMap::from([(
            crate::policy::PRIVILEGE_ORIGIN_ENV.to_string(),
            attested_json.clone(),
        )]));
        assert!(
            stamped
                .lines()
                .any(|line| line == format!("TM_PRIVILEGE_ORIGIN={attested_json}")),
            "attested stamp missing from child:\n{stamped}"
        );
        assert!(
            !stamped.contains("probe-ambient-stale"),
            "ambient value survived alongside stamp:\n{stamped}"
        );

        // explicit provider env keeps its existing marker behavior.
        let provided = child_env(&BTreeMap::from([(
            "ANTHROPIC_BASE_URL".to_string(),
            "https://probe-explicit.invalid/anthropic".to_string(),
        )]));
        assert!(
            provided
                .lines()
                .any(|line| line == "ANTHROPIC_BASE_URL=https://probe-explicit.invalid/anthropic"),
            "explicit provider env lost:\n{provided}"
        );
        assert!(
            provided
                .lines()
                .any(|line| line == "TM_EXPLICIT_PROVIDER_ENV=1"),
            "explicit provider marker missing:\n{provided}"
        );
        assert!(
            !has_line(&provided, "TM_PRIVILEGE_ORIGIN="),
            "ambient origin leaked alongside provider env:\n{provided}"
        );
    }

    #[test]
    fn spawn_authority_comes_from_the_authenticated_caller() {
        {
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::create_dir_all(home.path().join("config/runners")).unwrap();
            std::fs::write(
                home.path().join("config/engine.yaml"),
                "schema: 1\nrunner_groups:\n  test-group: [restricted]\n",
            )
            .unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            std::fs::write(
            home.path().join("config/runners/restricted.yaml"),
            "schema: 1\nadapter: codex\ncommand: [codex, -m, restricted-model]\nmode: control\ncapture_provider_raw: false\npresentation:\n  label: Restricted\n",
        )
        .unwrap();
            let repo = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(repo.path().join(".team-machine/rules")).unwrap();
            crate::config_engine::trust_repository_for_tests(repo.path());
            std::fs::write(
                repo.path().join(".team-machine/rules/tool-call.ts"),
                "import { defineRule } from 'team-machine'\nexport default defineRule({ runner: { blocked_models: [{ name: 'agent-restricted', model_regex: '^restricted-model$', use_instead: 'allowed-model', except_human: true }] } })\n",
            )
            .unwrap();
            crate::test_loopback::serve_idle_fleet();
            let mut actor = crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::AgentSession,
                "authenticated-agent",
                crate::session::now_ms(),
            );
            actor.grants.push(crate::authorization::ActorGrant {
                action: "session.spawn".to_string(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            });
            let mut spawn = request();
            spawn.agent = None;
            spawn.permissions = Some("global:worker".to_string());
            spawn.runner = Some("restricted".to_string());
            spawn.cwd = Some(repo.path().to_path_buf());
            // an absent caller-supplied spawner cannot impersonate a human.
            spawn.spawner_id = None;
            spawn.env.insert(
                crate::authorization::LAUNCH_ACTOR_KIND_ENV.to_string(),
                "\"local_cli\"".to_string(),
            );
            // model policy must win over a later account selection error.
            spawn.account = Some("missing-account".to_string());
            let error = resolved_spawn_request_for_actor(&spawn, false, &actor, None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("agent-restricted"), "{error}");
            spawn.account = None;
            spawn.runner = None;
            spawn.group = Some("test-group".to_string());
            let error = resolved_spawn_request_for_actor(&spawn, false, &actor, None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("agent-restricted"), "{error}");
            actor.kind = crate::authorization::ActorKind::Service;
            let error = resolved_spawn_request_for_actor(&spawn, false, &actor, None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("agent-restricted"), "{error}");
            for kind in [
                crate::authorization::ActorKind::LocalCli,
                crate::authorization::ActorKind::HumanDevice,
            ] {
                actor.kind = kind;
                spawn.spawner_id = Some("assignment-origin".to_string());
                let resolved =
                    resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
                assert_eq!(resolved.runner.as_deref(), Some("restricted"));
                assert_eq!(resolved.spawner_id.as_deref(), Some("assignment-origin"));
                assert!(
                    crate::authorization::launch_is_human(
                        resolved
                            .env
                            .get(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
                            .map(String::as_str)
                    )
                    .unwrap()
                );
                // a launch naming a parent session was started by an agent, so
                // the parent's own stop is not refused as a human launch.
                spawn.parent_id = Some("lead".to_string());
                let child = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
                assert!(
                    !crate::authorization::launch_is_human(
                        child
                            .env
                            .get(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
                            .map(String::as_str)
                    )
                    .unwrap()
                );
                spawn.parent_id = None;
            }
        }

        {
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::create_dir_all(home.path().join("config/runners")).unwrap();
            std::fs::write(
            home.path().join("config/engine.yaml"),
            "schema: 1\nauthorization: {default_permissions: 'global:worker'}\ngroup_permissions:\n  sm: global:worker-small\nrunner_groups:\n  sm: [test-runner]\n",
        )
        .unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker-small.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: children\n",
            )
            .unwrap();
            std::fs::write(
            home.path().join("config/runners/test-runner.yaml"),
            "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Test\n",
        )
        .unwrap();

            let repo = tempfile::tempdir().expect("tempdir");
            let actor = crate::authorization::Actor {
                reply_source_session: None,
                claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
                permission_profile: None,
                large_model: false,
                kind: crate::authorization::ActorKind::LocalCli,
                id: "local-cli".to_string(),
                grants: vec![crate::authorization::ActorGrant {
                    action: "session.spawn".to_string(),
                    scope: crate::config_engine::PermissionScope::Relationship(
                        crate::config_engine::RelationshipScope::Network,
                    ),
                }],
                issued_at_ms: crate::session::now_ms(),
                expires_at_ms: crate::session::now_ms() + 60_000,
                machine_id: crate::machine::this_machine_id(),
                project_id: None,
                parent_id: None,
                team_run_id: None,
            };

            // When group is sm and no explicit permissions: resolves to global:worker-small
            let mut spawn = request();
            spawn.agent = None;
            spawn.permissions = None;
            spawn.group = Some("sm".to_string());
            spawn.runner = None;
            spawn.cwd = Some(repo.path().to_path_buf());
            spawn.env.insert(
                FIRST_PROMPT_ACTOR_ENV.to_string(),
                serde_json::to_string(&crate::events::ActionActor::agent_session("forged"))
                    .unwrap(),
            );
            crate::test_loopback::serve_idle_fleet();
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker-small"));
            assert_eq!(
                serde_json::from_str::<crate::events::ActionActor>(
                    &resolved.env[FIRST_PROMPT_ACTOR_ENV]
                )
                .unwrap(),
                crate::events::ActionActor::from(&actor),
            );

            // When explicit permissions are passed with group: explicit wins
            spawn.permissions = Some("global:worker".to_string());
            crate::test_loopback::serve_idle_fleet();
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker"));

            // When no group and no agent: defaults to global:worker
            spawn.permissions = None;
            spawn.group = None;
            spawn.runner = Some("test-runner".to_string());
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker"));
        }

        {
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            std::fs::write(home.path().join("config/engine.yaml"), "schema: 1\n").unwrap();
            let repo = tempfile::tempdir().expect("tempdir");
            let actor = crate::authorization::Actor {
                reply_source_session: None,
                claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
                permission_profile: None,
                large_model: false,
                kind: crate::authorization::ActorKind::LocalCli,
                id: "local-cli".to_string(),
                grants: vec![crate::authorization::ActorGrant {
                    action: "session.spawn".to_string(),
                    scope: crate::config_engine::PermissionScope::Relationship(
                        crate::config_engine::RelationshipScope::Network,
                    ),
                }],
                issued_at_ms: crate::session::now_ms(),
                expires_at_ms: crate::session::now_ms() + 60_000,
                machine_id: crate::machine::this_machine_id(),
                project_id: None,
                parent_id: None,
                team_run_id: None,
            };
            let mut spawn = request();
            spawn.agent = None;
            spawn.runner = None;
            spawn.group = None;
            spawn.command = vec!["/bin/sh".to_string(), "-c".to_string(), "true".to_string()];
            spawn.inline_mode = Some(crate::config_engine::RunnerMode::Terminal);
            spawn.inline_capture_provider_raw = Some(false);
            spawn.permissions = Some("global:worker".to_string());
            spawn.cwd = Some(repo.path().to_path_buf());
            // a caller-supplied origin env value is stripped and the daemon
            // attestation stamped instead.
            spawn.env.insert(
                crate::policy::PRIVILEGE_ORIGIN_ENV.to_string(),
                r#"{"session":"forged-lg","model":"gpt-6.1-sol","effort":"high"}"#.to_string(),
            );
            let attested = crate::policy::PrivilegeOrigin {
                session: "origin-lg".to_string(),
                model: Some("gpt-6.1-sol".to_string()),
                effort: Some("high".to_string()),
                runner: Some("codex".to_string()),
            };
            spawn.privilege_origin = Some(attested.clone());
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            let stamped: crate::policy::PrivilegeOrigin = serde_json::from_str(
                resolved
                    .env
                    .get(crate::policy::PRIVILEGE_ORIGIN_ENV)
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(stamped, attested);
            // the shell keeps its own runner identity: empty options, no model.
            assert_eq!(
                resolved.env.get("TM_RUNNER_OPTIONS").map(String::as_str),
                Some("{}")
            );
            assert!(!resolved.env.contains_key("TM_RUNNER"));
            // without an attestation the caller value is stripped and nothing is
            // stamped: the shell keeps today's deny-unknown behavior.
            spawn.privilege_origin = None;
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert!(
                !resolved
                    .env
                    .contains_key(crate::policy::PRIVILEGE_ORIGIN_ENV)
            );
        }
    }

    #[test]
    fn preferred_runner_falls_back_through_the_shared_launch_resolver() {
        let home = crate::machine::TempStateHome::new();
        let write = |path: &str, text: &str| {
            let path = home.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let account_home = home.path().join("claude-work");
        std::fs::create_dir_all(&account_home).unwrap();
        write(
            "config/engine.yaml",
            &format!(
                "schema: 1\nauthorization:\n  default_permissions: global:worker\naccounts:\n  quota_refusal_ttl_ms: 60000\n  providers:\n    claude:\n      default_account: work\n      accounts:\n        work:\n          home: {}\nrunner_groups:\n  spare: [alternate]\n  ordered:\n    who: [profile:global:alternate-worker]\n",
                account_home.display()
            ),
        );
        write(
            "config/permissions/worker.yaml",
            "schema: 1\ngrants:\n- action: session.spawn\n  scope: network\n",
        );
        for (runner, adapter, model, account) in [
            ("preferred", "claude", "first", "account_provider: claude\n"),
            ("alternate", "codex", "second", ""),
        ] {
            write(
                &format!("config/runners/{runner}.yaml"),
                &format!(
                    "schema: 1\nadapter: {adapter}\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\n{account}options:\n  model:\n    type: enum\n    label: Model\n    values: [{{value: {model}, label: Model}}]\n  effort:\n    type: enum\n    label: Effort\n    values: [{{value: high, label: High}}]\ndefaults:\n  model: {model}\n  effort: high\npresentation:\n  label: {runner}\n"
                ),
            );
        }
        write(
            "config/profiles/preference/profile.md",
            "---\nschema: 1\npermissions: global:worker\nrunner: preferred\ngroup: spare\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: machine\n  restart: never\n  auto_reap: false\n  project_activity: false\nworkspace:\n  kind: project\npresentation:\n  label: Preference\n---\nWork.\n",
        );
        write(
            "config/profiles/alternate-worker/profile.md",
            &agent_fixture("owned", "Alternate worker")
                .replace("global:session", "global:worker")
                .replace("runner: shell", "who: [group:spare]")
                .replace("kind: state", "kind: project"),
        );
        let repo = tempfile::tempdir().unwrap();
        let mut actor = crate::authorization::Actor::unprivileged(
            crate::authorization::ActorKind::AgentSession,
            "fallback-probe",
            crate::session::now_ms(),
        );
        actor.grants.push(crate::authorization::ActorGrant {
            action: "session.spawn".to_string(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Network,
            ),
        });
        let mut spawn = request();
        spawn.agent = Some("global:preference".to_string());
        spawn.runner = None;
        spawn.command.clear();
        spawn.cwd = Some(repo.path().to_path_buf());
        spawn.options.insert(
            "effort".to_string(),
            crate::config_engine::OptionValue::String("high".to_string()),
        );
        let resolve =
            |spawn: &SpawnRequest| resolved_spawn_request_for_actor(spawn, false, &actor, None);
        let receipt = |resolved: &SpawnRequest| {
            serde_json::from_str::<crate::config_engine::LaunchReceipt>(
                &resolved.env["TM_LAUNCH_RECEIPT"],
            )
            .unwrap()
        };
        write(
            "accounts/state.json",
            r#"{"statuses":{"claude:work":{"provider":"claude","account":"work","status":"active","source":"manual"}}}"#,
        );
        crate::test_loopback::serve_idle_fleet();
        let first = resolve(&spawn).unwrap();
        assert_eq!(first.runner.as_deref(), Some("preferred"));
        assert!(receipt(&first).selection.unwrap().fallback_from.is_empty());
        write(
            "accounts/state.json",
            r#"{"statuses":{"claude:work":{"provider":"claude","account":"work","status":"paused","source":"manual"}}}"#,
        );
        let mut service = actor.clone();
        service.kind = crate::authorization::ActorKind::Service;
        service.id = "daemon-client@fixture".to_string();
        let service_fallback =
            resolved_spawn_request_for_actor(&spawn, false, &service, None).unwrap();
        assert_eq!(service_fallback.runner.as_deref(), Some("alternate"));
        let mut human = actor.clone();
        human.kind = crate::authorization::ActorKind::HumanDevice;
        let human_fallback = resolved_spawn_request_for_actor(&spawn, false, &human, None).unwrap();
        assert_eq!(human_fallback.runner.as_deref(), Some("alternate"));
        let mut ordered = spawn.clone();
        ordered.agent = None;
        ordered.who = vec![
            "model:preferred".parse().unwrap(),
            "group:ordered".parse().unwrap(),
        ];
        let fallback = resolve(&ordered).unwrap();
        assert_eq!(fallback.runner.as_deref(), Some("alternate"));
        assert_eq!(fallback.agent.as_deref(), Some("global:alternate-worker"));
        let selected = receipt(&fallback);
        assert_eq!(selected.runner_group.as_deref(), Some("ordered"));
        assert_eq!(selected.selection.unwrap().runner, "alternate");
        ordered.who.pop();
        assert!(resolve(&ordered).is_err());
        let admitted = resolved_spawn_request_for_actor(&ordered, false, &human, None).unwrap();
        assert_eq!(admitted.runner.as_deref(), Some("preferred"));
        let mut direct = spawn.clone();
        direct.agent = None;
        direct.runner = Some("preferred".to_string());
        direct.group = None;
        direct.account = Some("work".to_string());
        assert!(resolved_spawn_request_for_actor(&direct, false, &actor, None).is_err());
        assert!(resolved_spawn_request_for_actor(&direct, false, &service, None).is_ok());
        let mut cli = actor.clone();
        cli.kind = crate::authorization::ActorKind::LocalCli;
        assert!(resolved_spawn_request_for_actor(&direct, false, &cli, None).is_ok());
        assert!(resolved_spawn_request_for_actor(&direct, false, &human, None).is_ok());
        let mut managed = direct.clone();
        managed.lifecycle_managed = true;
        assert!(resolved_spawn_request_for_actor(&managed, false, &human, None).is_err());
        direct.account = Some("active".to_string());
        direct.account_strategy = Some(crate::accounts::AccountRoutingStrategy::Fixed);
        assert!(resolved_spawn_request_for_actor(&direct, false, &human, None).is_ok());
        assert!(resolved_spawn_request_for_actor(&direct, false, &service, None).is_ok());
        assert!(resolved_spawn_request_for_actor(&direct, false, &cli, None).is_ok());
        assert!(resolved_spawn_request_for_actor(&direct, false, &actor, None).is_err());
        write(
            "accounts/state.json",
            r#"{"statuses":{"claude:work":{"provider":"claude","account":"work","status":"signed_out","source":"manual"}}}"#,
        );
        direct.account = Some("work".to_string());
        assert!(resolved_spawn_request_for_actor(&direct, false, &human, None).is_ok());
        assert!(resolved_spawn_request_for_actor(&direct, false, &service, None).is_ok());
        write(
            "accounts/state.json",
            r#"{"statuses":{"claude:work":{"provider":"claude","account":"work","status":"paused","source":"manual"}}}"#,
        );
        let fallback = resolve(&spawn).unwrap();
        assert_eq!(fallback.runner.as_deref(), Some("alternate"));
        let selected = receipt(&fallback);
        assert_eq!(selected.runner_group.as_deref(), Some("spare"));
        assert_eq!(selected.model.as_deref(), Some("second"));
        assert_eq!(selected.effort.as_deref(), Some("high"));
        assert_eq!(selected.selection.unwrap().fallback_from[0].0, "preferred");
        let catalog = crate::agents::catalog(repo.path()).unwrap();
        let agent = catalog
            .agents
            .iter()
            .find(|agent| agent.id == "global:preference")
            .unwrap();
        assert_eq!(agent.default_runner.as_deref(), Some("alternate"));
        assert_eq!(agent.runners, ["preferred", "alternate"]);
        spawn.runner = Some("preferred".to_string());
        assert!(
            resolve(&spawn).is_err(),
            "an explicit agent runner stays strict"
        );
        spawn.agent = None;
        spawn.permissions = Some("global:worker".to_string());
        assert!(resolve(&spawn).is_err(), "a runner alone stays strict");
        spawn.group = Some("spare".to_string());
        // the same runner/group pair survives the remote launch payload unchanged.
        let wire =
            SpawnPreviewRequest::from_request(&spawn, repo.path().to_path_buf(), None).unwrap();
        let wire =
            serde_json::from_str::<SpawnPreviewRequest>(&serde_json::to_string(&wire).unwrap())
                .unwrap();
        let remote = wire.into_spec(actor.clone());
        assert_eq!(remote.runner, spawn.runner);
        assert_eq!(remote.group, spawn.group);
        assert_eq!(
            resolve(&spawn).unwrap().runner.as_deref(),
            Some("alternate")
        );
        spawn.options.insert(
            "model".to_string(),
            crate::config_engine::OptionValue::String("first".to_string()),
        );
        assert!(
            resolve(&spawn).is_err(),
            "an explicit model cannot be replaced by a different fallback model"
        );
        spawn.options.remove("model");
        spawn.options.insert(
            "effort".to_string(),
            crate::config_engine::OptionValue::String("unsupported".to_string()),
        );
        assert!(
            resolve(&spawn).is_err(),
            "fallback cannot drop explicit effort"
        );
        spawn.options.clear();
        crate::accounts::record_runner_quota_refusal("alternate", "fixture quota exhausted")
            .unwrap();
        let error = resolve(&spawn).unwrap_err().to_string();
        assert!(
            error.contains("preferred") && error.contains("alternate"),
            "{error}"
        );
    }

    #[test]
    fn runner_model_permissions_preserve_explicit_and_delegated_authority() {
        {
            let home = crate::machine::TempStateHome::new();
            std::fs::create_dir_all(home.path().join("config/permissions")).unwrap();
            std::fs::create_dir_all(home.path().join("config/runners")).unwrap();
            std::fs::write(home.path().join("config/engine.yaml"), "schema: 1\nauthorization: {default_permissions: 'global:worker'}\ngroup_permissions:\n  large: global:manager\nmodel_permission_groups:\n  large-model: large\n").unwrap();
            std::fs::write(
                home.path().join("config/permissions/worker.yaml"),
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            )
            .unwrap();
            std::fs::write(home.path().join("config/permissions/manager.yaml"), "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n  - action: policy.write\n    scope: network\n").unwrap();
            std::fs::write(home.path().join("config/runners/test-claude.yaml"), "schema: 1\nadapter: claude\ncommand: [claude, --model, large-model]\nmode: control\ncapture_provider_raw: false\npresentation:\n  label: Claude\n").unwrap();
            std::fs::write(home.path().join("config/runners/test-codex.yaml"), "schema: 1\nadapter: codex\ncommand: [codex, --model, large-model]\nmode: control\ncapture_provider_raw: false\npresentation:\n  label: Codex\n").unwrap();
            let repo = tempfile::tempdir().unwrap();
            let mut actor = crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::AgentSession,
                "test-parent",
                crate::session::now_ms(),
            );
            actor.grants.push(crate::authorization::ActorGrant {
                action: "session.spawn".to_string(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            });
            let mut spawn = request();
            spawn.agent = None;
            spawn.permissions = None;
            spawn.runner = Some("test-claude".to_string());
            spawn.cwd = Some(repo.path().to_path_buf());
            spawn.env.insert(
                "CLAUDE_CONFIG_DIR".to_string(),
                home.path().to_string_lossy().into_owned(),
            );
            crate::test_loopback::serve_idle_fleet();
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker"));
            spawn.permissions = Some("global:manager".to_string());
            assert!(resolved_spawn_request_for_actor(&spawn, false, &actor, None).is_err());
            spawn.permissions = None;
            actor.grants.push(crate::authorization::ActorGrant {
                action: "policy.write".to_string(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            });
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:manager"));
            spawn.permissions = Some("global:worker".to_string());
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker"));
            spawn.permissions = None;
            spawn.env.insert(
                "ANTHROPIC_BASE_URL".to_string(),
                "https://example.invalid".to_string(),
            );
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker"));
            spawn.env.remove("ANTHROPIC_BASE_URL");
            spawn.env.insert(
                "CODEX_HOME".to_string(),
                home.path().to_string_lossy().into_owned(),
            );
            spawn.runner = Some("test-codex".to_string());
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:manager"));
            spawn.env.insert(
                "OPENAI_BASE_URL".to_string(),
                "https://example.invalid".to_string(),
            );
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker"));
            let snapshot = crate::config_engine::refresh_runtime_snapshot(repo.path()).unwrap();
            let command = vec![
                "agy".to_string(),
                "--model".to_string(),
                "large-model".to_string(),
            ];
            assert_eq!(
                model_permission_for_command(&snapshot, &command, &BTreeMap::new(), repo.path()),
                Some(("global:manager", None))
            );
            assert_eq!(
                model_permission_for_command(
                    &snapshot,
                    &command,
                    &BTreeMap::from([("AGY_MODEL".to_string(), "other".to_string())]),
                    repo.path()
                ),
                None
            );

            std::fs::create_dir_all(home.path().join("config/engine.d")).unwrap();
            std::fs::write(
                home.path().join("config/engine.d/floors.yaml"),
                "model_permission_floor_groups: [large]\n",
            )
            .unwrap();
            spawn.runner = Some("test-claude".to_string());
            spawn.permissions = Some("global:worker".to_string());
            let resolved = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap();
            assert_eq!(resolved.permissions.as_deref(), Some("global:worker"));
            assert_eq!(resolved.env[MODEL_PERMISSION_FLOOR_ENV], "large");
            let receipt: crate::config_engine::LaunchReceipt =
                serde_json::from_str(&resolved.env["TM_LAUNCH_RECEIPT"]).unwrap();
            assert_eq!(receipt.permission_set.as_deref(), Some("global:manager"));
            actor.grants.retain(|grant| grant.action != "policy.write");
            let error = resolved_spawn_request_for_actor(&spawn, false, &actor, None).unwrap_err();
            assert!(error.to_string().contains("cannot delegate"), "{error:#}");
        }

        {
            let path = staged_payload_request(b"staged-payload");
            // an early post-staging failure (log path, log open, provider or
            // account env, spawn, session-id wait) returns without handing off:
            // dropping the guard must leave no staged payload behind.
            drop(StagedExecStdin(Some(path.clone())));
            assert!(
                !path.exists(),
                "no staged payload may survive an early launch failure"
            );

            let path = staged_payload_request(b"staged-payload");
            // a successful wrapper handoff disarms the guard: the target
            // shell's unlink-after-open owns the file, so dropping the guard
            // must not remove input prematurely.
            let mut guard = StagedExecStdin(Some(path.clone()));
            guard.handoff();
            drop(guard);
            assert_eq!(
                std::fs::read(&path).expect("payload survives handoff"),
                b"staged-payload"
            );
            std::fs::remove_file(&path).expect("test owns its staged file");
        }
    }

    /// A controlled caller stdin that fails every read the way a broken
    /// device does, so input-failure semantics are reproducible without
    /// sabotaging the test process's own fd 0.
    struct FailingStdinReader;
    impl std::io::Read for FailingStdinReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        }
    }

    /// A controlled caller stdin that delivers partial input, then fails:
    /// the case that must never silently become empty input.
    struct PartialThenFailingStdinReader {
        remaining: &'static [u8],
    }
    impl std::io::Read for PartialThenFailingStdinReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining.is_empty() {
                return Err(std::io::Error::from_raw_os_error(libc::EIO));
            }
            let n = self.remaining.len().min(buf.len());
            buf[..n].copy_from_slice(&self.remaining[..n]);
            self.remaining = &self.remaining[n..];
            Ok(n)
        }
    }

    /// A controlled caller stdin that fails the way a deliberately closed
    /// fd does, which keeps the empty-input contract.
    struct ClosedStdinReader;
    impl std::io::Read for ClosedStdinReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(libc::EBADF))
        }
    }

    #[test]
    fn captured_stdin_preserves_bytes_and_refuses_partial_reads() {
        {
            let error = capture_exec_stdin_from(FailingStdinReader)
                .expect_err("a stdin read failure must refuse before launch, never run empty");
            let message = format!("{error:#}");
            assert!(message.contains("stdin"), "refusal names stdin: {message}");

            let error = capture_exec_stdin_from(PartialThenFailingStdinReader {
                remaining: b"echo intended-input\n",
            })
            .expect_err("partial input followed by a read failure must refuse");
            let message = format!("{error:#}");
            assert!(
                !message.contains("echo intended-input"),
                "failure diagnostics stay payload-free: {message}"
            );
        }

        {
            assert_eq!(
                capture_exec_stdin_from(std::io::empty()).expect("empty reads as eof"),
                None
            );
            assert_eq!(
                capture_exec_stdin_from(&b"echo hi\n"[..])
                    .expect("bytes deliver")
                    .as_deref(),
                Some(&b"echo hi\n"[..])
            );

            assert_eq!(
                capture_exec_stdin_from(ClosedStdinReader)
                    .expect("closed stdin keeps the eof path"),
                None
            );
        }
    }

    /// Stage a real exec-stdin payload the way the launcher does: an
    /// `sh -c` command carrying base64 input.
    fn staged_payload_request(payload: &[u8]) -> PathBuf {
        use base64::Engine as _;
        let mut spawn = request();
        spawn.command = vec!["sh".to_string(), "-c".to_string(), "cat".to_string()];
        spawn.stdin_b64 = Some(base64::engine::general_purpose::STANDARD.encode(payload));
        let staged = stage_exec_stdin(&mut spawn).expect("stage payload");
        let path = staged.expect("payload stages to a file");
        assert_eq!(
            std::fs::read(&path).expect("staged payload is on disk"),
            payload,
            "the guard cleans the exact bytes staging wrote"
        );
        path
    }
}
const RUNNER_EXECUTION_ENV: &str = "TM_RUNNER_EXECUTION";
const PROVIDER_ROUTE_ENV: &str = "TM_PROVIDER_ROUTE";

// a remote shell keeps only the agent process on its Mac and has its own seats
// there, so a launch refused for local capacity often fits on a target.
fn remote_shell_hint(request: &SpawnRequest) -> String {
    if request.execution_target.is_some() {
        return String::new();
    }
    let Some(cwd) = request.cwd.clone().or_else(|| std::env::current_dir().ok()) else {
        return String::new();
    };
    let Ok(snapshot) = crate::config_engine::runtime_snapshot(&cwd) else {
        return String::new();
    };
    let ids = snapshot
        .engine
        .as_ref()
        .map(|engine| {
            engine
                .value
                .execution_targets
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return String::new();
    }
    format!(
        ". work whose shell can run on Linux has its own seats: relaunch with --execution-target {}",
        ids.join(" or ")
    )
}
