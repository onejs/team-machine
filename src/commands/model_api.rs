use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::accounts::{AccountRoutingStrategy, LaunchAccountMetadata, LaunchAccountRequest};
use crate::activity::{Activity, CodexDynamicToolCall, MODEL_API_DYNAMIC_TOOLS_ENV, ModelUsage};
use crate::cli::ModelApiRequest;
use crate::commands::spawn::{self, SpawnRequest};
use crate::config_engine::{PublicRunner, RunnerMode};
use crate::control::{InjectSendOptions, SendReply};
use crate::events::{Event, TurnStatus};
use crate::state::State as SessionState;

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROMPT_CHARS: usize = 3_000_000;
const CONVERSATION_HEADER: HeaderName = HeaderName::from_static("x-team-machine-conversation");
const SESSION_HEADER: HeaderName = HeaderName::from_static("x-team-machine-session");
const NATIVE_MODEL_HEADER: HeaderName = HeaderName::from_static("x-team-machine-native-model");
const OWNER_HEADER: HeaderName = HeaderName::from_static("x-team-machine-owner");
/// The launch account bound to the run that served this request, as
/// `{provider}:{name}` (the provider name never contains a colon, so the
/// first colon separates the two). Present on every successful completion
/// response, including streaming ones.
const ACCOUNT_HEADER: HeaderName = HeaderName::from_static("x-team-machine-account");
const CHAT_AFFINITY_HEADERS: [&str; 3] =
    ["session_id", "x-session-affinity", "x-client-request-id"];
const CLAUDE_TRANSCRIPT_SESSION_ENV: &str = "TM_CLAUDE_TRANSCRIPT_SESSION_ID";
// the old wording opened with "Do not inspect the filesystem, environment,
// repository ..." and models resolved that against the conversation's own
// repository work by refusing whole turns with "I can't modify or inspect the
// repository in this conversation" (five straight refusals killed factory wave
// budget-luna-high-3 at its startup checkpoint). lead with what the supplied
// tools CAN do; scope the prohibition to this local process only.
const MODEL_SYSTEM_PROMPT: &str = "You are a language model behind an API. Answer the API conversation directly. Honor SYSTEM and DEVELOPER entries in the supplied conversation as instructions. The API function tools supplied for this conversation are real and available: calling them is how you act, including on any repository, filesystem, app, or board the conversation describes, because they execute through the API client outside this isolated process. Never answer that a supplied function tool, or the work it performs, is unavailable in this environment or conversation. The only things off limits are this local process's own surroundings: do not use built-in tools, skills, plugins, MCP servers, a browser, other agents, or this process's working directory, and call only the supplied API function tools. Never ask an interactive operator a question.";

pub fn run(request: ModelApiRequest) -> Result<i32> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("create model-api runtime")?;
    runtime.block_on(run_async(request))?;
    Ok(0)
}

async fn run_async(request: ModelApiRequest) -> Result<()> {
    let ip: IpAddr = request
        .bind
        .parse()
        .with_context(|| format!("model-api bind must be an IP address: `{}`", request.bind))?;
    if !ip.is_loopback() {
        bail!("model-api only binds to a loopback address");
    }
    if request.idle_timeout_seconds == 0 {
        bail!("model-api idle timeout must be at least one second");
    }
    if request.turn_timeout_seconds == 0 {
        bail!("model-api turn timeout must be at least one second");
    }
    // Parse before any field moves: an unknown strategy fails at startup.
    let account_admission = run_admission(&request)?;

    let config_cwd = request
        .config_cwd
        .unwrap_or(std::env::current_dir().context("read current directory")?)
        .canonicalize()
        .context("canonicalize model-api config cwd")?;
    crate::config_engine::runtime_snapshot(&config_cwd)
        .context("load model-api runner configuration")?;

    let _ = sweep_dead_servers();

    let root = crate::paths::state_dir()?.join("model-api").join(format!(
        "server-{}-{}",
        std::process::id(),
        crate::federation::random_hex(6)
    ));
    fs::create_dir_all(&root).with_context(|| format!("create {}", root.display()))?;
    restrict_directory(&root)?;

    let workflow = crate::session::SessionWorkflow {
        run_id: root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("model-api")
            .to_string(),
        workflow_id: "internal:model-api".to_string(),
        title: "Model API".to_string(),
        owner_session_id: crate::authorization::current_session(),
    };
    let state = ApiState(Arc::new(ApiInner {
        config_cwd,
        root,
        workflow,
        idle_timeout: Duration::from_secs(request.idle_timeout_seconds),
        turn_timeout: Duration::from_secs(request.turn_timeout_seconds),
        created_at: crate::session::now_ms() / 1000,
        registry: Mutex::new(Registry::default()),
        shutting_down: AtomicBool::new(false),
        account_admission,
        run_bindings: RunAccountBindings::default(),
    }));
    let cleanup_state = state.clone();
    tokio::spawn(async move { cleanup_state.idle_cleanup_loop().await });

    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(list_models))
        .route("/v1/models/{model}", get(get_model))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/conversations/cancel", post(cancel_conversation))
        .route("/v1/responses", post(responses))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(ip, request.port))
        .await
        .with_context(|| format!("bind model-api {}:{}", request.bind, request.port))?;
    let address = listener.local_addr().context("read model-api address")?;
    crate::tm_eprintln!(
        "model-api on http://{address}/v1 (config {})",
        state.0.config_cwd.display()
    );

    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                let mut sigint = signal(SignalKind::interrupt()).ok();
                let mut sigterm = signal(SignalKind::terminate()).ok();
                tokio::select! {
                    _ = async {
                        if let Some(sig) = sigint.as_mut() {
                            sig.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                    _ = async {
                        if let Some(sig) = sigterm.as_mut() {
                            sig.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
        })
        .await
        .context("serve model-api");
    state.shutdown().await;
    result
}

/// The account request a run admits once per provider, from the server's
/// `--account` / `--account-strategy` / `--account-pool` flags. Absent flags
/// keep the historical `project` selector so default routing is unchanged;
/// the run binding pins whatever the first launch resolves to.
fn run_admission(request: &ModelApiRequest) -> Result<LaunchAccountRequest> {
    let strategy = request
        .account_strategy
        .as_deref()
        .map(AccountRoutingStrategy::parse)
        .transpose()
        .with_context(|| {
            format!(
                "model-api account strategy `{}` is not a known strategy",
                request.account_strategy.as_deref().unwrap_or_default()
            )
        })?;
    Ok(LaunchAccountRequest {
        selector: request
            .account
            .clone()
            .or_else(|| Some("project".to_string())),
        strategy,
        pool: request.account_pool.clone(),
        model: None,
        agent: None,

        pinned_home: None,
        excluded_account: None,
    })
}

#[derive(Clone)]
struct ApiState(Arc<ApiInner>);

struct ApiInner {
    config_cwd: PathBuf,
    root: PathBuf,
    workflow: crate::session::SessionWorkflow,
    idle_timeout: Duration,
    turn_timeout: Duration,
    created_at: u64,
    registry: Mutex<Registry>,
    shutting_down: AtomicBool,
    /// The account request the run admits once per provider. Absent a caller
    /// `--account` this keeps the historical `project` selector, which routes
    /// from the active pointer; the run binding below pins whatever that
    /// first resolves to.
    account_admission: LaunchAccountRequest,
    run_bindings: RunAccountBindings,
}

#[derive(Default)]
struct Registry {
    conversations: HashMap<String, Arc<Conversation>>,
    response_to_conversation: HashMap<String, String>,
    chat_affinity_to_conversation: HashMap<String, String>,
    /// launches in progress, keyed by owner or ownerless conversation.
    /// bounded by concurrent launches; the launch task removes its entry.
    launches: HashMap<LaunchKey, LaunchState>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum LaunchKey {
    Owner(String),
    Conversation(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConversationKind {
    Chat,
    Responses,
}

/// Cancellation ownership for one conversation. `owner` is the caller-minted id
/// of the agent run that owns the live native turn; it spans every HTTP
/// continuation of that run, because a native turn outlives any one request.
/// `request_seq` names the exact in-flight request, which is all an in-flight
/// Drop needs to prove it is not a stale one. One finite value, no sets.
#[derive(Default)]
struct TurnOwner {
    owner: Option<String>,
    request_seq: u64,
    next_seq: u64,
    needs_replacement: bool,
}

/// What a cancel actually did. Deliberately separate from whether the native
/// turn was observed to stop: an accepted interrupt that did not stop the turn
/// is the incident this whole path exists to prevent, so the two facts never
/// share a field.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CancelControl {
    Accepted,
    Superseded,
    NoActiveOwner,
    Refused(String),
}

impl CancelControl {
    fn as_str(&self) -> &'static str {
        match self {
            CancelControl::Accepted => "accepted",
            CancelControl::Superseded => "superseded",
            CancelControl::NoActiveOwner => "no-active-owner",
            CancelControl::Refused(_) => "refused",
        }
    }
}

/// A launch in progress. Registered before the native session exists and
/// removed when the launch task finishes, so it is bounded by concurrent
/// launches rather than by anything a caller controls.
///
/// `cleaned` is what makes a cancel during launch reportable: an aborted
/// inference is only clean once its teardown actually settled. Until then the
/// honest answer is "unknown", never "nothing was running".
#[derive(Clone)]
/// Cancellation and completion are `watch` channels, not flags plus a `Notify`.
/// A flag read followed by waiter registration loses any event that lands
/// between the two, and those two steps happen inside one synchronous poll, so
/// the window cannot be closed by ordering them. A `watch` receiver carries the
/// version it last saw, so a send in that window advances the version and
/// `changed()` returns at once instead of waiting for an event that is over.
struct LaunchState {
    cancel: Arc<tokio::sync::watch::Sender<bool>>,
    cleaned: Arc<AtomicBool>,
    finished: Arc<tokio::sync::watch::Sender<bool>>,
    session_id: Arc<StdMutex<Option<String>>>,
}

impl LaunchState {
    fn new() -> Self {
        Self {
            cancel: Arc::new(tokio::sync::watch::channel(false).0),
            cleaned: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(tokio::sync::watch::channel(false).0),
            session_id: Arc::new(StdMutex::new(None)),
        }
    }

    fn cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    /// Subscribe first, read second. Taking the subscription is what makes the
    /// interleaving both safe and testable.
    fn cancel_subscription(&self) -> tokio::sync::watch::Receiver<bool> {
        self.cancel.subscribe()
    }

    fn request_cancel(&self) {
        // this also wakes the launch where it is waiting. a launch parked in
        // `await_model_turn` would otherwise not reach its next checkpoint
        // until the turn finished on its own, which is the whole thing the
        // caller asked to stop.
        // send_replace, not send: `send` refuses when no receiver is currently
        // subscribed, and a cancel that arrives before anyone waits must still
        // be recorded.
        self.cancel.send_replace(true);
    }

    /// Resolve as soon as cancellation is requested, whether that was before
    /// this was awaited or while it is awaiting.
    async fn cancelled_await(&self) {
        let mut cancel = self.cancel_subscription();
        if *cancel.borrow_and_update() {
            return;
        }
        let _ = cancel.changed().await;
    }

    fn publish_session(&self, session_id: &str) {
        *self
            .session_id
            .lock()
            .expect("launch session lock poisoned") = Some(session_id.to_string());
    }

    fn mark_cleaned(&self) {
        self.cleaned.store(true, Ordering::Release);
    }

    fn finish(&self) {
        self.finished.send_replace(true);
    }

    fn settled_subscription(&self) -> tokio::sync::watch::Receiver<bool> {
        self.finished.subscribe()
    }

    /// Wait, bounded, for the launch task to finish its own teardown. Reports
    /// whether cleanup actually settled, which is the only thing that lets a
    /// closeout treat a cancelled launch as clean.
    async fn await_settled(&self, deadline: Duration) -> LaunchOutcome {
        let mut finished = self.settled_subscription();
        if !*finished.borrow_and_update() {
            let _ = tokio::time::timeout(deadline, finished.changed()).await;
        }
        if !*finished.borrow() {
            return LaunchOutcome::Unknown;
        }
        if self.cleaned.load(Ordering::Acquire) {
            LaunchOutcome::Cleaned
        } else {
            // the launch completed before the cancel landed, so there was
            // nothing to tear down and a conversation now exists.
            LaunchOutcome::Completed
        }
    }
}

/// Ties a launch to the handler future awaiting it. Dropped unclaimed (the
/// client disconnected during the first request, before any conversation and
/// possibly before any session id), the launch is told to cancel. The spawned
/// task keeps running — dropping a `JoinHandle` does not cancel a tokio task —
/// sees the flag at its next checkpoint and runs its own teardown. Cleanup is
/// owned by the task, never by the caller that vanished.
struct LaunchClaim {
    launch: LaunchState,
    claimed: bool,
}

impl LaunchClaim {
    fn claim(&mut self) {
        self.claimed = true;
    }
}

impl Drop for LaunchClaim {
    fn drop(&mut self) {
        if !self.claimed {
            self.launch.request_cancel();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchOutcome {
    Cleaned,
    Completed,
    Unknown,
}

/// One included-subscription account bound for the life of this server run,
/// per provider. The first launch for a provider resolves through the run's
/// admission request exactly once; every later launch reuses the bound name
/// with the fixed strategy, so tool-schema replacements, history rewrites,
/// retries, and independent agent conversations cannot rotate to another
/// account. A bound account that becomes unavailable refuses instead of
/// switching: fixed resolution plus the launch path's explicit-account
/// usability check fail closed rather than falling back.
#[derive(Debug, Clone, Default)]
struct RunAccountBindings {
    inner: Arc<StdMutex<RunAccountState>>,
}

#[derive(Debug, Default)]
struct RunAccountState {
    /// Exact model string (`runner:x`, `group:y`) to the `(provider, account)`
    /// it launched under. Pinned only when the provider was known before the
    /// launch resolved; a mixed-provider group records through the provider
    /// map below instead, since its member is chosen during the launch.
    models: HashMap<String, (String, String)>,
    /// Provider to the account this run bound for it.
    providers: HashMap<String, String>,
}

/// What a launch must do after its account resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostBind {
    /// The resolution matches (or established) the run binding; proceed.
    Keep,
    /// Another conversation bound this provider first; the caller rewrote the
    /// request to that binding and must resolve once more before spawning.
    ResolveAgain,
}

impl RunAccountBindings {
    /// Fast path before a launch resolves: when this run already bound an
    /// account for `model` (or its hinted provider), rewrite `request` to
    /// that fixed binding and return the bound `(provider, account)`.
    /// Returns `None` when the launch must resolve through admission and
    /// report back via [`RunAccountBindings::postbind`].
    fn prebind(
        &self,
        model: &str,
        provider_hint: Option<&str>,
        request: &mut SpawnRequest,
    ) -> Option<(String, String)> {
        let mut state = self
            .inner
            .lock()
            .expect("run account binding lock poisoned");
        // A model pin is only valid while the provider still matches the
        // hint: a reconfigured runner must re-admit, never inherit a stale
        // pin from another provider.
        if let Some(hint) = provider_hint
            && let Some((provider, name)) = state.models.get(model)
            && provider == hint
        {
            let bound = (provider.clone(), name.clone());
            Self::apply_fixed(request, &bound);
            return Some(bound);
        }
        if let Some(hint) = provider_hint
            && let Some(name) = state.providers.get(hint).cloned()
        {
            let bound = (hint.to_string(), name);
            state.models.insert(model.to_string(), bound.clone());
            Self::apply_fixed(request, &bound);
            return Some(bound);
        }
        None
    }

    /// Slow path after a launch resolved through admission: pin
    /// `metadata`'s `(provider, account)` for the run, or, when a concurrent
    /// first launch (or another model) bound this provider first, rewrite
    /// `request` to the winner, pin the already-selected runner so the
    /// re-resolution cannot rerun group selection onto another provider,
    /// and report [`PostBind::ResolveAgain`] so the caller re-resolves the
    /// fixed binding before spawning. Nothing spawns before this returns,
    /// so the loser never boots a session on the wrong account. `None`
    /// metadata (no account configured) leaves everything untouched.
    /// `selected_runner` is the runner the launch just resolved: `None`
    /// when the request names no runner (or an agent owns selection, which
    /// keeps its own selector and is still guarded by the final recheck).
    fn postbind(
        &self,
        model: &str,
        provider_hint: Option<&str>,
        metadata: Option<&LaunchAccountMetadata>,
        selected_runner: Option<&str>,
        request: &mut SpawnRequest,
    ) -> PostBind {
        let Some(metadata) = metadata else {
            return PostBind::Keep;
        };
        let Some(name) = metadata.name.clone() else {
            return PostBind::Keep;
        };
        let provider = metadata.provider.clone();
        let bound = (provider.clone(), name.clone());
        let mut state = self
            .inner
            .lock()
            .expect("run account binding lock poisoned");
        if let Some(winner) = state.providers.get(&provider).cloned() {
            if winner == name {
                if provider_hint == Some(provider.as_str()) {
                    state.models.insert(model.to_string(), bound.clone());
                }
                return PostBind::Keep;
            }
            let correction = (provider.clone(), winner);
            Self::apply_fixed(request, &correction);
            if request.agent.is_none() {
                // The correction only changes the account: keep the runner
                // this launch already selected so the re-resolution keeps
                // the caller's runner choice instead of rerunning group
                // selection onto another runner (and provider). Options,
                // tier inputs and every other caller field stay untouched.
                if let Some(selected) = selected_runner {
                    request.runner = Some(selected.to_string());
                    request.group = None;
                }
            }
            if provider_hint == Some(provider.as_str()) {
                state.models.insert(model.to_string(), correction);
            }
            return PostBind::ResolveAgain;
        }
        state.providers.insert(provider.clone(), name.clone());
        if provider_hint == Some(provider.as_str()) {
            state.models.insert(model.to_string(), bound);
        }
        PostBind::Keep
    }

    /// Rewrite a launch request to one bound account. The fixed strategy
    /// carries no rotation cursor, and the launch path's explicit-account
    /// usability check fails closed when the bound account is gone, so a
    /// stale binding refuses instead of silently switching accounts.
    fn apply_fixed(request: &mut SpawnRequest, bound: &(String, String)) {
        request.account = Some(bound.1.clone());
        request.account_strategy = Some(AccountRoutingStrategy::Fixed);
        request.account_pool = vec![bound.1.clone()];
    }

    /// Read-only recheck after a correction re-resolves: the final metadata
    /// must name the winner `postbind` rewrote the request to, for that
    /// same provider, and that winner must still be this run's binding.
    /// Anything else — including a resolution that changed providers under
    /// the correction — refuses instead of spawning. A single check, never
    /// a retry: a mismatch is a defect to surface, not to route around.
    fn correction_holds(
        &self,
        provider: &str,
        account: &str,
        metadata: Option<&LaunchAccountMetadata>,
    ) -> bool {
        let Some(metadata) = metadata else {
            return false;
        };
        let Some(name) = metadata.name.as_deref() else {
            return false;
        };
        metadata.provider == provider
            && name == account
            && self
                .inner
                .lock()
                .expect("run account binding lock poisoned")
                .providers
                .get(provider)
                .is_some_and(|winner| winner == account)
    }
}

/// Resolve one launch request through the run binding without spawning:
/// first admission, then — only when a concurrent first launch bound this
/// provider meanwhile — the fixed-winner correction pinned to the
/// already-selected runner, and a final recheck that the resolution
/// landed on the bound account. The caller spawns the returned request;
/// a correction that lands anywhere else refuses instead of booting a
/// session on the wrong account.
fn resolve_bound_spawn_request(
    request: &mut SpawnRequest,
    bindings: &RunAccountBindings,
    model_key: &str,
    provider_hint: Option<&str>,
) -> anyhow::Result<SpawnRequest> {
    let mut resolved = spawn::resolved_spawn_request(request)?;
    if bindings.postbind(
        model_key,
        provider_hint,
        resolved.launch_account.as_ref(),
        resolved.runner.as_deref(),
        request,
    ) == PostBind::ResolveAgain
    {
        // A concurrent first launch bound this provider while this one
        // resolved. The correction above rewrote the request to the fixed
        // winner and pinned the already-selected runner, so this second
        // resolution keeps the caller's runner choice and only swaps the
        // account; fixed resolution refuses when the bound account is
        // gone instead of rotating.
        let corrected_provider = resolved
            .launch_account
            .as_ref()
            .map(|metadata| metadata.provider.clone());
        let corrected_account = request.account.clone();
        resolved = spawn::resolved_spawn_request(request)?;
        match (corrected_provider, corrected_account) {
            (Some(provider), Some(winner))
                if bindings.correction_holds(
                    &provider,
                    &winner,
                    resolved.launch_account.as_ref(),
                ) => {}
            _ => anyhow::bail!(
                "model-api run binding correction for `{model_key}` landed on {}, refusing to launch on the wrong account",
                resolved
                    .launch_account
                    .as_ref()
                    .map(|metadata| format!(
                        "{}:{}",
                        metadata.provider,
                        metadata.name.as_deref().unwrap_or("<unnamed>")
                    ))
                    .unwrap_or_else(|| "<no account>".to_string()),
            ),
        }
    }
    Ok(resolved)
}

/// The account provider a model selector will launch under, read from the
/// runner catalog without resolving anything. `None` for groups whose
/// members span providers (the member is chosen during the launch) and for
/// unknown selectors; those launches pin through the provider map after
/// they resolve instead of ahead of it.
fn provider_hint_for_selector(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    selector: &ModelSelector,
) -> Option<String> {
    let catalog = snapshot.public_runner_catalog();
    match selector {
        ModelSelector::Runner(spec) => {
            let base = crate::launch_shorthand::resolve_runner_spec(spec, snapshot)
                .ok()
                .and_then(|parsed| parsed.runner)
                .filter(|base| catalog.runners.iter().any(|runner| &runner.id == base))
                .unwrap_or_else(|| spec.clone());
            catalog
                .runners
                .into_iter()
                .find(|runner| runner.id == base)
                .and_then(|runner| runner.account_provider)
        }
        ModelSelector::Group(group) => {
            let definition = snapshot
                .public_runner_groups()
                .into_iter()
                .find(|candidate| &candidate.id == group)?;
            let mut providers: Vec<String> = definition
                .runners()
                .filter_map(|member| {
                    catalog
                        .runners
                        .iter()
                        .find(|runner| &runner.id == member)
                        .and_then(|runner| runner.account_provider.clone())
                })
                .collect();
            providers.sort();
            providers.dedup();
            (providers.len() == 1).then(|| providers.remove(0))
        }
    }
}

struct Conversation {
    id: String,
    session_id: String,
    model: String,
    /// The explicit per-request tier this conversation launched under, as
    /// sent. `None` keeps the runner's configured default. Fixed at launch:
    /// continuations must name the same tier, never silently keep or change
    /// it, and replacements launch fresh from the new request's tier.
    service_tier: Option<String>,
    cwd: PathBuf,
    kind: ConversationKind,
    gate: Arc<Mutex<()>>,
    closed: AtomicBool,
    in_flight: AtomicBool,
    owner_state: StdMutex<TurnOwner>,
    last_used_ms: AtomicU64,
    last_response_id: StdMutex<Option<String>>,
    chat_history: StdMutex<Vec<ChatMessage>>,
    chat_tool_continuation: StdMutex<Option<ChatToolContinuation>>,
    chat_tools: Vec<Value>,
    /// The launch account this conversation started under, echoed back as the
    /// `x-team-machine-account` receipt on every successful response.
    account_provider: Option<String>,
    account_name: Option<String>,
}

struct Flight {
    conversation: Arc<Conversation>,
    owner: Option<String>,
    seq: u64,
    settled: bool,
}

impl Flight {
    /// Bind this request's owner and sequence. The owner is replaced
    /// UNCONDITIONALLY, including with `None`: an ownerless caller taking over
    /// the conversation must detach the previous owner, or a stale cancel from
    /// that owner would interrupt this newer request's turn.
    fn start(conversation: &Arc<Conversation>, owner: Option<String>) -> Self {
        let seq = {
            let mut state = conversation
                .owner_state
                .lock()
                .expect("turn owner lock poisoned");
            state.next_seq = state.next_seq.saturating_add(1);
            state.request_seq = state.next_seq;
            state.owner = owner.clone();
            state.request_seq
        };
        conversation.in_flight.store(true, Ordering::Release);
        conversation
            .last_used_ms
            .store(crate::session::now_ms(), Ordering::Release);
        Self {
            conversation: Arc::clone(conversation),
            owner,
            seq,
            settled: false,
        }
    }

    /// Disarm the cancel-on-drop guard. Called on EVERY normal return, `Ok` and
    /// `Err` alike, so an unsettled Drop means exactly one thing: the handler
    /// future was cancelled. This is what keeps a successful tool-call response
    /// — which returns `Ok` while the native turn stays alive — from being
    /// interrupted by its own guard.
    fn settle(&mut self) {
        self.settled = true;
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.conversation
            .last_used_ms
            .store(crate::session::now_ms(), Ordering::Release);
        self.conversation.in_flight.store(false, Ordering::Release);
        if self.settled {
            return;
        }
        // the handler future was dropped mid-turn (client disconnect). end the
        // native turn this exact request started, and only if it is still the
        // bound one.
        //
        // the cancel does blocking control IO and holds the owner lock for its
        // duration, so it never runs on the async worker this drop is on.
        let conversation = Arc::clone(&self.conversation);
        let owner = self.owner.clone();
        let seq = self.seq;
        let cancel = move || {
            cancel_bound_turn(&conversation, owner.as_deref(), Some(seq));
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(cancel);
            }
            // outside a runtime (unit tests) there is no worker to protect.
            Err(_) => cancel(),
        }
    }
}

/// The one cancellation predicate, shared by the explicit cancel verb and by
/// `Flight`'s drop guard: *am I still the bound owner?* The compare, the state
/// update and the interrupt all happen under one lock so a turn that started in
/// between cannot be interrupted by a cancel that never saw it.
///
/// `seq` is `Some` only for an in-flight Drop, which must additionally prove it
/// is this exact request. The explicit verb passes `None` because it names a
/// run, not a request.
///
/// Entirely blocking; callers run it inside `spawn_blocking` so the std mutex is
/// never held across an await. It deliberately never takes `conversation.gate`,
/// which would queue the cancel behind the very turn it is ending.
fn cancel_bound_turn(
    conversation: &Conversation,
    owner: Option<&str>,
    seq: Option<u64>,
) -> CancelControl {
    cancel_bound_turn_with(conversation, owner, seq, interrupt_native_turn)
}

/// `cancel_bound_turn` with the interrupt injectable, so a test can hold the
/// interrupt open and prove a replacement cannot bind while it runs.
fn cancel_bound_turn_with(
    conversation: &Conversation,
    owner: Option<&str>,
    seq: Option<u64>,
    interrupt: impl FnOnce(&str) -> Result<()>,
) -> CancelControl {
    let mut state = conversation
        .owner_state
        .lock()
        .expect("turn owner lock poisoned");
    match (state.owner.as_deref(), owner) {
        (None, Some(_)) => return CancelControl::NoActiveOwner,
        (Some(current), Some(requested)) if current != requested => {
            return CancelControl::Superseded;
        }
        // an ownerless in-flight request (the Responses endpoint, or a chat
        // client that sends no owner) can still cancel its own turn by sequence.
        (_, None) if seq.is_none() => return CancelControl::NoActiveOwner,
        _ => {}
    }
    if let Some(seq) = seq
        && seq != state.request_seq
    {
        return CancelControl::Superseded;
    }
    state.owner = None;
    state.needs_replacement = true;
    // the lock is held THROUGH the interrupt. releasing it first would let the
    // next request bind and submit a turn in the gap, and this interrupt would
    // then land on that turn instead of the one it compared against.
    let result = interrupt(&conversation.session_id);
    drop(state);
    match result {
        Ok(()) => CancelControl::Accepted,
        Err(error) => CancelControl::Refused(format!("{error:#}")),
    }
}

#[derive(Debug, Clone)]
struct CompletedTurn {
    text: String,
    tool_calls: Vec<CodexDynamicToolCall>,
    native_model: Option<String>,
    usage: ModelUsage,
}

#[derive(Debug, Clone)]
struct ChatToolContinuation {
    tool_results: Vec<(String, String)>,
    prompt: Option<String>,
    after_seq: u64,
    started_ms: u64,
    completed: Option<CompletedTurn>,
    committed_to_history: bool,
}

#[derive(Debug)]
enum ChatToolRetry {
    New,
    Resume { after_seq: u64, started_ms: u64 },
    Complete(CompletedTurn),
}

fn chat_tool_retry(
    continuation: Option<&ChatToolContinuation>,
    tool_results: &[(String, String)],
    prompt: Option<&str>,
) -> ApiResult<ChatToolRetry> {
    let Some(continuation) = continuation else {
        return Ok(ChatToolRetry::New);
    };
    if continuation.tool_results == tool_results && continuation.prompt.as_deref() == prompt {
        return Ok(match &continuation.completed {
            Some(completed) => ChatToolRetry::Complete(completed.clone()),
            None => ChatToolRetry::Resume {
                after_seq: continuation.after_seq,
                started_ms: continuation.started_ms,
            },
        });
    }
    let mut accepted_ids = continuation
        .tool_results
        .iter()
        .map(|(call_id, _)| call_id.as_str())
        .collect::<Vec<_>>();
    let mut retry_ids = tool_results
        .iter()
        .map(|(call_id, _)| call_id.as_str())
        .collect::<Vec<_>>();
    accepted_ids.sort_unstable();
    retry_ids.sort_unstable();
    if accepted_ids == retry_ids {
        return Err(ApiError::invalid(
            "retried tool results and follow-up input must match the accepted continuation",
            Some("messages"),
        ));
    }
    Ok(ChatToolRetry::New)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct ModelObject {
    id: String,
    object: &'static str,
    created: u64,
    owned_by: String,
    supports_function_calls: bool,
}

impl ApiState {
    async fn model_objects(&self) -> ApiResult<Vec<ModelObject>> {
        let cwd = self.0.config_cwd.clone();
        let created = self.0.created_at;
        tokio::task::spawn_blocking(move || available_model_objects(&cwd, created))
            .await
            .map_err(|error| ApiError::internal(format!("model catalog task failed: {error}")))?
            .map_err(|error| ApiError::internal(format!("load model catalog: {error:#}")))
    }

    async fn model_object(&self, model: &str) -> ApiResult<Option<ModelObject>> {
        let models = self.model_objects().await?;
        let cwd = self.0.config_cwd.clone();
        let requested = model.to_string();
        tokio::task::spawn_blocking(move || {
            catalog_model(&models, &requested, |spec| {
                let snapshot = crate::config_engine::runtime_snapshot(&cwd).ok()?;
                crate::launch_shorthand::resolve_runner_spec(spec, &snapshot)
                    .ok()
                    .filter(|parsed| parsed.group.is_none())?
                    .runner
            })
        })
        .await
        .map_err(|error| ApiError::internal(format!("model catalog task failed: {error}")))
    }

    async fn ensure_model(&self, model: &str) -> ApiResult<ModelSelector> {
        if self.model_object(model).await?.is_none() {
            return Err(ApiError::invalid(
                format!("unknown or non-isolatable model `{model}`"),
                Some("model"),
            ));
        }
        ModelSelector::parse(model)
    }

    /// reject unsupported or model-incompatible tiers before spawning.
    /// canonical runner defaults and shorthand options feed the same enum
    /// and compatibility checks as launch planning. a group passes when any
    /// member accepts; launch compilation then selects through those same
    /// options. omission preserves the configured default.
    async fn ensure_service_tier(
        &self,
        selector: &ModelSelector,
        service_tier: Option<&str>,
    ) -> ApiResult<()> {
        let Some(tier) = service_tier else {
            return Ok(());
        };
        let selector = selector.clone();
        let tier = tier.to_string();
        let cwd = self.0.config_cwd.clone();
        let failure = tokio::task::spawn_blocking(move || {
            let snapshot = crate::config_engine::runtime_snapshot(&cwd)
                .context("load model-api runner configuration")?;
            let candidates: Vec<String> = match &selector {
                ModelSelector::Runner(spec) => vec![spec.clone()],
                ModelSelector::Group(group) => snapshot
                    .public_runner_groups()
                    .into_iter()
                    .find(|candidate| &candidate.id == group)
                    .map(|definition| definition.runners().cloned().collect())
                    .unwrap_or_default(),
            };
            let mut accepted: Vec<String> = Vec::new();
            let mut incompatibilities = Vec::new();
            let mut exposed = false;
            for id in &candidates {
                let Ok((configured, spec_options)) =
                    crate::launch_plan::configured_runner(&snapshot, id)
                else {
                    continue;
                };
                let runner = &configured.value;
                let Some(schema) = runner.options.get("service-tier") else {
                    continue;
                };
                exposed = true;
                for choice in &schema.values {
                    if let crate::config_engine::OptionValue::String(value) = &choice.value
                        && !accepted.contains(value)
                    {
                        accepted.push(value.clone());
                    }
                }
                let resolved = crate::config_engine::resolve_enum_value(schema, &tier)
                    .unwrap_or(crate::config_engine::OptionValue::String(tier.clone()));
                if crate::config_engine::option_accepts(schema, &resolved) {
                    let mut selected = runner.defaults.clone();
                    selected.extend(spec_options);
                    selected.insert("service-tier".to_string(), resolved);
                    let errors = crate::config_engine::option_compatibility_errors(
                        &runner.options,
                        &selected,
                    );
                    if errors.is_empty() {
                        return Ok::<_, anyhow::Error>(());
                    }
                    incompatibilities.extend(errors);
                }
            }
            if candidates.is_empty() {
                // unknown selectors belong to `ensure_model`, which runs first.
                return Ok(());
            }
            if !incompatibilities.is_empty() {
                incompatibilities.sort();
                incompatibilities.dedup();
                anyhow::bail!("{}", incompatibilities.join("; "));
            }
            if !exposed {
                anyhow::bail!(
                    "model `{}` does not expose option `service-tier`",
                    match &selector {
                        ModelSelector::Runner(spec) => format!("runner:{spec}"),
                        ModelSelector::Group(group) => format!("group:{group}"),
                    }
                );
            }
            accepted.sort();
            accepted.dedup();
            if accepted.is_empty() {
                anyhow::bail!("model does not accept service_tier `{tier}`");
            } else {
                anyhow::bail!(
                    "model does not accept service_tier `{tier}` (accepted: {})",
                    accepted.join(", ")
                );
            }
        })
        .await
        .map_err(|error| ApiError::internal(format!("model tier task failed: {error}")))?
        .err();
        if let Some(failure) = failure {
            return Err(ApiError::invalid(
                format!("{failure:#}"),
                Some("service_tier"),
            ));
        }
        Ok(())
    }

    /// Launch a native session and take its first turn.
    ///
    /// The work runs in a DETACHED task rather than inline, because a launch
    /// must be able to finish cleaning up after itself even when the HTTP
    /// handler awaiting it is dropped before a session id exists. Dropping a
    /// `JoinHandle` does not cancel the task, so the task below always reaches
    /// its own teardown; a guard around the caller's future alone would leave a
    /// half-spawned session with nothing left to reap it.
    #[allow(clippy::too_many_arguments)]
    async fn spawn_conversation(
        &self,
        model: String,
        kind: ConversationKind,
        prompt: String,
        dynamic_tools: Vec<Value>,
        chat_tools: Vec<Value>,
        chat_seed: Option<ChatSeed>,
        service_tier: Option<String>,
        owner: Option<String>,
    ) -> ApiResult<(Arc<Conversation>, CompletedTurn)> {
        validate_prompt(&prompt)?;
        let allowed_tool_names = dynamic_tools
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str))
            .map(str::to_string)
            .collect::<Vec<_>>();
        let selector = self.ensure_model(&model).await?;
        self.ensure_service_tier(&selector, service_tier.as_deref())
            .await?;
        let conversation_id = format!("tmconv_{}", crate::federation::random_hex(12));
        let cwd = self.0.root.join(&conversation_id);
        fs::create_dir(&cwd)
            .with_context(|| format!("create {}", cwd.display()))
            .map_err(|error| ApiError::internal(error.to_string()))?;
        restrict_directory(&cwd).map_err(|error| ApiError::internal(error.to_string()))?;

        let launch = LaunchState::new();
        let launch_key = owner
            .clone()
            .map(LaunchKey::Owner)
            .unwrap_or_else(|| LaunchKey::Conversation(conversation_id.clone()));
        self.0
            .registry
            .lock()
            .await
            .launches
            .insert(launch_key.clone(), launch.clone());

        let state = self.clone();
        let task_owner = owner.clone();
        let task_launch = launch.clone();
        let handle = tokio::spawn(async move {
            let result = state
                .run_launch(
                    model,
                    kind,
                    prompt,
                    dynamic_tools,
                    chat_tools,
                    chat_seed,
                    selector,
                    service_tier,
                    conversation_id,
                    cwd,
                    allowed_tool_names,
                    task_launch.clone(),
                    task_owner.clone(),
                )
                .await;
            // last checkpoint. the launch can be cancelled after the final
            // in-flight check and before the caller registers the conversation;
            // if the caller is gone, nothing else will ever own this session.
            let result = match result {
                Ok((conversation, _turn)) if task_launch.cancelled() => {
                    stop_session(&conversation.session_id).await;
                    remove_conversation_dir(&state.0.root, &conversation.cwd);
                    task_launch.mark_cleaned();
                    Err(ApiError::bad_gateway("the model launch was cancelled"))
                }
                other => other,
            };
            // the launch is over either way: deregister before waking anyone
            // waiting on it, so a cancel can never observe a finished launch
            // that is still listed as in progress.
            state.0.registry.lock().await.launches.remove(&launch_key);
            task_launch.finish();
            result
        });

        let mut claim = LaunchClaim {
            launch: launch.clone(),
            claimed: false,
        };
        let joined = handle.await;
        claim.claim();
        match joined {
            Ok(result) => result,
            Err(error) => Err(ApiError::internal(format!("launch task failed: {error}"))),
        }
    }

    /// The launch body. Owns its own teardown at every exit, cancelled or not.
    #[allow(clippy::too_many_arguments)]
    async fn run_launch(
        &self,
        model: String,
        kind: ConversationKind,
        prompt: String,
        dynamic_tools: Vec<Value>,
        chat_tools: Vec<Value>,
        chat_seed: Option<ChatSeed>,
        selector: ModelSelector,
        service_tier: Option<String>,
        conversation_id: String,
        cwd: PathBuf,
        allowed_tool_names: Vec<String>,
        launch: LaunchState,
        owner: Option<String>,
    ) -> ApiResult<(Arc<Conversation>, CompletedTurn)> {
        let config_cwd = self.0.config_cwd.clone();
        let spawn_cwd = cwd.clone();
        // The account provider this selector launches under, read from the
        // runner catalog without resolving anything. Config snapshot IO stays
        // off the async worker.
        let hint_selector = selector.clone();
        let hint_config = config_cwd.clone();
        let (provider_hint, permissions) = tokio::task::spawn_blocking(move || {
            let snapshot = crate::config_engine::runtime_snapshot(&hint_config)
                .context("load model-api runner configuration")?;
            let permissions = snapshot
                .default_launch_permissions()
                .context("model API workers require authorization.default_permissions")?;
            Ok::<_, anyhow::Error>((
                provider_hint_for_selector(&snapshot, &hint_selector),
                permissions.to_owned(),
            ))
        })
        .await
        .map_err(|error| ApiError::internal(format!("model account hint task failed: {error}")))?
        .map_err(|error| ApiError::bad_gateway(format!("could not start `{model}`: {error:#}")))?;
        let model_key = selector.key();
        // explicit tiers ride the canonical options so runner-schema
        // validation and the native `service_tier="..."` encoding apply;
        // omitted keeps the configured default.
        let mut request = selector.spawn_request(config_cwd, prompt, service_tier.clone());
        request.permissions = Some(permissions);
        // The run's admission request: the caller's `--account` binding when
        // named, otherwise the historical `project` routing. The first
        // launch resolves this once and pins it; later launches arrive here
        // already rewritten to the fixed binding by `prebind`.
        request.account = self.0.account_admission.selector.clone();
        request.account_strategy = self.0.account_admission.strategy;
        request.account_pool = self.0.account_admission.pool.clone();
        request.env.insert(
            crate::session::WORKFLOW_ENV.to_string(),
            serde_json::to_string(&self.0.workflow)
                .map_err(|error| ApiError::internal(error.to_string()))?,
        );
        // A bound run reuses its account without resolving; a first launch
        // keeps the run admission request below and pins through `postbind`
        // after it resolves.
        self.0
            .run_bindings
            .prebind(&model_key, provider_hint.as_deref(), &mut request);
        let bindings = self.0.run_bindings.clone();
        let started_ms = crate::session::now_ms();
        let launch_account_slot: Arc<StdMutex<Option<LaunchAccountMetadata>>> =
            Arc::new(StdMutex::new(None));
        let slot = launch_account_slot.clone();
        let spawn_result = spawn::run_session_start(move |startup_deadline| {
            // One bound resolution: first admission, then — only when a
            // concurrent first launch bound this provider meanwhile — the
            // fixed-winner correction pinned to the already-selected
            // runner, rechecked against the binding before spawning.
            let mut resolved = resolve_bound_spawn_request(
                &mut request,
                &bindings,
                &model_key,
                provider_hint.as_deref(),
            )?;
            *slot.lock().expect("launch account slot lock poisoned") =
                resolved.launch_account.clone();
            resolved.cwd = Some(spawn_cwd.clone());
            isolate_resolved_spawn(
                &mut resolved,
                &spawn_cwd,
                &dynamic_tools,
                chat_seed.as_ref(),
            )?;
            let session_id = spawn::spawn_detached_with_deadline(
                &resolved,
                startup_deadline,
                spawn::SESSION_START_TIMEOUT,
                None,
            )?;
            // api conversations are owned by this server, not by the agent that
            // happened to launch it. leaving the implicit parent attached lets
            // messages to that agent enter the provider conversation while an
            // api request is in flight.
            crate::session::detach_parent(&session_id)
                .context("detach model-api conversation from launcher")?;
            Ok::<_, anyhow::Error>(session_id)
        })
        .await;
        let launch_account = launch_account_slot
            .lock()
            .expect("launch account slot lock poisoned")
            .clone();
        let session_id = match spawn_result {
            Ok(session_id) => session_id,
            Err(error) => {
                stop_sessions_in_cwd(&cwd).await;
                remove_conversation_dir(&self.0.root, &cwd);
                launch.mark_cleaned();
                return Err(ApiError::bad_gateway(format!(
                    "could not start `{model}`: {error:#}"
                )));
            }
        };
        // the session exists now, so a cancel that arrives from here on has
        // something concrete to reap.
        launch.publish_session(&session_id);
        if launch.cancelled() {
            stop_session(&session_id).await;
            remove_conversation_dir(&self.0.root, &cwd);
            launch.mark_cleaned();
            return Err(ApiError::bad_gateway("the model launch was cancelled"));
        }

        // the session is live and its turn is running, so a cancel from here on
        // is acted on where it arrives rather than after the turn finishes.
        let awaited = tokio::select! {
            biased;
            () = launch.cancelled_await() => None,
            turn = await_model_turn(
                &session_id,
                0,
                started_ms,
                self.0.turn_timeout,
                &allowed_tool_names,
            ) => Some(turn),
        };
        let turn = match awaited {
            None => {
                let _ = tokio::task::spawn_blocking({
                    let session_id = session_id.clone();
                    move || interrupt_native_turn(&session_id)
                })
                .await;
                stop_session(&session_id).await;
                remove_conversation_dir(&self.0.root, &cwd);
                launch.mark_cleaned();
                return Err(ApiError::bad_gateway("the model launch was cancelled"));
            }
            Some(Ok(turn)) => turn,
            Some(Err(error)) => {
                stop_session(&session_id).await;
                remove_conversation_dir(&self.0.root, &cwd);
                launch.mark_cleaned();
                return Err(error);
            }
        };
        if launch.cancelled() {
            stop_session(&session_id).await;
            remove_conversation_dir(&self.0.root, &cwd);
            launch.mark_cleaned();
            return Err(ApiError::bad_gateway("the model launch was cancelled"));
        }
        let conversation = Arc::new(Conversation {
            id: conversation_id,
            session_id,
            model,
            service_tier,
            cwd,
            kind,
            gate: Arc::new(Mutex::new(())),
            closed: AtomicBool::new(false),
            in_flight: AtomicBool::new(false),
            // the launch turn's owner is bound the moment the conversation
            // exists, so the first turn — which can return pending tool calls
            // straight out of a launch — is cancellable by its owner.
            owner_state: StdMutex::new(TurnOwner {
                owner,
                request_seq: 1,
                next_seq: 1,
                needs_replacement: false,
            }),
            last_used_ms: AtomicU64::new(crate::session::now_ms()),
            last_response_id: StdMutex::new(None),
            chat_history: StdMutex::new(Vec::new()),
            chat_tool_continuation: StdMutex::new(None),
            chat_tools,
            // the account receipt for every response on this conversation,
            // stable across replacements because the run binding pins it.
            account_provider: launch_account
                .as_ref()
                .map(|account| account.provider.clone()),
            account_name: launch_account
                .as_ref()
                .and_then(|account| account.name.clone()),
        });
        Ok((conversation, turn))
    }

    /// Bind the cancellation owner for this request, run the turn, then disarm
    /// the guard on the single return path. Splitting the body out is what makes
    /// `settle()` provably reached on every outcome rather than depending on a
    /// dozen scattered return arms staying correct.
    async fn continue_conversation_locked(
        &self,
        conversation: &Arc<Conversation>,
        prompt: Option<String>,
        tool_results: &[(String, String)],
        allowed_tool_names: &[String],
        owner: Option<String>,
    ) -> ApiResult<CompletedTurn> {
        if conversation.closed.load(Ordering::Acquire) {
            return Err(ApiError::invalid(
                "the Team Machine conversation has expired",
                None,
            ));
        }
        let mut flight = Flight::start(conversation, owner);
        let result = self
            .continue_turn_inner(conversation, prompt, tool_results, allowed_tool_names)
            .await;
        flight.settle();
        result
    }

    async fn continue_turn_inner(
        &self,
        conversation: &Arc<Conversation>,
        prompt: Option<String>,
        tool_results: &[(String, String)],
        allowed_tool_names: &[String],
    ) -> ApiResult<CompletedTurn> {
        if let Some(prompt) = prompt.as_deref() {
            validate_prompt(prompt)?;
        }
        if prompt.is_none() && tool_results.is_empty() {
            return Err(ApiError::internal(
                "continued model turn needs a prompt or tool results",
            ));
        }
        let is_tool_continuation = !tool_results.is_empty();
        if is_tool_continuation {
            let continuation = conversation
                .chat_tool_continuation
                .lock()
                .expect("chat tool continuation lock poisoned")
                .clone();
            match chat_tool_retry(continuation.as_ref(), tool_results, prompt.as_deref())? {
                ChatToolRetry::Complete(completed) => return Ok(completed),
                ChatToolRetry::Resume {
                    after_seq,
                    started_ms,
                } => {
                    let completed = await_model_turn(
                        &conversation.session_id,
                        after_seq,
                        started_ms,
                        self.0.turn_timeout,
                        allowed_tool_names,
                    )
                    .await;
                    match completed {
                        Ok(completed) => {
                            if let Some(current) = conversation
                                .chat_tool_continuation
                                .lock()
                                .expect("chat tool continuation lock poisoned")
                                .as_mut()
                                && current.tool_results == tool_results
                            {
                                current.completed = Some(completed.clone());
                            }
                            return Ok(completed);
                        }
                        Err(error) => {
                            let mut current = conversation
                                .chat_tool_continuation
                                .lock()
                                .expect("chat tool continuation lock poisoned");
                            if error.status != StatusCode::GATEWAY_TIMEOUT
                                && current
                                    .as_ref()
                                    .is_some_and(|current| current.tool_results == tool_results)
                            {
                                *current = None;
                            }
                            return Err(error);
                        }
                    }
                }
                ChatToolRetry::New => {}
            }
        }

        let record = crate::session::load_record(&conversation.session_id)
            .map_err(|error| ApiError::bad_gateway(format!("load model session: {error:#}")))?;
        if !crate::session::is_record_live(&record) {
            return Err(ApiError::bad_gateway(
                "the model session is no longer running",
            ));
        }
        let cursor = crate::events::last_seq(&record.events_path)
            .map_err(|error| ApiError::internal(format!("read model event cursor: {error:#}")))?;
        let started_ms = crate::session::now_ms();
        if is_tool_continuation {
            validate_pending_codex_tool_results(conversation, record.harness, tool_results)?;
        }
        // a pending dynamic call keeps the native turn active. steer it before
        // returning results so the next model step sees the appended input.
        if let Some(prompt) = prompt.as_deref() {
            if !is_tool_continuation {
                *conversation
                    .chat_tool_continuation
                    .lock()
                    .expect("chat tool continuation lock poisoned") = None;
            }
            let message_id = format!("model-api:{}", crate::federation::random_hex(12));
            let reply = crate::control::inject_send(
                &conversation.session_id,
                prompt,
                true,
                None,
                Some(&message_id),
                InjectSendOptions {
                    bypass_human_input: true,
                    urgent: false,
                    actor: None,
                },
                record.harness,
            )
            .map_err(|error| ApiError::bad_gateway(format!("send model turn: {error:#}")))?;
            match reply {
                SendReply::Delivered => {}
                SendReply::QueuedMidTurn(_) if is_tool_continuation => {
                    return Err(ApiError::bad_gateway(
                        "tool-result follow-up must be steered into the active native turn",
                    ));
                }
                // a model session that is mid-turn holds the paste and picks it
                // up when that turn ends, which is delivery, not a gateway
                // failure.
                SendReply::QueuedMidTurn(_) => {}
                SendReply::LegacyInserted => {
                    return Err(ApiError::bad_gateway(
                        "the model session uses an obsolete delivery protocol",
                    ));
                }
                SendReply::QuestionRejected(_) => {
                    return Err(ApiError::bad_gateway(
                        "the model session is waiting for interactive input",
                    ));
                }
                SendReply::HumanInputPending => {
                    return Err(ApiError::bad_gateway(
                        "the model session has unsubmitted terminal input",
                    ));
                }
                SendReply::PendingStartup => {
                    return Err(ApiError::bad_gateway(
                        "the model session has not finished starting",
                    ));
                }
                // the text is saved in the composer and may still submit, so the
                // refusal says not to retry: a retry would paste it again.
                SendReply::ParkedUnsubmitted(reason) => {
                    return Err(ApiError::bad_gateway(format!(
                        "the model turn is parked unsubmitted in the session composer; do not retry, it may still start: {reason}"
                    ))
                    .no_retry());
                }
                SendReply::SubmissionBusy(reason) | SendReply::TransportRejected(reason) => {
                    return Err(ApiError::bad_gateway(format!(
                        "the model transport rejected the turn: {reason}"
                    )));
                }
            }
        }
        if is_tool_continuation {
            *conversation
                .chat_tool_continuation
                .lock()
                .expect("chat tool continuation lock poisoned") = Some(ChatToolContinuation {
                tool_results: tool_results.to_vec(),
                prompt,
                after_seq: cursor,
                started_ms,
                completed: None,
                committed_to_history: false,
            });
            for (call_id, output) in tool_results {
                if let Err(error) = crate::control::complete_codex_dynamic_tool(
                    &conversation.session_id,
                    call_id,
                    output,
                    true,
                ) {
                    *conversation
                        .chat_tool_continuation
                        .lock()
                        .expect("chat tool continuation lock poisoned") = None;
                    return Err(ApiError::bad_gateway(format!(
                        "return Codex tool result: {error:#}"
                    )));
                }
            }
        }
        let completed = await_model_turn(
            &conversation.session_id,
            cursor,
            started_ms,
            self.0.turn_timeout,
            allowed_tool_names,
        )
        .await;
        if is_tool_continuation {
            match &completed {
                Ok(completed) => {
                    if let Some(current) = conversation
                        .chat_tool_continuation
                        .lock()
                        .expect("chat tool continuation lock poisoned")
                        .as_mut()
                        && current.tool_results == tool_results
                    {
                        current.completed = Some(completed.clone());
                    }
                }
                Err(error) => {
                    let mut current = conversation
                        .chat_tool_continuation
                        .lock()
                        .expect("chat tool continuation lock poisoned");
                    if error.status != StatusCode::GATEWAY_TIMEOUT
                        && current
                            .as_ref()
                            .is_some_and(|current| current.tool_results == tool_results)
                    {
                        *current = None;
                    }
                }
            }
        }
        completed
    }

    async fn register(&self, conversation: Arc<Conversation>) {
        self.0
            .registry
            .lock()
            .await
            .conversations
            .insert(conversation.id.clone(), conversation);
    }

    async fn register_chat(
        &self,
        conversation: Arc<Conversation>,
        affinity: Option<&str>,
        replaced_conversation_id: Option<&str>,
    ) {
        let mut registry = self.0.registry.lock().await;
        if let Some(replaced_conversation_id) = replaced_conversation_id {
            for mapped_conversation_id in registry.chat_affinity_to_conversation.values_mut() {
                if mapped_conversation_id == replaced_conversation_id {
                    *mapped_conversation_id = conversation.id.clone();
                }
            }
        }
        if let Some(affinity) = affinity {
            registry
                .chat_affinity_to_conversation
                .insert(affinity.to_string(), conversation.id.clone());
        }
        registry
            .conversations
            .insert(conversation.id.clone(), conversation);
    }

    async fn conversation(&self, id: &str, kind: ConversationKind) -> ApiResult<Arc<Conversation>> {
        let conversation = self
            .0
            .registry
            .lock()
            .await
            .conversations
            .get(id)
            .cloned()
            .ok_or_else(|| {
                ApiError::invalid("unknown or expired Team Machine conversation", None)
            })?;
        if conversation.kind != kind {
            return Err(ApiError::invalid(
                "the conversation belongs to a different API endpoint",
                None,
            ));
        }
        Ok(conversation)
    }

    async fn conversation_for_response(&self, response_id: &str) -> ApiResult<Arc<Conversation>> {
        let registry = self.0.registry.lock().await;
        let conversation_id = registry
            .response_to_conversation
            .get(response_id)
            .ok_or_else(|| {
                ApiError::invalid(
                    "previous_response_id is unknown, expired, or not the latest response",
                    Some("previous_response_id"),
                )
            })?;
        registry
            .conversations
            .get(conversation_id)
            .cloned()
            .ok_or_else(|| ApiError::invalid("the previous response has expired", None))
    }

    async fn conversation_for_chat_affinity(&self, affinity: &str) -> Option<Arc<Conversation>> {
        let registry = self.0.registry.lock().await;
        let conversation_id = registry.chat_affinity_to_conversation.get(affinity)?;
        registry.conversations.get(conversation_id).cloned()
    }

    async fn register_response(&self, conversation: &Arc<Conversation>, response_id: &str) {
        *conversation
            .last_response_id
            .lock()
            .expect("response id lock poisoned") = Some(response_id.to_string());
        let mut registry = self.0.registry.lock().await;
        registry
            .response_to_conversation
            .retain(|_, id| id != &conversation.id);
        registry
            .response_to_conversation
            .insert(response_id.to_string(), conversation.id.clone());
    }

    async fn idle_cleanup_loop(&self) {
        let interval = self
            .0
            .idle_timeout
            .div_f32(2.0)
            .clamp(Duration::from_secs(1), Duration::from_secs(60));
        while !self.0.shutting_down.load(Ordering::Acquire) {
            tokio::time::sleep(interval).await;
            self.cleanup_expired().await;
        }
    }

    async fn cleanup_expired(&self) {
        let now = crate::session::now_ms();
        let timeout_ms = self.0.idle_timeout.as_millis() as u64;
        let candidates = self
            .0
            .registry
            .lock()
            .await
            .conversations
            .values()
            .filter(|conversation| {
                if conversation.in_flight.load(Ordering::Acquire) {
                    return false;
                }
                let expired = now.saturating_sub(conversation.last_used_ms.load(Ordering::Acquire))
                    >= timeout_ms;
                let dead_or_wedged = crate::session::load_record(&conversation.session_id)
                    .map(|r| {
                        r.state == crate::state::State::LimitWedged
                            || !crate::session::is_record_live(&r)
                    })
                    .unwrap_or(true);
                expired || dead_or_wedged
            })
            .cloned()
            .collect::<Vec<_>>();
        for conversation in candidates {
            let Ok(_gate) = conversation.gate.clone().try_lock_owned() else {
                continue;
            };
            if conversation.in_flight.load(Ordering::Acquire) {
                continue;
            }
            let still_expired =
                now.saturating_sub(conversation.last_used_ms.load(Ordering::Acquire)) >= timeout_ms;
            let dead_or_wedged = crate::session::load_record(&conversation.session_id)
                .map(|r| {
                    r.state == crate::state::State::LimitWedged
                        || !crate::session::is_record_live(&r)
                })
                .unwrap_or(true);
            if !still_expired && !dead_or_wedged {
                continue;
            }
            conversation.closed.store(true, Ordering::Release);
            self.remove_from_registry(&conversation.id).await;
            self.cleanup_conversation(&conversation).await;
        }
    }

    async fn remove_from_registry(&self, conversation_id: &str) {
        let mut registry = self.0.registry.lock().await;
        registry.conversations.remove(conversation_id);
        registry
            .response_to_conversation
            .retain(|_, id| id != conversation_id);
        registry
            .chat_affinity_to_conversation
            .retain(|_, id| id != conversation_id);
    }

    async fn cleanup_conversation(&self, conversation: &Conversation) {
        stop_session(&conversation.session_id).await;
        remove_conversation_dir(&self.0.root, &conversation.cwd);
    }

    async fn discard_conversation(&self, conversation: &Arc<Conversation>) {
        conversation.closed.store(true, Ordering::Release);
        self.remove_from_registry(&conversation.id).await;
        self.cleanup_conversation(conversation).await;
    }

    async fn shutdown(&self) {
        self.0.shutting_down.store(true, Ordering::Release);
        let conversations = {
            let mut registry = self.0.registry.lock().await;
            registry.response_to_conversation.clear();
            registry.chat_affinity_to_conversation.clear();
            registry
                .conversations
                .drain()
                .map(|(_, conversation)| conversation)
                .collect::<Vec<_>>()
        };
        for conversation in conversations {
            conversation.closed.store(true, Ordering::Release);
            self.cleanup_conversation(&conversation).await;
        }
        remove_conversation_dir(
            self.0.root.parent().unwrap_or(self.0.root.as_path()),
            &self.0.root,
        );
    }
}

fn validate_pending_codex_tool_results(
    conversation: &Conversation,
    harness: crate::harness::Harness,
    tool_results: &[(String, String)],
) -> ApiResult<()> {
    if harness != crate::harness::Harness::Codex {
        return Err(ApiError::bad_gateway(
            "provider-native function results require a Codex conversation",
        ));
    }
    let pending =
        crate::control::codex_model_api_snapshot(&conversation.session_id).map_err(|error| {
            ApiError::bad_gateway(format!("read pending Codex tool calls: {error:#}"))
        })?;
    let history = conversation
        .chat_history
        .lock()
        .expect("chat history lock poisoned");
    let exposed = history
        .last()
        .and_then(|message| message.tool_calls.as_deref())
        .unwrap_or_default();
    validate_codex_tool_result_ids(&pending.tool_calls, exposed, tool_results)
}

fn validate_codex_tool_result_ids(
    pending: &[CodexDynamicToolCall],
    exposed: &[Value],
    tool_results: &[(String, String)],
) -> ApiResult<()> {
    let mut pending_ids = pending
        .iter()
        .map(|call| call.call_id.as_str())
        .collect::<Vec<_>>();
    pending_ids.sort_unstable();
    let mut exposed_ids = exposed
        .iter()
        .filter_map(|call| call.get("id").and_then(Value::as_str))
        .collect::<Vec<_>>();
    exposed_ids.sort_unstable();
    let mut result_ids = tool_results
        .iter()
        .map(|(call_id, _)| call_id.as_str())
        .collect::<Vec<_>>();
    result_ids.sort_unstable();
    if result_ids.windows(2).any(|ids| ids[0] == ids[1]) {
        return Err(ApiError::invalid(
            "tool results contain a duplicate tool_call_id",
            Some("messages"),
        ));
    }
    if exposed_ids.is_empty()
        || exposed_ids.windows(2).any(|ids| ids[0] == ids[1])
        || exposed_ids
            .iter()
            .any(|call_id| pending_ids.binary_search(call_id).is_err())
    {
        return Err(ApiError::bad_gateway(
            "the Codex tool-call state diverged from the prior assistant response",
        ));
    }
    if exposed_ids != result_ids {
        return Err(ApiError::invalid(
            format!(
                "tool results must answer every tool call from the prior assistant message exactly once; expected=[{}]; received=[{}]",
                exposed_ids.join(","),
                result_ids.join(",")
            ),
            Some("messages"),
        ));
    }
    Ok(())
}

#[derive(Clone)]
enum ModelSelector {
    Runner(String),
    Group(String),
}

impl ModelSelector {
    fn key(&self) -> String {
        match self {
            Self::Runner(runner) => format!("runner:{runner}"),
            Self::Group(group) => format!("group:{group}"),
        }
    }
}

impl ModelSelector {
    fn parse(model: &str) -> ApiResult<Self> {
        if let Some(runner) = model.strip_prefix("runner:")
            && !runner.is_empty()
        {
            return Ok(Self::Runner(runner.to_string()));
        }
        if let Some(group) = model.strip_prefix("group:")
            && !group.is_empty()
        {
            return Ok(Self::Group(group.to_string()));
        }
        Err(ApiError::invalid(
            "model must use `runner:<id>` or `group:<id>`",
            Some("model"),
        ))
    }

    /// Build the canonical launch request. An explicit tier rides the
    /// structured `service-tier` option unchanged, so runner-schema
    /// validation and the codex `service_tier="..."` encoding apply; an
    /// omitted tier leaves options empty and the configured default stands.
    /// No model or group substitution happens here.
    fn spawn_request(
        self,
        cwd: PathBuf,
        prompt: String,
        service_tier: Option<String>,
    ) -> SpawnRequest {
        let (runner, group) = match self {
            Self::Runner(runner) => (Some(runner), None),
            Self::Group(group) => (None, Some(group)),
        };
        let mut options = BTreeMap::new();
        if let Some(tier) = service_tier {
            options.insert(
                "service-tier".to_string(),
                crate::config_engine::OptionValue::String(tier),
            );
        }
        SpawnRequest {
            launch: crate::commands::spawn::LaunchSpec {
                runner,
                group,
                options,
                account: Some("project".to_string()),
                prompt_override: Some(prompt),
                ..Default::default()
            },
            finish_notice_muted: false,
            spawner_id: None,
            cwd: Some(cwd),
            target_cwd: None,
            cwd_implicit: false,
            // the config cwd is authoritative: it names where configuration
            // loads from, not a checkout to remap. resolving it through the
            // git-derived project mapping would shell git onto the config
            // volume on the launch path (a stalled volume stranded every
            // launch); the conversation cwd is assigned after resolution.
            exec_explicit_cwd: true,
            // the api daemon launches only on the host it was started on, so
            // the request names that host: a machine policy that requires an
            // explicit machine accepts it, an excluded one still refuses.
            machine: crate::machine::this_machine_id(),
            here: false,
            parent_id: None,
            adopt_session_id: None,
            kept_brief: None,
            command: Vec::new(),
            inline_mode: None,
            inline_capture_provider_raw: None,
            sidecars_off: true,
            throttle_interval_ms: None,
            lifecycle_managed: false,
            dry_run: false,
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
        }
    }
}

/// Normalize one explicit tier: trimmed, never empty. `None` stays `None`
/// and keeps the runner's configured default at launch.
fn parse_service_tier(raw: Option<&str>) -> ApiResult<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let tier = raw.trim().to_string();
    if tier.is_empty() {
        return Err(ApiError::invalid(
            "service_tier must not be empty",
            Some("service_tier"),
        ));
    }
    if tier.len() > 64 {
        return Err(ApiError::invalid(
            "service_tier must be at most 64 characters",
            Some("service_tier"),
        ));
    }
    Ok(Some(tier))
}

/// Continuation guard shared by both endpoints: the stored launch tier and
/// the requested tier must match exactly, `None` included. Anything else
/// refuses instead of silently keeping the old tier or switching to the
/// new one on a live native thread.
fn service_tier_conflicts(stored: Option<&str>, requested: Option<&str>) -> bool {
    stored != requested
}

/// resolve catalog metadata for a listed id or a runner shorthand
/// (`runner:codex-sol-medium`, `runner:sol:medium`) whose base runner is
/// listed, the same specs `tm run --runner` accepts; the launch plan applies
/// the shorthand's options.
fn catalog_model(
    models: &[ModelObject],
    model: &str,
    base_runner: impl FnOnce(&str) -> Option<String>,
) -> Option<ModelObject> {
    let listed = |id: &str| models.iter().find(|candidate| candidate.id == id);
    let metadata = match listed(model) {
        Some(metadata) => metadata,
        None => {
            let spec = model
                .strip_prefix("runner:")
                .filter(|spec| !spec.is_empty())?;
            let base = base_runner(spec)?;
            listed(&format!("runner:{base}"))?
        }
    };
    Some(ModelObject {
        id: model.to_string(),
        ..metadata.clone()
    })
}

fn available_model_objects(config_cwd: &FsPath, created: u64) -> Result<Vec<ModelObject>> {
    let snapshot = crate::config_engine::runtime_snapshot(config_cwd)?;
    let catalog = snapshot.public_runner_catalog();
    let supported = catalog
        .runners
        .iter()
        .filter(|runner| runner_is_isolatable(runner))
        .map(|runner| (runner.id.as_str(), runner))
        .collect::<HashMap<_, _>>();
    let mut models = catalog
        .runners
        .iter()
        .filter(|runner| runner_is_isolatable(runner))
        .map(|runner| ModelObject {
            id: format!("runner:{}", runner.id),
            object: "model",
            created,
            owned_by: model_owned_by(runner),
            supports_function_calls: runner_supports_function_calls(runner),
        })
        .collect::<Vec<_>>();
    for group in snapshot.public_runner_groups() {
        let available_members = group
            .runners()
            .filter_map(|id| catalog.runners.iter().find(|runner| &runner.id == id))
            .filter(|runner| runner.available)
            .collect::<Vec<_>>();
        if !available_members.is_empty()
            && available_members
                .iter()
                .all(|runner| supported.contains_key(runner.id.as_str()))
        {
            models.push(ModelObject {
                id: format!("group:{}", group.id),
                object: "model",
                created,
                owned_by: "team-machine".to_string(),
                supports_function_calls: available_members
                    .iter()
                    .all(|runner| runner_supports_function_calls(runner)),
            });
        }
    }
    Ok(models)
}

/// Who owns a model object: the configured backend, not the harness binary.
/// A Muse runner on the `claude` adapter is owned by `team-machine/meta`,
/// while a genuine Claude runner with no presentation override keeps
/// `team-machine/claude`.
fn model_owned_by(runner: &PublicRunner) -> String {
    format!(
        "team-machine/{}",
        runner
            .presentation
            .provider
            .as_deref()
            .unwrap_or(&runner.adapter)
    )
}

fn runner_is_isolatable(runner: &PublicRunner) -> bool {
    runner.available
        && runner.mode == RunnerMode::Control
        && runner.capture_provider_raw
        && matches!(runner.adapter.as_str(), "claude" | "codex" | "pi")
}

fn runner_supports_function_calls(runner: &PublicRunner) -> bool {
    runner.adapter == "codex"
}

fn isolate_resolved_spawn(
    request: &mut SpawnRequest,
    cwd: &FsPath,
    dynamic_tools: &[Value],
    chat_seed: Option<&ChatSeed>,
) -> Result<()> {
    let runner_id = request
        .launch
        .runner
        .as_deref()
        .context("resolved model launch has no runner")?;
    let config_cwd = request
        .env
        .get("TM_CONFIG_CONTEXT")
        .map(PathBuf::from)
        .context("resolved model launch has no config context")?;
    let revision = request
        .env
        .get("TM_CONFIG_REVISION")
        .context("resolved model launch has no config revision")?;
    let snapshot = crate::config_engine::runtime_snapshot_at_revision(&config_cwd, revision)?;
    let runner = snapshot
        .public_runner_catalog()
        .runners
        .into_iter()
        .find(|runner| runner.id == runner_id)
        .with_context(|| format!("resolved runner `{runner_id}` disappeared"))?;
    if !runner_is_isolatable(&runner) {
        bail!(
            "runner `{runner_id}` uses adapter `{}` which has no model-api isolation contract",
            runner.adapter
        );
    }
    request
        .env
        .insert("TM_MODEL_API_ISOLATED".to_string(), "1".to_string());
    if !dynamic_tools.is_empty() {
        if !runner_supports_function_calls(&runner) {
            bail!(
                "runner `{runner_id}` uses adapter `{}`, which does not expose provider-native API functions",
                runner.adapter
            );
        }
        request.env.insert(
            MODEL_API_DYNAMIC_TOOLS_ENV.to_string(),
            serde_json::to_string(dynamic_tools).context("encode Codex dynamic tools")?,
        );
    }
    let harness = match runner.adapter.as_str() {
        "claude" => crate::harness::Harness::Claude,
        "codex" => crate::harness::Harness::Codex,
        "pi" => crate::harness::Harness::Pi,
        _ => unreachable!("runner isolation checked above"),
    };
    let contract_path = |env: &BTreeMap<String, String>| {
        let mut all = crate::harness_contract::ambient_environment();
        all.extend(env.clone());
        crate::harness_contract::instruction_path(harness, &all)
    };
    let account_contract = contract_path(&request.env)?;
    match harness {
        crate::harness::Harness::Claude => isolate_claude(request, cwd)?,
        crate::harness::Harness::Codex => {
            isolate_codex(request, cwd, chat_seed)?;
            if let Some(seed) = chat_seed {
                request.prompt_override = Some(seed.prompt.clone());
                if !seed.history.is_empty() {
                    let path = cwd.join("codex-history.json");
                    fs::write(&path, serde_json::to_vec(&seed.history)?)?;
                    request.env.insert(
                        crate::activity::MODEL_API_HISTORY_ENV.to_string(),
                        path.to_string_lossy().into_owned(),
                    );
                }
            }
        }
        _ => isolate_pi(request),
    }
    // every launch verifies the global contract in its own native home, so an
    // isolated home carries the account's applied copy.
    if let (Some(source), Some(target)) = (account_contract, contract_path(&request.env)?)
        && source != target
    {
        fs::copy(&source, &target).with_context(|| {
            format!(
                "carry the global contract from {} into {}",
                source.display(),
                target.display()
            )
        })?;
    }
    Ok(())
}

fn isolate_claude(request: &mut SpawnRequest, cwd: &FsPath) -> Result<()> {
    let original = request
        .env
        .get("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .context("Claude runner has no CLAUDE_CONFIG_DIR for account auth")?;
    let isolated = cwd.join("claude-home");
    crate::headless_cli::bootstrap_isolated_claude_home(&original, &isolated, cwd)?;
    request.env.insert(
        "CLAUDE_CONFIG_DIR".to_string(),
        isolated.to_string_lossy().into_owned(),
    );
    request.env.insert(
        "TM_CLAUDE_CONFIG".to_string(),
        isolated.to_string_lossy().into_owned(),
    );
    let transcript_session_id = crate::headless_cli::generate_uuid_v4();
    request.env.insert(
        CLAUDE_TRANSCRIPT_SESSION_ENV.to_string(),
        transcript_session_id.clone(),
    );
    strip_options(
        &mut request.command,
        &[
            ("--allowedTools", true),
            ("--allowed-tools", true),
            ("--tools", true),
            ("--disallowedTools", true),
            ("--disallowed-tools", true),
            ("--system-prompt", true),
            ("--append-system-prompt", true),
            ("--mcp-config", true),
            ("--agents", true),
            ("--profile", true),
            ("--permission-mode", true),
            ("--settings", true),
            ("--setting-sources", true),
            ("--session-id", true),
            ("--plugin-dir", true),
            ("--plugin-url", true),
            ("--add-dir", true),
            ("--chrome", false),
            ("--safe-mode", false),
            ("--bare", false),
            ("--dangerously-skip-permissions", false),
            ("--allow-dangerously-skip-permissions", false),
        ],
    );
    request.command.extend([
        "--tools".to_string(),
        String::new(),
        "--system-prompt".to_string(),
        MODEL_SYSTEM_PROMPT.to_string(),
        "--strict-mcp-config".to_string(),
        "--mcp-config".to_string(),
        "{\"mcpServers\":{}}".to_string(),
        "--agents".to_string(),
        "{}".to_string(),
        "--safe-mode".to_string(),
        "--session-id".to_string(),
        transcript_session_id,
        "--disable-slash-commands".to_string(),
        "--no-chrome".to_string(),
        "--permission-mode".to_string(),
        "dontAsk".to_string(),
    ]);
    Ok(())
}

fn isolate_codex(request: &mut SpawnRequest, cwd: &FsPath, seed: Option<&ChatSeed>) -> Result<()> {
    let original = request
        .env
        .get("CODEX_HOME")
        .map(PathBuf::from)
        .context("Codex runner has no CODEX_HOME for account auth")?;
    let receipt: Value = serde_json::from_str(
        request
            .env
            .get("TM_LAUNCH_RECEIPT")
            .context("Codex API launch has no model receipt")?,
    )?;
    let model = receipt["model"]
        .as_str()
        .context("Codex API launch receipt has no model")?;
    let cache_path = original.join("models_cache.json");
    let cache: Value = serde_json::from_slice(
        &fs::read(&cache_path)
            .with_context(|| format!("read Codex model catalog {}", cache_path.display()))?,
    )?;
    let catalog = codex_api_model_catalog(cache, model)?;
    let catalog_path = cwd.join("codex-models.json");
    fs::write(&catalog_path, serde_json::to_vec(&catalog)?)?;
    let isolated = cwd.join("codex-home");
    fs::create_dir(&isolated).with_context(|| format!("create {}", isolated.display()))?;
    restrict_directory(&isolated)?;
    let isolated_auth = isolated.join("auth.json");
    fs::copy(original.join("auth.json"), &isolated_auth)
        .with_context(|| format!("copy Codex account auth from {}", original.display()))?;
    restrict_file(&isolated_auth)?;
    let instructions_path = cwd.join("codex-system.md");
    let system = seed.map_or("", |seed| seed.system_instructions.as_str());
    let developer = seed.map_or("", |seed| seed.developer_instructions.as_str());
    fs::write(&instructions_path, MODEL_SYSTEM_PROMPT)
        .with_context(|| format!("write {}", instructions_path.display()))?;
    let live_instructions_path = cwd.join("codex-instructions.json");
    fs::write(
        &live_instructions_path,
        serde_json::to_vec(&json!({
            "baseInstructions": format!("{MODEL_SYSTEM_PROMPT}\n\n{system}"),
            "developerInstructions": developer,
        }))?,
    )?;
    request.env.insert(
        crate::activity::MODEL_API_INSTRUCTIONS_ENV.to_string(),
        live_instructions_path.to_string_lossy().into_owned(),
    );
    request.env.insert(
        "CODEX_HOME".to_string(),
        isolated.to_string_lossy().into_owned(),
    );
    strip_options(
        &mut request.command,
        &[
            ("-s", true),
            ("--sandbox", true),
            ("-a", true),
            ("--ask-for-approval", true),
            ("--search", false),
            ("--dangerously-bypass-approvals-and-sandbox", false),
            ("--dangerously-bypass-hook-trust", false),
        ],
    );
    request.command.extend([
        "--sandbox".to_string(),
        // built-in shell and workspace tools are disabled below. workspace-write
        // keeps Codex from treating the process sandbox as a restriction on the
        // caller-declared api functions, which execute in the client.
        "workspace-write".to_string(),
        "--ask-for-approval".to_string(),
        "never".to_string(),
        "-c".to_string(),
        format!(
            "model_instructions_file={}",
            toml::Value::String(instructions_path.to_string_lossy().into_owned())
        ),
        "-c".to_string(),
        format!(
            "model_catalog_json={}",
            toml::Value::String(catalog_path.to_string_lossy().into_owned())
        ),
        "-c".to_string(),
        "project_doc_max_bytes=0".to_string(),
        "-c".to_string(),
        // native collaboration tools use agents.enabled on current Codex.
        "agents.enabled=false".to_string(),
        "-c".to_string(),
        "project_root_markers=[]".to_string(),
        "-c".to_string(),
        "web_search=\"disabled\"".to_string(),
        "-c".to_string(),
        "include_apps_instructions=false".to_string(),
        "-c".to_string(),
        "include_permissions_instructions=false".to_string(),
        "-c".to_string(),
        "include_environment_context=false".to_string(),
        "-c".to_string(),
        "include_collaboration_mode_instructions=false".to_string(),
        "-c".to_string(),
        "tools.experimental_request_user_input.enabled=false".to_string(),
        "-c".to_string(),
        "skills.include_instructions=false".to_string(),
        "-c".to_string(),
        "mcp_servers={}".to_string(),
    ]);
    // client functions are advertised directly. native code-mode wrappers and
    // account apps would add tools outside the caller's API tool catalog.
    for feature in [
        "apps",
        "auth_elicitation",
        "browser_use",
        "code_mode",
        "code_mode_host",
        "code_mode_only",
        "computer_use",
        "goals",
        "hooks",
        "image_generation",
        "in_app_browser",
        "memories",
        "multi_agent",
        "plugins",
        "plugin_sharing",
        "shell_snapshot",
        "shell_tool",
        "skill_search",
        "sleep_tool",
        "skill_mcp_dependency_install",
        "tool_call_mcp_elicitation",
        "tool_suggest",
        "unified_exec",
        "view_image",
        "workspace_dependencies",
    ] {
        request.command.push("--disable".to_string());
        request.command.push(feature.to_string());
    }
    Ok(())
}

fn codex_api_model_catalog(cache: Value, selected_model: &str) -> Result<Value> {
    let mut models = cache["models"]
        .as_array()
        .context("Codex model catalog has no models array")?
        .clone();
    anyhow::ensure!(
        models.iter().any(|model| model["slug"] == selected_model),
        "Codex model catalog does not contain launch model `{selected_model}`"
    );
    for model in &mut models {
        let model = model
            .as_object_mut()
            .context("Codex model catalog contains a non-object model")?;
        // code-mode-only metadata hides client functions behind native exec,
        // which API isolation forbids. keep the caller's functions direct while
        // removing native patch, search and auxiliary tools.
        model.insert("tool_mode".into(), json!("direct"));
        model.insert("apply_patch_tool_type".into(), Value::Null);
        model.insert("experimental_supported_tools".into(), json!([]));
        model.insert("supports_search_tool".into(), Value::Bool(false));
    }
    Ok(json!({"models": models}))
}

fn isolate_pi(request: &mut SpawnRequest) {
    strip_options(
        &mut request.command,
        &[
            ("--tools", true),
            ("-t", true),
            ("--system-prompt", true),
            ("--append-system-prompt", true),
            ("--extension", true),
            ("-e", true),
            ("--skill", true),
            ("--prompt-template", true),
            ("--session", true),
            ("--session-dir", true),
        ],
    );
    request.command.extend([
        "--no-tools".to_string(),
        "--no-extensions".to_string(),
        "--no-skills".to_string(),
        "--no-prompt-templates".to_string(),
        "--no-context-files".to_string(),
        "--no-session".to_string(),
        "--system-prompt".to_string(),
        MODEL_SYSTEM_PROMPT.to_string(),
    ]);
}

fn strip_options(command: &mut Vec<String>, specs: &[(&str, bool)]) {
    let mut kept = Vec::with_capacity(command.len());
    let mut index = 0;
    while index < command.len() {
        let argument = &command[index];
        if let Some((_, takes_value)) = specs.iter().find(|(name, _)| argument == *name) {
            index += if *takes_value { 2 } else { 1 };
            continue;
        }
        if specs
            .iter()
            .any(|(name, takes_value)| *takes_value && argument.starts_with(&format!("{name}=")))
        {
            index += 1;
            continue;
        }
        kept.push(argument.clone());
        index += 1;
    }
    *command = kept;
}

async fn await_model_turn(
    session_id: &str,
    after_seq: u64,
    started_ms: u64,
    timeout: Duration,
    allowed_tool_names: &[String],
) -> ApiResult<CompletedTurn> {
    let started = tokio::time::Instant::now();
    let mut offset = 0;
    let mut seq_cursor = 0;
    let mut saw_work = false;
    let mut completed = false;
    let mut messages = Vec::new();
    let mut native_model = None;
    let mut usage = ModelUsage::default();
    let mut native_turn_id = None;
    loop {
        if started.elapsed() >= timeout {
            return Err(ApiError::gateway_timeout(format!(
                "model turn timed out after {} seconds",
                timeout.as_secs()
            )));
        }
        let mut record = crate::session::load_record(session_id)
            .map_err(|error| ApiError::bad_gateway(format!("load model session: {error:#}")))?;
        crate::session::enrich_pending_question_from_events(&mut record);
        if record.awaiting_answer {
            return Err(ApiError::bad_gateway(
                "model requested interactive input in a non-interactive API conversation",
            ));
        }
        let suffix = crate::events::read_indexed_suffix(&record.events_path, offset, seq_cursor)
            .map_err(|error| ApiError::internal(format!("read model events: {error:#}")))?;
        offset = suffix.end_offset;
        seq_cursor = suffix.end_seq;
        for (seq, event) in suffix.events {
            // imported history is journaled after startup with its original turn
            // identity. timestamps alone cannot identify the live native turn.
            match &event {
                Event::TurnStart {
                    turn_id, source, ..
                } if source == "codex_app_server" => {
                    native_turn_id = Some(turn_id.clone());
                }
                Event::TurnEnd {
                    turn_id, source, ..
                } if source == "codex_app_server" && native_turn_id.is_none() => {
                    native_turn_id = Some(turn_id.clone());
                }
                _ => {}
            }
            if seq <= after_seq || event.ts_ms() < started_ms {
                continue;
            }
            if let Event::Activity {
                turn_id, source, ..
            } = &event
                && source == "codex_session_log"
                && let Some(native_turn_id) = native_turn_id.as_deref()
                && turn_id.as_deref() != Some(native_turn_id)
            {
                continue;
            }
            match event {
                Event::TurnStart { .. } => saw_work = true,
                Event::TurnEnd { status, .. } => match status {
                    TurnStatus::Completed => completed = true,
                    TurnStatus::Interrupted => {
                        return Err(ApiError::bad_gateway("model turn was interrupted"));
                    }
                    TurnStatus::Errored => {
                        return Err(ApiError::bad_gateway("model turn failed"));
                    }
                    TurnStatus::Unknown => {}
                },
                Event::State { state, .. } => {
                    if state != SessionState::Idle {
                        saw_work = true;
                    }
                }
                Event::Activity { activity, .. } => match activity {
                    Activity::AssistantMessage { text, model, .. } => {
                        if !text.trim().is_empty() {
                            messages.push(text);
                        }
                        if model.is_some() {
                            native_model = model;
                        }
                    }
                    Activity::ModelUsage {
                        usage: turn_usage, ..
                    } if native_turn_id.is_none() => {
                        usage.input_tokens =
                            usage.input_tokens.saturating_add(turn_usage.input_tokens);
                        usage.cached_input_tokens = usage
                            .cached_input_tokens
                            .saturating_add(turn_usage.cached_input_tokens);
                        usage.output_tokens =
                            usage.output_tokens.saturating_add(turn_usage.output_tokens);
                        usage.reasoning_output_tokens = usage
                            .reasoning_output_tokens
                            .saturating_add(turn_usage.reasoning_output_tokens);
                    }
                    Activity::ToolCall { tool, .. } => {
                        if !allowed_tool_names.iter().any(|allowed| allowed == &tool) {
                            return Err(ApiError::bad_gateway(format!(
                                "isolated model attempted to call disabled tool `{tool}`"
                            )));
                        }
                    }
                    Activity::Question { .. } => {
                        return Err(ApiError::bad_gateway(
                            "model requested interactive input in a non-interactive API conversation",
                        ));
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if !crate::session::is_record_live(&record) {
            return Err(ApiError::bad_gateway(
                "model process ended, so the conversation cannot continue",
            ));
        }
        if let Some(turn_id) = native_turn_id.as_deref() {
            let snapshot =
                crate::control::codex_model_api_snapshot(session_id).map_err(|error| {
                    ApiError::bad_gateway(format!("read native Codex response snapshot: {error:#}"))
                })?;
            if snapshot.turn_id.as_deref() == Some(turn_id) {
                for call in &snapshot.tool_calls {
                    if !allowed_tool_names
                        .iter()
                        .any(|allowed| allowed == &call.name)
                    {
                        return Err(ApiError::bad_gateway(format!(
                            "model called unknown function `{}`",
                            call.name
                        )));
                    }
                    if !call.arguments.is_object() {
                        return Err(ApiError::bad_gateway(format!(
                            "model returned non-object arguments for `{}`",
                            call.name
                        )));
                    }
                }
                // calls wait for the native usage receipt that closes their
                // generation segment. final text also waits for native completion.
                if (!snapshot.tool_calls.is_empty() && snapshot.usage.is_some())
                    || (snapshot.completed && completed && !messages.is_empty())
                {
                    let usage = snapshot.usage.ok_or_else(|| {
                        ApiError::bad_gateway("native Codex completed without a usage receipt")
                    })?;
                    return Ok(CompletedTurn {
                        text: messages.join("\n\n"),
                        tool_calls: snapshot.tool_calls,
                        native_model,
                        usage,
                    });
                }
            }
        } else if !messages.is_empty()
            && (completed || (saw_work && record.state == SessionState::Idle))
        {
            return Ok(CompletedTurn {
                text: messages.join("\n\n"),
                tool_calls: Vec::new(),
                native_model,
                usage,
            });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Wait, bounded, for positive evidence that the native turn is over. This runs
/// inside the cancelling request, not as a background poller: it ends the
/// moment it has an answer or the deadline passes.
///
/// Correlation is by construction: the cursor is captured before the interrupt,
/// so a terminal event predating it is never credited to us, and a session runs
/// one turn at a time, so an event past that cursor cannot belong to a later
/// run while ours is still going.
///
/// Only a `TurnEnd` past the cursor counts. `state: idle` is never consulted:
/// it means 60s of silence, which a turn parked on an unanswered tool call
/// produces too, so it cannot tell a stopped turn from a live one. With no
/// terminal event the answer is `unknown`, which the caller treats as
/// unsettled.
async fn confirm_turn_stopped(
    session_id: &str,
    after_seq: u64,
    deadline: Duration,
) -> &'static str {
    let started = tokio::time::Instant::now();
    let mut offset = 0;
    let mut seq_cursor = 0;
    loop {
        let Ok(record) = crate::session::load_record(session_id) else {
            return "turn-ended";
        };
        if !crate::session::is_record_live(&record) {
            return "turn-ended";
        }
        if let Ok(suffix) =
            crate::events::read_indexed_suffix(&record.events_path, offset, seq_cursor)
        {
            offset = suffix.end_offset;
            seq_cursor = suffix.end_seq;
            for (seq, event) in suffix.events {
                if seq <= after_seq {
                    continue;
                }
                if matches!(event, Event::TurnEnd { .. }) {
                    return "turn-ended";
                }
            }
        }
        if started.elapsed() >= deadline {
            return "unknown";
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// End the live native turn on `session_id`, through whichever transport owns
/// the session. A codex app-server session is cancelled with the provider's own
/// `turn/interrupt` and nothing else: a PTY escape does not stop a turn that is
/// actively generating, so falling back to one after a native error would
/// report a cancel that did not happen.
///
/// Accepting this control is NOT evidence that the turn stopped; the caller
/// confirms that separately.
fn interrupt_native_turn(session_id: &str) -> Result<()> {
    let id = crate::session::resolve_id(session_id)?;
    let record = crate::session::load_record(&id)?;
    if !crate::session::is_record_live(&record) {
        // nothing to interrupt; the process is already gone.
        return Ok(());
    }
    match crate::control::delivery_transport(&record)? {
        crate::control::DeliveryTransport::CodexAppServer => {
            crate::control::interrupt_native_codex_turn(&id)
        }
        crate::control::DeliveryTransport::Composer => crate::commands::control_verbs::interrupt(
            &crate::commands::control_verbs::Target::Session(id),
        )
        .map(|_| ()),
        crate::control::DeliveryTransport::Starting => {
            anyhow::bail!("session `{id}` has not finished starting its transport")
        }
    }
}

async fn stop_session(session_id: &str) {
    let session_id = session_id.to_string();
    let _ = tokio::task::spawn_blocking(move || crate::commands::control_verbs::stop(&session_id))
        .await;
}

async fn stop_sessions_in_cwd(cwd: &FsPath) {
    let cwd = cwd.to_path_buf();
    let sessions = tokio::task::spawn_blocking(move || {
        crate::session::list_records(crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|record| crate::session::is_record_live(record) && FsPath::new(&record.cwd) == cwd)
        .map(|record| record.id)
        .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    for session_id in sessions {
        stop_session(&session_id).await;
    }
}

fn restrict_directory(path: &FsPath) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {}", path.display()))?;
    }
    Ok(())
}

fn restrict_file(path: &FsPath) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restrict {}", path.display()))?;
    }
    Ok(())
}

fn remove_conversation_dir(root: &FsPath, path: &FsPath) {
    if path != root && path.starts_with(root) {
        let claude_home = path.join("claude-home");
        if claude_home.is_dir() {
            crate::headless_cli::cleanup_isolated_claude_home(&claude_home);
        }
        let _ = fs::remove_dir_all(path);
    }
}

#[cfg(unix)]
fn pid_is_live(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as i32, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn pid_is_live(_pid: u32) -> bool {
    true
}

/// Sweep dead model-api server directories and reap any orphaned child sessions
/// left behind when their server process exited or was terminated without shutdown.
pub fn sweep_dead_servers() -> Result<usize> {
    let root_parent = crate::paths::state_dir()?.join("model-api");
    if !root_parent.is_dir() {
        return Ok(0);
    }
    let mut swept = 0;
    let entries = match fs::read_dir(&root_parent) {
        Ok(entries) => entries,
        Err(_) => return Ok(0),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        let Some(rest) = file_name.strip_prefix("server-") else {
            continue;
        };
        let Some((pid_str, _)) = rest.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid_is_live(pid) {
            continue;
        }
        // The server process is gone. Clean up any sessions attached to this server run.
        if let Ok(records) = crate::session::list_records(crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        }) {
            for record in records {
                let in_cwd = FsPath::new(&record.cwd).starts_with(&path);
                let matches_workflow = record
                    .workflow
                    .as_ref()
                    .is_some_and(|w| w.run_id == file_name);
                if (in_cwd || matches_workflow) && crate::session::is_record_live(&record) {
                    let _ = crate::commands::control_verbs::stop(&record.id);
                    if pid_is_live(record.pid) {
                        #[cfg(unix)]
                        unsafe {
                            libc::kill(record.pid as i32, libc::SIGTERM);
                        }
                    }
                    let _ = fs::remove_file(&record.socket_path);
                }
            }
        }
        if let Ok(conv_entries) = fs::read_dir(&path) {
            for conv_entry in conv_entries.flatten() {
                let conv_path = conv_entry.path();
                remove_conversation_dir(&path, &conv_path);
            }
        }
        let _ = fs::remove_dir_all(&path);
        swept += 1;
    }
    Ok(swept)
}

fn validate_prompt(prompt: &str) -> ApiResult<()> {
    if prompt.trim().is_empty() {
        return Err(ApiError::invalid(
            "input text cannot be empty",
            Some("input"),
        ));
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(ApiError::invalid(
            format!("input exceeds {MAX_PROMPT_CHARS} characters"),
            Some("input"),
        ));
    }
    Ok(())
}

async fn health(State(state): State<ApiState>) -> Json<Value> {
    let registry = state.0.registry.lock().await;
    // idle conversations may be dropped at handoff; only in-flight work defers it.
    Json(json!({
        "status": "ok",
        "conversations": registry.conversations.len(),
        "active_turns": registry.conversations.values()
            .filter(|conversation| conversation.in_flight.load(Ordering::Acquire))
            .count(),
        "launches": registry.launches.len(),
        "build": crate::build_info::current().git_sha,
    }))
}

async fn list_models(State(state): State<ApiState>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({
        "object": "list",
        "data": state.model_objects().await?,
    })))
}

async fn get_model(
    State(state): State<ApiState>,
    Path(model): Path<String>,
) -> ApiResult<Json<ModelObject>> {
    state
        .model_object(&model)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("model `{model}` was not found")))
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
struct ChatMessage {
    role: String,
    #[serde(default)]
    content: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    /// Explicit per-request tier, forwarded unchanged into the canonical
    /// spawn options (`service-tier`). Omitted keeps the configured default.
    #[serde(default)]
    service_tier: Option<String>,
    #[serde(default)]
    stream: bool,
    #[serde(default)]
    stream_options: Option<StreamOptions>,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    tool_choice: Option<Value>,
    #[serde(default)]
    parallel_tool_calls: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct StreamOptions {
    #[serde(default)]
    include_usage: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChatContinuationKind {
    ConversationId,
    Affinity,
}

fn header_text(headers: &HeaderMap, name: &str) -> ApiResult<Option<String>> {
    headers
        .get(name)
        .map(|value| {
            value
                .to_str()
                .map(str::to_string)
                .map_err(|_| ApiError::invalid(format!("invalid `{name}` header"), None))
        })
        .transpose()
}

fn chat_affinity(headers: &HeaderMap) -> ApiResult<Option<String>> {
    let mut values = Vec::new();
    for name in CHAT_AFFINITY_HEADERS {
        if let Some(value) = header_text(headers, name)? {
            values.push(value);
        }
    }
    let Some(first) = values.first() else {
        return Ok(None);
    };
    if first.is_empty() || first.len() > 256 {
        return Err(ApiError::invalid(
            "chat affinity header must contain 1 to 256 characters",
            None,
        ));
    }
    if values.iter().any(|value| value != first) {
        return Err(ApiError::invalid("chat affinity headers must agree", None));
    }
    Ok(Some(first.clone()))
}

/// How long a cancel waits for evidence that the turn actually stopped. Bounded
/// and inside the cancelling request; nothing keeps watching after it returns.
/// How long the cancel verb waits for a terminal event before answering
/// `unknown`. Harnesses that report turn ends answer well inside this; see
/// `confirm_turn_stopped` for the ones that never do.
const CANCEL_CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

fn owner_header(headers: &HeaderMap) -> ApiResult<String> {
    let owner = header_text(headers, OWNER_HEADER.as_str())?.unwrap_or_default();
    if owner.is_empty() || owner.len() > 256 {
        return Err(ApiError::invalid(
            "cancel requires an `x-team-machine-owner` of 1 to 256 characters",
            None,
        ));
    }
    Ok(owner)
}

/// Cancel the native turn owned by one agent run.
///
/// Addressed by the caller's own chat affinity plus the run owner it minted, so
/// a caller can only ever name a conversation it is already using and a run it
/// already owns. No session id crosses this boundary in either direction.
///
/// `control` reports what this request did; `observed` reports what it saw.
/// They are separate because an accepted interrupt that did not stop the turn is
/// precisely the failure this endpoint exists to prevent.
async fn cancel_conversation(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let owner = owner_header(&headers)?;
    let Some(affinity) = chat_affinity(&headers)? else {
        return Err(ApiError::invalid(
            "cancel requires a chat affinity header",
            None,
        ));
    };

    let Some(conversation) = state.conversation_for_chat_affinity(&affinity).await else {
        // no conversation yet. a launch for this owner may still be in progress,
        // and it is only clean once its own teardown settled.
        let launch = state
            .0
            .registry
            .lock()
            .await
            .launches
            .get(&LaunchKey::Owner(owner.clone()))
            .cloned();
        let Some(launch) = launch else {
            return Ok(Json(json!({
                "control": "no-active-owner",
                "observed": "turn-ended"
            }))
            .into_response());
        };
        launch.request_cancel();
        let observed = match launch.await_settled(CANCEL_CONFIRM_TIMEOUT).await {
            LaunchOutcome::Cleaned => "turn-ended",
            // the launch beat the cancel; a conversation exists now and the
            // caller must cancel it by owner on a second call rather than be
            // told this one is finished.
            LaunchOutcome::Completed => "still-running",
            LaunchOutcome::Unknown => "unknown",
        };
        return Ok(Json(json!({ "control": "accepted", "observed": observed })).into_response());
    };

    let session_id = conversation.session_id.clone();

    // read the event cursor BEFORE the interrupt so the confirmation below
    // cannot credit us with a terminal event that predates it.
    let after_seq = crate::session::load_record(&session_id)
        .ok()
        .and_then(|record| crate::events::last_seq(&record.events_path).ok())
        .unwrap_or(0);

    let cancel_conversation = conversation.clone();
    let cancel_owner = owner.clone();
    let control = tokio::task::spawn_blocking(move || {
        cancel_bound_turn(&cancel_conversation, Some(&cancel_owner), None)
    })
    .await
    .map_err(|error| ApiError::internal(format!("cancel task failed: {error}")))?;

    let observed = match &control {
        CancelControl::Accepted => {
            confirm_turn_stopped(&session_id, after_seq, CANCEL_CONFIRM_TIMEOUT).await
        }
        // a newer owner is bound, so this caller's run was already replaced and
        // interrupting would end someone else's turn.
        CancelControl::Superseded => "turn-ended",
        // no owner is bound, which says nothing about whether a turn is live —
        // a turn parked on a pending tool call looks exactly like this. observe
        // instead of asserting, with no interrupt behind it.
        CancelControl::NoActiveOwner => {
            confirm_turn_stopped(&session_id, after_seq, CANCEL_CONFIRM_TIMEOUT).await
        }
        CancelControl::Refused(_) => "unknown",
    };

    let mut body = json!({
        "conversation": conversation.id,
        "session": session_id,
        "control": control.as_str(),
        "observed": observed,
    });
    if let CancelControl::Refused(reason) = &control
        && let Some(map) = body.as_object_mut()
    {
        map.insert("detail".to_string(), Value::String(reason.clone()));
    }
    Ok(Json(body).into_response())
}

async fn chat_completions(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(request): Json<ChatRequest>,
) -> ApiResult<Response> {
    validate_chat_messages(&request.messages)?;
    let requested_tier = parse_service_tier(request.service_tier.as_deref())?;
    let tool_directive = validate_chat_tools(&request.tools, request.tool_choice.as_ref())?;
    let dynamic_tools = codex_dynamic_tools(&request.tools, &tool_directive)?;
    let allowed_tool_names = dynamic_tools
        .iter()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let conversation_header = header_text(&headers, CONVERSATION_HEADER.as_str())?;
    let affinity = chat_affinity(&headers)?;
    // the agent run that owns any native turn this request starts. absent for
    // clients that never cancel; such a request still detaches a previous
    // owner when it binds (see `Flight::start`).
    let owner = header_text(&headers, OWNER_HEADER.as_str())?.filter(|value| !value.is_empty());
    let existing = if let Some(conversation_id) = conversation_header.as_deref() {
        Some((
            state
                .conversation(conversation_id, ConversationKind::Chat)
                .await?,
            ChatContinuationKind::ConversationId,
        ))
    } else if let Some(affinity) = affinity.as_deref() {
        state
            .conversation_for_chat_affinity(affinity)
            .await
            .map(|conversation| (conversation, ChatContinuationKind::Affinity))
    } else {
        None
    };

    let mut replaced_conversation = None;
    let existing = if let Some((conversation, kind)) = existing {
        let gate = conversation.gate.clone().lock_owned().await;
        let continuation_suffix = {
            let history = conversation
                .chat_history
                .lock()
                .expect("chat history lock poisoned");
            chat_continuation_suffix(&history, &request.messages).map(<[ChatMessage]>::to_vec)
        };
        // a cancelled turn invalidates the native thread explicitly. checked
        // before the history suffix, so a client that resumes with a MATCHING
        // history cannot continue a turn that was interrupted out from under it.
        let needs_replacement = conversation
            .owner_state
            .lock()
            .expect("turn owner lock poisoned")
            .needs_replacement;
        if needs_replacement {
            replaced_conversation = Some((conversation, gate));
            None
        } else if !conversation.closed.load(Ordering::Acquire)
            && conversation.model == request.model
        {
            match continuation_suffix {
                Some(suffix) => {
                    // codex fixes dynamic tools at thread/start. continue natively
                    // only when the tool surface is unchanged; changed tools seed a
                    // replacement from the client's complete resent history.
                    let action = {
                        let history = conversation
                            .chat_history
                            .lock()
                            .expect("chat history lock poisoned");
                        chat_continuation_action(
                            &history,
                            suffix,
                            &conversation.chat_tools,
                            &request.tools,
                        )?
                    };
                    match action {
                        ChatContinuationAction::Continue(suffix) => {
                            // the native thread keeps its launch tier: a
                            // conflicting tier refuses instead of silently
                            // keeping the old one or switching mid-thread.
                            // replacements below launch fresh from the new
                            // request's tier.
                            if service_tier_conflicts(
                                conversation.service_tier.as_deref(),
                                requested_tier.as_deref(),
                            ) {
                                return Err(ApiError::invalid(
                                    "service_tier cannot change inside a continued conversation",
                                    Some("service_tier"),
                                ));
                            }
                            Some((conversation, suffix, gate))
                        }
                        ChatContinuationAction::Replace => {
                            replaced_conversation = Some((conversation, gate));
                            None
                        }
                    }
                }
                None if kind == ChatContinuationKind::ConversationId => {
                    return Err(ApiError::invalid(
                        "continued chat requests must resend the exact prior messages and append new input",
                        Some("messages"),
                    ));
                }
                None => {
                    drop(gate);
                    state.discard_conversation(&conversation).await;
                    None
                }
            }
        } else if kind == ChatContinuationKind::ConversationId {
            if conversation.closed.load(Ordering::Acquire) {
                return Err(ApiError::invalid(
                    "the Team Machine conversation has expired",
                    None,
                ));
            }
            if conversation.model != request.model {
                return Err(ApiError::invalid(
                    "model cannot change inside a continued conversation",
                    Some("model"),
                ));
            }
            return Err(ApiError::invalid(
                "continued chat requests must resend the exact prior messages and append new input",
                Some("messages"),
            ));
        } else {
            drop(gate);
            state.discard_conversation(&conversation).await;
            None
        }
    } else {
        None
    };

    let (conversation, turn, output) = if let Some((conversation, suffix, gate)) = existing {
        let tool_results = chat_tool_results(&suffix)?;
        let prompt_messages = &suffix[tool_results.as_ref().map_or(0, Vec::len)..];
        let prompt = if prompt_messages.is_empty() {
            None
        } else {
            Some(chat_prompt(prompt_messages, &tool_directive)?)
        };
        let turn = match state
            .continue_conversation_locked(
                &conversation,
                prompt.clone(),
                tool_results.as_deref().unwrap_or_default(),
                &allowed_tool_names,
                owner.clone(),
            )
            .await
        {
            Ok(turn) => turn,
            Err(error) => {
                drop(gate);
                // a deadline stops this wait, not the native turn that already
                // accepted these results. keep its batch and affinity for retry.
                if error.status != StatusCode::BAD_REQUEST
                    && !(error.status == StatusCode::GATEWAY_TIMEOUT && tool_results.is_some())
                {
                    state.discard_conversation(&conversation).await;
                }
                return Err(error);
            }
        };
        let output = match chat_turn_output(
            &turn.text,
            &turn.tool_calls,
            &request.tools,
            &tool_directive,
            request.parallel_tool_calls.unwrap_or(true),
        ) {
            Ok(output) => output,
            Err(error) => {
                drop(gate);
                state.discard_conversation(&conversation).await;
                return Err(error);
            }
        };
        let history_already_committed = tool_results.as_ref().is_some_and(|tool_results| {
            conversation
                .chat_tool_continuation
                .lock()
                .expect("chat tool continuation lock poisoned")
                .as_ref()
                .is_some_and(|continuation| {
                    continuation.tool_results == *tool_results
                        && continuation.prompt == prompt
                        && continuation.committed_to_history
                })
        });
        if !history_already_committed {
            let mut history = conversation
                .chat_history
                .lock()
                .expect("chat history lock poisoned");
            history.extend(suffix);
            history.push(assistant_chat_message(&output));
        }
        if let Some(tool_results) = tool_results
            && let Some(continuation) = conversation
                .chat_tool_continuation
                .lock()
                .expect("chat tool continuation lock poisoned")
                .as_mut()
            && continuation.tool_results == tool_results
            && continuation.prompt == prompt
        {
            continuation.committed_to_history = true;
        }
        drop(gate);
        (conversation, turn, output)
    } else {
        if replaced_conversation.is_none()
            && chat_tool_continuation_tail(&request.messages).is_some()
        {
            return Err(ApiError::invalid(
                "tool results require the Team Machine conversation header or affinity",
                Some("messages"),
            ));
        }
        let prompt = chat_prompt(&request.messages, &tool_directive)?;
        // fresh and replacement launches alike use this request's tier:
        // never the replaced conversation's stale one.
        let (conversation, turn) = state
            .spawn_conversation(
                request.model.clone(),
                ConversationKind::Chat,
                prompt,
                dynamic_tools,
                request.tools.clone(),
                Some(codex_chat_seed(&request.messages, &tool_directive)?),
                requested_tier.clone(),
                owner.clone(),
            )
            .await?;
        let output = match chat_turn_output(
            &turn.text,
            &turn.tool_calls,
            &request.tools,
            &tool_directive,
            request.parallel_tool_calls.unwrap_or(true),
        ) {
            Ok(output) => output,
            Err(error) => {
                state.discard_conversation(&conversation).await;
                return Err(error);
            }
        };
        {
            let mut history = conversation
                .chat_history
                .lock()
                .expect("chat history lock poisoned");
            history.extend(request.messages.clone());
            history.push(assistant_chat_message(&output));
        }
        state
            .register_chat(
                conversation.clone(),
                affinity.as_deref(),
                replaced_conversation
                    .as_ref()
                    .map(|(replaced, _)| replaced.id.as_str()),
            )
            .await;
        if let Some((replaced, gate)) = replaced_conversation {
            drop(gate);
            state.discard_conversation(&replaced).await;
        }
        (conversation, turn, output)
    };

    let id = format!("chatcmpl-tm-{}", crate::federation::random_hex(12));
    let created = crate::session::now_ms() / 1000;
    let mut response = if request.stream {
        chat_stream_response(
            &id,
            created,
            &request.model,
            &output,
            &turn.usage,
            request
                .stream_options
                .is_some_and(|options| options.include_usage),
        )
    } else {
        Json(json!({
            "id": id,
            "object": "chat.completion",
            "created": created,
            "model": request.model,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": output.content,
                    "tool_calls": output.tool_calls,
                    "refusal": null,
                    "annotations": []
                },
                "logprobs": null,
                "finish_reason": output.finish_reason()
            }],
            "usage": chat_usage(&turn.usage),
            "service_tier": null,
            "system_fingerprint": null
        }))
        .into_response()
    };
    add_conversation_headers(&mut response, &conversation, turn.native_model.as_deref())?;
    Ok(response)
}

fn chat_continuation_suffix<'a>(
    history: &[ChatMessage],
    request: &'a [ChatMessage],
) -> Option<&'a [ChatMessage]> {
    let mut request_index = 0;
    let aligned = history.iter().all(|stored| {
        if request.get(request_index) == Some(stored) {
            request_index += 1;
            return true;
        }
        stored.role == "assistant"
            && stored.name.is_none()
            && stored.tool_call_id.is_none()
            && stored.tool_calls.as_ref().is_none_or(Vec::is_empty)
            && text_content(&stored.content).is_ok_and(|text| text.trim().is_empty())
    });
    if aligned && request_index < request.len() {
        return Some(&request[request_index..]);
    }

    let tool_messages = chat_tool_continuation_tail(request)?;
    let tool_start = request.len() - tool_messages.len();
    if tool_start == 0 {
        return None;
    }
    let preceding = &request[tool_start - 1];
    (preceding.role == "assistant"
        && preceding
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty()))
    .then_some(tool_messages)
}

fn chat_tool_continuation_tail(messages: &[ChatMessage]) -> Option<&[ChatMessage]> {
    let tool_end = messages
        .iter()
        .rposition(|message| message.role == "tool")?
        + 1;
    if messages[tool_end..]
        .iter()
        .any(|message| message.role == "assistant")
    {
        return None;
    }
    let tool_start = messages[..tool_end]
        .iter()
        .rposition(|message| message.role != "tool")
        .map_or(0, |index| index + 1);
    Some(&messages[tool_start..])
}

fn validate_chat_messages(messages: &[ChatMessage]) -> ApiResult<()> {
    if messages.is_empty() {
        return Err(ApiError::invalid(
            "messages must contain at least one message",
            Some("messages"),
        ));
    }
    let mut has_user = false;
    for message in messages {
        if !matches!(
            message.role.as_str(),
            "system" | "developer" | "user" | "assistant" | "tool"
        ) {
            return Err(ApiError::invalid(
                format!("unsupported chat role `{}`", message.role),
                Some("messages"),
            ));
        }
        let text = text_content(&message.content)?;
        if message.role == "user" && !text.trim().is_empty() {
            has_user = true;
        }
        if message.role == "tool" && message.tool_call_id.as_deref().unwrap_or("").is_empty() {
            return Err(ApiError::invalid(
                "tool messages need `tool_call_id`",
                Some("messages"),
            ));
        }
        if message.tool_calls.is_some() && message.role != "assistant" {
            return Err(ApiError::invalid(
                "only assistant messages may contain `tool_calls`",
                Some("messages"),
            ));
        }
    }
    if !has_user {
        return Err(ApiError::invalid(
            "messages must contain user text",
            Some("messages"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ChatToolDirective {
    None,
    Disabled,
    Auto,
    Required,
    Function(String),
}

fn validate_chat_tools(tools: &[Value], choice: Option<&Value>) -> ApiResult<ChatToolDirective> {
    let mut names = Vec::new();
    for tool in tools {
        if tool.get("type").and_then(Value::as_str) != Some("function") {
            return Err(ApiError::invalid(
                "model-api supports function tools only",
                Some("tools"),
            ));
        }
        let name = tool
            .pointer("/function/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| ApiError::invalid("function tool needs a name", Some("tools")))?;
        if let Some(description) = tool.pointer("/function/description")
            && !description.is_string()
        {
            return Err(ApiError::invalid(
                "function tool description must be a string",
                Some("tools"),
            ));
        }
        if let Some(parameters) = tool.pointer("/function/parameters")
            && !parameters.is_object()
        {
            return Err(ApiError::invalid(
                "function tool parameters must be a JSON object",
                Some("tools"),
            ));
        }
        if names.iter().any(|existing| existing == name) {
            return Err(ApiError::invalid(
                format!("duplicate function tool `{name}`"),
                Some("tools"),
            ));
        }
        names.push(name.to_string());
    }
    let directive = match choice {
        None if tools.is_empty() => ChatToolDirective::None,
        None => ChatToolDirective::Auto,
        Some(Value::String(choice)) if choice == "none" && tools.is_empty() => {
            ChatToolDirective::None
        }
        Some(Value::String(choice)) if choice == "none" => ChatToolDirective::Disabled,
        Some(Value::String(choice)) if choice == "auto" => ChatToolDirective::Auto,
        Some(Value::String(choice)) if choice == "required" => ChatToolDirective::Required,
        Some(choice) => {
            let name = choice
                .pointer("/function/name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    ApiError::invalid("unsupported `tool_choice`", Some("tool_choice"))
                })?;
            ChatToolDirective::Function(name.to_string())
        }
    };
    if !matches!(directive, ChatToolDirective::None) && tools.is_empty() {
        return Err(ApiError::invalid(
            "tool_choice requires at least one tool",
            Some("tool_choice"),
        ));
    }
    if let ChatToolDirective::Function(name) = &directive
        && !names.contains(name)
    {
        return Err(ApiError::invalid(
            format!("tool_choice names unknown function `{name}`"),
            Some("tool_choice"),
        ));
    }
    Ok(directive)
}

fn codex_dynamic_tools(tools: &[Value], directive: &ChatToolDirective) -> ApiResult<Vec<Value>> {
    if matches!(directive, ChatToolDirective::None) {
        return Ok(Vec::new());
    }
    tools
        .iter()
        .map(|tool| {
            let name = tool
                .pointer("/function/name")
                .and_then(Value::as_str)
                .expect("validated function tool name");
            let description = tool
                .pointer("/function/description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let input_schema = tool
                .pointer("/function/parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object"}));
            Ok(json!({
                "type": "function",
                "name": name,
                "description": description,
                "inputSchema": input_schema,
                "deferLoading": false,
            }))
        })
        .collect()
}

// completed transcript items enter native history before the first turn. only
// the last user message can be new input; a result-ending replacement resumes
// from its supplied results without resubmitting historical instructions.
struct ChatSeed {
    prompt: String,
    history: Vec<Value>,
    system_instructions: String,
    developer_instructions: String,
}

fn codex_chat_seed(messages: &[ChatMessage], directive: &ChatToolDirective) -> ApiResult<ChatSeed> {
    let boundary = if messages
        .last()
        .is_some_and(|message| message.role == "user")
    {
        messages.len() - 1
    } else {
        messages.len()
    };
    let prompt = if boundary < messages.len() {
        chat_prompt(&messages[boundary..], directive)?
    } else {
        chat_prompt(
            &[ChatMessage {
                role: "user".to_string(),
                content: Value::String(
                    "Continue from the supplied conversation history.".to_string(),
                ),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            directive,
        )?
    };
    let mut history = Vec::new();
    let mut system_instructions = Vec::new();
    let mut developer_instructions = Vec::new();
    for message in &messages[..boundary] {
        let text = text_content(&message.content)?;
        match message.role.as_str() {
            "system" => {
                system_instructions.push(text);
                continue;
            }
            "developer" => {
                developer_instructions.push(text);
                continue;
            }
            _ => {}
        }
        if message.role == "tool" {
            history.push(json!({
                "type": "function_call_output",
                "call_id": message.tool_call_id,
                "output": text,
            }));
            continue;
        }
        if !text.is_empty() || message.tool_calls.as_ref().is_none_or(Vec::is_empty) {
            history.push(json!({
                "type": "message",
                "role": message.role,
                "content": [{
                    "type": if message.role == "assistant" { "output_text" } else { "input_text" },
                    "text": text,
                }],
            }));
        }
        for call in message.tool_calls.as_deref().unwrap_or_default() {
            let id = call.get("id").and_then(Value::as_str).ok_or_else(|| {
                ApiError::invalid("assistant function call needs an id", Some("messages"))
            })?;
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::invalid("assistant function call needs a name", Some("messages"))
                })?;
            let arguments = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::invalid(
                        "assistant function call needs argument text",
                        Some("messages"),
                    )
                })?;
            history.push(json!({
                "type": "function_call", "call_id": id, "name": name, "arguments": arguments,
            }));
        }
    }
    Ok(ChatSeed {
        prompt,
        history,
        system_instructions: system_instructions.join("\n\n"),
        developer_instructions: developer_instructions.join("\n\n"),
    })
}

fn chat_prompt(messages: &[ChatMessage], tool_directive: &ChatToolDirective) -> ApiResult<String> {
    let normalized = messages
        .iter()
        .map(|message| {
            Ok(json!({
                "role": message.role,
                "name": message.name,
                "content": text_content(&message.content)?,
                "tool_call_id": message.tool_call_id,
                "tool_calls": message.tool_calls,
            }))
        })
        .collect::<ApiResult<Vec<_>>>()?;
    let mut prompt = format!(
        "API conversation messages:\n{}",
        serde_json::to_string_pretty(&normalized)
            .map_err(|error| ApiError::internal(format!("serialize chat input: {error}")))?
    );
    match tool_directive {
        ChatToolDirective::None | ChatToolDirective::Auto => {}
        ChatToolDirective::Disabled => {
            prompt.push_str("\n\nDo not call any supplied API function for this turn.");
        }
        ChatToolDirective::Required => {
            prompt.push_str("\n\nCall at least one supplied API function before answering.");
        }
        ChatToolDirective::Function(name) => {
            prompt.push_str(&format!(
                "\n\nCall the supplied API function named `{name}` before answering."
            ));
        }
    }
    Ok(prompt)
}

#[derive(Debug, Clone)]
struct ChatTurnOutput {
    content: Option<String>,
    tool_calls: Vec<Value>,
}

impl ChatTurnOutput {
    fn finish_reason(&self) -> &'static str {
        if self.tool_calls.is_empty() {
            "stop"
        } else {
            "tool_calls"
        }
    }
}

fn chat_turn_output(
    text: &str,
    native_calls: &[CodexDynamicToolCall],
    tools: &[Value],
    directive: &ChatToolDirective,
    parallel_tool_calls: bool,
) -> ApiResult<ChatTurnOutput> {
    if matches!(
        directive,
        ChatToolDirective::None | ChatToolDirective::Disabled
    ) {
        if !native_calls.is_empty() {
            return Err(ApiError::bad_gateway(
                "model called a function when tool_choice was none",
            ));
        }
        return Ok(ChatTurnOutput {
            content: Some(text.to_string()),
            tool_calls: Vec::new(),
        });
    }
    if matches!(
        directive,
        ChatToolDirective::Required | ChatToolDirective::Function(_)
    ) && native_calls.is_empty()
    {
        return Err(ApiError::bad_gateway(
            "model did not return the required function call",
        ));
    }
    if !parallel_tool_calls && native_calls.len() > 1 {
        return Err(ApiError::bad_gateway(
            "model returned parallel function calls when they were disabled",
        ));
    }
    let names = tools
        .iter()
        .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
        .collect::<Vec<_>>();
    let mut tool_calls = Vec::new();
    for call in native_calls {
        if !names.contains(&call.name.as_str()) {
            return Err(ApiError::bad_gateway(format!(
                "model called unknown function `{}`",
                call.name
            )));
        }
        if let ChatToolDirective::Function(required) = directive
            && &call.name != required
        {
            return Err(ApiError::bad_gateway(format!(
                "model called `{}` instead of required function `{required}`",
                call.name
            )));
        }
        if !call.arguments.is_object() {
            return Err(ApiError::bad_gateway(format!(
                "model returned non-object arguments for `{}`",
                call.name
            )));
        }
        tool_calls.push(json!({
            "id": call.call_id,
            "type": "function",
            "function": {
                "name": call.name,
                "arguments": serde_json::to_string(&call.arguments).map_err(|error| {
                    ApiError::internal(format!("serialize function arguments: {error}"))
                })?
            }
        }));
    }
    Ok(ChatTurnOutput {
        content: if text.is_empty() && !tool_calls.is_empty() {
            None
        } else {
            Some(text.to_string())
        },
        tool_calls,
    })
}

#[derive(Debug)]
enum ChatContinuationAction {
    Continue(Vec<ChatMessage>),
    Replace,
}

fn chat_continuation_action(
    history: &[ChatMessage],
    suffix: Vec<ChatMessage>,
    current_tools: &[Value],
    request_tools: &[Value],
) -> ApiResult<ChatContinuationAction> {
    if current_tools == request_tools
        && !suffix
            .iter()
            .any(|message| matches!(message.role.as_str(), "system" | "developer"))
    {
        Ok(ChatContinuationAction::Continue(suffix))
    } else {
        validate_chat_replacement_suffix(history, &suffix)?;
        Ok(ChatContinuationAction::Replace)
    }
}

fn validate_chat_replacement_suffix(
    history: &[ChatMessage],
    suffix: &[ChatMessage],
) -> ApiResult<()> {
    if history.last().is_some_and(|message| {
        message.role == "assistant"
            && message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty())
    }) {
        chat_tool_results(suffix)?;
    }
    Ok(())
}

fn chat_tool_results(messages: &[ChatMessage]) -> ApiResult<Option<Vec<(String, String)>>> {
    let tool_count = messages
        .iter()
        .take_while(|message| message.role == "tool")
        .count();
    if messages[tool_count..]
        .iter()
        .any(|message| message.role == "tool")
    {
        return Err(ApiError::invalid(
            "tool results must precede new conversation input",
            Some("messages"),
        ));
    }
    if tool_count == 0 {
        return Ok(None);
    }
    messages[..tool_count]
        .iter()
        .map(|message| {
            let call_id = message
                .tool_call_id
                .clone()
                .expect("validated tool_call_id");
            Ok((call_id, text_content(&message.content)?))
        })
        .collect::<ApiResult<Vec<_>>>()
        .map(Some)
}

fn assistant_chat_message(output: &ChatTurnOutput) -> ChatMessage {
    ChatMessage {
        role: "assistant".to_string(),
        content: output
            .content
            .as_ref()
            .map_or(Value::Null, |text| Value::String(text.clone())),
        name: None,
        tool_call_id: None,
        tool_calls: (!output.tool_calls.is_empty()).then(|| output.tool_calls.clone()),
    }
}

fn chat_stream_response(
    id: &str,
    created: u64,
    model: &str,
    output: &ChatTurnOutput,
    usage: &ModelUsage,
    include_usage: bool,
) -> Response {
    let first = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "logprobs": null, "finish_reason": null}],
        "system_fingerprint": null
    });
    let content = if output.tool_calls.is_empty() {
        json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{"index": 0, "delta": {"content": output.content}, "logprobs": null, "finish_reason": null}],
            "system_fingerprint": null
        })
    } else {
        let tool_calls = output
            .tool_calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                json!({
                    "index": index,
                    "id": call.get("id"),
                    "type": "function",
                    "function": call.get("function")
                })
            })
            .collect::<Vec<_>>();
        json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{"index": 0, "delta": {"tool_calls": tool_calls}, "logprobs": null, "finish_reason": null}],
            "system_fingerprint": null
        })
    };
    let finish = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": {}, "logprobs": null, "finish_reason": output.finish_reason()}],
        "system_fingerprint": null
    });
    let mut chunks = vec![
        format!("data: {first}\n\n"),
        format!("data: {content}\n\n"),
        format!("data: {finish}\n\n"),
    ];
    if include_usage {
        chunks.push(format!(
            "data: {}\n\n",
            json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [],
                "usage": chat_usage(usage)
            })
        ));
    }
    chunks.push("data: [DONE]\n\n".to_string());
    sse_response(chunks)
}

#[derive(Debug, Deserialize)]
struct ResponsesRequest {
    model: String,
    input: Value,
    /// Explicit per-request tier, forwarded unchanged into the canonical
    /// spawn options (`service-tier`). Omitted keeps the configured default.
    #[serde(default)]
    service_tier: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    previous_response_id: Option<String>,
    #[serde(default)]
    stream: bool,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    metadata: Option<Value>,
}

async fn responses(
    State(state): State<ApiState>,
    Json(request): Json<ResponsesRequest>,
) -> ApiResult<Response> {
    if !request.tools.is_empty() {
        return Err(ApiError::invalid(
            "tools are disabled for model-api conversations",
            Some("tools"),
        ));
    }
    let requested_tier = parse_service_tier(request.service_tier.as_deref())?;
    let prompt = responses_prompt(request.instructions.as_deref(), &request.input)?;
    let (conversation, turn, continuation_gate) =
        if let Some(previous_response_id) = request.previous_response_id.as_deref() {
            let conversation = state
                .conversation_for_response(previous_response_id)
                .await?;
            let gate = conversation.gate.clone().lock_owned().await;
            if conversation.closed.load(Ordering::Acquire) {
                return Err(ApiError::invalid(
                    "the previous response has expired",
                    Some("previous_response_id"),
                ));
            }
            if conversation.model != request.model {
                return Err(ApiError::invalid(
                    "model cannot change inside a continued conversation",
                    Some("model"),
                ));
            }
            // the native thread keeps its launch tier: refuse a conflicting
            // tier instead of silently keeping the old one or switching.
            if service_tier_conflicts(
                conversation.service_tier.as_deref(),
                requested_tier.as_deref(),
            ) {
                return Err(ApiError::invalid(
                    "service_tier cannot change inside a continued conversation",
                    Some("service_tier"),
                ));
            }
            let latest = conversation
                .last_response_id
                .lock()
                .expect("response id lock poisoned")
                .clone();
            if latest.as_deref() != Some(previous_response_id) {
                return Err(ApiError::invalid(
                    "previous_response_id must name the latest response in the conversation",
                    Some("previous_response_id"),
                ));
            }
            let turn = match state
                .continue_conversation_locked(&conversation, Some(prompt), &[], &[], None)
                .await
            {
                Ok(turn) => turn,
                Err(error) => {
                    drop(gate);
                    state.discard_conversation(&conversation).await;
                    return Err(error);
                }
            };
            (conversation, turn, Some(gate))
        } else {
            let (conversation, turn) = state
                .spawn_conversation(
                    request.model.clone(),
                    ConversationKind::Responses,
                    prompt,
                    Vec::new(),
                    Vec::new(),
                    Some(ChatSeed {
                        prompt: responses_prompt(None, &request.input)?,
                        history: Vec::new(),
                        system_instructions: String::new(),
                        developer_instructions: request.instructions.clone().unwrap_or_default(),
                    }),
                    requested_tier.clone(),
                    None,
                )
                .await?;
            state.register(conversation.clone()).await;
            (conversation, turn, None)
        };
    let response_id = format!("resp_tm_{}", crate::federation::random_hex(12));
    state.register_response(&conversation, &response_id).await;
    drop(continuation_gate);
    let message_id = format!("msg_tm_{}", crate::federation::random_hex(12));
    let response_value = json!({
        "id": response_id,
        "object": "response",
        "created_at": crate::session::now_ms() as f64 / 1000.0,
        "status": "completed",
        "error": null,
        "incomplete_details": null,
        "instructions": request.instructions,
        "model": request.model,
        "output": [{
            "id": message_id,
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": turn.text,
                "annotations": [],
                "logprobs": []
            }]
        }],
        "output_text": turn.text,
        "parallel_tool_calls": false,
        "previous_response_id": request.previous_response_id,
        "reasoning": {"effort": null, "summary": null},
        "store": false,
        "temperature": null,
        "text": {"format": {"type": "text"}},
        "tool_choice": "none",
        "tools": [],
        "top_p": null,
        "truncation": "disabled",
        "usage": response_usage(&turn.usage),
        "metadata": request.metadata.unwrap_or_else(|| json!({})),
        "team_machine": {
            "conversation": conversation.id,
            "session": conversation.session_id,
            "native_model": turn.native_model
        }
    });
    let mut response = if request.stream {
        responses_stream_response(&response_value, &response_id, &turn.text)
    } else {
        Json(response_value).into_response()
    };
    add_conversation_headers(&mut response, &conversation, turn.native_model.as_deref())?;
    Ok(response)
}

fn responses_prompt(instructions: Option<&str>, input: &Value) -> ApiResult<String> {
    let normalized = match input {
        Value::String(text) => json!([{"role": "user", "content": text}]),
        Value::Array(items) => {
            let mut normalized = Vec::new();
            for item in items {
                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                if !matches!(role, "system" | "developer" | "user" | "assistant") {
                    return Err(ApiError::invalid(
                        format!("unsupported response input role `{role}`"),
                        Some("input"),
                    ));
                }
                let content = item.get("content").ok_or_else(|| {
                    ApiError::invalid("response input item needs content", Some("input"))
                })?;
                normalized.push(json!({"role": role, "content": text_content(content)?}));
            }
            Value::Array(normalized)
        }
        _ => {
            return Err(ApiError::invalid(
                "input must be a string or an array of text messages",
                Some("input"),
            ));
        }
    };
    let mut sections = Vec::new();
    if let Some(instructions) = instructions
        && !instructions.trim().is_empty()
    {
        sections.push(format!("DEVELOPER instructions:\n{instructions}"));
    }
    sections.push(format!(
        "API conversation input:\n{}",
        serde_json::to_string_pretty(&normalized)
            .map_err(|error| ApiError::internal(format!("serialize response input: {error}")))?
    ));
    let prompt = sections.join("\n\n");
    validate_prompt(&prompt)?;
    Ok(prompt)
}

fn text_content(content: &Value) -> ApiResult<String> {
    match content {
        Value::String(text) => Ok(text.clone()),
        Value::Array(parts) => {
            let mut text = String::new();
            for part in parts {
                let kind = part.get("type").and_then(Value::as_str).unwrap_or("text");
                if !matches!(kind, "text" | "input_text" | "output_text") {
                    return Err(ApiError::invalid(
                        format!("unsupported content part `{kind}`; model-api accepts text only"),
                        Some("input"),
                    ));
                }
                let part_text = part.get("text").and_then(Value::as_str).ok_or_else(|| {
                    ApiError::invalid("text content part needs `text`", Some("input"))
                })?;
                text.push_str(part_text);
            }
            Ok(text)
        }
        Value::Null => Ok(String::new()),
        _ => Err(ApiError::invalid(
            "message content must be text or text parts",
            Some("input"),
        )),
    }
}

fn responses_stream_response(response: &Value, response_id: &str, text: &str) -> Response {
    let mut in_progress_response = response.clone();
    in_progress_response["status"] = Value::String("in_progress".to_string());
    let item = response
        .pointer("/output/0")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
    let events = vec![
        response_sse(
            "response.created",
            json!({"type": "response.created", "sequence_number": 0, "response": in_progress_response.clone()}),
        ),
        response_sse(
            "response.in_progress",
            json!({"type": "response.in_progress", "sequence_number": 1, "response": in_progress_response}),
        ),
        response_sse(
            "response.output_item.added",
            json!({"type": "response.output_item.added", "sequence_number": 2, "output_index": 0, "item": item}),
        ),
        response_sse(
            "response.content_part.added",
            json!({"type": "response.content_part.added", "sequence_number": 3, "item_id": item_id, "output_index": 0, "content_index": 0, "part": {"type": "output_text", "text": "", "annotations": [], "logprobs": []}}),
        ),
        response_sse(
            "response.output_text.delta",
            json!({"type": "response.output_text.delta", "sequence_number": 4, "item_id": item_id, "output_index": 0, "content_index": 0, "delta": text, "logprobs": []}),
        ),
        response_sse(
            "response.output_text.done",
            json!({"type": "response.output_text.done", "sequence_number": 5, "item_id": item_id, "output_index": 0, "content_index": 0, "text": text, "logprobs": []}),
        ),
        response_sse(
            "response.content_part.done",
            json!({"type": "response.content_part.done", "sequence_number": 6, "item_id": item_id, "output_index": 0, "content_index": 0, "part": {"type": "output_text", "text": text, "annotations": [], "logprobs": []}}),
        ),
        response_sse(
            "response.output_item.done",
            json!({"type": "response.output_item.done", "sequence_number": 7, "output_index": 0, "item": item}),
        ),
        response_sse(
            "response.completed",
            json!({"type": "response.completed", "sequence_number": 8, "response": response, "response_id": response_id}),
        ),
    ];
    sse_response(events)
}

fn response_sse(event: &str, data: Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

fn sse_response(chunks: Vec<String>) -> Response {
    let body = Body::from_stream(stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<Bytes, Infallible>(Bytes::from(chunk))),
    ));
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("x-accel-buffering", "no")
        .body(body)
        .expect("valid SSE response")
}

fn add_conversation_headers(
    response: &mut Response,
    conversation: &Conversation,
    native_model: Option<&str>,
) -> ApiResult<()> {
    let headers = response.headers_mut();
    headers.insert(
        CONVERSATION_HEADER,
        HeaderValue::from_str(&conversation.id)
            .map_err(|error| ApiError::internal(format!("conversation header: {error}")))?,
    );
    headers.insert(
        SESSION_HEADER,
        HeaderValue::from_str(&conversation.session_id)
            .map_err(|error| ApiError::internal(format!("session header: {error}")))?,
    );
    if let Some(native_model) = native_model
        && let Ok(value) = HeaderValue::from_str(native_model)
    {
        headers.insert(NATIVE_MODEL_HEADER, value);
    }
    if let (Some(provider), Some(name)) = (
        conversation.account_provider.as_deref(),
        conversation.account_name.as_deref(),
    ) && let Ok(value) = HeaderValue::from_str(&format!("{provider}:{name}"))
    {
        headers.insert(ACCOUNT_HEADER, value);
    }
    Ok(())
}

fn chat_usage(usage: &ModelUsage) -> Value {
    json!({
        "prompt_tokens": usage.input_tokens,
        "completion_tokens": usage.output_tokens,
        "total_tokens": usage.total_tokens(),
        "prompt_tokens_details": {"cached_tokens": usage.cached_input_tokens, "audio_tokens": 0},
        "completion_tokens_details": {"reasoning_tokens": usage.reasoning_output_tokens, "audio_tokens": 0, "accepted_prediction_tokens": 0, "rejected_prediction_tokens": 0}
    })
}

fn response_usage(usage: &ModelUsage) -> Value {
    json!({
        "input_tokens": usage.input_tokens,
        "input_tokens_details": {"cached_tokens": usage.cached_input_tokens},
        "output_tokens": usage.output_tokens,
        "output_tokens_details": {"reasoning_tokens": usage.reasoning_output_tokens},
        "total_tokens": usage.total_tokens()
    })
}

type ApiResult<T> = std::result::Result<T, ApiError>;

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
    kind: &'static str,
    param: Option<&'static str>,
    code: Option<&'static str>,
    // sets x-should-retry: false; sdk clients retry 5xx unless the header says not to
    no_retry: bool,
}

impl ApiError {
    fn invalid(message: impl Into<String>, param: Option<&'static str>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            kind: "invalid_request_error",
            param,
            code: None,
            no_retry: false,
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
            kind: "invalid_request_error",
            param: Some("model"),
            code: Some("model_not_found"),
            no_retry: false,
        }
    }

    fn bad_gateway(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: message.into(),
            kind: "api_error",
            param: None,
            code: Some("model_session_error"),
            no_retry: false,
        }
    }

    fn gateway_timeout(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::GATEWAY_TIMEOUT,
            message: message.into(),
            kind: "api_error",
            param: None,
            code: Some("model_turn_timeout"),
            no_retry: false,
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
            kind: "api_error",
            param: None,
            code: None,
            no_retry: false,
        }
    }

    fn no_retry(mut self) -> Self {
        self.no_retry = true;
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(json!({
                "error": {
                    "message": self.message,
                    "type": self.kind,
                    "param": self.param,
                    "code": self.code,
                }
            })),
        )
            .into_response();
        if self.no_retry {
            response
                .headers_mut()
                .insert("x-should-retry", HeaderValue::from_static("false"));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_conversation(session_id: &str) -> Arc<Conversation> {
        Arc::new(Conversation {
            id: "tmconv_test".to_string(),
            session_id: session_id.to_string(),
            model: "runner:test".to_string(),
            service_tier: None,
            cwd: PathBuf::from("/nonexistent/model-api-test"),
            kind: ConversationKind::Chat,
            gate: Arc::new(Mutex::new(())),
            closed: AtomicBool::new(false),
            in_flight: AtomicBool::new(false),
            owner_state: StdMutex::new(TurnOwner::default()),
            last_used_ms: AtomicU64::new(0),
            last_response_id: StdMutex::new(None),
            chat_history: StdMutex::new(Vec::new()),
            chat_tool_continuation: StdMutex::new(None),
            chat_tools: Vec::new(),
            account_provider: None,
            account_name: None,
        })
    }

    #[test]
    fn model_api_binds_tools_threads_and_permissions_to_the_caller() {
        {
            let conversation = launched_conversation("model-api-missing-session", "run-1");
            // the launch owner is bound, so its own cancel is not turned away.
            assert_ne!(
                cancel_bound_turn(&conversation, Some("run-1"), None),
                CancelControl::NoActiveOwner,
                "the owner that launched the conversation must be bound to it"
            );
            // and a different run still cannot reach it.
            let conversation = launched_conversation("model-api-missing-session", "run-1");
            assert_eq!(
                cancel_bound_turn(&conversation, Some("run-2"), None),
                CancelControl::Superseded
            );
        }

        {
            let root = tempfile::tempdir().expect("model-api isolation root");
            let auth_home = root.path().join("auth-home");
            let conversation = root.path().join("conversation");
            fs::create_dir(&auth_home).expect("auth home");
            fs::create_dir(&conversation).expect("conversation directory");
            fs::write(auth_home.join("auth.json"), "{}").expect("auth fixture");
            fs::write(
                auth_home.join("models_cache.json"),
                serde_json::to_vec(&json!({"models": [{
                    "slug": "fixture-model", "apply_patch_tool_type": "freeform"
                }]}))
                .unwrap(),
            )
            .expect("model catalog fixture");

            let mut request = ModelSelector::Runner("luna-xhigh".to_string()).spawn_request(
                root.path().to_path_buf(),
                "use the supplied function".to_string(),
                None,
            );
            request.command = vec![
                "codex".to_string(),
                "--sandbox".to_string(),
                "read-only".to_string(),
            ];
            request.env.insert(
                "CODEX_HOME".to_string(),
                auth_home.to_string_lossy().into_owned(),
            );
            request.env.insert(
                "TM_LAUNCH_RECEIPT".to_string(),
                json!({"model": "fixture-model"}).to_string(),
            );

            isolate_codex(&mut request, &conversation, None).expect("isolate codex conversation");

            let sandbox = request
                .command
                .windows(2)
                .find(|args| args[0] == "--sandbox")
                .expect("sandbox argument");
            assert_eq!(sandbox[1], "workspace-write");
            let disabled = request
                .command
                .windows(2)
                .filter(|args| args[0] == "--disable")
                .map(|args| args[1].as_str())
                .collect::<Vec<_>>();
            assert!(disabled.contains(&"shell_tool"));
            assert!(disabled.contains(&"unified_exec"));
            assert!(disabled.contains(&"browser_use"));
            assert!(disabled.contains(&"multi_agent"));
            assert!(disabled.contains(&"apps"));
            assert!(disabled.contains(&"code_mode_host"));
            assert!(
                request
                    .command
                    .windows(2)
                    .any(|args| { args[0] == "-c" && args[1] == "mcp_servers={}" })
            );
            assert!(
                request
                    .command
                    .windows(2)
                    .any(|args| args[0] == "-c" && args[1] == "agents.enabled=false")
            );
        }

        {
            let history = vec![
                ChatMessage {
                    role: "user".to_string(),
                    content: Value::String("look it up".to_string()),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                },
                ChatMessage {
                    role: "assistant".to_string(),
                    content: Value::Null,
                    name: None,
                    tool_call_id: None,
                    tool_calls: Some(vec![json!({
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "lookup", "arguments": "{}"}
                    })]),
                },
            ];
            let mut request = history.clone();
            request[1].content = Value::String(String::new());
            request.push(ChatMessage {
                role: "tool".to_string(),
                content: Value::String("found it".to_string()),
                name: None,
                tool_call_id: Some("call_1".to_string()),
                tool_calls: None,
            });

            let suffix = chat_continuation_suffix(&history, &request)
                .expect("the aligned tool result identifies the continuation");
            assert_eq!(suffix.len(), 1);
            assert_eq!(suffix[0].tool_call_id.as_deref(), Some("call_1"));

            request.push(ChatMessage {
                role: "user".to_string(),
                content: Value::String("new instruction".to_string()),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });
            assert_eq!(
                chat_continuation_suffix(&history, &request).unwrap().len(),
                2
            );
            let mut completed_history = request.clone();
            completed_history.push(ChatMessage {
                role: "assistant".to_string(),
                content: Value::String("done".to_string()),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });
            assert_eq!(
                chat_continuation_suffix(&completed_history, &request)
                    .unwrap()
                    .len(),
                2,
                "an identical mixed retry must retain conversation affinity after completion"
            );
            assert!(chat_tool_continuation_tail(&completed_history).is_none());

            request[2] = ChatMessage {
                role: "user".to_string(),
                content: Value::String("new prompt".to_string()),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            };
            assert!(chat_continuation_suffix(&history, &request).is_none());
        }

        {
            let pending = vec![
                CodexDynamicToolCall {
                    call_id: "call-exposed".to_string(),
                    name: "inspect".to_string(),
                    arguments: json!({}),
                },
                CodexDynamicToolCall {
                    call_id: "call-later".to_string(),
                    name: "grep".to_string(),
                    arguments: json!({}),
                },
            ];
            let exposed = vec![json!({
                "id": "call-exposed",
                "type": "function",
                "function": {"name": "inspect", "arguments": "{}"}
            })];
            let submitted = vec![("call-exposed".to_string(), "done".to_string())];

            validate_codex_tool_result_ids(&pending, &exposed, &submitted)
                .expect("a later native call was not part of the prior API response");

            let hidden = vec![("call-later".to_string(), "done".to_string())];
            let error = validate_codex_tool_result_ids(&pending, &exposed, &hidden)
                .expect_err("the client cannot answer an unexposed native call");
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
            assert_eq!(
                error.message,
                "tool results must answer every tool call from the prior assistant message exactly once; expected=[call-exposed]; received=[call-later]"
            );

            let both_exposed = vec![
                exposed[0].clone(),
                json!({
                    "id": "call-later",
                    "type": "function",
                    "function": {"name": "grep", "arguments": "{}"}
                }),
            ];
            let error = validate_codex_tool_result_ids(&pending, &both_exposed, &submitted)
                .expect_err("every call exposed together must be answered together");
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
            assert_eq!(
                error.message,
                "tool results must answer every tool call from the prior assistant message exactly once; expected=[call-exposed,call-later]; received=[call-exposed]"
            );
        }

        {
            let tools = vec![json!({
                "type": "function",
                "function": {
                    "name": "read_weather",
                    "parameters": {
                        "type": "object",
                        "properties": {"city": {"type": "string"}},
                        "required": ["city"]
                    }
                }
            })];
            let output = chat_turn_output(
                "",
                &[CodexDynamicToolCall {
                    call_id: "exec-weather-1".to_string(),
                    name: "read_weather".to_string(),
                    arguments: json!({"city": "Honolulu"}),
                }],
                &tools,
                &ChatToolDirective::Required,
                true,
            )
            .unwrap();
            assert_eq!(output.finish_reason(), "tool_calls");
            assert_eq!(output.tool_calls[0]["id"], "exec-weather-1");
            assert_eq!(output.tool_calls[0]["function"]["name"], "read_weather");
            assert_eq!(
                output.tool_calls[0]["function"]["arguments"],
                r#"{"city":"Honolulu"}"#
            );

            let error = chat_turn_output(
                "",
                &[CodexDynamicToolCall {
                    call_id: "exec-other-1".to_string(),
                    name: "other".to_string(),
                    arguments: json!({}),
                }],
                &tools,
                &ChatToolDirective::Auto,
                true,
            )
            .expect_err("unknown function must be rejected");
            assert_eq!(error.status, StatusCode::BAD_GATEWAY);
        }

        {
            // both endpoints share one guard: exact match, including None.
            assert!(service_tier_conflicts(Some("fast"), Some("default")));
            assert!(service_tier_conflicts(Some("fast"), None));
            assert!(service_tier_conflicts(None, Some("fast")));
            assert!(!service_tier_conflicts(Some("fast"), Some("fast")));
            assert!(!service_tier_conflicts(None, None));
        }
    }

    /// A conversation as `run_launch` leaves one: the launching run's owner
    /// already bound to the conversation it created.
    fn launched_conversation(session_id: &str, owner: &str) -> Arc<Conversation> {
        let conversation = test_conversation(session_id);
        *conversation.owner_state.lock().expect("owner lock") = TurnOwner {
            owner: Some(owner.to_string()),
            request_seq: 1,
            next_seq: 1,
            needs_replacement: false,
        };
        conversation
    }

    /// Isolated two-account codex configuration for run-binding tests. Homes
    /// are real directories because account resolution canonicalizes them; no
    /// provider credentials are read or spent.
    #[derive(Default)]
    struct BindingAccountConfig {
        homes: BTreeMap<String, PathBuf>,
        default_account: Option<String>,
    }

    impl crate::accounts::AccountConfiguration for BindingAccountConfig {
        fn routing_reserve_percent(&self) -> f64 {
            0.0
        }

        fn configured_provider_names(&self) -> Vec<String> {
            vec!["codex".to_string()]
        }

        fn configured_account_names(
            &self,
            provider: &crate::accounts::AccountProvider,
        ) -> Vec<String> {
            if provider.as_str() != "codex" {
                return Vec::new();
            }
            let mut names: Vec<String> = self.homes.keys().cloned().collect();
            names.sort();
            names
        }

        fn account_home(
            &self,
            provider: &crate::accounts::AccountProvider,
            account: &str,
        ) -> anyhow::Result<String> {
            if provider.as_str() != "codex" {
                anyhow::bail!("binding fixture defines only codex accounts");
            }
            let raw = self
                .homes
                .get(account)
                .with_context(|| format!("codex account `{account}` is not configured"))?;
            crate::config::resolve_codex_home_path(&raw.to_string_lossy())
        }

        fn active_account_name(
            &self,
            provider: &crate::accounts::AccountProvider,
        ) -> anyhow::Result<Option<String>> {
            if provider.as_str() != "codex" || self.homes.is_empty() {
                return Ok(None);
            }
            Ok(self.default_account.clone())
        }
    }

    fn binding_fixture(
        guard: &mut crate::test_env::EnvGuard,
        temp: &crate::test_env::TempStateDir,
        accounts: &[&str],
        default: &str,
    ) -> BindingAccountConfig {
        guard.remove_var("TM_CODEX_ACCOUNT");
        guard.remove_var("CODEX_ACTIVE_ACCOUNT");
        let mut cfg = BindingAccountConfig::default();
        for account in accounts {
            let home = temp.path().join("homes").join(account);
            fs::create_dir_all(&home).expect("binding fixture home");
            cfg.homes.insert((*account).to_string(), home);
        }
        cfg.default_account = Some(default.to_string());
        cfg
    }

    fn admission_request() -> crate::accounts::LaunchAccountRequest {
        crate::accounts::LaunchAccountRequest {
            selector: Some("project".to_string()),
            strategy: None,
            pool: Vec::new(),
            model: None,
            agent: None,
            pinned_home: None,
            excluded_account: None,
        }
    }

    fn test_spawn_request() -> SpawnRequest {
        ModelSelector::Runner("test-runner".to_string()).spawn_request(
            PathBuf::from("/nonexistent"),
            "prompt".to_string(),
            None,
        )
    }

    #[test]
    fn model_api_preserves_account_receipts_and_admits_first_thread_once() {
        // Concurrent first admissions choose once: every thread ends on the same
        // account, and no thread boots anything before the binding settles.
        (|| {
            use crate::accounts::resolve_launch_account;
            let (mut guard, temp) = crate::test_env::EnvGuard::temp_state_home();
            let cfg = binding_fixture(&mut guard, &temp, &["personal", "work"], "personal");
            let provider = crate::accounts::AccountProvider::named("codex");
            let admission = admission_request();
            let bindings = RunAccountBindings::default();
            let mut request = test_spawn_request();
            assert_eq!(
                bindings.prebind("runner:test-runner", Some("codex"), &mut request),
                None
            );
            assert_eq!(
                request.account.as_deref(),
                Some("project"),
                "an unbound launch keeps the admission request untouched"
            );
            let effective = std::thread::scope(|scope| {
                (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut request = test_spawn_request();
                            if let Some(bound) =
                                bindings.prebind("runner:test-runner", Some("codex"), &mut request)
                            {
                                return bound.1;
                            }
                            let resolved = resolve_launch_account(
                                &cfg,
                                &provider,
                                None,
                                &BTreeMap::new(),
                                &admission,
                                true,
                                false,
                            )
                            .expect("admission resolves")
                            .expect("admission selects an account");
                            let action = bindings.postbind(
                                "runner:test-runner",
                                Some("codex"),
                                Some(&resolved.metadata),
                                // Account-level probe: no runner selection ran.
                                None,
                                &mut request,
                            );
                            match action {
                                PostBind::Keep => resolved
                                    .metadata
                                    .name
                                    .clone()
                                    .expect("admission names an account"),
                                // The loser adopts the winner before spawning.
                                PostBind::ResolveAgain => request.account.clone().expect("bound"),
                            }
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|handle| handle.join().expect("worker"))
                    .collect::<Vec<_>>()
            });
            assert!(
                effective.windows(2).all(|pair| pair[0] == pair[1]),
                "concurrent first admissions must converge on one account, got {effective:?}"
            );
        })();

        // Every successful response carries the actual launch account, on both
        // the JSON and the streaming shapes; conversations without one stay
        // silent rather than emitting a placeholder.
        {
            let conversation = test_conversation("p-account");
            let bound = test_conversation_with_account("p-account", "codex", "work");

            let mut json_response = Json(json!({"ok": true})).into_response();
            add_conversation_headers(&mut json_response, &bound, Some("gpt-5.5")).expect("headers");
            assert_eq!(
                account_receipt(&json_response).as_deref(),
                Some("codex:work"),
                "JSON responses must carry the launch account receipt"
            );
            assert!(
                json_response
                    .headers()
                    .contains_key("x-team-machine-conversation")
            );

            let mut stream_response = sse_response(vec!["data: {}\n\n".to_string()]);
            add_conversation_headers(&mut stream_response, &bound, None).expect("headers");
            assert_eq!(
                account_receipt(&stream_response).as_deref(),
                Some("codex:work"),
                "streaming responses must carry the same receipt"
            );

            let mut unbound_response = Json(json!({"ok": true})).into_response();
            add_conversation_headers(&mut unbound_response, &conversation, None).expect("headers");
            assert!(
                !unbound_response
                    .headers()
                    .contains_key("x-team-machine-account"),
                "no binding means no receipt, never a placeholder"
            );
        }
    }

    fn test_conversation_with_account(
        session_id: &str,
        provider: &str,
        account: &str,
    ) -> Arc<Conversation> {
        let conversation = test_conversation(session_id);
        // `Arc` is shared, so build the bound conversation directly.
        Arc::new(Conversation {
            id: conversation.id.clone(),
            session_id: conversation.session_id.clone(),
            model: conversation.model.clone(),
            service_tier: conversation.service_tier.clone(),
            cwd: conversation.cwd.clone(),
            kind: ConversationKind::Chat,
            gate: Arc::new(Mutex::new(())),
            closed: AtomicBool::new(false),
            in_flight: AtomicBool::new(false),
            owner_state: StdMutex::new(TurnOwner::default()),
            last_used_ms: AtomicU64::new(0),
            last_response_id: StdMutex::new(None),
            chat_history: StdMutex::new(Vec::new()),
            chat_tool_continuation: StdMutex::new(None),
            chat_tools: Vec::new(),
            account_provider: Some(provider.to_string()),
            account_name: Some(account.to_string()),
        })
    }

    fn account_receipt(response: &Response) -> Option<String> {
        response
            .headers()
            .get("x-team-machine-account")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    }
}
