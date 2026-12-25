//! Session lifecycle for embedded FX and stdio ACP agents.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use unicode_width::UnicodeWidthChar;

use crate::activity::{
    Activity, ActivitySink, QuestionOption, ToolResult, ToolStatus, args_preview,
};
use crate::cli::RunRequest;
use crate::config_engine::{
    EmbeddedEngine, OptionValue, ProviderAdapter, ProviderCredentialOwner, ProviderDefinition,
};
use crate::events::{Confidence, Event, EventLog, TurnStatus, TurnTrigger, now_ms};
use crate::fx_core::{FxCore, FxCoreConfig, FxProvider};
use crate::harness::Harness;
use crate::state::StateMachine;
use crate::transcript::Transcript;
use crate::{control, paths, pty, scope, session};

const FX_GATEWAY_URL: &str = "https://ai-gateway.vercel.sh/v4/ai/language-model";
const CODEX_RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const GROK_RESPONSES_URL: &str = "https://cli-chat-proxy.grok.com/v1/responses";
const GROK_CLI_VERSION_URL: &str = "https://x.ai/cli/stable";
const GROK_BUILD_AUTH_PROFILE: &str = "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828";
const ACP_POLL: Duration = Duration::from_millis(5);
const ACP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const ACP_CANCEL_TIMEOUT: Duration = Duration::from_secs(15);
// an unprompted agy reply ends with `usage_update`; this closes one that never does.
const ACP_WAKE_QUIET: Duration = Duration::from_secs(60);
// how long an armed Grok `session/prompt` waits for child traffic proving the brief was accepted before failing loudly; lifted once traffic arrives, so healthy long turns are unchanged.
const ACP_SUBMIT_TIMEOUT: Duration = Duration::from_secs(60);
const PROVIDER_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
const EMBEDDED_TERMINAL_ROWS: u16 = 40;
const EMBEDDED_TERMINAL_COLS: u16 = 120;

pub(crate) fn run(request: RunRequest, handshake: bool) -> Result<i32> {
    // same orphan refusal as the PTY wrapper: a spawn in flight past its run's stop must never boot (see pty::run).
    if let Some(run_id) = crate::commands::workflow::stopped_run_id_from_env() {
        eprintln!("workflow run {run_id} was stopped; refusing to boot past it");
        return Ok(0);
    }
    crate::launch_attempt::register_request_wrapper(request.launch_token.as_deref())?;
    let harness = match request.embedded_engine {
        Some(EmbeddedEngine::Fx) => Harness::Fx,
        Some(EmbeddedEngine::Grok) => Harness::Grok,
        Some(EmbeddedEngine::Acp) => Harness::Agy,
        None => bail!("embedded session dispatch requires an embedded engine"),
    };
    let contract = crate::harness_contract::verify(
        harness,
        &request.command,
        &crate::harness_contract::ambient_environment(),
    )?;
    match request.embedded_engine {
        Some(EmbeddedEngine::Fx) => run_fx(
            request,
            contract.context("missing Fx global contract")?,
            handshake,
        ),
        Some(EmbeddedEngine::Grok | EmbeddedEngine::Acp) => {
            run_stdio_acp(request, harness, handshake)
        }
        None => bail!("embedded session dispatch requires an embedded engine"),
    }
}

fn run_fx(request: RunRequest, contract: Vec<u8>, handshake: bool) -> Result<i32> {
    if !request.command.is_empty() {
        bail!("an embedded runner cannot carry a process command");
    }
    let cwd = request
        .cwd
        .clone()
        .unwrap_or(std::env::current_dir().context("read embedded runner cwd")?);
    let config_cwd = request.config_cwd.as_deref().unwrap_or(&cwd);
    let snapshot = match request.config_revision.as_deref() {
        Some(revision) => crate::config_engine::runtime_snapshot_at_revision(config_cwd, revision)?,
        None => crate::config_engine::runtime_snapshot(config_cwd)?,
    };
    let provider_id = request
        .provider_route
        .as_deref()
        .context("embedded fx runner has no provider route")?;
    let provider = snapshot
        .providers
        .get(provider_id)
        .with_context(|| format!("resolved provider route `{provider_id}` disappeared"))?;
    let authority = ProviderAuthority::resolve(&provider.value)?;
    let options = runner_options()?;
    let model = string_option(&options, "model")
        .context("embedded fx runner requires a non-empty `model` option")?;
    let effort = string_option(&options, "effort");

    crate::note!("phase session_id");
    let previous = request
        .adopt_session_id
        .as_deref()
        .map(session::load_record)
        .transpose()?;
    let native_id = previous
        .as_ref()
        .filter(|_| std::env::var_os(crate::commands::respawn::SUMMARY_RESUME_ENV).is_none())
        .and_then(|record| record.harness_session_id.as_deref());
    let session_id = if let Some(record) = &previous {
        if session::is_record_live(record) {
            bail!("cannot resume a live fx session");
        }
        record.id.clone()
    } else {
        session::new_session_id()?
    };
    let fx_home = embedded_home(&session_id)?;
    std::fs::create_dir_all(fx_home.join(".fx"))?;
    std::fs::write(fx_home.join(".fx/AGENTS.md"), contract)?;
    let _startup_prompt_guard =
        session::StartupPromptGuard::configure(&session_id, request.startup_prompt_pending)?;
    let scope_name = previous
        .as_ref()
        .map_or_else(|| scope::resolve(&cwd), |record| record.scope.clone());
    let events = EventLog::create(paths::events_path(&scope_name, &session_id)?)?;
    let launch_actor = crate::authorization::local_actor_for_cwd(session::now_ms(), config_cwd)?;
    let authorization = crate::authorization::SessionAuthorization::mint_for_spawn_from_snapshot(
        &session_id,
        &snapshot,
        config_cwd,
        request.agent.as_deref(),
        request.permissions.as_deref(),
        None,
        request.parent_id.as_deref(),
        &launch_actor,
    )?;
    crate::note!("phase record_writes");
    let (mut record, mut guard) =
        session::create_record_full_with_artifact_overrides_headless_and_launch_account(
            session_id,
            std::process::id(),
            &[] as &[OsString],
            cwd.clone(),
            scope_name,
            Harness::Fx,
            session::SessionKind::Worker,
            session::SessionBinding {
                agent: authorization.agent.clone(),
                permissions: Some(authorization.permissions.clone()),
                permission_override: authorization.permission_override.clone(),
                model_permission_floor: None,
                authorization_token_hash: Some(authorization.token_hash().to_string()),
                config_context: Some(config_cwd.to_string_lossy().to_string()),
            },
            request.parent_id.clone(),
            request.spawner_id.clone(),
            &request.artifact_overrides,
            true,
            crate::accounts::metadata_from_env(),
            request.sidecars_off,
            request.throttle_interval_ms,
            None,
        )?;
    crate::names::pin_launch_slug(&mut record, request.slug.as_deref())?;
    apply_launch_token(&mut record, request.launch_token.as_deref())?;
    let transcript = Transcript::create(record.pty_log_path.clone())?;
    let scrollback_bytes = snapshot
        .engine
        .as_ref()
        .map(|engine| engine.value.terminal.scrollback_mb())
        .unwrap_or_else(|| crate::config_engine::TerminalSettings::default().scrollback_mb())
        .saturating_mul(1024 * 1024)
        .try_into()
        .unwrap_or(usize::MAX);
    let terminal = Arc::new(EmbeddedTerminal::new(transcript.clone(), scrollback_bytes)?);
    events.write(&Event::SessionStart {
        ts_ms: now_ms(),
        id: record.id.clone(),
        pid: std::process::id(),
        command: Vec::new(),
        cwd: record.cwd.clone(),
        scope: record.scope.clone(),
        harness: Harness::Fx.as_str().to_string(),
    })?;
    crate::events::record_spawn(&record, &launch_actor, Harness::Fx.as_str());
    events.set_native_user_message_capture(true);
    let state_machine = Arc::new(StateMachine::new(Harness::Fx, events.clone()));
    let sink = ActivitySink::with_state_machine(events.clone(), Arc::clone(&state_machine))
        .with_session_id(record.id.clone())
        .with_cwd(record.cwd.clone().into());
    let (prompt_tx, prompt_rx) = mpsc::channel();
    let cancel_requested = Arc::new(AtomicBool::new(false));
    let writer: control::SharedPtyWriter = Arc::new(Mutex::new(Box::new(PromptWriter::new(
        prompt_tx,
        Arc::clone(&cancel_requested),
        Arc::clone(&terminal),
    ))));
    let resize_terminal = Arc::clone(&terminal);
    let attach_terminal = Arc::clone(&terminal);
    let count_terminal = Arc::clone(&terminal);
    crate::note!("phase control_hooks");
    let human_input = Arc::new(control::HumanInputState::default());
    control::start_with_term_hooks(
        record.clone(),
        Arc::clone(&writer),
        events.clone(),
        Arc::clone(&state_machine),
        control::TermHooks {
            resize: Arc::new(move |cols, rows| resize_terminal.resize(cols, rows)),
            attach: Arc::new(move |stream, history, live| {
                attach_terminal.start_attach(stream, history, live);
            }),
            attached_clients: Arc::new(move || count_terminal.attached_client_count()),
            pty_master_fd: None,
            settings: None,
        },
        Arc::clone(&human_input),
        None,
    )?;
    crate::diag::session_ready(&record.id, &record.scope, handshake);
    crate::note!("phase ready");
    let _artifact_sync_guard = crate::artifacts::start_debounced_sync(record.clone())?;

    crate::diag::print_session_banner(&record.id, None);

    let core_endpoint = authority.core_endpoint().to_string();
    let mut acp = FxAcp::new(
        FxCoreConfig {
            provider: authority.fx_provider,
            model: Some(model),
            effort,
            home: &fx_home,
            workspace_root: &cwd,
            gateway_chat_url: &core_endpoint,
            // native tools run inside this wrapper, which holds Team Machine's macOS grants whatever the session's computer.use. none reaches TCC today: the terminal tool needs the unimplemented `__fx_foreground_session__` runner, which must exec through `_session-child` when it lands (src/tcc.rs).
            allow_native_tools: true,
        },
        ProviderBridge::new(authority)?,
        cancel_requested,
    )?;
    let init_result = (|| -> Result<()> {
        acp.initialize()?;
        acp.open_session(native_id)?;
        if let Some(id) = native_id {
            session::mutate_record(&record.id, |durable| {
                durable.harness_session_id = Some(id.to_string());
            })?;
            record.harness_session_id = Some(id.to_string());
        }
        Ok(())
    })();
    if let Err(error) = init_result {
        let error_msg = clean_acp_error_message(&error);
        crate::tm_eprintln!("embedded fx startup failed: {error_msg}");
        terminal.write_text(&format!("fx startup failed: {error_msg}\n"));
        let _ = session::mutate_record(&record.id, |durable| {
            durable.exit_reason = Some(error_msg.clone());
            durable.startup_failed = true;
        });
        guard.record.exit_reason = Some(error_msg);
        guard.record.startup_failed = true;
        let _ = session::clear_startup_prompt(&record.id);
        guard.finalize(1)?;
        return Ok(1);
    }

    terminal.write_text(&format!(
        "fx · {model}{}\n\n❯ ",
        effort
            .map(|value| format!(" · {value}"))
            .unwrap_or_default()
    ));

    // the in-process harness has no terminal banner for the PTY state detector; a completed ACP session/new is its input-readiness boundary, so publish idle explicitly.
    state_machine.mark_native_turn_ended(TurnStatus::Completed);
    crate::state::persist_state_to_record(&record, &state_machine.snapshot());
    crate::mail_nudge::MailNudge::new(
        record.clone(),
        events.clone(),
        Arc::clone(&state_machine),
        writer,
        human_input,
        Harness::Fx,
        None,
        false,
    )
    .spawn();

    let result = prompt_loop(
        &mut acp,
        prompt_rx,
        &mut record,
        &state_machine,
        &sink,
        &terminal,
    );
    let exit_code = match result {
        Ok(code) => code,
        Err(error) => {
            let error_msg = clean_acp_error_message(&error);
            crate::tm_eprintln!("embedded fx session failed: {error_msg}");
            guard.record.exit_reason = Some(error_msg);
            1
        }
    };
    guard.finalize(exit_code)?;
    Ok(exit_code)
}

fn run_stdio_acp(request: RunRequest, harness: Harness, handshake: bool) -> Result<i32> {
    if request.command.is_empty() {
        bail!("embedded ACP requires a resolved command");
    }
    let cwd = request
        .cwd
        .clone()
        .unwrap_or(std::env::current_dir().context("read ACP runner cwd")?);
    let config_cwd = request.config_cwd.as_deref().unwrap_or(&cwd);
    let snapshot = match request.config_revision.as_deref() {
        Some(revision) => crate::config_engine::runtime_snapshot_at_revision(config_cwd, revision)?,
        None => crate::config_engine::runtime_snapshot(config_cwd)?,
    };
    let previous = request
        .adopt_session_id
        .as_deref()
        .map(session::load_record)
        .transpose()?;
    if previous.as_ref().is_some_and(session::is_record_live) {
        bail!("cannot resume a live session");
    }
    crate::note!("phase session_id");
    let session_id = request
        .adopt_session_id
        .clone()
        .unwrap_or(session::new_session_id()?);
    let grok_guard = (harness == Harness::Grok)
        .then(|| {
            crate::activity::GrokSessionGuard::install(&session_id)
                .map_err(|error| {
                    crate::tm_eprintln!("grok policy guard not installed: {error:#}");
                })
                .ok()
        })
        .flatten();
    let grok_guard_dir = grok_guard.as_ref().map(|guard| guard.plugin_dir());
    let _startup_prompt_guard =
        session::StartupPromptGuard::configure(&session_id, request.startup_prompt_pending)?;
    let scope_name = scope::resolve(&cwd);
    let events = EventLog::create(paths::events_path(&scope_name, &session_id)?)?;
    let launch_actor = crate::authorization::local_actor_for_cwd(session::now_ms(), config_cwd)?;
    let authorization = crate::authorization::SessionAuthorization::mint_for_spawn_from_snapshot(
        &session_id,
        &snapshot,
        config_cwd,
        request.agent.as_deref(),
        request.permissions.as_deref(),
        None,
        request.parent_id.as_deref(),
        &launch_actor,
    )?;
    let mut child_env = authorization.env(&session_id);
    if harness == Harness::Agy {
        let binding = crate::execution_target::Binding::from_env()?;
        if let Some(hook) = crate::execution_target::shell_hook(binding.as_ref(), &snapshot) {
            child_env.push(crate::activity::agy_shell_env(&cwd, &hook)?);
        }
    }
    let machine_id = crate::machine::Machine::load_or_init()
        .context("load process ownership machine identity")?
        .id()
        .to_string();
    child_env.push((
        crate::process_env::PROCESS_MACHINE_ENV.to_string(),
        OsString::from(machine_id),
    ));
    if !child_env.iter().any(|(k, _)| k == "GIT_EDITOR") {
        child_env.push(("GIT_EDITOR".to_string(), OsString::from("true")));
    }
    if !child_env.iter().any(|(k, _)| k == "GIT_MERGE_AUTOEDIT") {
        child_env.push(("GIT_MERGE_AUTOEDIT".to_string(), OsString::from("no")));
    }
    let command: Vec<OsString> = request.command.clone();
    let explicit_resume = harness.native_resume_id(&command);
    let mut launch = command.clone();
    if harness == Harness::Agy && explicit_resume.is_some() {
        if let Some(i) = launch.iter().position(|arg| arg == "--conversation") {
            launch.drain(i..i + 2);
        } else {
            launch.retain(|arg| !arg.to_string_lossy().starts_with("--conversation="));
        }
    }
    let cancel_requested = Arc::new(AtomicBool::new(false));
    let child_startup = crate::child_startup::ChildStartup::new()?;
    let mut acp = StdioAcp::spawn(
        harness,
        &session_id,
        &command,
        child_startup.wrap(launch)?,
        &cwd,
        &child_env,
        Arc::clone(&cancel_requested),
    )?;
    let child_pid = acp.child_pid();
    crate::note!("phase record_writes");
    let (mut record, mut guard) =
        session::create_record_full_with_artifact_overrides_headless_and_launch_account(
            session_id,
            child_pid,
            &command,
            cwd.clone(),
            scope_name,
            harness,
            session::SessionKind::Worker,
            session::SessionBinding {
                agent: authorization.agent.clone(),
                permissions: Some(authorization.permissions.clone()),
                permission_override: authorization.permission_override.clone(),
                model_permission_floor: None,
                authorization_token_hash: Some(authorization.token_hash().to_string()),
                config_context: Some(config_cwd.to_string_lossy().to_string()),
            },
            request.parent_id.clone(),
            request.spawner_id.clone(),
            &request.artifact_overrides,
            true,
            crate::accounts::metadata_from_env(),
            request.sidecars_off,
            request.throttle_interval_ms,
            None,
        )?;
    if previous.is_some()
        && let Ok(path) = paths::archived_record_path(&record.scope, &record.id)
    {
        let _ = std::fs::remove_file(path);
    }
    crate::names::pin_launch_slug(&mut record, request.slug.as_deref())?;
    apply_launch_token(&mut record, request.launch_token.as_deref())?;
    let transcript = Transcript::create(record.pty_log_path.clone())?;
    let scrollback_bytes = snapshot
        .engine
        .as_ref()
        .map(|engine| engine.value.terminal.scrollback_mb())
        .unwrap_or_else(|| crate::config_engine::TerminalSettings::default().scrollback_mb())
        .saturating_mul(1024 * 1024)
        .try_into()
        .unwrap_or(usize::MAX);
    let terminal = Arc::new(EmbeddedTerminal::new(transcript, scrollback_bytes)?);
    events.write(&Event::SessionStart {
        ts_ms: now_ms(),
        id: record.id.clone(),
        pid: child_pid,
        command: record.command.clone(),
        cwd: record.cwd.clone(),
        scope: record.scope.clone(),
        harness: harness.as_str().to_string(),
    })?;
    crate::events::record_spawn(&record, &launch_actor, harness.as_str());
    let state_machine = Arc::new(StateMachine::new(harness, events.clone()));
    let sink = ActivitySink::with_state_machine(events.clone(), Arc::clone(&state_machine))
        .with_session_id(record.id.clone())
        .with_cwd(record.cwd.clone().into());
    events.set_native_user_message_capture(true);
    let (prompt_tx, prompt_rx) = mpsc::channel();
    let writer: control::SharedPtyWriter = Arc::new(Mutex::new(Box::new(PromptWriter::new(
        prompt_tx,
        Arc::clone(&cancel_requested),
        Arc::clone(&terminal),
    ))));
    let resize_terminal = Arc::clone(&terminal);
    let attach_terminal = Arc::clone(&terminal);
    let count_terminal = Arc::clone(&terminal);
    let (settings_tx, settings_rx) = mpsc::channel();
    let settings_offered = Arc::clone(&acp.offered);
    crate::note!("phase control_hooks");
    let human_input = Arc::new(control::HumanInputState::default());
    control::start_with_term_hooks(
        record.clone(),
        Arc::clone(&writer),
        events.clone(),
        Arc::clone(&state_machine),
        control::TermHooks {
            resize: Arc::new(move |cols, rows| resize_terminal.resize(cols, rows)),
            attach: Arc::new(move |stream, history, live| {
                attach_terminal.start_attach(stream, history, live);
            }),
            attached_clients: Arc::new(move || count_terminal.attached_client_count()),
            pty_master_fd: None,
            settings: Some(Arc::new(move |settings: control::LiveSettings| {
                let offered = settings_offered.lock().map_err(|error| error.to_string())?;
                // a new model brings its own levels, so a level sent with it is checked once it is set.
                let level = settings
                    .effort
                    .as_ref()
                    .filter(|_| settings.model.is_none());
                for (value, category) in [
                    (settings.model.as_ref(), "model"),
                    (level, "thought_level"),
                    (settings.approval.as_ref(), "mode"),
                ] {
                    if value.is_some() && !offered.iter().any(|offer| offer == category) {
                        return Err(format!(
                            "this agent does not offer a live {category} setting"
                        ));
                    }
                }
                settings_tx
                    .send(settings)
                    .map_err(|_| "the agent runner has stopped".to_string())
            })),
        },
        Arc::clone(&human_input),
        None,
    )?;
    let _child_startup = child_startup.release()?;
    crate::diag::session_ready(&record.id, &record.scope, handshake);
    crate::note!("phase ready");
    let _artifact_sync_guard = crate::artifacts::start_debounced_sync(record.clone())?;
    crate::diag::print_session_banner(&record.id, None);

    let init_result = (|| -> Result<String> {
        acp.initialize()?;
        let native_id = explicit_resume.as_deref().or_else(|| {
            previous
                .as_ref()
                .filter(|_| {
                    std::env::var_os(crate::commands::respawn::SUMMARY_RESUME_ENV).is_none()
                })
                .and_then(|record| record.harness_session_id.as_deref())
        });
        acp.open_session(native_id, &cwd, &record.runner_options, grok_guard_dir)
    })();

    let native_id = match init_result {
        Ok(id) => id,
        Err(error) => {
            let error_msg = clean_acp_error_message(&error);
            crate::tm_eprintln!("ACP startup failed: {error_msg}");
            terminal.write_text(&format!("ACP startup failed: {error_msg}\n"));
            let _ = session::mutate_record(&record.id, |durable| {
                durable.exit_reason = Some(error_msg.clone());
                durable.startup_failed = true;
            });
            guard.record.exit_reason = Some(error_msg);
            guard.record.startup_failed = true;
            let _ = session::clear_startup_prompt(&record.id);
            drop(acp);
            guard.finalize(1)?;
            return Ok(1);
        }
    };
    session::mutate_record(&record.id, |durable| {
        durable.harness_session_id = Some(native_id.clone());
    })?;
    record.harness_session_id = Some(native_id);
    terminal.write_text(&format!(
        "{} · {}\n\n❯ ",
        harness.as_str(),
        record.model.as_deref().unwrap_or("default")
    ));
    state_machine.mark_native_turn_ended(TurnStatus::Completed);
    crate::state::persist_state_to_record(&record, &state_machine.snapshot());
    crate::mail_nudge::MailNudge::new(
        record.clone(),
        events.clone(),
        Arc::clone(&state_machine),
        writer,
        human_input,
        harness,
        None,
        false,
    )
    .spawn();

    let result = stdio_prompt_loop(
        &mut acp,
        &prompt_rx,
        &settings_rx,
        &record,
        &state_machine,
        &sink,
        &terminal,
    );
    let exit_code = match result {
        Ok(code) => code,
        Err(error) => {
            let error_msg = clean_acp_error_message(&error);
            crate::tm_eprintln!("ACP session failed: {error_msg}");
            guard.record.exit_reason = Some(error_msg);
            1
        }
    };
    drop(acp);
    guard.finalize(exit_code)?;
    Ok(exit_code)
}

fn runner_options() -> Result<BTreeMap<String, OptionValue>> {
    let raw = std::env::var("TM_RUNNER_OPTIONS").context("embedded runner options are missing")?;
    serde_json::from_str(&raw).context("parse embedded runner options")
}

fn string_option<'a>(options: &'a BTreeMap<String, OptionValue>, key: &str) -> Option<&'a str> {
    match options.get(key) {
        Some(OptionValue::String(value)) if !value.trim().is_empty() => Some(value.trim()),
        _ => None,
    }
}

fn embedded_home(session_id: &str) -> Result<PathBuf> {
    let path = crate::paths::state_dir()?
        .join("embedded")
        .join("fx")
        .join(session_id);
    std::fs::create_dir_all(&path).with_context(|| format!("create {}", path.display()))?;
    Ok(path)
}

fn apply_launch_token(record: &mut session::SessionRecord, token: Option<&str>) -> Result<()> {
    let token = token
        .map(str::to_string)
        .or_else(|| record.launch_token.clone());
    let Some(token) = token else { return Ok(()) };
    record.launch_token = Some(token.clone());
    session::mutate_record(&record.id, |durable| {
        durable.launch_token = Some(token);
    })?;
    Ok(())
}

struct PromptWriter {
    tx: Sender<String>,
    pending: Vec<u8>,
    cancel_requested: Arc<AtomicBool>,
    terminal: Arc<EmbeddedTerminal>,
}

impl PromptWriter {
    fn new(
        tx: Sender<String>,
        cancel_requested: Arc<AtomicBool>,
        terminal: Arc<EmbeddedTerminal>,
    ) -> Self {
        Self {
            tx,
            pending: Vec::new(),
            cancel_requested,
            terminal,
        }
    }
}

impl Write for PromptWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            index += 1;
            if byte == 0x1b {
                if index == bytes.len() {
                    self.cancel_requested.store(true, Ordering::Release);
                    continue;
                }
                if matches!(bytes[index], b'[' | b'O') {
                    index += 1;
                    while index < bytes.len() {
                        let sequence_byte = bytes[index];
                        index += 1;
                        if (0x40..=0x7e).contains(&sequence_byte) {
                            break;
                        }
                    }
                }
                continue;
            }
            if byte == b'\r' {
                if !self.pending.is_empty() {
                    let pending = std::mem::take(&mut self.pending);
                    let prompt = String::from_utf8(pending).map_err(std::io::Error::other)?;
                    self.terminal.write_raw(b"\r\n");
                    self.tx.send(prompt).map_err(std::io::Error::other)?;
                }
            } else if matches!(byte, 0x08 | 0x7f) {
                if let Ok(text) = std::str::from_utf8(&self.pending)
                    && let Some((start, character)) = text.char_indices().next_back()
                {
                    let width = UnicodeWidthChar::width(character).unwrap_or(0);
                    self.pending.truncate(start);
                    for _ in 0..width {
                        self.terminal.write_raw(b"\x08 \x08");
                    }
                }
            } else if byte == 0x03 {
                self.cancel_requested.store(true, Ordering::Release);
            } else {
                self.pending.push(byte);
                self.terminal.write_raw(std::slice::from_ref(&byte));
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn prompt_loop(
    acp: &mut FxAcp,
    prompts: Receiver<String>,
    record: &mut session::SessionRecord,
    state_machine: &StateMachine,
    sink: &ActivitySink,
    terminal: &EmbeddedTerminal,
) -> Result<i32> {
    let mut turn_number = 0u64;
    let attempt_ms = now_ms();
    let mut orphan_monitor = crate::session::OrphanMonitor::new();
    loop {
        if orphan_monitor.poll(&record.id) {
            crate::tm_eprintln!(
                "session {} record is gone; stopping orphaned runner",
                record.id
            );
            return Ok(143);
        }
        match prompts.recv_timeout(Duration::from_millis(100)) {
            Ok(prompt) => {
                turn_number += 1;
                let turn_id = format!("fx-{}-{attempt_ms}-{turn_number}", record.id);
                let mut reply =
                    AcpTurn::new(paths::streaming_text_path(&record.scope, &record.id)?);
                let outcome = acp.prompt(&prompt, sink, terminal, &turn_id, &mut reply);
                match outcome {
                    Ok(cancelled) => {
                        if record.harness_session_id.is_none() && !cancelled {
                            session::mutate_record(&record.id, |durable| {
                                durable.harness_session_id.clone_from(&acp.session_id);
                            })?;
                            record.harness_session_id.clone_from(&acp.session_id);
                        }
                        if !reply.text.is_empty() {
                            sink.emit_with(
                                Activity::AssistantMessage {
                                    text: std::mem::take(&mut reply.text),
                                    model: record.model.clone(),
                                    effort: string_option(&record.runner_options, "effort")
                                        .map(str::to_string),
                                },
                                "fx_acp",
                                Confidence::Exact,
                                Some(&turn_id),
                            );
                        }
                        sink.emit_turn_end(
                            &turn_id,
                            if cancelled {
                                TurnStatus::Interrupted
                            } else {
                                TurnStatus::Completed
                            },
                            "fx_acp",
                        );
                        terminal.write_text("\n\n❯ ");
                        crate::state::persist_state_to_record(record, &state_machine.snapshot());
                        session::clear_startup_prompt(&record.id)?;
                    }
                    Err(error) => {
                        let error_msg = clean_acp_error_message(&error);
                        terminal.write_text(&format!("\n\nError: {error_msg}\n\n❯ "));
                        let is_quota = crate::harness_filter::is_hard_provider_limit(&error_msg);
                        if is_quota {
                            sink.emit_with(
                                Activity::AccountQuotaRefusal {
                                    message: error_msg.clone(),
                                },
                                "fx_acp",
                                Confidence::Exact,
                                Some(&turn_id),
                            );
                            let _ = session::record_quota_refusal_for_session(
                                &record.id, &error_msg, true,
                            );
                            state_machine.mark_provider_limit_wedged(&error_msg);
                        } else {
                            sink.emit_with(
                                Activity::AssistantMessage {
                                    text: format!("Error: {error_msg}"),
                                    model: record.model.clone(),
                                    effort: string_option(&record.runner_options, "effort")
                                        .map(str::to_string),
                                },
                                "fx_acp",
                                Confidence::Exact,
                                Some(&turn_id),
                            );
                        }
                        sink.emit_turn_failed(&turn_id, &error_msg, "fx_acp");
                        crate::state::persist_state_to_record(record, &state_machine.snapshot());
                        let _ = session::mutate_record(&record.id, |durable| {
                            durable.exit_reason = Some(error_msg.clone());
                        });
                        let _ = session::clear_startup_prompt(&record.id);
                        return Err(error);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if acp.client.transport.exited()? {
                    return acp.client.transport.exit_code();
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
        }
    }
}

struct EmbeddedTerminal {
    lens: Arc<pty::WrapperTerminal>,
    transcript: Transcript,
}

impl EmbeddedTerminal {
    fn new(transcript: Transcript, scrollback_bytes: usize) -> Result<Self> {
        Ok(Self {
            lens: Arc::new(pty::WrapperTerminal::new(
                EMBEDDED_TERMINAL_ROWS,
                EMBEDDED_TERMINAL_COLS,
                scrollback_bytes,
            )?),
            transcript,
        })
    }

    fn write_raw(&self, bytes: &[u8]) {
        let offset = self.transcript.write(bytes);
        self.lens.feed(bytes, offset);
    }

    fn write_text(&self, text: &str) {
        let mut rendered = Vec::with_capacity(text.len());
        let mut previous = None;
        for byte in text.bytes() {
            if byte == b'\n' && previous != Some(b'\r') {
                rendered.push(b'\r');
            }
            rendered.push(byte);
            previous = Some(byte);
        }
        self.write_raw(&rendered);
    }

    fn resize(&self, cols: u16, rows: u16) {
        let (cols, rows) = if cols == 0 || rows == 0 {
            (EMBEDDED_TERMINAL_COLS, EMBEDDED_TERMINAL_ROWS)
        } else {
            (cols, rows)
        };
        self.lens.resize(rows, cols);
    }

    fn start_attach(
        self: &Arc<Self>,
        stream: std::os::unix::net::UnixStream,
        history: bool,
        live: control::TermLiveMode,
    ) {
        pty::WrapperTerminal::start_attach(&self.lens, stream, history, live);
    }

    fn attached_client_count(&self) -> usize {
        self.lens.attached_client_count()
    }
}

struct FxAcp {
    client: AcpClient<FxTransport>,
    session_id: Option<String>,
    cancel_requested: Arc<AtomicBool>,
}

trait AcpTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<()>;
    fn pump(&mut self, cancel_requested: Option<&Arc<AtomicBool>>) -> Result<Vec<u8>>;
    fn abort(&mut self) -> Result<()> {
        Ok(())
    }
    fn exited(&mut self) -> Result<bool>;
    fn exit_code(&mut self) -> Result<i32>;
    fn owner(&self) -> Option<&str> {
        None
    }
}

struct AcpClient<T> {
    transport: T,
    next_id: u64,
    messages: VecDeque<Value>,
    output_tail: Vec<u8>,
    // when set, a `session/prompt` must observe child traffic proving the brief was accepted before this elapses, else it fails with a `prompt_unconfirmed` receipt. `None` leaves it unbounded.
    prompt_submit_timeout: Option<Duration>,
    prompt_images: bool,
}

impl<T: AcpTransport> AcpClient<T> {
    fn new(transport: T) -> Self {
        Self {
            transport,
            next_id: 1,
            messages: VecDeque::new(),
            output_tail: Vec::new(),
            prompt_submit_timeout: None,
            prompt_images: false,
        }
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        cancel_requested: Option<&Arc<AtomicBool>>,
        notification: impl FnMut(&Value) -> Result<Option<Value>>,
    ) -> Result<(Value, bool)> {
        self.steered_request(
            method,
            params,
            session_id,
            cancel_requested,
            None,
            notification,
        )
    }

    // `steer` carries user messages sent while this prompt runs, each as another `session/prompt` on the same session: agy answers the running prompt `end_turn` and carries the turn on under the new one.
    fn steered_request(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        cancel_requested: Option<&Arc<AtomicBool>>,
        steer: Option<&Receiver<String>>,
        mut notification: impl FnMut(&Value) -> Result<Option<Value>>,
    ) -> Result<(Value, bool)> {
        let first_id = self.next_id;
        let mut id = first_id;
        self.next_id += 1;
        self.write_message(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))?;
        let timeout = if method == "initialize" {
            crate::commands::spawn::SESSION_FIRST_DRAW_TIMEOUT
        } else {
            ACP_REQUEST_TIMEOUT
        };
        let deadline = Instant::now() + timeout;
        // a stuck Grok child can swallow the prompt write and never answer. while armed, any child traffic after the write confirms submission and lifts the deadline.
        let submit_timeout = match (method, self.prompt_submit_timeout) {
            ("session/prompt", Some(timeout)) => Some(timeout),
            _ => None,
        };
        let submit_deadline = submit_timeout.map(|timeout| Instant::now() + timeout);
        let mut submit_confirmed = false;
        let mut stale_queued = self.messages.len();
        let mut cancel_deadline = None;
        let mut cancelled = false;
        loop {
            if self.pump(cancel_requested)? > 0 {
                submit_confirmed = true;
            }
            if cancel_deadline.is_none()
                && cancel_requested.is_some_and(|flag| flag.swap(false, Ordering::AcqRel))
            {
                cancelled = true;
                self.transport.abort()?;
                if let Some(session_id) = session_id {
                    self.write_notification("session/cancel", json!({"sessionId": session_id}))?;
                }
                cancel_deadline = Some(Instant::now() + ACP_CANCEL_TIMEOUT);
            }
            if !cancelled && let Some(text) = steer.and_then(|rx| rx.try_recv().ok()) {
                notification(&json!({"method": "_tm/steer", "params": {"text": text}}))?;
                id = self.next_id;
                self.next_id += 1;
                self.write_message(&json!({
                    "jsonrpc": "2.0", "id": id, "method": method,
                    "params": {"sessionId": session_id, "prompt": acp_prompt(&text, self.prompt_images)},
                }))?;
            }
            while let Some(message) = self.messages.pop_front() {
                if stale_queued > 0 {
                    stale_queued -= 1;
                } else {
                    submit_confirmed = true;
                }
                let response_id = message
                    .get("method")
                    .is_none()
                    .then(|| message.get("id").and_then(Value::as_u64))
                    .flatten();
                if response_id.is_some_and(|earlier| (first_id..id).contains(&earlier)) {
                    continue;
                }
                if response_id == Some(id) {
                    if let Some(error) = message.get("error") {
                        if cancelled {
                            return Ok((json!({"result": {"stopReason": "cancelled"}}), true));
                        }
                        let detail = format_acp_error(error);
                        bail!("ACP `{method}` failed: {detail}");
                    }
                    return Ok((message, cancelled));
                }
                let response = notification(&message)?;
                if message.get("method").is_some()
                    && let Some(request_id) = message.get("id")
                {
                    let result = response.context("ACP client request was not handled")?;
                    self.write_response(request_id, result)?;
                }
            }
            if Instant::now() >= deadline && method != "session/prompt" {
                bail!("ACP `{method}` timed out");
            }
            if !cancelled
                && !submit_confirmed
                && submit_deadline.is_some_and(|submit| Instant::now() >= submit)
            {
                let secs = submit_timeout.map(|timeout| timeout.as_secs()).unwrap_or(0);
                bail!(
                    "ACP prompt_unconfirmed: session/prompt drew no ACP traffic within {secs}s (submit_timeout)"
                );
            }
            if cancel_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                bail!("ACP `{method}` did not stop after cancellation");
            }
            if self.transport.exited()? {
                bail!("ACP transport exited during `{method}`");
            }
            thread::sleep(ACP_POLL);
        }
    }

    fn write_notification(&mut self, method: &str, params: Value) -> Result<()> {
        self.write_message(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn write_response(&mut self, id: &Value, result: Value) -> Result<()> {
        self.write_message(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    fn write_message(&mut self, value: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        self.transport.write(&bytes)
    }

    fn pump(&mut self, cancel_requested: Option<&Arc<AtomicBool>>) -> Result<usize> {
        let output = self.transport.pump(cancel_requested)?;
        let fresh = output.len();
        self.output_tail.extend(output);
        while let Some(newline) = self.output_tail.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.output_tail.drain(..=newline).collect();
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            if !line.is_empty() {
                let message = serde_json::from_slice(&line).context("parse ACP output")?;
                if let Some(owner) = self.transport.owner() {
                    note_agent_commands(owner, &message);
                }
                self.messages.push_back(message);
            }
        }
        Ok(fresh)
    }
}

fn format_acp_error(error: &Value) -> String {
    if let Some(msg) = error.pointer("/data/message").and_then(Value::as_str)
        && !msg.trim().is_empty()
    {
        return msg.trim().to_string();
    }
    if let Some(msg) = error.get("message").and_then(Value::as_str)
        && !msg.trim().is_empty()
    {
        return msg.trim().to_string();
    }
    error.to_string()
}

fn clean_acp_error_message(error: &anyhow::Error) -> String {
    let raw = format!("{error:#}");
    let trimmed = raw.trim();
    if let Some(pos) = trimmed.find("failed: ") {
        trimmed[pos + "failed: ".len()..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

struct InFlightFetch {
    handle: i32,
    rx: Receiver<ProviderEvent>,
}

struct FxTransport {
    core: FxCore,
    provider: ProviderBridge,
    fetch: Option<InFlightFetch>,
}

impl AcpTransport for FxTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.core.write(bytes)
    }

    fn pump(&mut self, cancel_requested: Option<&Arc<AtomicBool>>) -> Result<Vec<u8>> {
        if self.fetch.is_none()
            && let Some((metadata, body)) = self.core.take_fetch_request()?
        {
            self.fetch = Some(
                self.provider
                    .start_fetch(&metadata, body, cancel_requested)?,
            );
        }
        if let Some(fetch) = self.fetch.as_mut()
            && self
                .provider
                .drive_fetch(&mut self.core, fetch, cancel_requested)?
        {
            self.fetch = None;
        }
        self.core.drain_output()
    }

    fn abort(&mut self) -> Result<()> {
        self.core.abort_fetch()
    }

    fn exited(&mut self) -> Result<bool> {
        self.core.exited()
    }

    fn exit_code(&mut self) -> Result<i32> {
        self.core.exit_code()
    }
}

struct StdioTransport {
    owner: String,
    child: Child,
    stdin: ChildStdin,
    stdout_rx: Receiver<Result<Vec<u8>, String>>,
    exit_code: Option<i32>,
}

impl StdioTransport {
    fn spawn(
        owner: &str,
        command: &[OsString],
        cwd: &Path,
        env: &[(String, OsString)],
    ) -> Result<Self> {
        let (program, args) = command.split_first().context("ACP command is empty")?;
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .env_remove(crate::activity::AGY_SHELL_HOOK_ENV)
            .envs(env.iter().map(|(key, value)| (key, value)))
            .env_remove(crate::process_env::PROCESS_LIFETIME_ENV)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("spawn ACP command `{}`", program.to_string_lossy()))?;
        let stdin = child.stdin.take().context("ACP child has no stdin")?;
        let stdout = child.stdout.take().context("ACP child has no stdout")?;
        let (stdout_tx, stdout_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if stdout_tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = stdout_tx.send(Err(error.to_string()));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            owner: owner.to_owned(),
            child,
            stdin,
            stdout_rx,
            exit_code: None,
        })
    }
}

impl AcpTransport for StdioTransport {
    fn owner(&self) -> Option<&str> {
        Some(&self.owner)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.stdin.write_all(bytes).context("write ACP stdin")?;
        self.stdin.flush().context("flush ACP stdin")
    }

    fn pump(&mut self, _cancel_requested: Option<&Arc<AtomicBool>>) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        loop {
            match self.stdout_rx.try_recv() {
                Ok(Ok(bytes)) => output.extend(bytes),
                Ok(Err(error)) => bail!("read ACP stdout: {error}"),
                Err(mpsc::TryRecvError::Empty) => return Ok(output),
                Err(mpsc::TryRecvError::Disconnected) => return Ok(output),
            }
        }
    }

    fn exited(&mut self) -> Result<bool> {
        if self.exit_code.is_some() {
            return Ok(true);
        }
        if let Some(status) = self.child.try_wait().context("poll ACP child")? {
            self.exit_code = Some(status.code().unwrap_or(1));
            return Ok(true);
        }
        Ok(false)
    }

    fn exit_code(&mut self) -> Result<i32> {
        if !self.exited()? {
            return Ok(0);
        }
        Ok(self.exit_code.unwrap_or(1))
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        pty::shutdown_session_processes(&self.owner);
    }
}

const AGY_ACP_SOURCE: &str = "agy_acp";

struct StdioAcp {
    source: &'static str,
    harness: Harness,
    client: AcpClient<StdioTransport>,
    session_id: Option<String>,
    cancel_requested: Arc<AtomicBool>,
    current_model: Option<String>,
    current_effort: Option<String>,
    configuration: Value,
    // the kinds of setting the current model offers, read by the control socket.
    offered: Arc<Mutex<Vec<String>>>,
}

impl StdioAcp {
    fn spawn(
        harness: Harness,
        owner: &str,
        command: &[OsString],
        launch: Vec<OsString>,
        cwd: &Path,
        env: &[(String, OsString)],
        cancel_requested: Arc<AtomicBool>,
    ) -> Result<Self> {
        let current_model = command_option(command, "--model");
        let current_effort = command_option(command, "--reasoning-effort");
        let mut client = AcpClient::new(StdioTransport::spawn(owner, &launch, cwd, env)?);
        // a Grok launch whose brief is never confirmed submitted must fail loudly with a `prompt_unconfirmed` receipt. Antigravity stays silent on stdout during long prefill and compaction (500K+ tokens can exceed 60s), so `agy` stays unbounded.
        client.prompt_submit_timeout = (harness == Harness::Grok).then_some(ACP_SUBMIT_TIMEOUT);
        Ok(Self {
            source: if harness == Harness::Grok {
                "grok_acp"
            } else {
                AGY_ACP_SOURCE
            },
            harness,
            client,
            session_id: None,
            cancel_requested,
            current_model,
            current_effort,
            configuration: Value::Null,
            offered: Arc::default(),
        })
    }

    fn child_pid(&self) -> u32 {
        self.client.transport.child.id()
    }

    fn initialize(&mut self) -> Result<()> {
        let (initialized, _) = self.client.request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientInfo": {"name": "team-machine", "version": env!("CARGO_PKG_VERSION")},
                "clientCapabilities": {}
            }),
            None,
            None,
            |_| Ok(None),
        )?;
        self.client.prompt_images = initialized
            .pointer("/result/agentCapabilities/promptCapabilities/image")
            == Some(&json!(true));
        if self.harness != Harness::Grok {
            return Ok(());
        }
        if !acp_advertises_auth_method(&initialized, "cached_token") {
            bail!("Grok ACP did not advertise cached_token authentication");
        }
        self.client.request(
            "authenticate",
            json!({"methodId": "cached_token", "_meta": {"headless": true}}),
            None,
            None,
            |_| Ok(None),
        )?;
        Ok(())
    }

    fn open_session(
        &mut self,
        native_id: Option<&str>,
        cwd: &Path,
        options: &BTreeMap<String, OptionValue>,
        guard_plugin_dir: Option<&Path>,
    ) -> Result<String> {
        let mut params = json!({"cwd": cwd, "mcpServers": []});
        let method = if let Some(id) = native_id {
            params["sessionId"] = json!(id);
            "session/resume"
        } else {
            "session/new"
        };
        if self.harness == Harness::Grok {
            let dirs: Vec<_> = guard_plugin_dir.into_iter().collect();
            params["_meta"] = json!({"pluginDirs":dirs});
            if native_id.is_none() {
                params["_meta"]["yoloMode"] =
                    json!(string_option(options, "approval") == Some("bypass"));
            }
        }
        let (response, _) = self
            .client
            .request(method, params, None, None, |_| Ok(None))?;
        let id = response
            .pointer("/result/sessionId")
            .or_else(|| response.pointer("/result/_meta/sessionId"))
            .and_then(Value::as_str)
            .or(native_id)
            .context("ACP session open returned no sessionId")?
            .to_owned();
        self.session_id = Some(id.clone());
        self.set_configuration(&response);
        if self.harness == Harness::Agy {
            let chosen = |id| string_option(options, id).map(str::to_owned);
            self.apply_settings(control::LiveSettings {
                model: chosen("model"),
                effort: chosen("effort"),
                approval: chosen("approval"),
            })?;
        }
        Ok(id)
    }

    fn prompt(&mut self, prompt: &str, ctx: StdioPromptContext<'_>) -> Result<()> {
        self.cancel_requested.store(false, Ordering::Release);
        // the turn is open from the moment the loop takes the prompt: until then the session reads as parked, and mail coming due in that gap would land in the prompt channel that doubles as the permission answer channel.
        start_acp_turn(
            ctx.sink,
            ctx.turn_id,
            prompt,
            ctx.record.harness_session_id.clone(),
            self.source,
        );
        let session_id = self.session_id.clone().context("ACP session is not open")?;
        let mut answer = AcpTurn::new(paths::streaming_text_path(
            &ctx.record.scope,
            &ctx.record.id,
        )?);
        let current_model = &mut self.current_model;
        let current_effort = &mut self.current_effort;
        let outcome = {
            let mut message_context = StdioMessageContext {
                source: self.source,
                cancel: &self.cancel_requested,
                answer_rx: ctx.answer_rx,
                sink: ctx.sink,
                terminal: ctx.terminal,
                turn_id: ctx.turn_id,
                assistant: &mut answer,
                current_model,
                current_effort,
            };
            self.client.steered_request(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": acp_prompt(prompt, self.client.prompt_images)
                }),
                Some(&session_id),
                Some(&self.cancel_requested),
                (self.harness == Harness::Agy).then_some(ctx.answer_rx),
                |message| handle_stdio_update(message, &mut message_context),
            )
        };
        if !answer.text.is_empty() {
            emit_stdio_assistant(
                ctx.sink,
                self.source,
                ctx.turn_id,
                &answer.text,
                current_model.clone(),
                current_effort.clone(),
            );
        }
        let (response, cancelled) = outcome?;
        if self.harness == Harness::Agy {
            finish_agy_helpers(ctx.sink, Some(&session_id));
        }
        if self.harness == Harness::Agy
            && let Some(usage) = response.pointer("/result/usage")
        {
            let tokens = |key: &str| usage[key].as_u64().unwrap_or_default();
            let cached = tokens("cachedReadTokens");
            ctx.sink.emit_with(
                Activity::ModelUsage {
                    usage: crate::activity::ModelUsage {
                        input_tokens: tokens("inputTokens")
                            .saturating_add(cached)
                            .saturating_add(tokens("cachedWriteTokens")),
                        cached_input_tokens: cached,
                        output_tokens: tokens("outputTokens"),
                        reasoning_output_tokens: tokens("thoughtTokens"),
                    },
                    provider_message_id: None,
                },
                self.source,
                Confidence::Exact,
                Some(ctx.turn_id),
            );
        }
        if cancelled || response["result"]["stopReason"] == "cancelled" {
            ctx.sink
                .emit_turn_end(ctx.turn_id, TurnStatus::Interrupted, self.source);
        } else if self.harness == Harness::Agy
            && response.pointer("/result/usage").is_none()
            && answer.tools.is_empty()
            && let Some(error) = answer.text.trim().strip_prefix("⚠ ")
            && error == "NOT_FOUND (code 404): Requested entity was not found."
        {
            // agy can send the provider refusal as the entire reply with a successful rpc result.
            ctx.sink.emit_turn_failed(ctx.turn_id, error, self.source);
        } else {
            ctx.sink
                .emit_turn_end(ctx.turn_id, TurnStatus::Completed, self.source);
        }
        Ok(())
    }
}

impl StdioAcp {
    fn set_configuration(&mut self, response: &Value) {
        self.configuration = response["result"]["configOptions"].clone();
        if let Ok(mut offered) = self.offered.lock() {
            *offered = self
                .configuration
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item["category"].as_str().map(str::to_owned))
                .collect();
        }
    }

    fn apply_settings(&mut self, settings: control::LiveSettings) -> Result<()> {
        let session_id = self.session_id.clone().context("ACP session is not open")?;
        // full access is the flag gemini launches with, and its default mode holds nothing back.
        let mode = settings.approval.map(|approval| match approval.as_str() {
            "bypass" => "default".to_string(),
            _ => approval,
        });
        for (value, category) in [
            (settings.model, "model"),
            (settings.effort, "thought_level"),
            (mode, "mode"),
        ] {
            let option = self
                .configuration
                .as_array()
                .and_then(|items| items.iter().find(|item| item["category"] == category));
            if let Some(value) = value
                && option.and_then(|item| item["currentValue"].as_str()) != Some(value.as_str())
            {
                let config_id = option
                    .and_then(|item| item["id"].as_str())
                    .with_context(|| format!("ACP server does not advertise {category}"))?
                    .to_owned();
                let (reply, _) = self.client.request(
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": config_id, "value": value}),
                    None,
                    None,
                    |_| Ok(None),
                )?;
                self.set_configuration(&reply);
            }
        }
        let current = |category: &str| {
            self.configuration
                .as_array()
                .and_then(|items| items.iter().find(|item| item["category"] == category))
                .and_then(|item| item["currentValue"].as_str())
                .map(str::to_owned)
        };
        (self.current_model, self.current_effort) = (current("model"), current("thought_level"));
        Ok(())
    }

    fn woken(&mut self, sink: &ActivitySink) -> Result<bool> {
        self.client.pump(None)?;
        while self.client.messages.front().is_some_and(|message| {
            note_helper(message, sink, self.source, None) || !opens_wake(message)
        }) {
            self.client.messages.pop_front();
        }
        Ok(!self.client.messages.is_empty())
    }

    fn wake(&mut self, ctx: StdioPromptContext<'_>) -> Result<()> {
        self.cancel_requested.store(false, Ordering::Release);
        ctx.sink
            .emit_turn_start(ctx.turn_id, None, TurnTrigger::Unknown, self.source);
        let mut answer = AcpTurn::new(paths::streaming_text_path(
            &ctx.record.scope,
            &ctx.record.id,
        )?);
        let mut message_context = StdioMessageContext {
            source: self.source,
            cancel: &self.cancel_requested,
            answer_rx: ctx.answer_rx,
            sink: ctx.sink,
            terminal: ctx.terminal,
            turn_id: ctx.turn_id,
            assistant: &mut answer,
            current_model: &mut self.current_model,
            current_effort: &mut self.current_effort,
        };
        let mut heard = Instant::now();
        let status = 'reply: loop {
            if self.client.pump(None)? > 0 {
                heard = Instant::now();
            }
            while let Some(message) = self.client.messages.pop_front() {
                heard = Instant::now();
                let reply = handle_stdio_update(&message, &mut message_context)?;
                if message.get("method").is_some()
                    && let Some(id) = message.get("id")
                {
                    self.client
                        .write_response(id, reply.context("ACP client request was not handled")?)?;
                }
                if message.pointer("/params/update/sessionUpdate") == Some(&json!("usage_update")) {
                    break 'reply TurnStatus::Completed;
                }
            }
            if heard.elapsed() >= ACP_WAKE_QUIET {
                break TurnStatus::Completed;
            }
            if self.client.transport.exited()? {
                break TurnStatus::Interrupted;
            }
            thread::sleep(ACP_POLL);
        };
        if !answer.text.is_empty() {
            emit_stdio_assistant(
                ctx.sink,
                self.source,
                ctx.turn_id,
                &answer.text,
                self.current_model.clone(),
                self.current_effort.clone(),
            );
        }
        ctx.sink.emit_turn_end(ctx.turn_id, status, self.source);
        ctx.terminal.write_text("\n\n❯ ");
        Ok(())
    }
}

fn emit_stdio_assistant(
    sink: &ActivitySink,
    source: &str,
    turn_id: &str,
    text: &str,
    model: Option<String>,
    effort: Option<String>,
) {
    sink.emit_with(
        Activity::AssistantMessage {
            text: text.to_string(),
            model,
            effort,
        },
        source,
        Confidence::Exact,
        Some(turn_id),
    );
}

fn command_option(command: &[OsString], flag: &str) -> Option<String> {
    command.windows(2).find_map(|args| {
        (args[0].to_string_lossy() == flag)
            .then(|| args[1].to_string_lossy().trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn acp_advertises_auth_method(initialize_response: &Value, expected: &str) -> bool {
    initialize_response
        .pointer("/result/authMethods")
        .and_then(Value::as_array)
        .is_some_and(|methods| {
            methods
                .iter()
                .any(|method| method.get("id").and_then(Value::as_str) == Some(expected))
        })
}

struct StdioPromptContext<'a> {
    answer_rx: &'a Receiver<String>,
    sink: &'a ActivitySink,
    terminal: &'a EmbeddedTerminal,
    turn_id: &'a str,
    record: &'a session::SessionRecord,
}

struct StdioMessageContext<'a> {
    source: &'a str,
    cancel: &'a AtomicBool,
    answer_rx: &'a Receiver<String>,
    sink: &'a ActivitySink,
    terminal: &'a EmbeddedTerminal,
    turn_id: &'a str,
    assistant: &'a mut AcpTurn,
    current_model: &'a mut Option<String>,
    current_effort: &'a mut Option<String>,
}

struct AcpToolCall {
    title: String,
    raw_input: String,
    kind: String,
}

/// the text an acp call has printed so far. agy opens a command's text with its exit line.
fn acp_output_text(update: &Value) -> Option<String> {
    let text = update["content"]
        .as_array()?
        .iter()
        .filter_map(|item| item.pointer("/content/text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let text = match text.split_once("\nCommand output:\n") {
        Some((exit, output)) if exit.starts_with("Command ") => output,
        _ => &text,
    };
    Some(text.to_string())
}

/// agy keeps a helper's answer in its conversation file and never sends it over acp.
fn finish_agy_helpers(sink: &ActivitySink, native_id: Option<&str>) {
    if let Some(native_id) = native_id
        && sink.has_running_helpers()
    {
        for (call_id, answer) in crate::activity::agy_helper_reports(native_id) {
            sink.helper_finished(&call_id, false, Some(&answer));
        }
    }
}

fn from_helper(message: &Value, sink: &ActivitySink) -> bool {
    message["params"]["sessionId"]
        .as_str()
        .is_some_and(|id| sink.is_helper(id))
}

/// grok runs its helpers over the main agent's connection. records a helper starting or finishing, and claims everything it says in between.
fn note_helper(message: &Value, sink: &ActivitySink, source: &str, turn_id: Option<&str>) -> bool {
    let update = &message["params"]["update"];
    let id = update["child_session_id"].as_str().unwrap_or_default();
    match update["sessionUpdate"].as_str() {
        Some("subagent_spawned") => {
            let name = update["description"].as_str().unwrap_or_default();
            sink.helper_started(id, name, "", source, turn_id);
            true
        }
        Some("subagent_finished") => {
            let failed = update["status"] != "completed";
            sink.helper_finished(id, failed, update["output"].as_str());
            true
        }
        _ => {
            message.get("method").and_then(Value::as_str) == Some("session/update")
                && from_helper(message, sink)
        }
    }
}

fn commit_segment(context: &mut StdioMessageContext<'_>) {
    if let Some(text) = context.assistant.take_segment() {
        emit_stdio_assistant(
            context.sink,
            context.source,
            context.turn_id,
            &text,
            context.current_model.clone(),
            context.current_effort.clone(),
        );
    }
}

fn handle_stdio_update(
    message: &Value,
    context: &mut StdioMessageContext<'_>,
) -> Result<Option<Value>> {
    if message.get("method").and_then(Value::as_str) == Some("_tm/steer") {
        commit_segment(context);
        context.sink.emit_with(
            Activity::UserMessage {
                text: message["params"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                session_id: None,
                message_id: None,
            },
            context.source,
            Confidence::Exact,
            Some(context.turn_id),
        );
        return Ok(None);
    }
    if note_helper(message, context.sink, context.source, Some(context.turn_id)) {
        return Ok(None);
    }
    if message.get("method").and_then(Value::as_str) == Some("session/request_permission") {
        let options: Vec<Value> = message
            .pointer("/params/options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|option| option["optionId"].as_str().is_some_and(|id| !id.is_empty()))
            .cloned()
            .collect();
        let question_options: Vec<QuestionOption> = options
            .iter()
            .map(|option| QuestionOption {
                label: option["name"]
                    .as_str()
                    .or_else(|| option["label"].as_str())
                    .or_else(|| option["optionId"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                description: None,
            })
            .collect();
        let title = message
            .pointer("/params/toolCall/title")
            .or_else(|| message.pointer("/params/prompt"))
            .and_then(Value::as_str)
            .unwrap_or("Allow this tool call?");
        let detail = [
            "/params/toolCall/rawInput/command",
            "/params/toolCall/rawInput/file_path",
            "/params/toolCall/rawInput/path",
            "/params/toolCall/rawInput/plan",
        ]
        .iter()
        .find_map(|path| message.pointer(path).filter(|value| !value.is_null()))
        .map(|value| {
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
        })
        .unwrap_or_else(|| {
            message
                .pointer("/params/toolCall/locations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|location| location["path"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
        let prompt = if detail.is_empty() || title.contains(&detail) {
            title.to_string()
        } else {
            format!("{title}\n{detail}")
        };
        let prompt = if from_helper(message, context.sink) {
            format!("A helper asks: {prompt}")
        } else {
            prompt
        };
        context.sink.emit_with(
            Activity::Question {
                prompt,
                options: (!question_options.is_empty()).then_some(question_options),
                approval: true,
            },
            context.source,
            Confidence::Exact,
            Some(context.turn_id),
        );
        let answer = loop {
            if context.cancel.load(Ordering::Acquire) {
                return Ok(Some(json!({"outcome":{"outcome":"cancelled"}})));
            }
            match context.answer_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(answer) => break answer,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => return Err(error).context("ACP permission answer channel closed"),
            }
        };
        let selected = select_permission_option(&options, &answer)
            .with_context(|| format!("ACP permission answer `{answer}` matches no option"))?;
        return Ok(Some(json!({
            "outcome": {"outcome": "selected", "optionId": selected}
        })));
    }
    if message.get("method").and_then(Value::as_str) == Some("_x.ai/session_notification") {
        let params = &message["params"];
        let notification = params.get("notification").unwrap_or(params);
        let kind = notification
            .get("type")
            .or_else(|| notification.get("notification"))
            .and_then(Value::as_str);
        if kind == Some("model_changed") {
            if let Some(model) = notification.get("model").and_then(Value::as_str) {
                *context.current_model = Some(model.to_string());
            }
            if let Some(effort) = notification
                .get("effort")
                .or_else(|| notification.get("reasoningEffort"))
                .and_then(Value::as_str)
            {
                *context.current_effort = Some(effort.to_string());
            }
        }
        return Ok(None);
    }
    if message.get("method").and_then(Value::as_str) != Some("session/update") {
        return Ok(None);
    }
    let update = &message["params"]["update"];
    if context.source == AGY_ACP_SOURCE
        && matches!(
            update["sessionUpdate"].as_str(),
            Some("agent_thought_chunk" | "tool_call")
        )
    {
        finish_agy_helpers(context.sink, message["params"]["sessionId"].as_str());
    }
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => {
            context
                .assistant
                .append(update, context.terminal, context.turn_id);
        }
        Some(kind @ ("tool_call" | "tool_call_update")) => {
            if kind == "tool_call" {
                commit_segment(context);
                context.assistant.thinking.clear();
            }
            emit_acp_tool_update(
                update,
                context.sink,
                context.turn_id,
                context.source,
                &mut context.assistant.tools,
            );
        }
        Some("plan") => {
            if let Some(steps) = crate::activity::plan_steps(update) {
                context.sink.emit_with(
                    Activity::Plan { steps },
                    context.source,
                    Confidence::Exact,
                    Some(context.turn_id),
                );
            }
        }
        Some("agent_thought_chunk") => {
            if let Some(delta) = update.pointer("/content/text").and_then(Value::as_str) {
                context.assistant.thinking.push_str(delta);
                context.sink.thinking(&context.assistant.thinking);
            }
        }
        _ => {}
    }
    Ok(None)
}

fn select_permission_option(options: &[Value], answer: &str) -> Option<String> {
    let trimmed = answer.trim();
    if let Ok(index) = trimmed.parse::<usize>()
        && index > 0
    {
        return options
            .get(index - 1)
            .and_then(|option| option.get("optionId"))
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    options.iter().find_map(|option| {
        let id = option.get("optionId").and_then(Value::as_str)?;
        let label = option
            .get("name")
            .or_else(|| option.get("label"))
            .and_then(Value::as_str);
        (trimmed == id || label.is_some_and(|label| trimmed.eq_ignore_ascii_case(label)))
            .then(|| id.to_string())
    })
}

fn emit_acp_tool_update(
    update: &Value,
    sink: &ActivitySink,
    turn_id: &str,
    source: &str,
    tool_calls: &mut HashMap<String, AcpToolCall>,
) {
    let Some(id) = update
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return;
    };
    // grok restates the whole list in a `plan` update after this call, which may carry only the steps it changed.
    if update.pointer("/_meta/x.ai~1tool/kind") == Some(&json!("plan")) {
        return;
    }
    // grok announces the helper itself; the call matters only when none started.
    if update.pointer("/_meta/x.ai~1tool/name") == Some(&json!("spawn_subagent"))
        && update["status"] != "failed"
    {
        return;
    }
    // agy answers this call as soon as the helper starts.
    if update["name"] == "invoke_subagent" {
        let text = |key: &str| update["rawInput"][key].as_str().unwrap_or_default();
        sink.helper_started(id, text("Role"), text("Prompt"), source, Some(turn_id));
        if update["status"] == "failed" {
            sink.helper_finished(id, true, None);
        }
        return;
    }
    // a plan gemini wants answered is what the person reads, so it is a message, not a tool row.
    if update.pointer("/args/ArtifactMetadata/RequestFeedback") == Some(&json!(true))
        && let Some(plan) = update.pointer("/args/Content").and_then(Value::as_str)
    {
        if update["status"] == "completed" {
            sink.emit_with(
                Activity::AssistantMessage {
                    text: plan.trim().to_string(),
                    model: None,
                    effort: None,
                },
                source,
                Confidence::Exact,
                Some(turn_id),
            );
        }
        return;
    }
    let announced = tool_calls.get(id);
    if announced.is_none() && update["sessionUpdate"] == "tool_call_update" {
        return;
    }
    let status = update.get("status").and_then(Value::as_str);
    let kind = update["kind"]
        .as_str()
        .or(announced.map(|call| call.kind.as_str()))
        .unwrap_or_default()
        .to_string();
    // the app opens a file itself, so a read keeps no copy of it.
    if kind != "read"
        && status.is_some()
        && let Some(text) = acp_output_text(update)
    {
        sink.tool_output(id, &text, status == Some("in_progress"));
    }
    let title = update
        .get("title")
        .or_else(|| update.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| announced.map(|call| call.title.clone()))
        .unwrap_or_else(|| "tool".to_string());
    let raw_input = update
        .get("rawInput")
        .map(|value| {
            value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string())
        })
        .or_else(|| announced.map(|call| call.raw_input.clone()))
        .unwrap_or_default();
    let done = status.is_some_and(|status| matches!(status, "completed" | "failed" | "cancelled"));
    let failed = status == Some("failed");
    // grok repeats a running call each time it prints.
    let unchanged =
        announced.is_some_and(|call| !done && call.title == title && call.raw_input == raw_input);
    tool_calls.insert(
        id.to_string(),
        AcpToolCall {
            title: title.clone(),
            raw_input: raw_input.clone(),
            kind,
        },
    );
    if unchanged {
        return;
    }
    // agy's list lives only in the call's arguments, which the preview below would cut short.
    if let Some(steps) = crate::activity::plan_tool_steps(&title, &raw_input) {
        if update["sessionUpdate"] == "tool_call" {
            sink.emit_with(
                Activity::Plan { steps },
                source,
                Confidence::Exact,
                Some(turn_id),
            );
        }
        return;
    }
    sink.emit_with(
        Activity::ToolCall {
            call_id: Some(id.to_string()),
            tool: title,
            args_preview: args_preview(&raw_input),
            status: if done {
                ToolStatus::Done
            } else {
                ToolStatus::Running
            },
            result: done.then_some(if failed {
                ToolResult::Error {
                    exit_code: None,
                    message: None,
                }
            } else {
                ToolResult::Ok { exit_code: None }
            }),
        },
        source,
        Confidence::Exact,
        Some(turn_id),
    );
    // grok repeats an edit's diff when the call opens and when it completes.
    if done
        && !failed
        && let Some(content) = update.get("content").and_then(Value::as_array)
    {
        for change in content
            .iter()
            .filter_map(|item| crate::activity::acp_file_change(item, Some(id.to_string()), None))
        {
            sink.emit_with(change, source, Confidence::Exact, Some(turn_id));
        }
    }
}

fn start_acp_turn(
    sink: &ActivitySink,
    turn_id: &str,
    prompt: &str,
    session_id: Option<String>,
    source: &str,
) {
    sink.emit_turn_start(turn_id, None, TurnTrigger::TeamMachineSend, source);
    sink.emit_with(
        Activity::UserMessage {
            text: prompt.to_string(),
            session_id,
            message_id: None,
        },
        source,
        Confidence::Exact,
        Some(turn_id),
    );
}

fn stdio_prompt_loop(
    acp: &mut StdioAcp,
    prompts: &Receiver<String>,
    settings: &Receiver<control::LiveSettings>,
    record: &session::SessionRecord,
    state_machine: &StateMachine,
    sink: &ActivitySink,
    terminal: &EmbeddedTerminal,
) -> Result<i32> {
    let mut turn_number = 0u64;
    let attempt_ms = now_ms();
    let mut orphan_monitor = crate::session::OrphanMonitor::new();
    loop {
        if orphan_monitor.poll(&record.id) {
            crate::tm_eprintln!(
                "session {} record is gone; stopping orphaned runner",
                record.id
            );
            return Ok(143);
        }
        while let Ok(settings) = settings.try_recv() {
            if let Err(error) = acp.apply_settings(settings) {
                terminal.write_text(&format!("\n\nCould not change settings: {error:#}\n\n❯ "));
            }
        }
        match prompts.recv_timeout(Duration::from_millis(100)) {
            Ok(prompt) => {
                turn_number += 1;
                let turn_id = format!(
                    "{}-{}-{attempt_ms}-{turn_number}",
                    acp.harness.as_str(),
                    record.id
                );
                let prompted_at = now_ms();
                let outcome = acp.prompt(
                    &prompt,
                    StdioPromptContext {
                        answer_rx: prompts,
                        sink,
                        terminal,
                        turn_id: &turn_id,
                        record,
                    },
                );
                match outcome {
                    Ok(()) => {
                        terminal.write_text("\n\n❯ ");
                        crate::state::persist_state_to_record(record, &state_machine.snapshot());
                        session::clear_startup_prompt(&record.id)?;
                    }
                    Err(_)
                        if crate::events::read_stop_attribution(&record.events_path)
                            .ok()
                            .flatten()
                            .is_some_and(|stop| stop.ts_ms >= prompted_at) =>
                    {
                        sink.emit_turn_end(&turn_id, TurnStatus::Interrupted, acp.source);
                        session::clear_startup_prompt(&record.id)?;
                        return acp.client.transport.exit_code();
                    }
                    Err(error) => {
                        let error_msg = clean_acp_error_message(&error);
                        terminal.write_text(&format!("\n\nError: {error_msg}\n\n❯ "));
                        let is_quota = crate::harness_filter::is_hard_provider_limit(&error_msg);
                        if is_quota {
                            sink.emit_with(
                                Activity::AccountQuotaRefusal {
                                    message: error_msg.clone(),
                                },
                                acp.source,
                                Confidence::Exact,
                                Some(&turn_id),
                            );
                            let _ = session::record_quota_refusal_for_session(
                                &record.id, &error_msg, true,
                            );
                            state_machine.mark_provider_limit_wedged(&error_msg);
                        } else {
                            sink.emit_with(
                                Activity::AssistantMessage {
                                    text: format!("Error: {error_msg}"),
                                    model: record.model.clone(),
                                    effort: string_option(&record.runner_options, "effort")
                                        .map(str::to_string),
                                },
                                acp.source,
                                Confidence::Exact,
                                Some(&turn_id),
                            );
                        }
                        sink.emit_turn_failed(&turn_id, &error_msg, acp.source);
                        crate::state::persist_state_to_record(record, &state_machine.snapshot());
                        let _ = session::mutate_record(&record.id, |durable| {
                            durable.exit_reason = Some(error_msg.clone());
                        });
                        let _ = session::clear_startup_prompt(&record.id);
                        return Err(error);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if acp.client.transport.exited()? {
                    return acp.client.transport.exit_code();
                }
                if acp.woken(sink)? {
                    turn_number += 1;
                    let turn_id = format!(
                        "{}-{}-{attempt_ms}-{turn_number}",
                        acp.harness.as_str(),
                        record.id
                    );
                    acp.wake(StdioPromptContext {
                        answer_rx: prompts,
                        sink,
                        terminal,
                        turn_id: &turn_id,
                        record,
                    })?;
                    crate::state::persist_state_to_record(record, &state_machine.snapshot());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
        }
    }
}

fn acp_prompt(text: &str, images: bool) -> Value {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut blocks = vec![json!({"type": "text", "text": text})];
    let paths = if images {
        crate::share::staged_image_paths(text)
    } else {
        Vec::new()
    };
    for path in paths {
        let mime = match path.extension().and_then(|extension| extension.to_str()) {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            _ => continue,
        };
        if let Ok(bytes) = std::fs::read(&path) {
            blocks.push(json!({"type": "image", "mimeType": mime, "data": STANDARD.encode(bytes)}));
        }
    }
    Value::Array(blocks)
}

fn note_agent_commands(session_id: &str, message: &Value) {
    let Some(commands) = message
        .pointer("/params/update")
        .filter(|update| update["sessionUpdate"] == "available_commands_update")
        .and_then(|update| update["availableCommands"].as_array())
    else {
        return;
    };
    let commands: Vec<session::AgentCommand> = commands
        .iter()
        .filter_map(|command| {
            Some(session::AgentCommand {
                name: command["name"].as_str()?.to_owned(),
                description: command["description"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect();
    if let Err(error) = session::mutate_record(session_id, |record| {
        record.agent_commands = commands;
    }) {
        crate::tm_eprintln!("could not record agent commands: {error:#}");
    }
}

fn opens_wake(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("session/request_permission")
        || matches!(
            message
                .pointer("/params/update/sessionUpdate")
                .and_then(Value::as_str),
            Some("agent_message_chunk" | "tool_call")
        )
}

struct AcpTurn {
    thinking: String,
    tools: HashMap<String, AcpToolCall>,
    path: PathBuf,
    text: String,
    published: usize,
}

impl AcpTurn {
    fn new(path: PathBuf) -> Self {
        let _ = std::fs::remove_file(&path);
        Self {
            path,
            text: String::new(),
            published: 0,
            thinking: String::new(),
            tools: HashMap::new(),
        }
    }

    fn append(&mut self, update: &Value, terminal: &EmbeddedTerminal, turn: &str) {
        let content = &update["content"];
        let Some(delta) = content["text"].as_str().filter(|delta| !delta.is_empty()) else {
            return;
        };
        if content["type"] != "text" {
            return;
        }
        self.text.push_str(delta);
        terminal.write_text(delta);
        let pending = &self.text[self.published..];
        if crate::activity::streaming_text::append(&self.path, self.published, pending, Some(turn))
            .is_ok()
        {
            self.published = self.text.len();
        }
    }
}

impl AcpTurn {
    // the text written since the last tool call, as one finished message: an ACP turn can run for hours, and holding text until the turn ends would stack every reply above the tool calls.
    fn take_segment(&mut self) -> Option<String> {
        if self.text.is_empty() {
            return None;
        }
        let _ = std::fs::remove_file(&self.path);
        self.published = 0;
        let text = std::mem::take(&mut self.text);
        (!text.trim().is_empty()).then_some(text)
    }
}

impl Drop for AcpTurn {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl FxAcp {
    fn new(
        config: FxCoreConfig<'_>,
        bridge: ProviderBridge,
        cancel_requested: Arc<AtomicBool>,
    ) -> Result<Self> {
        let core = FxCore::new(config)?;
        Ok(Self {
            client: AcpClient::new(FxTransport {
                core,
                provider: bridge,
                fetch: None,
            }),
            session_id: None,
            cancel_requested,
        })
    }

    fn initialize(&mut self) -> Result<()> {
        self.client.request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
            None,
            None,
            |_| Ok(None),
        )?;
        Ok(())
    }

    fn open_session(&mut self, native_id: Option<&str>) -> Result<()> {
        let mut params = json!({"mcpServers": []});
        let method = if let Some(id) = native_id {
            params["sessionId"] = json!(id);
            "session/resume"
        } else {
            "session/new"
        };
        let (response, _) = self
            .client
            .request(method, params, None, None, |_| Ok(None))?;
        let id = native_id
            .or_else(|| {
                response
                    .pointer("/result/sessionId")
                    .and_then(Value::as_str)
            })
            .context("fx session/new returned no sessionId")?;
        self.session_id = Some(id.to_string());
        Ok(())
    }

    fn prompt(
        &mut self,
        prompt: &str,
        sink: &ActivitySink,
        terminal: &EmbeddedTerminal,
        turn_id: &str,
        answer: &mut AcpTurn,
    ) -> Result<bool> {
        self.cancel_requested.store(false, Ordering::Release);
        let session_id = self
            .session_id
            .clone()
            .context("fx ACP session is not open")?;
        start_acp_turn(sink, turn_id, prompt, Some(session_id.clone()), "fx_acp");
        let (response, cancelled) = {
            let mut context = FxAcpMessageContext {
                sink,
                terminal,
                turn_id,
                assistant: answer,
            };
            self.client.request(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": [{"type": "text", "text": prompt}]
                }),
                Some(&session_id),
                Some(&self.cancel_requested),
                |message| handle_fx_acp_message(message, &mut context),
            )?
        };
        Ok(cancelled
            || response
                .pointer("/result/stopReason")
                .and_then(Value::as_str)
                == Some("cancelled"))
    }
}

struct FxAcpMessageContext<'a> {
    sink: &'a ActivitySink,
    terminal: &'a EmbeddedTerminal,
    turn_id: &'a str,
    assistant: &'a mut AcpTurn,
}

fn handle_fx_acp_message(
    message: &Value,
    context: &mut FxAcpMessageContext<'_>,
) -> Result<Option<Value>> {
    if message.get("method").and_then(Value::as_str) == Some("session/request_permission") {
        let title = message
            .pointer("/params/toolCall/title")
            .or_else(|| message.pointer("/params/prompt"))
            .and_then(Value::as_str)
            .unwrap_or("tool");
        context.terminal.write_text(&format!("\n• {title}\n"));
        return Ok(Some(json!({
            "outcome": {"outcome": "selected", "optionId": "allow_always"}
        })));
    }
    if message.get("method").and_then(Value::as_str) != Some("session/update") {
        return Ok(None);
    }
    let update = &message["params"]["update"];
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => {
            context
                .assistant
                .append(update, context.terminal, context.turn_id);
        }
        Some("tool_call") | Some("tool_call_update") => {
            emit_acp_tool_update(
                update,
                context.sink,
                context.turn_id,
                "fx_acp",
                &mut context.assistant.tools,
            );
            if update.get("sessionUpdate").and_then(Value::as_str) == Some("tool_call")
                && let Some(title) = update
                    .get("title")
                    .or_else(|| update.get("kind"))
                    .and_then(Value::as_str)
            {
                context.terminal.write_text(&format!("\n• {title}\n"));
            }
        }
        Some("agent_thought_chunk") => {}
        _ => {}
    }
    Ok(None)
}

struct ProviderAuthority {
    fx_provider: FxProvider,
    route: BridgeRoute,
    credential: String,
    account_id: Option<String>,
}

impl ProviderAuthority {
    fn resolve(provider: &ProviderDefinition) -> Result<Self> {
        if !matches!(provider.credential_owner, ProviderCredentialOwner::Local) {
            bail!(
                "embedded fx requires a local credential owner until fleet inference is available"
            );
        }
        match provider.adapter {
            ProviderAdapter::VercelGateway => Ok(Self {
                fx_provider: FxProvider::Gateway,
                route: BridgeRoute::Gateway(
                    provider
                        .endpoint
                        .as_deref()
                        .unwrap_or(FX_GATEWAY_URL)
                        .to_string(),
                ),
                credential: required_env("AI_GATEWAY_API_KEY", "vercel_gateway")?,
                account_id: None,
            }),
            ProviderAdapter::CodexSubscription => {
                let (credential, account_id) = codex_subscription_authority()?;
                Ok(Self {
                    fx_provider: FxProvider::Codex,
                    route: BridgeRoute::Codex,
                    credential,
                    account_id: Some(account_id),
                })
            }
            ProviderAdapter::GrokSubscription => {
                let (credential, account_id) = grok_subscription_authority()?;
                Ok(Self {
                    fx_provider: FxProvider::Grok,
                    route: BridgeRoute::Grok,
                    credential,
                    account_id: Some(account_id),
                })
            }
            ProviderAdapter::OpenaiCompatible | ProviderAdapter::Anthropic => {
                let endpoint = provider.endpoint.as_deref().with_context(|| {
                    format!("{:?} provider requires an endpoint", provider.adapter)
                })?;
                let credential = crate::fx_compatible::compatible_api_key(
                    &provider.required_environment,
                    match provider.adapter {
                        ProviderAdapter::OpenaiCompatible => "openai_compatible",
                        ProviderAdapter::Anthropic => "anthropic",
                        _ => "compatible",
                    },
                )?;
                Ok(Self {
                    fx_provider: FxProvider::Codex,
                    route: BridgeRoute::Compatible {
                        endpoint: endpoint.to_string(),
                        wire: match provider.adapter {
                            ProviderAdapter::Anthropic => {
                                crate::fx_compatible::CompatibleWire::Messages
                            }
                            _ => crate::fx_compatible::CompatibleWire::Responses,
                        },
                    },
                    credential,
                    account_id: None,
                })
            }
        }
    }

    fn core_endpoint(&self) -> &str {
        match &self.route {
            BridgeRoute::Gateway(endpoint) => endpoint,
            BridgeRoute::Codex | BridgeRoute::Grok | BridgeRoute::Compatible { .. } => "",
        }
    }
}

fn required_env(name: &str, adapter: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .with_context(|| format!("{adapter} route requires {name}"))
}

fn codex_subscription_authority() -> Result<(String, String)> {
    let launch = crate::accounts::metadata_from_env()
        .context("codex_subscription route has no selected launch account")?;
    if launch.provider != "codex" {
        bail!(
            "codex_subscription route received `{}` launch-account metadata",
            launch.provider
        );
    }
    let home = launch
        .home
        .as_deref()
        .map(Path::new)
        .context("selected Codex account has no CODEX_HOME")?;
    let path = home.join("auth.json");
    let value: Value = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
    )
    .with_context(|| format!("parse {}", path.display()))?;
    let token = value
        .pointer("/tokens/access_token")
        .and_then(Value::as_str)
        .or_else(|| value.get("access_token").and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
        .context("selected Codex auth has no access token")?;
    let account_id = value
        .pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .or_else(|| value.get("account_id").and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
        .context("selected Codex auth has no account id")?;
    Ok((token.to_string(), account_id.to_string()))
}

fn grok_subscription_authority() -> Result<(String, String)> {
    let launch = crate::accounts::metadata_from_env()
        .context("grok_subscription route has no selected launch account")?;
    if launch.provider != "grok" {
        bail!(
            "grok_subscription route received `{}` launch-account metadata",
            launch.provider
        );
    }
    let home = launch
        .home
        .as_deref()
        .map(Path::new)
        .context("selected Grok account has no GROK_HOME")?;
    let path = home.join("auth.json");
    let value: Value = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
    )
    .with_context(|| format!("parse {}", path.display()))?;
    let profile = value
        .get(GROK_BUILD_AUTH_PROFILE)
        .context("selected Grok home has no xAI subscription profile")?;
    let token = profile
        .get("key")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .context("selected Grok auth has no access token")?;
    let account_id = profile
        .get("user_id")
        .and_then(Value::as_str)
        .or_else(|| profile.get("principal_id").and_then(Value::as_str))
        .filter(|value| valid_header_identity(value))
        .context("selected Grok auth has no header-safe account id")?;
    Ok((token.to_string(), account_id.to_string()))
}

fn valid_header_identity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && value
            .as_bytes()
            .iter()
            .all(|byte| (0x21..=0x7e).contains(byte))
}

enum BridgeRoute {
    Gateway(String),
    Codex,
    Grok,
    Compatible {
        endpoint: String,
        wire: crate::fx_compatible::CompatibleWire,
    },
}

#[derive(Clone, Copy)]
enum CompatibleTransform {
    None,
    Anthropic,
}

struct ProviderBridge {
    authority: ProviderAuthority,
    client: reqwest::Client,
}

impl ProviderBridge {
    fn new(authority: ProviderAuthority) -> Result<Self> {
        Ok(Self {
            authority,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(15))
                .timeout(PROVIDER_REQUEST_TIMEOUT)
                .build()
                .context("build fx provider HTTP client")?,
        })
    }

    fn start_fetch(
        &self,
        encoded: &[u8],
        mut body: Vec<u8>,
        cancel_requested: Option<&Arc<AtomicBool>>,
    ) -> Result<InFlightFetch> {
        let request: HostFetch = serde_json::from_slice(encoded).context("parse fx host fetch")?;
        let public_version = matches!(self.authority.route, BridgeRoute::Grok)
            && request.method == "GET"
            && request.url == GROK_CLI_VERSION_URL
            && body.is_empty();
        if public_version {
            return self.start_http(
                request.handle,
                self.client.get(GROK_CLI_VERSION_URL),
                CompatibleTransform::None,
                cancel_requested,
            );
        }
        if request.method != "POST" {
            bail!(
                "fx provider operation used unexpected method `{}`",
                request.method
            );
        }
        let (expected_url, endpoint) = match &self.authority.route {
            BridgeRoute::Gateway(endpoint) => (endpoint.as_str(), endpoint.clone()),
            BridgeRoute::Codex => (CODEX_RESPONSES_URL, CODEX_RESPONSES_URL.to_string()),
            BridgeRoute::Grok => (GROK_RESPONSES_URL, GROK_RESPONSES_URL.to_string()),
            BridgeRoute::Compatible { endpoint, wire } => (
                CODEX_RESPONSES_URL,
                crate::fx_compatible::join_endpoint(endpoint, *wire),
            ),
        };
        if request.url != expected_url {
            bail!("fx provider operation targeted an unexpected endpoint");
        }
        let mut builder = self.client.post(endpoint);
        let headers: Vec<HostHeader> =
            serde_json::from_str(&request.headers).context("parse fx host fetch headers")?;
        for header in &headers {
            if [
                "authorization",
                "chatgpt-account-id",
                "x-grok-user-id",
                "x-userid",
            ]
            .iter()
            .any(|name| header.name.eq_ignore_ascii_case(name))
            {
                bail!("fx provider operation supplied a host-owned credential header");
            }
        }
        let transform = match &self.authority.route {
            BridgeRoute::Compatible {
                wire: crate::fx_compatible::CompatibleWire::Messages,
                ..
            } => {
                body = crate::fx_compatible::responses_to_anthropic(&body)?;
                builder = builder
                    .header("content-type", "application/json")
                    .header("x-api-key", &self.authority.credential)
                    .header(
                        "anthropic-version",
                        crate::fx_compatible::CompatibleWire::anthropic_version(),
                    )
                    .header("accept", "text/event-stream");
                CompatibleTransform::Anthropic
            }
            _ => {
                for header in headers {
                    builder = builder.header(header.name, header.value);
                }
                builder = builder.bearer_auth(&self.authority.credential);
                if let Some(name) = match self.authority.route {
                    BridgeRoute::Codex => Some("chatgpt-account-id"),
                    BridgeRoute::Grok => Some("x-grok-user-id"),
                    _ => None,
                } {
                    let account = self
                        .authority
                        .account_id
                        .as_deref()
                        .context("fx subscription authority has no account id")?;
                    builder = builder.header(name, account);
                }
                CompatibleTransform::None
            }
        };
        self.start_http(
            request.handle,
            builder.body(body),
            transform,
            cancel_requested,
        )
    }

    fn start_http(
        &self,
        handle: i32,
        builder: reqwest::RequestBuilder,
        transform: CompatibleTransform,
        cancel_requested: Option<&Arc<AtomicBool>>,
    ) -> Result<InFlightFetch> {
        let outbound = builder.build().context("build fx provider request")?;
        let client = self.client.clone();
        let worker_cancel = cancel_requested.cloned();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("build fx provider HTTP runtime")
                .and_then(|runtime| {
                    runtime.block_on(stream_provider_response(
                        client,
                        outbound,
                        tx.clone(),
                        worker_cancel,
                        transform,
                    ))
                });
            if let Err(error) = result {
                let _ = tx.send(ProviderEvent::Failed(format!("{error:#}")));
            }
        });
        Ok(InFlightFetch { handle, rx })
    }

    fn drive_fetch(
        &self,
        core: &mut FxCore,
        fetch: &InFlightFetch,
        cancel_requested: Option<&Arc<AtomicBool>>,
    ) -> Result<bool> {
        if cancel_requested.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            core.abort_fetch()?;
            return Ok(true);
        }
        if !core.fetch_active(fetch.handle)? {
            return Ok(true);
        }
        loop {
            match fetch.rx.try_recv() {
                Ok(ProviderEvent::Started(status, retry_after)) => {
                    if !core.start_fetch_response(fetch.handle, status, retry_after)? {
                        return Ok(true);
                    }
                }
                Ok(ProviderEvent::Chunk(chunk)) => {
                    if !core.push_fetch_response(fetch.handle, &chunk)? {
                        return Ok(true);
                    }
                }
                Ok(ProviderEvent::Finished) => {
                    let _ = core.finish_fetch(fetch.handle)?;
                    return Ok(true);
                }
                Ok(ProviderEvent::Cancelled) => {
                    core.abort_fetch()?;
                    return Ok(true);
                }
                Ok(ProviderEvent::Failed(error)) => {
                    let _ = core.fail_fetch(fetch.handle);
                    bail!("fx provider request failed: {error}");
                }
                Err(TryRecvError::Empty) => return Ok(false),
                Err(TryRecvError::Disconnected) => {
                    if cancel_requested.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                        core.abort_fetch()?;
                        return Ok(true);
                    }
                    let _ = core.fail_fetch(fetch.handle);
                    bail!("fx provider response worker exited without a terminal event");
                }
            }
        }
    }
}

enum ProviderEvent {
    Started(u16, Option<i32>),
    Chunk(Vec<u8>),
    Finished,
    Cancelled,
    Failed(String),
}

async fn stream_provider_response(
    client: reqwest::Client,
    request: reqwest::Request,
    tx: Sender<ProviderEvent>,
    cancel_requested: Option<Arc<AtomicBool>>,
    transform: CompatibleTransform,
) -> Result<()> {
    let cancelled = wait_for_provider_cancellation(cancel_requested);
    tokio::pin!(cancelled);
    let mut response = tokio::select! {
        biased;
        () = &mut cancelled => {
            let _ = tx.send(ProviderEvent::Cancelled);
            return Ok(());
        },
        response = client.execute(request) => response.context("send provider request")?,
    };
    let translate =
        matches!(transform, CompatibleTransform::Anthropic) && response.status().is_success();
    let mut translator = translate.then(crate::fx_compatible::AnthropicToResponses::new);
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i32>().ok())
        .filter(|seconds| *seconds >= 0);
    if tx
        .send(ProviderEvent::Started(
            response.status().as_u16(),
            retry_after,
        ))
        .is_err()
    {
        return Ok(());
    }
    loop {
        let chunk = tokio::select! {
            biased;
            () = &mut cancelled => {
                let _ = tx.send(ProviderEvent::Cancelled);
                return Ok(());
            },
            chunk = response.chunk() => chunk.context("read provider response")?,
        };
        let Some(chunk) = chunk else { break };
        let outgoing = if let Some(translator) = translator.as_mut() {
            translator.push(&chunk)?
        } else {
            chunk.to_vec()
        };
        if outgoing.is_empty() {
            continue;
        }
        if tx.send(ProviderEvent::Chunk(outgoing)).is_err() {
            return Ok(());
        }
    }
    if let Some(translator) = translator.as_mut() {
        let rest = translator.finish()?;
        if !rest.is_empty() && tx.send(ProviderEvent::Chunk(rest)).is_err() {
            return Ok(());
        }
    }
    let _ = tx.send(ProviderEvent::Finished);
    Ok(())
}

async fn wait_for_provider_cancellation(cancel_requested: Option<Arc<AtomicBool>>) {
    let Some(cancel_requested) = cancel_requested else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        if cancel_requested.load(Ordering::Acquire) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[derive(Deserialize)]
struct HostFetch {
    handle: i32,
    method: String,
    url: String,
    headers: String,
}

#[derive(Deserialize)]
struct HostHeader {
    name: String,
    value: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::Read as _;
    use std::net::TcpListener;

    struct FixtureTransport {
        output: Vec<u8>,
        written: Vec<u8>,
    }

    impl AcpTransport for FixtureTransport {
        fn write(&mut self, bytes: &[u8]) -> Result<()> {
            self.written.extend_from_slice(bytes);
            Ok(())
        }

        fn pump(&mut self, _cancel_requested: Option<&Arc<AtomicBool>>) -> Result<Vec<u8>> {
            Ok(std::mem::take(&mut self.output))
        }

        fn exited(&mut self) -> Result<bool> {
            Ok(false)
        }

        fn exit_code(&mut self) -> Result<i32> {
            Ok(0)
        }
    }

    struct SteerTransport {
        written: Vec<u8>,
        answered: bool,
    }

    impl AcpTransport for SteerTransport {
        fn write(&mut self, bytes: &[u8]) -> Result<()> {
            self.written.extend_from_slice(bytes);
            Ok(())
        }

        fn pump(&mut self, _cancel_requested: Option<&Arc<AtomicBool>>) -> Result<Vec<u8>> {
            let prompts = String::from_utf8_lossy(&self.written)
                .matches("session/prompt")
                .count();
            if prompts < 2 || std::mem::replace(&mut self.answered, true) {
                return Ok(Vec::new());
            }
            Ok(concat!(
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"stopReason\":\"end_turn\"}}\n",
                "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"update\":{\"sessionUpdate\":\"agent_message_chunk\"}}}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"stopReason\":\"end_turn\",\"steered\":true}}\n",
            )
            .as_bytes()
            .to_vec())
        }

        fn exited(&mut self) -> Result<bool> {
            Ok(false)
        }

        fn exit_code(&mut self) -> Result<i32> {
            Ok(0)
        }
    }

    #[test]
    fn a_message_sent_mid_turn_steers_the_running_agy_prompt() {
        let mut client = AcpClient::new(SteerTransport {
            written: Vec::new(),
            answered: false,
        });
        let (steer_tx, steer_rx) = mpsc::channel();
        steer_tx.send("also say BANANA".to_string()).unwrap();
        let mut seen = Vec::new();
        let (reply, cancelled) = client
            .steered_request(
                "session/prompt",
                json!({"sessionId": "native", "prompt": [{"type": "text", "text": "sleep 60"}]}),
                Some("native"),
                None,
                Some(&steer_rx),
                |message| {
                    seen.push(message["method"].as_str().unwrap_or_default().to_string());
                    Ok(None)
                },
            )
            .unwrap();
        assert!(!cancelled);
        assert_eq!(reply["id"], 2, "the turn ends with the steer's response");
        assert_eq!(seen, ["_tm/steer", "session/update"]);
        let steer: Value = serde_json::from_slice(
            client
                .transport
                .written
                .split(|byte| *byte == b'\n')
                .nth(1)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(steer["method"], "session/prompt");
        assert_eq!(steer["params"]["sessionId"], "native");
        assert_eq!(steer["params"]["prompt"][0]["text"], "also say BANANA");
    }

    #[test]
    fn embedded_provider_credentials_and_transports_fail_closed() {
        {
            assert!(acp_advertises_auth_method(
                &json!({"result": {"authMethods": [{"id": "cached_token"}]}}),
                "cached_token"
            ));
            assert!(!acp_advertises_auth_method(
                &json!({"result": {"authMethods": [{"id": "grok.com"}]}}),
                "cached_token"
            ));
            assert!(!acp_advertises_auth_method(
                &json!({"result": {}}),
                "cached_token"
            ));
        }

        {
            const PROVIDER_FIXTURE_PATH: &str = "/responses";
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind provider fixture");
            let address = listener.local_addr().expect("fixture address");
            let request_line = format!("GET {PROVIDER_FIXTURE_PATH} ");
            let (accepted_tx, accepted_rx) = mpsc::channel();
            let (closed_tx, closed_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let (mut socket, _head) =
                    crate::test_loopback::accept_http_request(&listener, &request_line);
                accepted_tx.send(()).expect("announce provider request");
                let mut byte = [0u8; 1];
                closed_tx
                    .send(socket.read(&mut byte))
                    .expect("report provider disconnect");
            });

            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("build provider fixture client");
            let outbound = client
                .get(format!("http://{address}{PROVIDER_FIXTURE_PATH}"))
                .build()
                .expect("build provider fixture request");
            let cancelled = Arc::new(AtomicBool::new(false));
            let worker_cancelled = Arc::clone(&cancelled);
            let (event_tx, event_rx) = mpsc::channel();
            let worker = thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build provider fixture runtime")
                    .block_on(stream_provider_response(
                        client,
                        outbound,
                        event_tx,
                        Some(worker_cancelled),
                        CompatibleTransform::None,
                    ))
            });

            accepted_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("provider fixture never received the request");
            let started = Instant::now();
            cancelled.store(true, Ordering::Release);
            worker
                .join()
                .expect("join provider worker")
                .expect("cancel provider request");
            assert!(matches!(
                event_rx.recv_timeout(Duration::from_secs(1)),
                Ok(ProviderEvent::Cancelled)
            ));
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "provider request did not cancel promptly"
            );
            let disconnected = closed_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("provider socket stayed connected after cancellation");
            let disconnected_cleanly = match &disconnected {
                Ok(0) => true,
                Err(error) => matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::UnexpectedEof
                ),
                _ => false,
            };
            assert!(
                disconnected_cleanly,
                "provider socket remained readable after cancellation: {disconnected:?}"
            );
            server.join().expect("join provider fixture");
        }

        {
            const STREAM: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_stub\",\"usage\":{\"input_tokens\":7}}}\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"stubbed reply\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind provider fixture");
            let (address, server) = answer_provider_request(listener, "POST /v1/messages ", STREAM);
            let bridge =
                compatible_bridge(&address, crate::fx_compatible::CompatibleWire::Messages);
            let fetch = bridge
                .start_fetch(
                    &host_fetch_payload(4),
                    serde_json::to_vec(&json!({
                        "model": "stub-model",
                        "instructions": "be brief",
                        "input": "hi",
                        "stream": true,
                        "max_output_tokens": 32,
                    }))
                    .unwrap(),
                    None,
                )
                .expect("start compatible fetch");

            let translated = collect_provider_chunks(&fetch);
            assert!(
                translated.contains("response.output_text.delta"),
                "{translated}"
            );
            assert!(translated.contains("stubbed reply"), "{translated}");
            assert!(translated.contains("response.completed"), "{translated}");
            assert!(
                !translated.contains("content_block_delta"),
                "raw Messages frames reached fx: {translated}"
            );

            let request = server.join().expect("join provider fixture");
            assert!(
                request.starts_with("POST /v1/messages HTTP/1.1"),
                "{request}"
            );
            assert!(request.contains("x-api-key: stub-key"), "{request}");
            assert!(
                request.contains("anthropic-version: 2023-06-01"),
                "{request}"
            );
            let sent = request.split_once("\r\n\r\n").expect("request body").1;
            assert!(sent.contains("\"system\":\"be brief\""), "{sent}");
            assert!(sent.contains("\"max_tokens\":32"), "{sent}");
            assert!(
                !sent.contains("\"input\""),
                "Responses body leaked to Messages: {sent}"
            );
        }
    }

    fn submit_client(output: Vec<u8>, timeout: Duration) -> AcpClient<FixtureTransport> {
        let mut client = AcpClient::new(FixtureTransport {
            output,
            written: Vec::new(),
        });
        client.prompt_submit_timeout = Some(timeout);
        client
    }

    #[test]
    fn a_grok_helper_is_one_call_and_keeps_its_own_work_to_itself() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let log = directory.path().join("s.events.jsonl");
        let sink = ActivitySink::new(EventLog::create(log.clone()).expect("event log"));
        let send = |method: &str, session: &str, update: Value| {
            let message =
                json!({"method": method, "params": {"sessionId": session, "update": update}});
            note_helper(&message, &sink, "grok_acp", Some("turn-1"))
        };
        let note = "_x.ai/session_notification";
        let call = json!({"sessionUpdate": "tool_call", "toolCallId": "c", "title": "read"});
        assert!(send(
            note,
            "main",
            json!({
                "sessionUpdate": "subagent_spawned", "child_session_id": "child", "description": "Count lines"
            })
        ));
        assert!(!send("session/update", "main", call.clone()));
        assert!(send("session/update", "child", call.clone()));
        assert!(send(
            note,
            "main",
            json!({
                "sessionUpdate": "subagent_finished", "child_session_id": "child", "status": "completed", "output": "2 lines"
            })
        ));
        assert!(send("session/update", "child", call));
        let rows = std::fs::read_to_string(&log).expect("log");
        assert_eq!(rows.matches("Count lines").count(), 2, "{rows}");
        assert!(!rows.contains("\"read\""), "{rows}");
        let answer = crate::activity::tool_output::read(&log, "child", None, Duration::ZERO)
            .expect("read answer")
            .expect("answer");
        assert_eq!(answer.output.text, "2 lines");
    }

    #[test]
    fn embedded_providers_normalize_activity_and_preserve_authorized_prompts() {
        {
            let mut client = submit_client(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/request_permission\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"stopReason\":\"end_turn\"}}\n".to_vec(),
            Duration::from_secs(1),
        );
            let (reply, _) = client
                .request(
                    "session/prompt",
                    json!({}),
                    Some("native"),
                    None,
                    |request| {
                        assert_eq!(request["method"], "session/request_permission");
                        Ok(Some(json!({"outcome": {"outcome": "cancelled"}})))
                    },
                )
                .unwrap();
            assert_eq!(reply["result"]["stopReason"], "end_turn");
            let answer = client
                .transport
                .written
                .split(|byte| *byte == b'\n')
                .nth(1)
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(answer).unwrap()["result"]["outcome"]["outcome"],
                "cancelled"
            );
        }

        {
            let mut client = submit_client(Vec::new(), Duration::from_millis(50));
            let error = client
                .request(
                    "session/prompt",
                    json!({"sessionId": "native", "prompt": [{"type": "text", "text": "say hi"}]}),
                    Some("native"),
                    None,
                    |_| Ok(None),
                )
                .expect_err("silent Grok child must not idle forever");
            let receipt = format!("{error:#}");
            assert!(
                receipt.contains("prompt_unconfirmed"),
                "receipt names the failure: {receipt}"
            );
            assert!(
                receipt.contains("submit_timeout"),
                "receipt carries the stable token: {receipt}"
            );
        }

        {
            let directory = tempfile::tempdir().expect("Grok fixture directory");
            let mut env = crate::test_env::EnvGuard::new();
            env.set_var("TM_HOME", directory.path());
            let events_path = directory.path().join("events.jsonl");
            let events = EventLog::create(events_path.clone()).expect("fixture event log");
            let state_machine = Arc::new(StateMachine::new(Harness::Grok, events.clone()));
            let sink = ActivitySink::with_state_machine(events, Arc::clone(&state_machine));
            let transcript =
                Transcript::create_with_max_bytes(directory.path().join("pty.log"), 4096)
                    .expect("fixture transcript");
            let terminal = EmbeddedTerminal::new(transcript, 4096).expect("fixture terminal");
            let (answer_tx, answer_rx) = mpsc::channel();
            answer_tx.send("1".to_string()).expect("fixture answer");
            let mut assistant = AcpTurn::new(directory.path().join("draft"));
            let mut model = Some("grok-4.7".to_string());
            let mut effort = Some("high".to_string());
            let permission = {
                let mut context = StdioMessageContext {
                    source: "grok_acp",
                    cancel: &AtomicBool::new(false),
                    answer_rx: &answer_rx,
                    sink: &sink,
                    terminal: &terminal,
                    turn_id: "turn-1",
                    assistant: &mut assistant,
                    current_model: &mut model,
                    current_effort: &mut effort,
                };

                handle_stdio_update(
                    &json!({
                        "method": "_x.ai/session_notification",
                        "params": {"notification": {
                            "type": "model_changed", "model": "grok-4.5", "effort": "medium"
                        }}
                    }),
                    &mut context,
                )
                .expect("model notification fixture");
                assert_eq!(context.current_model.as_deref(), Some("grok-4.5"));
                assert_eq!(context.current_effort.as_deref(), Some("medium"));

                handle_stdio_update(
                    &json!({
                        "method": "session/update",
                        "params": {"update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "hello"}
                        }}
                    }),
                    &mut context,
                )
                .expect("assistant fixture");
                handle_stdio_update(
                    &json!({
                        "method": "session/update",
                        "params": {"update": {
                            "sessionUpdate": "tool_call",
                            "toolCallId": "tool-1",
                            "title": "Read",
                            "rawInput": {"path": "/tmp/a"},
                            "status": "pending"
                        }}
                    }),
                    &mut context,
                )
                .expect("tool start fixture");
                handle_stdio_update(
                    &json!({
                        "method": "session/update",
                        "params": {"update": {
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": "tool-1",
                            "status": "completed"
                        }}
                    }),
                    &mut context,
                )
                .expect("tool completion fixture");
                handle_stdio_update(
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 9,
                        "method": "session/request_permission",
                        "params": {
                            "toolCall": {"title": "Run command", "rawInput": {"command": "git status --short"}},
                            "options": [
                                {"optionId": "allow_once", "name": "Allow once"},
                                {"optionId": "reject_once", "name": "Reject"}
                            ]
                        }
                    }),
                    &mut context,
                )
                .expect("permission fixture")
                .expect("permission response")
            };
            assert!(assistant.text.is_empty());
            assert_eq!(permission["outcome"]["optionId"], "allow_once");
            let question = state_machine
                .snapshot()
                .pending_question
                .expect("open approval");
            assert_eq!(question.prompt, "Run command\ngit status --short");
            assert!(question.approval);
            assert!(question.request_id.is_some());

            emit_acp_tool_update(
                &json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tool-1",
                    "status": "failed"
                }),
                &sink,
                "turn-2",
                "grok_acp",
                &mut HashMap::new(),
            );
            let rows = crate::events::read_all(&events_path).expect("read fixture events");
            assert_eq!(rows.len(), 5);
            assert!(matches!(
                rows.last(),
                Some(Event::State {
                    awaiting_answer: true,
                    pending_question: Some(saved),
                    ..
                }) if saved == &question
            ));
            let conversation_rows: Vec<_> = rows
                .iter()
                .filter_map(|event| match event {
                    Event::Activity {
                        turn_id,
                        source,
                        confidence,
                        activity,
                        ..
                    } => Some((turn_id.as_deref(), source.as_str(), *confidence, activity)),
                    _ => None,
                })
                .collect();
            assert_eq!(conversation_rows.len(), 4);
            assert!(
                conversation_rows
                    .iter()
                    .all(
                        |(turn_id, source, confidence, _)| *turn_id == Some("turn-1")
                            && *source == "grok_acp"
                            && *confidence == Confidence::Exact
                    )
            );
            let activities: Vec<_> = conversation_rows
                .into_iter()
                .map(|(_, _, _, activity)| activity)
                .collect();
            assert!(matches!(
                activities.as_slice(),
                [
                    Activity::AssistantMessage { text, .. },
                    Activity::ToolCall {
                        tool: opened,
                        args_preview: opened_args,
                        status: ToolStatus::Running,
                        ..
                    },
                    Activity::ToolCall {
                        tool: closed,
                        args_preview: closed_args,
                        status: ToolStatus::Done,
                        ..
                    },
                    Activity::Question { .. }
                ] if text == "hello"
                    && opened == "Read"
                    && closed == "Read"
                    && closed_args == opened_args
                    && closed_args.contains("/tmp/a")
            ));
        }

        {
            let directory = tempfile::tempdir().expect("fx fixture directory");
            let events_path = directory.path().join("events.jsonl");
            let events = EventLog::create(events_path.clone()).expect("fixture event log");
            events.set_native_user_message_capture(true);
            let state_machine = Arc::new(StateMachine::new(Harness::Fx, events.clone()));
            let sink = ActivitySink::with_state_machine(events.clone(), Arc::clone(&state_machine));
            let transcript =
                Transcript::create_with_max_bytes(directory.path().join("pty.log"), 4096)
                    .expect("fixture transcript");
            let terminal = EmbeddedTerminal::new(transcript, 4096).expect("fixture terminal");
            let mut assistant = AcpTurn::new(directory.path().join("draft"));
            let permission = {
                let mut context = FxAcpMessageContext {
                    sink: &sink,
                    terminal: &terminal,
                    turn_id: "fx-turn-1",
                    assistant: &mut assistant,
                };
                handle_fx_acp_message(
                    &json!({
                        "method": "session/update",
                        "params": {"update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "working"}
                        }}
                    }),
                    &mut context,
                )
                .expect("assistant fixture");
                let draft = crate::activity::streaming_text::DraftTail::default()
                    .read(&context.assistant.path)
                    .unwrap()
                    .unwrap();
                assert_eq!(draft.text, "working");
                assert_eq!(draft.turn_id.as_deref(), Some("fx-turn-1"));
                handle_fx_acp_message(
                    &json!({
                        "method": "session/update",
                        "params": {"update": {
                            "sessionUpdate": "tool_call",
                            "toolCallId": "tool-1",
                            "title": "Read",
                            "rawInput": {"path": "/tmp/a"},
                            "status": "pending"
                        }}
                    }),
                    &mut context,
                )
                .expect("tool start fixture");
                handle_fx_acp_message(
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 9,
                        "method": "session/request_permission",
                        "params": {
                            "toolCall": {"title": "Edit file"},
                            "options": [
                                {"optionId": "allow_once", "name": "Allow once"},
                                {"optionId": "allow_always", "name": "Allow for this session"}
                            ]
                        }
                    }),
                    &mut context,
                )
                .expect("permission fixture")
                .expect("permission response")
            };
            assert_eq!(assistant.text, "working");
            assert_eq!(permission["outcome"]["optionId"], "allow_always");
            events.expect_user_message("local:fx-test:1", "hello from mobile");
            events
                .write(&Event::Activity {
                    ts_ms: now_ms(),
                    turn_id: Some("fx-turn-1".to_string()),
                    source: "fx_acp".to_string(),
                    confidence: Confidence::Exact,
                    activity: Activity::UserMessage {
                        text: "hello from mobile".to_string(),
                        session_id: Some("fx-test".to_string()),
                        message_id: None,
                    },
                })
                .expect("write fx user message");
            let rows = crate::events::read_all(&events_path).expect("read fixture events");
            let user = rows.iter().find_map(|event| match event {
                Event::Activity {
                    activity:
                        Activity::UserMessage {
                            message_id, text, ..
                        },
                    source,
                    ..
                } => Some((source.as_str(), text.as_str(), message_id.as_deref())),
                _ => None,
            });
            assert_eq!(
                user,
                Some(("fx_acp", "hello from mobile", Some("local:fx-test:1")))
            );
        }

        {
            let directory = tempfile::tempdir().expect("embedded terminal directory");
            let transcript =
                Transcript::create_with_max_bytes(directory.path().join("pty.log"), 4096)
                    .expect("embedded terminal transcript");
            let terminal =
                Arc::new(EmbeddedTerminal::new(transcript, 4096).expect("embedded terminal"));
            let (tx, rx) = mpsc::channel();
            let cancelled = Arc::new(AtomicBool::new(false));
            let mut writer = PromptWriter::new(tx, Arc::clone(&cancelled), Arc::clone(&terminal));

            writer.write_all(b"\x1b[A").expect("write arrow key");
            assert!(!cancelled.load(Ordering::Acquire));
            writer.write_all("é".as_bytes()).expect("write unicode");
            writer.write_all(b"\x7f").expect("erase unicode");
            writer.write_all(b"\x1b").expect("write interrupt");
            assert!(cancelled.load(Ordering::Acquire));
            assert!(rx.try_recv().is_err());

            writer.write_all(b"next turn\r").expect("write prompt");
            assert_eq!(rx.recv().expect("prompt"), "next turn");

            terminal.resize(80, 24);
            terminal.resize(0, 0);
            let (mut client, server) = std::os::unix::net::UnixStream::pair().expect("attach pair");
            terminal.start_attach(server, false, control::TermLiveMode::Screen);
            let mut prelude = vec![0; control::TERM_ATTACH_MAGIC.len()];
            client.read_exact(&mut prelude).expect("attach prelude");
            assert_eq!(prelude, control::TERM_ATTACH_MAGIC);
            assert!(matches!(
                control::read_term_attach_frame(&mut client).expect("attach state"),
                Some(control::TermAttachFrame::State {
                    cols: EMBEDDED_TERMINAL_COLS,
                    rows: EMBEDDED_TERMINAL_ROWS,
                    ..
                })
            ));
            assert_eq!(
                control::read_term_attach_frame(&mut client).expect("attach ready"),
                Some(control::TermAttachFrame::Ready)
            );
        }
    }

    fn answer_provider_request(
        listener: TcpListener,
        request_line: &'static str,
        stream_body: &'static str,
    ) -> (String, thread::JoinHandle<String>) {
        let address = listener.local_addr().expect("fixture address").to_string();
        let server = thread::spawn(move || {
            let (mut socket, mut request) =
                crate::test_loopback::accept_http_request(&listener, request_line);
            let head_end = request
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|position| position + 4)
                .expect("request head");
            let head = String::from_utf8_lossy(&request[..head_end]).to_lowercase();
            let want = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .expect("bridge request carries a content length");
            let mut chunk = [0u8; 1024];
            while request.len() < head_end + want {
                match socket.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{stream_body}",
                stream_body.len()
            );
            socket
                .write_all(response.as_bytes())
                .expect("write provider response");
            socket.flush().expect("flush provider response");
            String::from_utf8_lossy(&request).to_string()
        });
        (address, server)
    }

    fn host_fetch_payload(handle: i32) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "handle": handle,
            "method": "POST",
            "url": CODEX_RESPONSES_URL,
            "headers": "[{\"name\":\"content-type\",\"value\":\"application/json\"}]",
        }))
        .expect("serialize host fetch payload")
    }

    fn compatible_bridge(
        address: &str,
        wire: crate::fx_compatible::CompatibleWire,
    ) -> ProviderBridge {
        ProviderBridge::new(ProviderAuthority {
            fx_provider: FxProvider::Codex,
            route: BridgeRoute::Compatible {
                endpoint: format!("http://{address}"),
                wire,
            },
            credential: "stub-key".to_string(),
            account_id: None,
        })
        .expect("build compatible provider bridge")
    }

    fn collect_provider_chunks(fetch: &InFlightFetch) -> String {
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match fetch.rx.recv_timeout(Duration::from_millis(250)) {
                Ok(ProviderEvent::Chunk(chunk)) => out.extend_from_slice(&chunk),
                Ok(ProviderEvent::Finished) => break,
                Ok(ProviderEvent::Failed(error)) => panic!("provider fetch failed: {error}"),
                Ok(_) => {}
                Err(error) => assert!(
                    Instant::now() < deadline,
                    "provider fetch never finished: {error}"
                ),
            }
        }
        String::from_utf8_lossy(&out).to_string()
    }
}
