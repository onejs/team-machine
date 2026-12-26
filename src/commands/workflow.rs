//! `tm run <workflow>` resolves global and project workflow definitions and runs them
//! in a Bun subprocess.
//!
//! each standardized workflow directory contains `workflow.yaml` plus
//! `workflow.js` or `workflow.ts`. the manifest bounds workers, host calls, and runtime.
//! owner-configured scripts have normal Bun process access. the provided host
//! functions enforce the manifest limits, and `workflow` carries the invocation:
//!
//!   agent(prompt, opts) -> Promise<string>   spawn a worker, wait for its
//!                                             output file, return its contents
//!   sh(cmd)             -> Promise<string>   run a shell command, return stdout
//!   readFile/writeFile  -> Promise           file io
//!   log(msg)                                 progress line
//!   args                                     the --set key/values
//!
//! because agent() is an async host fn it appears to js as a Promise, so a
//! bounded fan-out is ordinary async javascript:
//!   await Promise.all(items.map(i => agent(`analyze ${i}`, { profile: 'reviewer' })))
//! the manifest's semaphore and total-worker limit cap the fan-out. worker
//! results use engine-owned private files outside the repository and are read
//! back with a fixed size limit.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::commands::control_verbs;
use crate::commands::spawn::{self, SpawnRequest};
use crate::state::State;
use crate::{authorization, session};

const DEFAULT_AGENT_TIMEOUT_MS: u64 = 20 * 60 * 1000;
const OUTPUT_STABLE_MS: u64 = 800;
const MAX_WORKER_OUTPUT_BYTES: u64 = 1024 * 1024;
const IDLE_GRACE_MS: u64 = 5000;
const POLL_MS: u64 = 400;

const WORKFLOW_RUNNER: &str = include_str!("workflow_runner.ts");

#[derive(Debug, Clone)]
pub enum WorkflowRequest {
    Run {
        cwd: Option<PathBuf>,
        workflow: String,
        source_session: Option<String>,
        composer_text: Option<String>,
        set: Vec<(String, String)>,
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Canceled,
}

impl WorkflowRunStatus {
    fn name(self) -> &'static str {
        match self {
            WorkflowRunStatus::Queued => "queued",
            WorkflowRunStatus::Running => "running",
            WorkflowRunStatus::Succeeded => "succeeded",
            WorkflowRunStatus::Failed => "failed",
            WorkflowRunStatus::Canceled => "canceled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WorkflowRunRecord {
    pub run_id: String,
    pub workflow_id: String,
    pub definition_revision: String,
    pub source_session_id: String,
    pub project_id: Option<String>,
    pub machine_id: Option<String>,
    pub status: WorkflowRunStatus,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub latest_progress: Option<String>,
    pub worker_session_ids: Vec<String>,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    pub commit_shas: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRunStartRequest {
    pub workflow_id: String,
    pub definition_revision: String,
    pub source_session_id: String,
    pub composer_text: Option<String>,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowInvocation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    event: Option<crate::hooks::HookEnvelope>,
    run: WorkflowInvocationRun,
    source: WorkflowInvocationSource,
    args: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowInvocationRun {
    id: String,
    definition_id: String,
    definition_revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowInvocationSource {
    session_id: String,
    slug: Option<String>,
    machine_id: Option<String>,
    project_id: Option<String>,
    worktree_id: Option<String>,
    cwd: String,
    summary: WorkflowInvocationSummary,
    recent_output_lines: Vec<String>,
    history_truncated: bool,
    composer_text: Option<String>,
    git: WorkflowInvocationGit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowInvocationSummary {
    headline: Option<String>,
    body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowInvocationGit {
    head: String,
    candidate_paths: Vec<String>,
    path_content_hashes: BTreeMap<String, String>,
    colliding_paths: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct AgentOpts {
    cwd: Option<String>,
    permissions: Option<String>,
    who: Vec<crate::launch_shorthand::LaunchSelector>,
    runner: Option<String>,
    group: Option<String>,
    #[serde(rename = "profile")]
    agent: Option<String>,
    options: BTreeMap<String, crate::config_engine::OptionValue>,
    machine: Option<String>,
    slug: Option<String>,
    timeout_ms: Option<u64>,
}

struct Engine {
    sem: tokio::sync::Semaphore,
    out_dir: PathBuf,
    default_cwd: PathBuf,
    parent_id: Option<String>,
    workflow: crate::session::SessionWorkflow,
    default_agent: Option<String>,
    default_who: Vec<crate::launch_shorthand::LaunchSelector>,
    default_permissions: Option<String>,
    default_runner: Option<String>,
    default_group: Option<String>,
    default_options: BTreeMap<String, crate::config_engine::OptionValue>,
    allowed_worker_selectors: Vec<crate::config_engine::WorkflowWorkerSelector>,
    max_total_agents: u64,
    host_calls: std::collections::BTreeSet<String>,
    invocation: WorkflowInvocation,
    run_dir: PathBuf,
    counter: AtomicU64,
    workers: Mutex<Vec<String>>,
    worker_history: Mutex<Vec<String>>,
    commit_shas: Mutex<Vec<String>>,
    latest_progress: Mutex<Option<String>>,
    /// serialize the spawn step so many workers don't fork and boot at once and trip the child's 30-second
    /// session-start deadline; work stays concurrent.
    spawn_lock: tokio::sync::Mutex<()>,
}

impl Engine {
    fn register(&self, id: &str) {
        self.workers.lock().unwrap().push(id.to_string());
    }

    fn unregister(&self, id: &str) {
        self.workers.lock().unwrap().retain(|w| w != id);
    }

    fn worker_ids(&self) -> Vec<String> {
        self.worker_history.lock().unwrap().clone()
    }

    fn committed_shas(&self) -> Vec<String> {
        self.commit_shas.lock().unwrap().clone()
    }

    fn record_progress(&self, message: String) {
        let message = message.chars().take(4096).collect::<String>();
        *self.latest_progress.lock().unwrap() = Some(message.clone());
        let state_path = self.run_dir.join("state.json");
        if let Ok(bytes) = std::fs::read(&state_path)
            && let Ok(mut record) = serde_json::from_slice::<WorkflowRunRecord>(&bytes)
            && matches!(
                record.status,
                WorkflowRunStatus::Queued | WorkflowRunStatus::Running
            )
        {
            record.latest_progress = Some(message.clone());
            let _ = write_private_json(&state_path, &record);
        }
        let _ = append_run_event(
            &self.run_dir,
            json!({
                "ts_ms": crate::session::now_ms(),
                "progress": message,
            }),
        );
    }

    fn stop_all(&self) {
        let ids: Vec<String> = std::mem::take(&mut *self.workers.lock().unwrap());
        for id in ids {
            let _ = control_verbs::stop(&id);
        }
    }

    fn stop_requested(&self) -> bool {
        stop_requested(&self.run_dir)
    }

    async fn run_agent(self: Arc<Self>, prompt: String, opts: AgentOpts) -> Result<String, String> {
        if !self.host_calls.contains("agent.spawn") {
            return Err("workflow did not declare the `agent.spawn` host call".to_string());
        }
        if self.stop_requested() {
            return Err("workflow run stopped".to_string());
        }
        // the agent timeout bounds the whole call (slot wait, spawn, output wait) from one deadline, so a
        // worker stuck in startup cannot hang agent() past `timeoutMs`.
        let timeout = Duration::from_millis(opts.timeout_ms.unwrap_or(DEFAULT_AGENT_TIMEOUT_MS));
        let deadline = Instant::now() + timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let timed_out = |phase: &str| {
            format!(
                "agent worker {phase} timed out after {}s without writing output",
                timeout.as_secs()
            )
        };
        let _permit = tokio::time::timeout(remaining(), self.sem.acquire())
            .await
            .map_err(|_| timed_out("waiting for a worker slot"))?
            .map_err(|e| e.to_string())?;
        if self.stop_requested() {
            return Err("workflow run stopped".to_string());
        }
        let n = self.counter.fetch_add(1, Ordering::SeqCst);
        if n >= self.max_total_agents {
            return Err(format!(
                "workflow worker limit exceeded (maximum {})",
                self.max_total_agents
            ));
        }

        let uses_default_binding =
            opts.agent.is_none() && opts.permissions.is_none() && opts.who.is_empty();
        let who = if uses_default_binding && opts.group.is_none() && opts.runner.is_none() {
            self.default_who.clone()
        } else {
            opts.who.clone()
        };
        let (agent, permissions, runner, group, mut options) = if uses_default_binding {
            (
                self.default_agent.clone(),
                self.default_permissions.clone(),
                opts.runner.clone().or_else(|| self.default_runner.clone()),
                opts.group.clone().or_else(|| self.default_group.clone()),
                self.default_options.clone(),
            )
        } else {
            (
                opts.agent.clone(),
                opts.permissions.clone(),
                opts.runner.clone(),
                opts.group.clone(),
                BTreeMap::new(),
            )
        };
        options.extend(opts.options.clone());
        if opts.runner.is_some() {
            return Err(
                "configured workflows select workers with an allowed group or agent".to_string(),
            );
        }
        let selector_allowed = self.allowed_worker_selectors.iter().any(|allowed| {
            if !who.is_empty() || !allowed.who.is_empty() {
                return who == allowed.who
                    && agent.is_none()
                    && runner.is_none()
                    && group.is_none()
                    && permissions == allowed.permissions;
            }
            match (&allowed.group, &allowed.agent, &allowed.permissions) {
                (Some(allowed_group), None, Some(allowed_permissions)) => {
                    agent.is_none()
                        && group.as_deref() == Some(allowed_group.as_str())
                        && permissions.as_deref() == Some(allowed_permissions.as_str())
                }
                (None, Some(allowed_agent), None) => {
                    group.is_none()
                        && permissions.is_none()
                        && agent.as_deref() == Some(allowed_agent.as_str())
                }
                _ => false,
            }
        });
        if !selector_allowed {
            return Err(format!(
                "worker selector is not allowed by workflow `{}`",
                self.invocation.run.definition_id
            ));
        }
        fs::create_dir_all(&self.out_dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.out_dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let output_path = self.out_dir.join(format!("{n}.txt"));
        let _ = fs::remove_file(&output_path);
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&output_path)
            .map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&output_path, fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }

        // keep the appended instruction on one line: PTY prompt injection is far more reliable with a single
        // line than a large multiline paste. the caller's `prompt` may still be multiline.
        let full_prompt = format!(
            "{prompt}  [workflow] REQUIRED: your chat reply is discarded. Write your complete \
             final result to the file at {path} (create it), then stop. Nothing else is read back.",
            path = output_path.display()
        );

        let mut env = BTreeMap::new();
        env.insert(
            "TM_WORKFLOW_OUTPUT".to_string(),
            output_path.display().to_string(),
        );
        env.insert(
            crate::session::WORKFLOW_ENV.to_string(),
            serde_json::to_string(&self.workflow).map_err(|error| error.to_string())?,
        );

        // per-attempt fence: a spawn that outlives the deadline is dropped but its launch thread keeps
        // running. the receipt refuses a wrapper arriving after the attempt settled, and the token names the
        // worker for a best-effort stop (see reap_fenced_attempt_best_effort).
        let launch_token = crate::session::mint_launch_token();
        let attempt = crate::launch_attempt::begin(&launch_token)
            .map_err(|error| format!("spawn: {error:#}"))?;
        let requester = crate::authorization::Actor::unprivileged(
            crate::authorization::ActorKind::Service,
            format!("workflow:{}", self.workflow.run_id),
            crate::session::now_ms(),
        );
        attempt
            .attribute(&requester, "workflow", None)
            .map_err(|error| format!("attribute workflow launch: {error:#}"))?;

        let request = SpawnRequest {
            launch: crate::commands::spawn::LaunchSpec {
                who,
                agent,
                permissions,
                runner,
                group,
                options,
                prompt_override: Some(full_prompt),
                slug: opts.slug.clone(),
                ..Default::default()
            },
            finish_notice_muted: false,
            spawner_id: None,
            cwd: Some(
                opts.cwd
                    .clone()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.default_cwd.clone()),
            ),
            target_cwd: None,
            cwd_implicit: false,
            exec_explicit_cwd: false,
            machine: opts.machine.clone(),
            here: false,
            parent_id: self.parent_id.clone(),
            adopt_session_id: None,
            kept_brief: None,
            command: Vec::new(),
            inline_mode: None,
            inline_capture_provider_raw: None,
            // output is a file, so skip the summary sidecar's activity decode and its per-worker model call.
            sidecars_off: true,
            throttle_interval_ms: None,
            lifecycle_managed: false,
            dry_run: false,
            json: false,
            quiet: true,
            env,
            stdin_b64: None,
            pty_raw_output: false,
            idle: false,
            tier_via_named_agent: false,
            wait: false,
            wait_timeout: None,
            launch_account: None,
            privilege_origin: None,
            launch_token: Some(launch_token.clone()),
        };

        // spawn the worker directly from this process (not the daemon), so its `tm _session` wrapper and the
        // injected task use this binary and the worker is a child of the run. serialize only resolution so
        // harnesses boot side by side (a Muse boot alone is ~40s). a spawn outliving the deadline is dropped;
        // its settled receipt refuses the late wrapper, and a registered wrapper is stopped by token.
        let worker_id = match tokio::time::timeout(remaining(), async {
            let resolved = {
                let _spawn = self.spawn_lock.lock().await;
                tokio::task::spawn_blocking(move || spawn::resolved_spawn_request(&request))
                    .await
                    .map_err(|e| format!("spawn: {e}"))?
                    .map_err(|e| format!("spawn: {e:#}"))?
            };
            spawn::run_session_start(move |startup_deadline| {
                spawn::spawn_detached_with_deadline(
                    &resolved,
                    startup_deadline,
                    spawn::SESSION_START_TIMEOUT,
                    None,
                )
            })
            .await
            .map_err(|e| format!("spawn: {e:#}"))
        })
        .await
        {
            Ok(Ok(worker_id)) => {
                attempt.finish(&Ok(worker_id.clone()));
                worker_id
            }
            Ok(Err(error)) => {
                attempt.finish(&Err(anyhow::anyhow!("{error}")));
                reap_fenced_attempt_best_effort(&launch_token).await;
                return Err(error);
            }
            Err(_) => {
                let error = timed_out("spawn");
                attempt.finish(&Err(anyhow::anyhow!("{error}")));
                reap_fenced_attempt_best_effort(&launch_token).await;
                return Err(error);
            }
        };
        self.register(&worker_id);
        self.worker_history.lock().unwrap().push(worker_id.clone());

        let result = await_output(&worker_id, &output_path, remaining()).await;

        // reap the worker regardless of outcome; stop cascades to anything it spawned.
        let wid = worker_id.clone();
        let _ = tokio::task::spawn_blocking(move || control_verbs::stop(&wid)).await;
        self.unregister(&worker_id);

        result
    }
}

enum WorkerStatus {
    Working,
    Idle,
    Blocked,
    Dead,
}

fn sample_worker(worker_id: &str) -> WorkerStatus {
    let Ok(mut record) = session::load_record(worker_id) else {
        return WorkerStatus::Dead;
    };
    if !session::is_record_live(&record) {
        return WorkerStatus::Dead;
    }
    session::enrich_pending_question_from_events(&mut record);
    if record.awaiting_answer {
        return WorkerStatus::Blocked;
    }
    match record.state {
        // an `idle` scrape is not turn truth for a native harness: its TUI keeps repainting after a turn ends
        // and can read idle mid-tool-call, so only a settled transcript counts as finished. Codex also
        // supplies an authoritative native turn close; non-turn harnesses keep the plain read.
        State::Idle if !record.harness.has_conversation_turns() => WorkerStatus::Idle,
        State::Idle if worker_turn_settled(&record) => WorkerStatus::Idle,
        State::Idle => WorkerStatus::Working,
        _ => WorkerStatus::Working,
    }
}

/// Codex must close its latest native turn before idle can mean finished; other conversational
/// harnesses keep the reply/tool predicate. read only on the idle path.
fn worker_turn_settled(record: &session::SessionRecord) -> bool {
    let Ok(events) = crate::events::read_all(&record.events_path) else {
        return false;
    };
    if events.is_empty() {
        return false;
    }
    let turns = crate::turns::build_turns(&events);
    if record.harness == crate::harness::Harness::Codex
        && !turns
            .iter()
            .filter(|turn| turn.started_ms.is_some())
            .max_by_key(|turn| turn.started_ms)
            .is_some_and(|turn| turn.native_turn_id.is_some() && turn.status.is_some())
    {
        return false;
    }
    crate::turns::last_activity_is_reply(&turns) && !crate::turns::has_open_tool_call(&turns)
}

fn read_if_present(path: &Path) -> Result<Option<String>, String> {
    match fs::metadata(path) {
        Ok(m) if m.len() > 0 => {
            if m.len() > MAX_WORKER_OUTPUT_BYTES {
                return Err(format!(
                    "worker output exceeds {} bytes",
                    MAX_WORKER_OUTPUT_BYTES
                ));
            }
            restrict_output_permissions(path);
            let file = fs::File::open(path).map_err(|error| error.to_string())?;
            let mut bytes = Vec::with_capacity(m.len() as usize);
            file.take(MAX_WORKER_OUTPUT_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| error.to_string())?;
            if bytes.len() as u64 > MAX_WORKER_OUTPUT_BYTES {
                return Err(format!(
                    "worker output exceeds {} bytes",
                    MAX_WORKER_OUTPUT_BYTES
                ));
            }
            String::from_utf8(bytes)
                .map(Some)
                .map_err(|error| format!("worker output is not UTF-8: {error}"))
        }
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn restrict_output_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// why a worker stopped producing, carried across polls so the grace window reports the reason last
/// observed.
#[derive(Clone, Copy)]
enum Stall {
    Question,
    TurnEnded,
    Gone,
}

async fn await_output(worker_id: &str, path: &Path, timeout: Duration) -> Result<String, String> {
    let start = Instant::now();
    let mut last_size: u64 = 0;
    let mut last_change = Instant::now();
    // how long the worker has stopped producing, and why: a small grace lets the file appear (worker
    // writes, then its turn ends) before we give up.
    let mut stalled_since: Option<(Instant, Stall)> = None;
    // a freshly spawned harness sits idle at its prompt while it boots, which is not turn completion:
    // treat idle as finished only once the worker has been seen running.
    let mut worked = false;
    loop {
        if start.elapsed() > timeout {
            return Err(format!(
                "agent {worker_id} timed out after {}s without writing output",
                timeout.as_secs()
            ));
        }

        if let Ok(m) = fs::metadata(path)
            && m.len() > 0
        {
            let size = m.len();
            if size > MAX_WORKER_OUTPUT_BYTES {
                return Err(format!(
                    "agent {worker_id} output exceeds {} bytes",
                    MAX_WORKER_OUTPUT_BYTES
                ));
            }
            if size != last_size {
                last_size = size;
                last_change = Instant::now();
                stalled_since = None;
            } else if last_change.elapsed() >= Duration::from_millis(OUTPUT_STABLE_MS) {
                return read_if_present(path)?.ok_or_else(|| {
                    format!("agent {worker_id} output disappeared before it was collected")
                });
            }
            tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
            continue;
        }

        let wid = worker_id.to_string();
        let status = tokio::task::spawn_blocking(move || sample_worker(&wid))
            .await
            .unwrap_or(WorkerStatus::Working);
        let stall = match status {
            WorkerStatus::Working => {
                worked = true;
                None
            }
            WorkerStatus::Dead => {
                if let Some(out) = read_if_present(path)? {
                    return Ok(out);
                }
                // a dead read before the worker ever ran is a failed start and stays immediate. past that, dead is
                // one more single-poll scrape that can flip under load, so it holds the same grace as the other stalls.
                if !worked {
                    return Err(format!("agent {worker_id} ended without writing output"));
                }
                Some(Stall::Gone)
            }
            WorkerStatus::Blocked => Some(Stall::Question),
            WorkerStatus::Idle if !worked => None,
            WorkerStatus::Idle => Some(Stall::TurnEnded),
        };
        // both stalls mean "stopped producing" and are read off a terminal-scrape heuristic that can flip for
        // one poll while the worker is mid-tool-call, so neither ends the wait on one sample: hold the same
        // grace, then report whichever was seen last.
        match (stall, stalled_since) {
            (None, _) => stalled_since = None,
            (Some(stall), None) => stalled_since = Some((Instant::now(), stall)),
            (Some(stall), Some((since, _))) => {
                if since.elapsed() >= Duration::from_millis(IDLE_GRACE_MS) {
                    if let Some(out) = read_if_present(path)? {
                        return Ok(out);
                    }
                    return Err(match stall {
                        Stall::Question => format!(
                            "agent {worker_id} is blocked asking a question; workflow tasks must complete without prompting for input"
                        ),
                        Stall::TurnEnded => format!(
                            "agent {worker_id} finished its turn without writing output to {}",
                            path.display()
                        ),
                        Stall::Gone => format!("agent {worker_id} ended without writing output"),
                    });
                }
                stalled_since = Some((since, stall));
            }
        }
        tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
    }
}

fn new_run_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "wr-{}-{}-{}",
        crate::session::now_ms(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// stop marker: presence in a run dir means "end this run, spawn nothing more". written by
/// `tm stop <run>` from any process; the engine winds down to Canceled and workers
/// refuse to boot past it. a file, not a socket call, so a CLI can stop a daemon-hosted run and vice
/// versa. content is best-effort JSON (`{"by": <actor>, "at_ms": <t>}`).
pub(crate) const WORKFLOW_STOP_MARKER: &str = "stop-requested";

fn stop_requested(run_dir: &Path) -> bool {
    run_dir.join(WORKFLOW_STOP_MARKER).exists()
}

/// watch for the stop marker, returning once it appears. races the script future so a stop unwinds the
/// whole run even if the script would catch a per-call error and keep spawning.
async fn stop_watcher(run_dir: PathBuf) {
    loop {
        if stop_requested(&run_dir) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// locate every run dir for `run_id` by sweeping all scopes for `workflow-runs/<run_id>/state.json`,
/// which is authoritative since the id is unique. reads only, and never reads session records:
/// narrowing scopes through the archive first cost a full archive scan to save a few thousand stats.
fn find_workflow_run_dirs(run_id: &str) -> Result<Vec<PathBuf>> {
    crate::paths::validate_session_id(run_id)?;
    let mut dirs = Vec::new();
    let scopes_root = crate::paths::state_dir().map(|dir| dir.join("scopes"));
    if let Ok(root) = scopes_root
        && let Ok(entries) = std::fs::read_dir(&root)
    {
        for entry in entries.flatten() {
            let dir = entry.path().join("workflow-runs").join(run_id);
            if dir.join("state.json").is_file() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    if dirs.is_empty() {
        anyhow::bail!("no such workflow run `{run_id}`");
    }
    dirs.sort();
    Ok(dirs)
}

pub(crate) fn workflow_run_exists(run_id: &str) -> bool {
    find_workflow_run_dirs(run_id)
        .map(|dirs| !dirs.is_empty())
        .unwrap_or(false)
}

/// flip a Queued/Running run record to Canceled (atomic write), returning the previous status when
/// the run was already terminal. a live engine converges to the same status, so both writers agree.
fn cancel_run_state(dir: &Path) -> Result<Option<WorkflowRunStatus>> {
    let path = dir.join("state.json");
    let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let mut record: WorkflowRunRecord =
        serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
    if matches!(
        record.status,
        WorkflowRunStatus::Succeeded | WorkflowRunStatus::Failed | WorkflowRunStatus::Canceled
    ) {
        return Ok(Some(record.status));
    }
    record.status = WorkflowRunStatus::Canceled;
    record.finished_at_ms = Some(crate::session::now_ms());
    write_private_json(&path, &record)?;
    let stop = std::fs::read(dir.join(WORKFLOW_STOP_MARKER))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let _ = append_run_event(
        dir,
        serde_json::json!({
            "ts_ms": record.finished_at_ms,
            "status": "canceled",
            "stop": stop,
        }),
    );
    Ok(None)
}

/// signal a workflow run to end: write the stop marker (no future spawns) and flip Queued/Running
/// state to Canceled for engines already gone. worker stops flow through the normal stop path,
/// signaled first so the engine cannot respawn during the reap.
pub fn signal_workflow_run(run_id: &str) -> Result<()> {
    let dirs = find_workflow_run_dirs(run_id)?;
    let actor = crate::events::ActionActor::current_or_local();
    let marker = serde_json::json!({
        "by": serde_json::to_value(&actor).unwrap_or(serde_json::Value::Null),
        "at_ms": crate::session::now_ms(),
    });
    let marker_bytes = serde_json::to_vec(&marker).unwrap_or_else(|_| b"{}".to_vec());
    for dir in &dirs {
        if let Err(error) = std::fs::write(dir.join(WORKFLOW_STOP_MARKER), &marker_bytes) {
            anyhow::bail!(
                "cannot stop workflow run `{run_id}`: write {}: {error:#}",
                dir.join(WORKFLOW_STOP_MARKER).display()
            );
        }
        let _ = cancel_run_state(dir);
    }
    Ok(())
}

/// the stopped workflow run this process was spawned into, if any. workers check this at boot and
/// refuse to start past a stop, so an in-flight spawn cannot come up as an orphan. fail-open: unreadable
/// state boots normally rather than stranding a session.
pub(crate) fn stopped_run_id_from_env() -> Option<String> {
    let workflow = std::env::var(crate::session::WORKFLOW_ENV).unwrap_or_default();
    if workflow.trim().is_empty() {
        return None;
    }
    let run_id = serde_json::from_str::<crate::session::SessionWorkflow>(&workflow)
        .map(|workflow| workflow.run_id)
        .unwrap_or_default();
    if run_id.is_empty() {
        return None;
    }
    find_workflow_run_dirs(&run_id)
        .ok()
        .filter(|dirs| dirs.iter().any(|dir| stop_requested(dir)))
        .map(|_| run_id)
}

fn workflow_run_dir(scope: &str, run_id: &str) -> Result<PathBuf> {
    crate::paths::validate_session_id(run_id)?;
    let dir = crate::paths::scope_workflow_runs_dir(scope)?.join(run_id);
    std::fs::create_dir(&dir)
        .with_context(|| format!("create workflow run directory {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

fn write_private_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(value)?;
    std::fs::write(&temp, bytes).with_context(|| format!("write {}", temp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&temp, path)
        .with_context(|| format!("promote workflow state to {}", path.display()))
}

fn append_run_event(run_dir: &Path, event: serde_json::Value) -> Result<()> {
    let path = run_dir.join("events.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let mut line = serde_json::to_vec(&event)?;
    line.push(b'\n');
    file.write_all(&line)?;
    Ok(())
}

fn git_text(cwd: &Path, args: &[&str], index: Option<&Path>) -> Result<String> {
    let output = crate::recovery::git_checked(cwd, args, index)?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn path_content_hash(repo: &Path, path: &str) -> Result<String> {
    let absolute = repo.join(path);
    let metadata = match std::fs::symlink_metadata(&absolute) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok("deleted".to_string());
        }
        Err(error) => return Err(error).with_context(|| format!("stat {}", absolute.display())),
    };
    let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    if metadata.file_type().is_symlink() {
        digest.update(b"symlink\0");
        digest.update(std::fs::read_link(&absolute)?.to_string_lossy().as_bytes());
    } else if metadata.is_file() {
        digest.update(b"file\0");
        digest.update(&std::fs::read(&absolute)?);
    } else {
        anyhow::bail!("workflow candidate is not a file: {path}");
    }
    Ok(crate::crypto::hex(digest.finish().as_ref()))
}

fn resolve_workflow_path(cwd: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn build_invocation(
    run_id: &str,
    workflow: &crate::config_engine::Sourced<crate::config_engine::WorkflowRecord>,
    definition_revision: &str,
    source: &crate::session::SessionRecord,
    cwd: Option<&Path>,
    composer_text: Option<String>,
    args: BTreeMap<String, String>,
) -> Result<WorkflowInvocation> {
    if composer_text
        .as_ref()
        .is_some_and(|text| text.len() > 32 * 1024)
    {
        anyhow::bail!("workflow composer text exceeds 32 KiB");
    }
    // a run acts on the repository it was started from; a session works across
    // repositories, so where it started decides only a run with no cwd (a hook)
    let repo = cwd
        .and_then(crate::git::toplevel)
        .or_else(|| crate::git::toplevel(Path::new(&source.cwd)))
        .with_context(|| match cwd {
            Some(cwd) => format!("{} is not in a Git repository", cwd.display()),
            None => format!(
                "source session cwd {} is not in a Git repository",
                source.cwd
            ),
        })?;
    let head = crate::git::head(&repo).context("source worktree has no HEAD")?;
    let events = crate::events::read_all(&source.events_path).unwrap_or_default();
    let owned = crate::attribution::session_changed_paths(&events, &repo);
    let dirty = crate::turns::build_working_tree_change_set_for_path("workflow", &repo)?
        .files
        .into_iter()
        .map(|file| file.path)
        .collect::<std::collections::BTreeSet<_>>();
    let candidate_paths = owned.intersection(&dirty).cloned().collect::<Vec<_>>();

    let live = crate::session::list_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    let mut colliding_paths = std::collections::BTreeSet::new();
    for other in live {
        if other.id == source.id {
            continue;
        }
        let Some(other_repo) = crate::git::toplevel(Path::new(&other.cwd)) else {
            continue;
        };
        if other_repo != repo {
            continue;
        }
        let other_events = crate::events::read_all(&other.events_path).unwrap_or_default();
        for path in crate::attribution::session_changed_paths(&other_events, &repo) {
            if candidate_paths.binary_search(&path).is_ok() {
                colliding_paths.insert(path);
            }
        }
    }
    let path_content_hashes = candidate_paths
        .iter()
        .map(|path| Ok((path.clone(), path_content_hash(&repo, path)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let payload = crate::commands::handoff::build_payload(
        &source.id,
        workflow.value.definition.context.recent_output_lines,
        false,
    )?;
    let invocation = WorkflowInvocation {
        event: None,
        run: WorkflowInvocationRun {
            id: run_id.to_string(),
            definition_id: workflow.qualified_id.clone(),
            definition_revision: definition_revision.to_string(),
        },
        source: WorkflowInvocationSource {
            session_id: source.id.clone(),
            slug: source.slug.clone(),
            machine_id: source.machine_id.clone(),
            project_id: source.project_id.clone(),
            worktree_id: source.worktree_id.clone(),
            cwd: repo.to_string_lossy().into_owned(),
            summary: WorkflowInvocationSummary {
                headline: payload.summary_headline,
                body: payload.summary_body,
            },
            recent_output_lines: payload.tail,
            history_truncated: payload.pty_retained_start_offset > 0,
            composer_text: (workflow.value.definition.context.composer_text == "optional")
                .then_some(composer_text)
                .flatten(),
            git: WorkflowInvocationGit {
                head,
                candidate_paths,
                path_content_hashes,
                colliding_paths: colliding_paths.into_iter().collect(),
            },
        },
        args,
    };
    if serde_json::to_vec(&invocation)?.len() > 256 * 1024 {
        anyhow::bail!("workflow invocation exceeds 256 KiB");
    }
    Ok(invocation)
}

fn build_standalone_invocation(
    run_id: &str,
    workflow: &crate::config_engine::Sourced<crate::config_engine::WorkflowRecord>,
    cwd: Option<&Path>,
    args: BTreeMap<String, String>,
) -> Result<WorkflowInvocation> {
    let effective_cwd = cwd
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"));
    let (head, candidate_paths, path_content_hashes, colliding_paths) =
        if let Some(repo) = crate::git::toplevel(&effective_cwd) {
            let head = crate::git::head(&repo).unwrap_or_default();
            (head, Vec::new(), BTreeMap::new(), Vec::new())
        } else {
            (String::new(), Vec::new(), BTreeMap::new(), Vec::new())
        };

    let invocation = WorkflowInvocation {
        event: None,
        run: WorkflowInvocationRun {
            id: run_id.to_string(),
            definition_id: workflow.qualified_id.clone(),
            definition_revision: workflow.value.definition_revision.clone(),
        },
        source: WorkflowInvocationSource {
            session_id: "standalone".to_string(),
            slug: None,
            machine_id: None,
            project_id: None,
            worktree_id: None,
            cwd: effective_cwd.to_string_lossy().into_owned(),
            summary: WorkflowInvocationSummary {
                headline: None,
                body: None,
            },
            recent_output_lines: Vec::new(),
            history_truncated: false,
            composer_text: None,
            git: WorkflowInvocationGit {
                head,
                candidate_paths,
                path_content_hashes,
                colliding_paths,
            },
        },
        args,
    };
    if serde_json::to_vec(&invocation)?.len() > 256 * 1024 {
        anyhow::bail!("workflow invocation exceeds 256 KiB");
    }
    Ok(invocation)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GitCommitPlan {
    source_session_id: String,
    expected_head: String,
    expected_path_hashes: BTreeMap<String, String>,
    paths: Vec<String>,
    message: String,
    verification: String,
}

struct WorkflowGitLock {
    _file: std::fs::File,
}

fn acquire_workflow_lock(path: &Path, busy_message: &str) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("open workflow lock {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            anyhow::bail!("{busy_message}");
        }
    }
    Ok(file)
}

impl WorkflowGitLock {
    fn acquire(repo: &Path) -> Result<Self> {
        let common = git_text(repo, &["rev-parse", "--git-common-dir"], None)?;
        let common = PathBuf::from(common);
        let common = if common.is_absolute() {
            common
        } else {
            repo.join(common)
        };
        let path = common.join("team-machine-workflow-commit.lock");
        let file = acquire_workflow_lock(
            &path,
            "another Team Machine workflow is committing in this repository",
        )?;
        Ok(Self { _file: file })
    }
}

impl Drop for WorkflowGitLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let _ = unsafe { libc::flock(self._file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

fn live_collisions(
    source: &crate::session::SessionRecord,
    repo: &Path,
    selected: &std::collections::BTreeSet<String>,
) -> Result<Vec<String>> {
    let live = crate::session::list_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    let mut collisions = std::collections::BTreeSet::new();
    for other in live {
        if other.id == source.id {
            continue;
        }
        let Some(other_repo) = crate::git::toplevel(Path::new(&other.cwd)) else {
            continue;
        };
        if other_repo != repo {
            continue;
        }
        let events = crate::events::read_all(&other.events_path).unwrap_or_default();
        for path in crate::attribution::session_changed_paths(&events, repo) {
            if selected.contains(&path) {
                collisions.insert(path);
            }
        }
    }
    Ok(collisions.into_iter().collect())
}

fn guarded_git_commit(engine: &Engine, raw_plan: &str) -> Result<serde_json::Value> {
    if !engine.host_calls.contains("git.commit") {
        anyhow::bail!("workflow did not declare the `git.commit` host call");
    }
    let plan: GitCommitPlan = serde_json::from_str(raw_plan).context("decode commit plan")?;
    if plan.source_session_id != engine.invocation.source.session_id {
        anyhow::bail!("commit plan source session does not match the workflow invocation");
    }
    if plan.expected_head != engine.invocation.source.git.head {
        anyhow::bail!("commit plan HEAD does not match the workflow invocation");
    }
    let source = crate::session::load_record(&engine.invocation.source.session_id)?;
    if !crate::session::is_record_live(&source) {
        anyhow::bail!("source session ended before the workflow could commit");
    }
    if source.state != crate::state::State::Idle || source.awaiting_answer {
        anyhow::bail!("source session must be idle before a workflow can commit its work");
    }
    let repo = crate::git::toplevel(Path::new(&source.cwd))
        .context("source session cwd is no longer in a Git repository")?;
    if repo != Path::new(&engine.invocation.source.cwd) {
        anyhow::bail!("source session repository changed during the workflow");
    }
    let mut paths = plan.paths;
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        anyhow::bail!("commit plan selected no paths");
    }
    let candidates = engine
        .invocation
        .source
        .git
        .candidate_paths
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    for path in &paths {
        if !candidates.contains(path) {
            anyhow::bail!("commit plan selected path outside the source session: {path}");
        }
        let expected = engine
            .invocation
            .source
            .git
            .path_content_hashes
            .get(path)
            .context("candidate path has no captured content hash")?;
        if plan.expected_path_hashes.get(path) != Some(expected) {
            anyhow::bail!("commit plan content hash does not match the invocation for {path}");
        }
        let current = path_content_hash(&repo, path)?;
        if &current != expected {
            anyhow::bail!("source path changed while the workflow was running: {path}");
        }
    }
    let selected = paths
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let collisions = live_collisions(&source, &repo, &selected)?;
    if !collisions.is_empty() {
        anyhow::bail!(
            "selected paths are also owned by another live session: {}",
            collisions.join(", ")
        );
    }

    let message = plan.message.trim();
    let subject = message.lines().next().unwrap_or_default();
    let conventional = regex::Regex::new(r"^[a-z][a-z0-9-]*(\([a-z0-9._/-]+\))?!?: .+")?;
    if !conventional.is_match(subject) {
        anyhow::bail!("commit subject is not Conventional Commits format: {subject}");
    }
    if message.contains("Team-Machine-Session:") || message.contains("Team-Machine-Workflow-Run:") {
        anyhow::bail!("commit plan must not supply Team Machine trailers");
    }
    let verification = plan.verification.trim();
    let mut commit_message = message.to_string();
    if !verification.is_empty() {
        commit_message.push_str("\n\nVerification: ");
        commit_message.push_str(verification);
    }
    commit_message.push_str(&format!(
        "\n\nTeam-Machine-Session: {}\nTeam-Machine-Workflow-Run: {}",
        source.id, engine.invocation.run.id
    ));

    let _lock = WorkflowGitLock::acquire(&repo)?;
    let current_head = crate::git::head(&repo).context("source worktree lost HEAD")?;
    if current_head != engine.invocation.source.git.head {
        anyhow::bail!("repository HEAD changed while the workflow was running");
    }
    for path in &paths {
        let current = path_content_hash(&repo, path)?;
        if Some(&current) != engine.invocation.source.git.path_content_hashes.get(path) {
            anyhow::bail!("source path changed before the commit transaction: {path}");
        }
    }

    let commit = commit_selected_paths(
        &repo,
        &engine.invocation.source.git.head,
        &paths,
        &commit_message,
    )?;
    engine.commit_shas.lock().unwrap().push(commit.clone());
    Ok(json!({
        "status": "committed",
        "sha": commit,
        "message": subject,
        "paths": paths,
        "verification": verification,
    }))
}

fn commit_selected_paths(
    repo: &Path,
    expected_head: &str,
    paths: &[String],
    commit_message: &str,
) -> Result<String> {
    let temp = crate::recovery::TemporaryGitIndex::create("workflow")?;
    let index_path = temp.index_path();
    crate::recovery::git_checked(repo, &["read-tree", expected_head], Some(&index_path))?;
    let expected_index_entries = paths
        .iter()
        .map(|path| {
            let output = crate::recovery::git_checked(
                repo,
                &["ls-files", "--stage", "-z", "--", path],
                Some(&index_path),
            )?;
            Ok((path.clone(), output.stdout))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let mut add_args = vec!["add", "-A", "--"];
    add_args.extend(paths.iter().map(String::as_str));
    crate::recovery::git_checked(repo, &add_args, Some(&index_path))?;
    let tree = git_text(repo, &["write-tree"], Some(&index_path))?;
    let expected_tree = format!("{expected_head}^{{tree}}");
    let parent_tree = git_text(repo, &["rev-parse", &expected_tree], None)?;
    if tree == parent_tree {
        anyhow::bail!("selected paths produce no commit");
    }
    let commit = git_text(
        repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            expected_head,
            "-m",
            commit_message,
        ],
        None,
    )?;
    let branch = git_text(repo, &["symbolic-ref", "-q", "HEAD"], None)
        .context("workflow commit requires a branch checkout")?;
    crate::recovery::git_checked(repo, &["update-ref", &branch, &commit, expected_head], None)?;

    for path in paths {
        let current =
            crate::recovery::git_checked(repo, &["ls-files", "--stage", "-z", "--", path], None)?;
        if current.stdout != expected_index_entries[path] {
            continue;
        }
        let committed = crate::recovery::git_checked(
            repo,
            &["ls-files", "--stage", "-z", "--", path],
            Some(&index_path),
        )?;
        if committed.stdout.is_empty() {
            crate::recovery::git_checked(repo, &["update-index", "--remove", "--", path], None)?;
            continue;
        }
        let entry = String::from_utf8(committed.stdout)
            .with_context(|| format!("decode committed index entry for {path}"))?;
        let metadata = entry
            .split_once('\t')
            .map(|(metadata, _)| metadata)
            .context("committed index entry is missing its path separator")?;
        let mut fields = metadata.split_whitespace();
        let mode = fields
            .next()
            .context("committed index entry is missing its mode")?;
        let object = fields
            .next()
            .context("committed index entry is missing its object id")?;
        if fields.next() != Some("0") || fields.next().is_some() {
            anyhow::bail!("committed index entry has an unexpected stage for {path}");
        }
        crate::recovery::git_checked(
            repo,
            &["update-index", "--add", "--cacheinfo", mode, object, path],
            None,
        )?;
    }
    Ok(commit)
}

pub fn run(request: WorkflowRequest) -> Result<i32> {
    match request {
        WorkflowRequest::Run {
            cwd,
            workflow,
            source_session,
            composer_text,
            set,
            json,
        } => {
            let record = run_configured_workflow(
                cwd,
                &workflow,
                source_session.as_deref(),
                composer_text,
                set,
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&record)?);
            } else if record.status == WorkflowRunStatus::Succeeded {
                println!("[workflow] {} complete", record.run_id);
                if let Some(result) = &record.result {
                    println!("{}", serde_json::to_string_pretty(result)?);
                }
            } else {
                eprintln!(
                    "[workflow] {} failed: {}",
                    record.run_id,
                    record.error.as_deref().unwrap_or("unknown error")
                );
            }
            Ok(i32::from(record.status != WorkflowRunStatus::Succeeded))
        }
    }
}

pub fn run_configured_workflow(
    cwd: Option<PathBuf>,
    workflow_name: &str,
    source_session: Option<&str>,
    composer_text: Option<String>,
    set: Vec<(String, String)>,
) -> Result<WorkflowRunRecord> {
    execute_prepared_workflow(prepare_configured_workflow(
        cwd,
        workflow_name,
        None,
        source_session,
        composer_text,
        set.into_iter().collect(),
        None,
    )?)
}

pub fn run_scheduled_workflow(
    workflow_name: &str,
    cwd: Option<PathBuf>,
) -> Result<WorkflowRunRecord> {
    execute_prepared_workflow(prepare_configured_workflow(
        cwd,
        workflow_name,
        None,
        None,
        None,
        BTreeMap::new(),
        None,
    )?)
}

pub(crate) fn run_hook_workflow(
    cwd: PathBuf,
    workflow_name: &str,
    event: crate::hooks::HookEnvelope,
    timeout: Duration,
) -> Result<WorkflowRunRecord> {
    execute_prepared_workflow(prepare_configured_workflow(
        Some(cwd),
        workflow_name,
        None,
        None,
        None,
        BTreeMap::new(),
        Some((event, timeout)),
    )?)
}

pub fn start_configured_workflow(request: WorkflowRunStartRequest) -> Result<WorkflowRunRecord> {
    let prepared = prepare_configured_workflow(
        None,
        &request.workflow_id,
        Some(&request.definition_revision),
        Some(&request.source_session_id),
        request.composer_text,
        request.args,
        None,
    )?;
    let queued = prepared.record.clone();
    std::thread::Builder::new()
        .name(format!("workflow-{}", queued.run_id))
        .spawn(move || {
            if let Err(error) = execute_prepared_workflow(prepared) {
                crate::tm_eprintln!("workflow runtime failed: {error:#}");
            }
        })
        .context("spawn workflow runtime")?;
    Ok(queued)
}

pub fn load_workflow_run(source_session_id: &str, run_id: &str) -> Result<WorkflowRunRecord> {
    crate::paths::validate_session_id(run_id)?;
    let source = crate::session::load_record(source_session_id)?;
    let path = crate::paths::scope_workflow_runs_dir(&source.scope)?
        .join(run_id)
        .join("state.json");
    let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let record: WorkflowRunRecord =
        serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
    if record.source_session_id != source.id {
        anyhow::bail!(
            "workflow run does not belong to source session {}",
            source.id
        );
    }
    Ok(record)
}

struct PreparedWorkflowRun {
    timeout: Duration,
    workflow: crate::config_engine::Sourced<crate::config_engine::WorkflowRecord>,
    engine: Arc<Engine>,
    run_dir: PathBuf,
    record: WorkflowRunRecord,
    _exclusive: Option<WorkflowExclusiveLock>,
}

struct WorkflowExclusiveLock {
    _file: std::fs::File,
}

impl WorkflowExclusiveLock {
    fn acquire(source: &crate::session::SessionRecord, repo: &Path) -> Result<Self> {
        let identity = source
            .worktree_id
            .as_deref()
            .unwrap_or_else(|| repo.to_str().unwrap_or("worktree"));
        let digest = crate::crypto::sha256_hex(identity.as_bytes());
        let path = crate::paths::scope_workflow_runs_dir(&source.scope)?
            .join(format!("worktree-{digest}.lock"));
        let file = acquire_workflow_lock(
            &path,
            "another workflow is already running for this worktree",
        )?;
        Ok(Self { _file: file })
    }
}

impl Drop for WorkflowExclusiveLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let _ = unsafe { libc::flock(self._file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

fn prepare_configured_workflow(
    cwd: Option<PathBuf>,
    workflow_name: &str,
    expected_revision: Option<&str>,
    source_session: Option<&str>,
    composer_text: Option<String>,
    args: BTreeMap<String, String>,
    hook: Option<(crate::hooks::HookEnvelope, Duration)>,
) -> Result<PreparedWorkflowRun> {
    let source_ref = if let Some((event, _)) = &hook {
        event.session.as_ref().map(|session| session.id.clone())
    } else {
        source_session
            .map(str::to_string)
            .or_else(authorization::current_session)
    };
    let source = match source_ref {
        Some(ref_name) => {
            let source_id = crate::session::resolve_id(&ref_name)?;
            Some(crate::session::load_record(&source_id)?)
        }
        None => None,
    };
    let config_cwd = cwd
        .clone()
        .or_else(|| source.as_ref().map(|s| PathBuf::from(&s.cwd)))
        .or_else(|| std::env::current_dir().ok());
    let snapshot = match &config_cwd {
        Some(path) => crate::config_engine::runtime_snapshot(path)?,
        None => crate::config_engine::runtime_global_snapshot()?,
    };
    let workflow = snapshot
        .resolve_workflow(workflow_name)
        .cloned()
        .with_context(|| format!("workflow `{workflow_name}` is not configured"))?;
    if expected_revision.is_some_and(|revision| revision != workflow.value.definition_revision) {
        anyhow::bail!("workflow definition changed; refresh the menu and try again");
    }
    crate::config_engine::validate_workflow_argument_values(
        workflow.value.definition.arguments.as_ref(),
        &args,
    )?;
    let run_id = new_run_id();
    let (mut invocation, exclusive, source_session_id, project_id, machine_id, scope, parent_id) =
        match source {
            Some(source) => {
                let invocation = build_invocation(
                    &run_id,
                    &workflow,
                    &workflow.value.definition_revision,
                    &source,
                    cwd.as_deref(),
                    composer_text,
                    args,
                )?;
                let repo = PathBuf::from(&invocation.source.cwd);
                let exclusive = if workflow.value.definition.limits.exclusive == "none" {
                    None
                } else {
                    Some(WorkflowExclusiveLock::acquire(&source, &repo)?)
                };
                (
                    invocation,
                    exclusive,
                    source.id.clone(),
                    source.project_id.clone(),
                    source.machine_id.clone(),
                    source.scope.clone(),
                    Some(source.id.clone()),
                )
            }
            None => {
                if workflow.value.definition.context.session == "required" {
                    anyhow::bail!("workflow `{workflow_name}` requires a source session");
                }
                let invocation =
                    build_standalone_invocation(&run_id, &workflow, cwd.as_deref(), args)?;
                let exclusive = if workflow.value.definition.limits.exclusive == "none" {
                    None
                } else {
                    let repo = PathBuf::from(&invocation.source.cwd);
                    let digest = crate::crypto::sha256_hex(repo.to_string_lossy().as_bytes());
                    let lock_path = crate::paths::scope_workflow_runs_dir("global")?
                        .join(format!("worktree-{digest}.lock"));
                    let file = acquire_workflow_lock(
                        &lock_path,
                        "another workflow is already running for this worktree",
                    )?;
                    Some(WorkflowExclusiveLock { _file: file })
                };
                (
                    invocation,
                    exclusive,
                    "standalone".to_string(),
                    None,
                    None,
                    "global".to_string(),
                    None,
                )
            }
        };
    let workflow_timeout = Duration::from_secs(workflow.value.definition.limits.timeout_seconds);
    let timeout = if let Some((event, timeout)) = hook {
        invocation.event = Some(event);
        workflow_timeout.min(timeout)
    } else {
        workflow_timeout
    };
    let run_dir = workflow_run_dir(&scope, &run_id)?;
    write_private_json(&run_dir.join("invocation.json"), &invocation)?;

    let started_at_ms = crate::session::now_ms();
    let record = WorkflowRunRecord {
        run_id: run_id.clone(),
        workflow_id: workflow.qualified_id.clone(),
        definition_revision: workflow.value.definition_revision.clone(),
        source_session_id: source_session_id.clone(),
        project_id,
        machine_id,
        status: WorkflowRunStatus::Queued,
        started_at_ms,
        finished_at_ms: None,
        latest_progress: None,
        worker_session_ids: Vec::new(),
        result: None,
        error: None,
        commit_shas: Vec::new(),
    };
    write_private_json(&run_dir.join("state.json"), &record)?;
    append_run_event(
        &run_dir,
        json!({ "ts_ms": started_at_ms, "status": "queued" }),
    )?;

    let selector = workflow.value.definition.allowed_worker_selectors.first();
    let engine = Arc::new(Engine {
        sem: tokio::sync::Semaphore::new(
            workflow
                .value
                .definition
                .limits
                .max_concurrent_agents
                .max(1),
        ),
        out_dir: run_dir.join("workers"),
        default_cwd: PathBuf::from(&invocation.source.cwd),
        parent_id,
        workflow: crate::session::SessionWorkflow {
            run_id: run_id.clone(),
            workflow_id: workflow.qualified_id.clone(),
            title: workflow.value.definition.title.clone(),
            owner_session_id: if source_session_id == "standalone" {
                None
            } else {
                Some(source_session_id)
            },
        },
        default_agent: selector.and_then(|selector| selector.agent.clone()),
        default_who: selector
            .map(|selector| selector.who.clone())
            .unwrap_or_default(),
        default_permissions: selector.and_then(|selector| selector.permissions.clone()),
        default_runner: None,
        default_group: selector.and_then(|selector| selector.group.clone()),
        default_options: BTreeMap::new(),
        allowed_worker_selectors: workflow.value.definition.allowed_worker_selectors.clone(),
        max_total_agents: workflow.value.definition.limits.max_total_agents as u64,
        host_calls: workflow
            .value
            .definition
            .host_calls
            .iter()
            .cloned()
            .collect(),
        invocation,
        run_dir: run_dir.clone(),
        counter: AtomicU64::new(0),
        workers: Mutex::new(Vec::new()),
        worker_history: Mutex::new(Vec::new()),
        commit_shas: Mutex::new(Vec::new()),
        latest_progress: Mutex::new(None),
        spawn_lock: tokio::sync::Mutex::new(()),
    });

    Ok(PreparedWorkflowRun {
        timeout,
        workflow,
        engine,
        run_dir,
        record,
        _exclusive: exclusive,
    })
}

fn execute_prepared_workflow(prepared: PreparedWorkflowRun) -> Result<WorkflowRunRecord> {
    let PreparedWorkflowRun {
        timeout,
        workflow,
        engine,
        run_dir,
        mut record,
        _exclusive,
    } = prepared;

    enum RunOutcome {
        Completed(Result<serde_json::Value>),
        Stopped,
    }
    let outcome = (|| -> Result<RunOutcome> {
        if stop_requested(&run_dir) {
            return Ok(RunOutcome::Stopped);
        }
        record.status = WorkflowRunStatus::Running;
        write_private_json(&run_dir.join("state.json"), &record)?;
        append_run_event(
            &run_dir,
            json!({ "ts_ms": crate::session::now_ms(), "status": "running" }),
        )?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("building workflow tokio runtime")?;
        let deadline = Instant::now() + timeout;
        Ok(runtime.block_on(async {
            tokio::select! {
                _ = stop_watcher(run_dir.clone()) => RunOutcome::Stopped,
                result = tokio::time::timeout(
                    timeout,
                    run_bun(&workflow.value.module, engine.clone()),
                ) => match result {
                    Ok(inner) if Instant::now() < deadline => RunOutcome::Completed(inner),
                    _ => RunOutcome::Completed(Err(anyhow!(
                        "workflow timed out after {} ms",
                        timeout.as_millis()
                    ))),
                },
            }
        }))
    })();
    let outcome = outcome.unwrap_or_else(|error| RunOutcome::Completed(Err(error)));
    // fence the run before the sweep for every outcome: a launch that outlived a timed-out agent() is
    // untracked, so it must refuse to boot past this marker rather than appear after the sweep.
    if !stop_requested(&run_dir) {
        let _ = std::fs::write(run_dir.join(WORKFLOW_STOP_MARKER), b"{}");
    }
    engine.stop_all();
    // authoritative sweep: a stop can land mid-spawn after the worker exists but before the engine
    // registered it, so teardown stops by run id, not just the tracked set.
    stop_run_workers_best_effort(&record.run_id);

    record.worker_session_ids = engine.worker_ids();
    record.commit_shas = engine.committed_shas();
    record.latest_progress = engine.latest_progress.lock().unwrap().clone();
    record.finished_at_ms = Some(crate::session::now_ms());
    match outcome {
        RunOutcome::Completed(Ok(result)) => {
            record.status = WorkflowRunStatus::Succeeded;
            record.result = Some(result);
        }
        RunOutcome::Completed(Err(error)) => {
            record.status = WorkflowRunStatus::Failed;
            record.error = Some(format!("{error:#}"));
        }
        RunOutcome::Stopped => {
            record.status = WorkflowRunStatus::Canceled;
        }
    }
    write_private_json(&run_dir.join("state.json"), &record)?;
    append_run_event(
        &run_dir,
        json!({
            "ts_ms": record.finished_at_ms,
            "status": record.status.name(),
            "error": record.error,
            "commit_shas": record.commit_shas,
        }),
    )?;
    Ok(record)
}

/// stop every live session carrying `run_id`, tracked or not, for run teardown. live only: an
/// archived worker already exited, and the archived lookup reads every archived record on the machine.
fn stop_run_workers_best_effort(run_id: &str) {
    let workers = control_verbs::live_workers_for_workflow_run(run_id).unwrap_or_default();
    for worker in workers {
        let _ = control_verbs::stop(&worker.id);
    }
}

/// reap the worker of a spawn attempt that never produced a tracked id. the settled receipt already
/// refuses a late wrapper; a wrapper that registered first boots untracked, so stop it by launch
/// token. only waits briefly, and only while the receipt is pending: run teardown sweeps by run id anyway.
async fn reap_fenced_attempt_best_effort(launch_token: &str) {
    if stop_token_worker(launch_token) {
        return;
    }
    let pending = crate::launch_attempt::peek(launch_token)
        .ok()
        .flatten()
        .is_some_and(|attempt| attempt.is_pending());
    if !pending {
        return;
    }
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if stop_token_worker(launch_token) {
            return;
        }
    }
}

fn stop_token_worker(launch_token: &str) -> bool {
    let id = crate::session::find_live_by_launch_token(launch_token)
        .ok()
        .flatten()
        .map(|record| record.id);
    match id {
        Some(id) => {
            let _ = control_verbs::stop(&id);
            true
        }
        None => false,
    }
}

async fn workflow_shell(cmd: &str, cwd: &Path) -> std::io::Result<std::process::Output> {
    struct ShellGroup(Option<u32>);
    impl Drop for ShellGroup {
        fn drop(&mut self) {
            if let Some(pid) = self.0 {
                unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
            }
        }
    }

    use std::process::Stdio;
    let child = tokio::process::Command::new("sh")
        .args(["-c", cmd])
        .current_dir(cwd)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut group = ShellGroup(child.id());
    let output = child.wait_with_output().await?;
    group.0 = None;
    Ok(output)
}

async fn workflow_host_call(
    engine: Arc<Engine>,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let arg = |index: usize| {
        params
            .get(index)
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    };
    match method {
        "agent" => {
            let options = serde_json::from_value(params.get(1).cloned().unwrap_or(json!({})));
            match options {
                Ok(opts) => match engine.run_agent(arg(0), opts).await {
                    Ok(output) => json!({"ok": true, "output": output}),
                    Err(error) => json!({"ok": false, "error": error}),
                },
                Err(error) => {
                    json!({"ok": false, "error": format!("invalid agent() options: {error}")})
                }
            }
        }
        "sh" => {
            if !engine.host_calls.contains("shell") {
                return json!({"code": -1, "stderr": "workflow did not declare the `shell` host call"});
            }
            match workflow_shell(&arg(0), &engine.default_cwd).await {
                Ok(output) => {
                    json!({"code": output.status.code().unwrap_or(-1), "stdout": String::from_utf8_lossy(&output.stdout), "stderr": String::from_utf8_lossy(&output.stderr)})
                }
                Err(error) => json!({"code": -1, "stderr": error.to_string()}),
            }
        }
        "readFile" | "writeFile" => {
            let permission = if method == "readFile" {
                "file.read"
            } else {
                "file.write"
            };
            if !engine.host_calls.contains(permission) {
                return json!({"ok": false, "error": format!("workflow did not declare the `{permission}` host call")});
            }
            let path = resolve_workflow_path(&engine.default_cwd, &arg(0));
            let content = arg(1);
            let write = method == "writeFile";
            match tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
                if write {
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&path, content)
                        .with_context(|| format!("write {}", path.display()))?;
                    Ok(json!({"ok": true}))
                } else {
                    let content = fs::read_to_string(&path)
                        .with_context(|| format!("read {}", path.display()))?;
                    Ok(json!({"ok": true, "content": content}))
                }
            })
            .await
            {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => json!({"ok": false, "error": format!("{error:#}")}),
                Err(error) => json!({"ok": false, "error": format!("join: {error}")}),
            }
        }
        "gitCommit" => {
            let plan = params.get(0).cloned().unwrap_or(json!({})).to_string();
            match tokio::task::spawn_blocking(move || guarded_git_commit(&engine, &plan)).await {
                Ok(Ok(result)) => json!({"ok": true, "result": result}),
                Ok(Err(error)) => json!({"ok": false, "error": format!("{error:#}")}),
                Err(error) => json!({"ok": false, "error": format!("git commit join: {error}")}),
            }
        }
        _ => json!({"ok": false, "error": format!("unknown workflow host call `{method}`")}),
    }
}

async fn run_bun(module: &Path, engine: Arc<Engine>) -> Result<serde_json::Value> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut child = tokio::process::Command::new(crate::commands::cloud_writer::bun_program())
        .current_dir("/")
        .args(["--no-env-file", "-e", WORKFLOW_RUNNER])
        .env("BUN_RUNTIME_TRANSPILER_CACHE_PATH", "0")
        .env_remove("TM_TOKEN")
        .env_remove("TM_ROLE_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .context("start Bun workflow")?;
    let mut stdin = child.stdin.take().context("workflow stdin")?;
    let stdout = child.stdout.take().context("workflow stdout")?;
    let ctx = crate::scripts::script_context(Path::new(&engine.invocation.source.cwd));
    let start =
        json!({"start": true, "command": module, "invocation": &engine.invocation, "ctx": ctx});
    stdin.write_all(format!("{start}\n").as_bytes()).await?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let mut calls = tokio::task::JoinSet::new();
    let mut lines = BufReader::new(stdout).lines();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let line = line.context("read Bun workflow output")?.context("Bun workflow exited without a result")?;
                let message: serde_json::Value = serde_json::from_str(&line).context("decode Bun workflow message")?;
                if message.get("done").and_then(|v| v.as_bool()) == Some(true) {
                    if let Some(error) = message.get("error").and_then(|v| v.as_str()) { anyhow::bail!("workflow: {error}"); }
                    let result = message.get("result").cloned().unwrap_or(serde_json::Value::Null);
                    let status = child.wait().await.context("wait for Bun workflow")?;
                    anyhow::ensure!(status.success(), "Bun workflow exited with {status}");
                    return Ok(result);
                }
                let method = message.get("method").and_then(|v| v.as_str()).context("workflow message missing method")?.to_string();
                let params = message.get("params").cloned().unwrap_or(json!([]));
                if method == "log" {
                    engine.record_progress(params.get(0).and_then(|v| v.as_str()).unwrap_or_default().to_string());
                    continue;
                }
                let id = message.get("id").cloned().context("workflow message missing id")?;
                let engine = engine.clone();
                let tx = tx.clone();
                calls.spawn(async move {
                    let result = workflow_host_call(engine, &method, params).await;
                    let _ = tx.send(json!({"id": id, "result": result}));
                });
            }
            Some(response) = rx.recv() => {
                stdin.write_all(format!("{response}\n").as_bytes()).await.context("write workflow host response")?;
            }
            Some(result) = calls.join_next(), if !calls.is_empty() => {
                result.context("workflow host call failed")?;
            }
        }
    }
}

pub(crate) struct ScriptRunOptions<'a> {
    pub cwd: &'a Path,
    pub timeout: Duration,
    pub env: &'a BTreeMap<String, String>,
    pub background: bool,
    pub clean_schedule_env: bool,
    pub scheduled_id: Option<&'a str>,
    pub hook_id: Option<&'a str>,
    pub hook_event: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

pub(crate) struct ScriptRunOutput {
    pub exit: Option<i32>,
    pub result: std::result::Result<serde_json::Value, String>,
    pub stderr: String,
}

const SCRIPT_MAX_STDOUT_BYTES: u64 = 8 * 1024 * 1024;
const SCRIPT_MAX_STDERR_BYTES: u64 = 1024 * 1024;

pub(crate) struct ScriptBatchItem<'a> {
    pub path: &'a Path,
    pub export_name: Option<&'a str>,
    pub input: serde_json::Value,
    pub cwd: &'a Path,
}

/// run a pure JSON-in/JSON-out module in a warm persistent Bun worker so rule
/// evaluations (governor, windows, placement, mail) avoid spawning a fresh cold
/// Bun process on every call. the worker exits when a file it loaded changes, and
/// a call it never answered runs in a one-shot `run_bun_module`.
pub(crate) fn run_bun_module_persistent(
    path: &Path,
    export_name: Option<&str>,
    input: serde_json::Value,
    opts: &ScriptRunOptions<'_>,
) -> Result<ScriptRunOutput> {
    #[cfg(not(unix))]
    {
        return run_bun_module(path, export_name, input, opts, None);
    }
    #[cfg(unix)]
    {
        if !opts.env.is_empty()
            || opts.background
            || opts.clean_schedule_env
            || opts.scheduled_id.is_some()
            || opts.hook_id.is_some()
            || opts.session_id.is_some()
        {
            return run_bun_module(path, export_name, input, opts, None);
        }
        let env_key = (std::env::var_os("TM_HOME"), std::env::var_os("PATH"));
        let pool = WARM_MODULE_WORKER.get_or_init(|| Mutex::new(None));
        let mut slot = pool.lock().unwrap_or_else(|e| e.into_inner());
        let need_spawn = match slot.as_mut() {
            Some(worker) => {
                worker.env_key != env_key
                    || worker.calls >= WARM_WORKER_MAX_CALLS
                    || worker.spawned_at.elapsed() >= WARM_WORKER_MAX_AGE
                    || worker.child.try_wait().ok().flatten().is_some()
            }
            None => true,
        };
        if need_spawn {
            if let Some(old) = slot.take() {
                old.shutdown();
            }
            if let Ok(worker) = WarmBunWorker::spawn(opts, env_key.clone()) {
                *slot = Some(worker);
            }
        }
        if let Some(worker) = slot.as_mut() {
            match worker.call(path, export_name, &input, opts.cwd, opts.timeout) {
                WarmCallOutcome::Answered(output) => return Ok(output),
                WarmCallOutcome::TimedOut => {
                    if let Some(dead) = slot.take() {
                        dead.kill_now();
                    }
                    return Ok(ScriptRunOutput {
                        exit: None,
                        result: Err(format!(
                            "script {} timed out after {} ms",
                            path.display(),
                            opts.timeout.as_millis()
                        )),
                        stderr: String::new(),
                    });
                }
                WarmCallOutcome::TransportFailed => {
                    if let Some(dead) = slot.take() {
                        dead.kill_now();
                    }
                }
            }
        }
        drop(slot);
        run_bun_module(path, export_name, input, opts, None)
    }
}

#[cfg(unix)]
const WARM_WORKER_MAX_CALLS: usize = 500;
#[cfg(unix)]
const WARM_WORKER_MAX_AGE: Duration = Duration::from_secs(15 * 60);

#[cfg(unix)]
static WARM_MODULE_WORKER: OnceLock<Mutex<Option<WarmBunWorker>>> = OnceLock::new();

#[cfg(unix)]
enum WarmCallOutcome {
    Answered(ScriptRunOutput),
    TimedOut,
    TransportFailed,
}

#[cfg(unix)]
struct WarmBunWorker {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    spawned_at: Instant,
    calls: usize,
    next_id: u64,
    env_key: (Option<std::ffi::OsString>, Option<std::ffi::OsString>),
}

#[cfg(unix)]
impl WarmBunWorker {
    fn spawn(
        opts: &ScriptRunOptions<'_>,
        env_key: (Option<std::ffi::OsString>, Option<std::ffi::OsString>),
    ) -> Result<Self> {
        use std::os::unix::process::CommandExt;

        let mut command = bun_script_command(opts)?;
        command.args(["--", "--module-worker"]);
        command.process_group(0);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start persistent Bun rule worker")?;
        let stdin = child.stdin.take().context("take worker stdin")?;
        let stdout = child.stdout.take().context("take worker stdout")?;
        Ok(Self {
            child,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
            spawned_at: Instant::now(),
            calls: 0,
            next_id: 0,
            env_key,
        })
    }

    fn call(
        &mut self,
        path: &Path,
        export_name: Option<&str>,
        input: &serde_json::Value,
        cwd: &Path,
        timeout: Duration,
    ) -> WarmCallOutcome {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({
            "id": id,
            "module": {
                "path": path.to_string_lossy(),
                "exportName": export_name,
                "input": input,
                "cwd": cwd.to_string_lossy(),
            }
        });
        let Ok(mut encoded) = serde_json::to_vec(&request) else {
            return WarmCallOutcome::TransportFailed;
        };
        encoded.push(b'\n');
        if self.stdin.write_all(&encoded).is_err() || self.stdin.flush().is_err() {
            return WarmCallOutcome::TransportFailed;
        }
        let deadline = Instant::now() + timeout;
        let line = match read_line_with_timeout(
            &mut self.stdout,
            deadline,
            SCRIPT_MAX_STDOUT_BYTES as usize,
        ) {
            Ok(Some(line)) => line,
            Ok(None) => return WarmCallOutcome::TransportFailed,
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
                return WarmCallOutcome::TimedOut;
            }
            Err(_) => return WarmCallOutcome::TransportFailed,
        };
        let Ok(message) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            return WarmCallOutcome::TransportFailed;
        };
        if message.get("id").and_then(|v| v.as_u64()) != Some(id)
            || message.get("done").and_then(|v| v.as_bool()) != Some(true)
        {
            return WarmCallOutcome::TransportFailed;
        }
        self.calls += 1;
        if let Some(error) = message.get("error").and_then(|v| v.as_str()) {
            return WarmCallOutcome::Answered(ScriptRunOutput {
                exit: Some(1),
                result: Err(error.to_owned()),
                stderr: String::new(),
            });
        }
        WarmCallOutcome::Answered(ScriptRunOutput {
            exit: Some(0),
            result: Ok(message
                .get("result")
                .cloned()
                .unwrap_or(serde_json::Value::Null)),
            stderr: String::new(),
        })
    }

    fn shutdown(mut self) {
        drop(self.stdin);
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        unsafe { libc::killpg(self.child.id() as i32, libc::SIGKILL) };
        let _ = self.child.wait();
    }

    fn kill_now(mut self) {
        unsafe { libc::killpg(self.child.id() as i32, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
fn read_line_with_timeout(
    reader: &mut BufReader<ChildStdout>,
    deadline: Instant,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    use std::os::unix::io::AsRawFd;

    let mut line = Vec::new();
    loop {
        if !reader.buffer().is_empty() {
            let buf = reader.buffer();
            if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                if line.len() + take > max_bytes {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "worker stdout line exceeded limit",
                    ));
                }
                line.extend_from_slice(&buf[..take]);
                reader.consume(take);
                return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
            }
            let len = buf.len();
            if line.len() + len > max_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "worker stdout line exceeded limit",
                ));
            }
            line.extend_from_slice(buf);
            reader.consume(len);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "worker response timed out",
            ));
        };
        let timeout_ms = remaining.as_millis().min(i32::MAX as u128).max(1) as i32;
        let mut pfd = libc::pollfd {
            fd: reader.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "worker response timed out",
            ));
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let filled = reader.fill_buf()?;
        if filled.is_empty() {
            return Ok(if line.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&line).into_owned())
            });
        }
    }
}

/// always returns captured stderr and exit status so callers keep diagnostics on script failures.
pub(crate) fn run_bun_module(
    path: &Path,
    export_name: Option<&str>,
    input: serde_json::Value,
    opts: &ScriptRunOptions<'_>,
    window: Option<crate::windows::BackgroundWindow>,
) -> Result<ScriptRunOutput> {
    let start = json!({
        "start": true,
        "module": {
            "path": path.to_string_lossy(),
            "exportName": export_name,
            "input": input,
        }
    });
    let label = path.display().to_string();
    run_bun_protocol(start, &label, opts, window)
}

/// run multiple TypeScript module calls sequentially inside one Bun process, so batch checks never
/// spawn one Bun process per candidate.
pub(crate) fn run_bun_batch(
    items: &[ScriptBatchItem<'_>],
    opts: &ScriptRunOptions<'_>,
) -> Result<ScriptRunOutput> {
    let batch: Vec<serde_json::Value> = items
        .iter()
        .map(|item| {
            json!({
                "path": item.path.to_string_lossy(),
                "exportName": item.export_name,
                "input": item.input,
                "cwd": item.cwd.to_string_lossy(),
            })
        })
        .collect();
    let label = items
        .first()
        .map(|item| format!("batch({})", item.path.display()))
        .unwrap_or_else(|| "batch".to_string());
    run_bun_protocol(json!({ "start": true, "batch": batch }), &label, opts, None)
}

pub(crate) fn bun_script_command(opts: &ScriptRunOptions<'_>) -> Result<std::process::Command> {
    use std::process::Command;

    let bun = crate::commands::cloud_writer::bun_program();
    let mut paths: Vec<PathBuf> = opts
        .env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    if let Some(bun_dir) = bun.parent().filter(|dir| !dir.as_os_str().is_empty())
        && !paths.iter().any(|entry| entry == bun_dir)
    {
        paths.insert(0, bun_dir.to_path_buf());
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(Path::parent)
        && !paths.iter().any(|entry| entry == exe_dir)
    {
        paths.insert(0, exe_dir.to_path_buf());
    }
    let joined_path = crate::process_env::prepend_mise_shims(std::env::join_paths(paths).ok());

    let mut command = if opts.background {
        let mut command = crate::disk_cache::background_command();
        command.arg(&bun);
        command
    } else {
        Command::new(&bun)
    };
    command
        .args(["--no-env-file", "-e", WORKFLOW_RUNNER])
        .current_dir(opts.cwd);

    if opts.clean_schedule_env {
        let home = crate::paths::login_home_dir()?;
        command.env_clear().env("HOME", &home);
        for name in [
            "USER",
            "LOGNAME",
            "SHELL",
            "TMPDIR",
            "TM_HOME",
            "GIT_EXEC_PATH",
            "GIT_TEMPLATE_DIR",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    }
    command.envs(opts.env);
    command
        .env("BUN_RUNTIME_TRANSPILER_CACHE_PATH", "0")
        .env_remove("TM_STANDING_SCRIPT")
        .env_remove("TM_ROLE_TOKEN");
    if let Some(hook_id) = opts.hook_id {
        command.env("TM_HOOK_ID", hook_id);
    }
    if let Some(hook_event) = opts.hook_event {
        command.env("TM_EVENT", hook_event);
    }
    if let Some(session_id) = opts.session_id {
        if std::env::var("TM_SESSION").as_deref() != Ok(session_id) {
            command.env_remove("TM_TOKEN");
        }
        command.env("TM_SESSION", session_id);
    } else {
        command.env_remove("TM_TOKEN");
        if opts.hook_id.is_some() {
            command.env_remove("TM_SESSION");
        }
    }
    if let Some(scheduled_id) = opts.scheduled_id {
        command.env(crate::scheduled_commands::COMMAND_ID_ENV, scheduled_id);
    }
    if let Some(path_value) = joined_path {
        command.env("PATH", path_value);
    }
    command.env(
        crate::process_env::MISE_TRUSTED_CONFIG_PATHS_ENV,
        crate::process_env::mise_trusted_config_paths(opts.cwd),
    );
    Ok(command)
}

fn run_bun_protocol(
    start: serde_json::Value,
    label: &str,
    opts: &ScriptRunOptions<'_>,
    window: Option<crate::windows::BackgroundWindow>,
) -> Result<ScriptRunOutput> {
    use std::io::{Seek, SeekFrom};
    #[cfg(unix)]
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    let mut command = bun_script_command(opts)?;

    let mut stdin_file = tempfile::tempfile().context("create script stdin")?;
    let mut line = serde_json::to_vec(&start)?;
    line.push(b'\n');
    stdin_file.write_all(&line)?;
    stdin_file.rewind()?;

    let mut stdout_file = tempfile::tempfile().context("create script stdout")?;
    let mut stderr_file = tempfile::tempfile().context("create script stderr")?;

    // a process group is all the timeout kill needs; a pre_exec hook would force a fork of the whole daemon per script.
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command
        .stdin(stdin_file)
        .stdout(stdout_file.try_clone()?)
        .stderr(stderr_file.try_clone()?)
        .spawn()
        .with_context(|| format!("start Bun script {label}"))?;
    let scheduled = window.is_some() || opts.scheduled_id.is_some();
    drop(window);

    let started = Instant::now();
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().context("wait for Bun script")? {
            break (status, false);
        }
        let remaining = opts.timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            #[cfg(unix)]
            {
                if scheduled {
                    crate::pty::end_wait_process_group(child.id());
                } else {
                    unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
                }
            }
            #[cfg(not(unix))]
            let _ = child.kill();
            break (child.wait().context("reap timed-out Bun script")?, true);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    };

    let capture = |file: &mut fs::File, limit: u64, tail: bool| -> Result<String> {
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(if tail {
            len.saturating_sub(limit)
        } else {
            0
        }))?;
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let stdout = capture(&mut stdout_file, SCRIPT_MAX_STDOUT_BYTES, false)?;
    let stderr = capture(&mut stderr_file, SCRIPT_MAX_STDERR_BYTES, true)?;

    if timed_out {
        return Ok(ScriptRunOutput {
            exit: None,
            result: Err(format!(
                "script {label} timed out after {} ms",
                opts.timeout.as_millis()
            )),
            stderr,
        });
    }
    let exit = status.code();
    let last_line = stdout.lines().rfind(|line| !line.trim().is_empty());
    if let Some(line) = last_line
        && let Ok(message) = serde_json::from_str::<serde_json::Value>(line)
        && message.get("done").and_then(|value| value.as_bool()) == Some(true)
    {
        if let Some(error) = message.get("error").and_then(|value| value.as_str()) {
            return Ok(ScriptRunOutput {
                exit: exit.filter(|&code| code != 0).or(Some(1)),
                result: Err(error.to_owned()),
                stderr,
            });
        }
        if status.success() {
            return Ok(ScriptRunOutput {
                exit: exit.or(Some(0)),
                result: Ok(message
                    .get("result")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null)),
                stderr,
            });
        }
    }
    let detail = stderr
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .map(str::trim)
        .unwrap_or("(no output)");
    #[cfg(unix)]
    if let Some(signal) = status.signal() {
        return Ok(ScriptRunOutput {
            exit: None,
            result: Err(format!(
                "script {label} killed by signal {signal}: {detail}"
            )),
            stderr,
        });
    }
    Ok(ScriptRunOutput {
        exit,
        result: Err(format!("script {label} exited with {status}: {detail}")),
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workflow_output_stays_within_caller_authority_and_size_bounds() {
        {
            assert!(serde_json::from_value::<AgentOpts>(json!({"output": "/tmp/escape"})).is_err());
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("result.txt");
            std::fs::write(&path, vec![b'x'; MAX_WORKER_OUTPUT_BYTES as usize + 1]).unwrap();
            let error = read_if_present(&path).unwrap_err();
            assert_eq!(
                error,
                format!("worker output exceeds {} bytes", MAX_WORKER_OUTPUT_BYTES)
            );
        }
    }

    #[test]
    fn selected_path_commit_preserves_unrelated_staged_work() {
        let mut env = crate::test_env::EnvGuard::new();
        let path = std::env::var_os("PATH").expect("test PATH");
        let git_dir = std::env::split_paths(&path)
            .find(|dir| !dir.ends_with("git-guard") && dir.join("git").is_file())
            .expect("Git binary behind the session shim");
        env.set_var(
            "PATH",
            std::env::join_paths(std::iter::once(git_dir).chain(std::env::split_paths(&path)))
                .expect("PATH with Git first"),
        );
        let repo = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| git_text(repo.path(), args, None).unwrap();
        run(&["init", "-q"]);
        run(&["config", "user.name", "Workflow Test"]);
        run(&["config", "user.email", "workflow@example.com"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.path().join("owned.txt"), "before\n").unwrap();
        std::fs::write(repo.path().join("other.txt"), "before\n").unwrap();
        run(&["add", "owned.txt", "other.txt"]);
        run(&["commit", "-q", "-m", "chore: initial"]);

        std::fs::write(repo.path().join("owned.txt"), "after\n").unwrap();
        std::fs::write(repo.path().join("other.txt"), "staged elsewhere\n").unwrap();
        run(&["add", "other.txt"]);
        let head = run(&["rev-parse", "HEAD"]);
        let commit = commit_selected_paths(
            repo.path(),
            &head,
            &["owned.txt".to_string()],
            "fix: commit owned work\n\nTeam-Machine-Session: p-test\nTeam-Machine-Workflow-Run: wr-test",
        )
        .unwrap();

        assert_eq!(run(&["rev-parse", "HEAD"]), commit);
        assert_eq!(
            run(&["show", "--pretty=", "--name-only", &commit]),
            "owned.txt"
        );
        assert_eq!(run(&["diff", "--cached", "--name-only"]), "other.txt");
        assert_eq!(
            run(&["show", "-s", "--format=%B", &commit]),
            "fix: commit owned work\n\nTeam-Machine-Session: p-test\nTeam-Machine-Workflow-Run: wr-test"
        );
        let info = crate::git::commit_info(repo.path(), &commit).unwrap();
        assert_eq!(
            info.trailers
                .get("Team-Machine-Workflow-Run")
                .map(String::as_str),
            Some("wr-test")
        );
    }

    #[cfg(unix)]
    #[test]
    fn warm_module_worker_reuses_process_reloads_edits_and_recovers_after_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let module = dir.path().join("rule.ts");
        std::fs::write(
            &module,
            "import { v } from './lib.ts';\nexport default (input: any) => ({ pid: process.pid, v, x: input.x });\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("lib.ts"), "export const v = 1;\n").unwrap();
        let empty = BTreeMap::new();
        let opts = |timeout| ScriptRunOptions {
            cwd: dir.path(),
            timeout,
            env: &empty,
            background: false,
            clean_schedule_env: false,
            scheduled_id: None,
            hook_id: None,
            hook_event: None,
            session_id: None,
        };

        let first = run_bun_module_persistent(
            &module,
            None,
            json!({"x": "a"}),
            &opts(Duration::from_secs(10)),
        )
        .unwrap()
        .result
        .unwrap();
        let second = run_bun_module_persistent(
            &module,
            None,
            json!({"x": "b"}),
            &opts(Duration::from_secs(10)),
        )
        .unwrap()
        .result
        .unwrap();
        assert_eq!(first["pid"], second["pid"], "warm worker must reuse pid");
        assert_eq!(first["v"], 1);
        assert_eq!(second["x"], "b");

        std::fs::write(dir.path().join("lib.ts"), "export const v = 2;\n").unwrap();
        let reloaded = run_bun_module_persistent(
            &module,
            None,
            json!({"x": "c"}),
            &opts(Duration::from_secs(10)),
        )
        .unwrap()
        .result
        .unwrap();
        assert_eq!(reloaded["v"], 2);

        // timeout kills the worker and the next call transparently respawns a fresh one
        let hang = dir.path().join("hang.ts");
        std::fs::write(&hang, "export default async () => new Promise(() => {});\n").unwrap();
        let timed =
            run_bun_module_persistent(&hang, None, json!({}), &opts(Duration::from_millis(200)))
                .unwrap();
        assert!(
            timed
                .result
                .as_ref()
                .is_err_and(|e| e.contains("timed out")),
            "expected timeout, got {:?}",
            timed.result
        );

        let recovered = run_bun_module_persistent(
            &module,
            None,
            json!({"x": "d"}),
            &opts(Duration::from_secs(10)),
        )
        .unwrap()
        .result
        .unwrap();
        assert_eq!(recovered["v"], 2);
        assert_eq!(recovered["x"], "d");
        assert_ne!(
            recovered["pid"], first["pid"],
            "recovery after timeout must use a new worker pid"
        );
    }
}
