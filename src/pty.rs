use std::collections::{HashMap, HashSet};
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::io::{BorrowedFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel,
};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use crossterm::terminal;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::activity::{
    ActivityDecoder, ActivitySink, AgySessionLogTransport, ClaudeTranscriptTransport,
    CodexAppServer, CodexDeliveryControl, CodexSessionLogTransport, GrokSessionLogTransport,
    HookBridge, MuseMailBridge, MuseSessionLogTransport, OpenCodeTransport,
};
use crate::cli::RunRequest;
use crate::config;
use crate::events::{Event, EventLog, now_ms};
use crate::harness::Harness;
use crate::state::{self, StateMachine};
use crate::terminal_engine::TerminalEngine;
use crate::terminal_query::TerminalQueryResponder;
use crate::transcript::Transcript;
use crate::{control, mailbox, paths, scope, session};

/// zero output post-processing and clear ONLCR so the transcript records exact command bytes even if the child re-enables it; input processing, echo, signals and job control stay as the child expects from a terminal.
fn disable_pty_output_postprocessing(master: &dyn MasterPty) -> Result<()> {
    let fd = master
        .as_raw_fd()
        .context("pty master exposes no fd for termios")?;
    // safety: tcgetattr only reads the tty's termios.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut termios) } != 0 {
        bail!("cannot read pty termios: {}", io::Error::last_os_error());
    }
    termios.c_oflag &= !(libc::OPOST as libc::tcflag_t);
    termios.c_oflag &= !(libc::ONLCR as libc::tcflag_t);
    // safety: `fd` is the live pty master and `termios` comes from its own read above.
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) } != 0 {
        bail!("cannot set pty termios: {}", io::Error::last_os_error());
    }
    Ok(())
}

pub fn run(
    request: RunRequest,
    handshake: bool,
    mut laps: crate::commands::spawn::Laps,
) -> Result<i32> {
    // config io bounds and progress belong to initialization, not the agent's lifetime; early returns restore the calling thread's scope.
    let startup_progress = crate::diag::startup_progress_scope();
    if crate::bootstrap_namespace::is_dead() {
        bail!(
            "cannot launch a session from a destroyed macOS login bootstrap namespace; launch through a daemon in a current login context"
        );
    }
    // before anything spawns, so the agent and every tool it runs inherit it; a config that fails to load fails the launch below.
    if let Ok(cfg) = config::Config::load()
        && cfg.session.agent_nice > 0
    {
        // SAFETY: setpriority on the calling process has no memory effects.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, cfg.session.agent_nice) };
    }
    // a spawn in flight when its workflow run ended must not become an orphan: refuse before creating any record.
    if let Some(run_id) = crate::commands::workflow::stopped_run_id_from_env() {
        eprintln!("workflow run {run_id} was stopped; refusing to boot past it");
        return Ok(0);
    }
    // account for this detached wrapper on the launch receipt before any record or child exists, or refuse once the caller was told a retry is safe.
    crate::launch_attempt::register_request_wrapper(request.launch_token.as_deref())?;
    if let Some(token) = request.launch_token.as_deref() {
        crate::execution_receipt::accepted(token)?;
    }
    laps.lap("entry_checks");
    if let Some(raw_slug) = request.slug.as_deref() {
        let normalized = crate::title::slugify_explicit(raw_slug).with_context(|| {
            format!("`--slug {raw_slug}` has no usable slug characters (need letters or digits)")
        })?;
        crate::names::validate_explicit_slug(&normalized)
            .with_context(|| format!("invalid `--slug {raw_slug}`"))?;
    }
    // the command the user typed, shown in the record even when a native transport rewrites argv.
    let child_command = request.command.clone();
    // the spawning session, recorded so ending the parent cascades to this child.
    let parent_id = request.parent_id.clone();
    let child_cwd = request
        .cwd
        .clone()
        .unwrap_or(std::env::current_dir().context("failed to read current directory")?);
    let config_cwd = request.config_cwd.as_deref().unwrap_or(&child_cwd);
    let mut scope_name = scope::resolve(&child_cwd);
    let harness = request
        .harness
        .or_else(|| Some(Harness::detect(&child_command)))
        .unwrap();
    crate::note!("phase account_resolution");
    let mut account_launch = resolved_run_account_environment();
    let mut home_already_prepared =
        std::env::var_os(crate::commands::spawn::HARNESS_HOME_PREPARED_ENV).is_some();
    // direct agy `_session` launches that bypassed spawn.rs need prepareHome before headless settings are written, so the profile HOME is mirrored first.
    if !home_already_prepared && harness == Harness::Agy {
        let mut agy_env = account_launch.env.clone();
        for (key, value) in std::env::vars() {
            agy_env.entry(key).or_insert(value);
        }
        let home = crate::activity::agy_home(&agy_env);
        match crate::scripts::harness_prepare_home(
            "agy",
            Some(&home),
            Some(&child_cwd),
            crate::scripts::HarnessPreparePurpose::Launch,
            false,
        ) {
            Ok(Some(prepared)) => {
                for key in &prepared.env_remove {
                    account_launch.env.remove(key);
                }
                account_launch.env.extend(prepared.env);
                home_already_prepared = true;
            }
            Ok(None) => {}
            Err(err) => {
                crate::tm_eprintln!("warning: could not prepare agy home: {err:#}");
            }
        }
    }
    let mut contract_env = crate::harness_contract::ambient_environment();
    contract_env.extend(account_launch.env.clone());
    let verified_contract =
        crate::harness_contract::verify(harness, &child_command, &contract_env)?;
    crate::note!("phase blocked_model_policy");
    {
        let blocked_models = crate::policy::load_blocked_models_for(config_cwd)?;
        let mut model_env = account_launch.env.clone();
        for (key, value) in std::env::vars() {
            model_env.entry(key).or_insert(value);
        }
        let command: Vec<String> = child_command
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        crate::launch_plan::enforce_blocked_models(
            &blocked_models,
            &command,
            &model_env,
            crate::authorization::launch_is_human(
                model_env
                    .get(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
                    .map(String::as_str),
            )?,
        )?;
    }

    // codex gates a new working dir behind an interactive "trust this folder?" prompt that `--yolo` does not skip; detached it auto-answers "No, quit" and exits. pre-trust the cwd in ~/.codex/config.toml; best effort, a failure only brings the prompt back.
    if harness == Harness::Codex
        && let Err(err) = crate::codex_trust::ensure_trusted_with_home(
            &child_cwd,
            account_launch
                .env
                .get("CODEX_HOME")
                .map(std::path::Path::new),
        )
    {
        crate::tm_eprintln!("warning: could not pre-trust codex cwd: {err:#}");
    }

    if harness == Harness::Agy && !io::stdin().is_terminal() {
        prepare_agy_headless_settings(account_launch.env.get("HOME").map(Path::new))?;
    }
    laps.lap("account_and_policy");

    // reserve the session id up front: native activity transports bind session-keyed capture paths and may rewrite argv before spawn, so they need the id and events log ahead of `create_record_full`.
    // when this launch is a harness-native resume (`claude --resume <uuid>`), reuse the Team Machine id of the session that owned that conversation: the event log, pty log, summary and commit attribution are keyed by `(scope, id)` and append, so reuse continues one timeline. `resume` passes the id explicitly; a raw run resolves it from the native id in argv.
    crate::note!("phase session_id");
    // judge recovery staleness before anything loads the record: `load_record` finalizes unreachable records as a side effect (recovery claims are process-local), and judging that copy would refuse every legitimate resume.
    if let Some(explicit) = request.adopt_session_id.as_deref() {
        refuse_stale_recovery_adoption(explicit)?;
    }
    let adopt_id = resolve_adopt_id(
        request.adopt_session_id.as_deref(),
        harness,
        &child_command,
        &mut scope_name,
    )?;
    let adoption_guard = if let Some(id) = adopt_id.as_deref() {
        let path = paths::state_dir()?.join("adoption-locks").join(format!(
            "{}.lock",
            crate::federation::sha256_hex(id.as_bytes())
        ));
        let guard = crate::session_id::FileLock::try_acquire(&path)?
            .with_context(|| format!("session {id} is already being adopted"))?;
        let record = session::load_record_readonly(id)?;
        if let Some(boot) = std::env::var_os(crate::reboot_recovery::REBOOT_ADOPTION_ENV) {
            let boot = boot.to_string_lossy().parse::<u64>()?;
            let snapshot = crate::reboot_recovery::snapshot()?;
            if snapshot.os_boot_ms != boot
                || crate::reboot_recovery::recheck_adoption(&snapshot, &record)?
                    != crate::reboot_recovery::RebootAction::Resume
            {
                bail!("reboot session changed before adoption");
            }
        }
        refuse_stale_recovery_adoption(id)?;
        Some(guard)
    } else {
        None
    };
    if let Some(adopt_id) = adopt_id.as_deref()
        && let Ok(record) = session::load_record(adopt_id)
    {
        crate::commands::spawn::refuse_blocked_recorded_launch(
            &record,
            crate::authorization::launch_is_human(
                std::env::var(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
                    .ok()
                    .as_deref(),
            )?,
        )?;
    }
    // id assignment takes two blocking cross-process locks and the liveness check can wait on a stop, so each announces itself: a stall names its step.
    crate::note!("phase session_id_assign");
    let session_id = match (request.session_id.clone(), adopt_id.clone()) {
        (Some(id), _) => {
            paths::validate_session_id(&id)?;
            id
        }
        (None, Some(id)) => id,
        // each note follows a completed allocation step, so a stall's last line names the operation that did not finish. bare `session_id_assign ...` lines, not `phase ...`: phases mean current step, these mean completed step.
        (None, None) => session::new_session_id_with_progress(&|stage| {
            crate::note!("session_id_assign {stage}")
        })?,
    };
    laps.identify(&session_id);
    // the prompt guard writes marker files after allocation; its own phase keeps a slow disk from reading as a stuck allocation lock.
    crate::note!("phase session_id_prompt_guard");
    let _startup_prompt_guard =
        session::StartupPromptGuard::configure(&session_id, request.startup_prompt_pending)?;
    crate::note!("phase session_id_liveness");
    if adopt_id.is_some()
        && let Ok(record) = session::load_record(&session_id)
        && session::is_record_live(&record)
    {
        anyhow::bail!("session {session_id} is still live; stop it before adopting its id");
    }
    if adopt_id.is_some() {
        use std::os::unix::fs::FileTypeExt;
        let socket = paths::socket_path(&session_id)?;
        match std::os::unix::net::UnixStream::connect(&socket) {
            Ok(_) => anyhow::bail!("session {session_id} still has a live control socket"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                if std::fs::symlink_metadata(&socket)?.file_type().is_socket() {
                    std::fs::remove_file(&socket).context("remove stale control socket")?;
                } else {
                    anyhow::bail!("control socket path is not a socket: {}", socket.display());
                }
            }
            Err(error) => return Err(error).context("check prior control socket"),
        }
    }
    // each config step announces itself as it starts, so a loaded machine stretching this block shows progress and a hang names its step; every note follows a completed operation, never a timer.
    crate::note!("phase config_events");
    let events_path = crate::paths::events_path(&scope_name, &session_id)?;
    let events = EventLog::create(events_path.clone())?;
    laps.lap("identity_and_paths");
    crate::note!("phase config_load");
    let runtime_config = config::Config::load_for_cwd_with_artifact_overrides(
        config_cwd,
        &request.artifact_overrides,
    )
    .with_context(|| format!("failed to load config for {}", config_cwd.display()))?;
    let terminal_close_grace = runtime_config.session.terminal_close_grace_duration()?;
    let artifact_config = runtime_config.artifacts;
    crate::note!("phase config_actor");
    let launch_actor =
        crate::authorization::local_actor_for_cwd(crate::session::now_ms(), config_cwd)?;
    let caller_kind = crate::authorization::wrapper_launch_actor_kind(
        &launch_actor,
        std::env::var(crate::authorization::LAUNCH_ACTOR_KIND_ENV)
            .ok()
            .as_deref(),
    )?;
    // a non-human resume preserves the last deliberate launch's provenance.
    let launch_actor_kind = if (!caller_kind.is_human()
        || std::env::var_os(crate::startup_recovery::RECOVERY_AUTO_RESUME_ENV).is_some())
        && let Some(id) = adopt_id.as_deref()
    {
        session::load_record(id)?.launch_actor_kind
    } else {
        Some(caller_kind)
    };
    crate::note!("phase config_snapshot");
    let snapshot = match request.config_revision.as_deref() {
        Some(revision) => crate::config_engine::runtime_snapshot_at_revision(config_cwd, revision)?,
        None => crate::config_engine::runtime_snapshot(config_cwd)?,
    };
    let terminal_scrollback_bytes = snapshot
        .engine
        .as_ref()
        .map(|engine| engine.value.terminal.scrollback_mb())
        .unwrap_or_else(|| crate::config_engine::TerminalSettings::default().scrollback_mb())
        .saturating_mul(1024 * 1024)
        .try_into()
        .unwrap_or(usize::MAX);
    crate::note!("phase config_authorization");
    let model_permission_floor = crate::commands::spawn::wrapper_model_permission_floor(
        &snapshot,
        &child_command,
        &child_cwd,
    )?;
    let authorization = crate::authorization::SessionAuthorization::mint_for_spawn_from_snapshot(
        &session_id,
        &snapshot,
        config_cwd,
        request.agent.as_deref(),
        request.permissions.as_deref(),
        model_permission_floor,
        parent_id.as_deref(),
        &launch_actor,
    )?;
    let mut authorization_env = authorization.env(&session_id);
    crate::note!("phase config_machine_env");
    let machine_id = crate::machine::Machine::load_or_init()
        .context("load process ownership machine identity")?
        .id()
        .to_string();
    authorization_env.push((
        crate::process_env::PROCESS_MACHINE_ENV.to_string(),
        std::ffi::OsString::from(machine_id),
    ));
    // every agent's git runs through the shared-checkout guard; this env list reaches the PTY child and codex's app-server. shims go first so tool shells resolve the cwd's pinned toolchain; the raw base stays so the harness binary resolves as before.
    let raw_base_path = account_launch
        .env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    let base_path = crate::process_env::prepend_mise_shims(raw_base_path.clone());
    authorization_env.extend(crate::process_env::session_tool_env(
        &child_cwd,
        base_path.as_deref(),
    )?);

    let split_output = std::env::var_os(crate::child_startup::SPLIT_OUTPUT_ENV).is_some();
    let state_machine = Arc::new(if split_output {
        StateMachine::for_command(harness, events.clone())
    } else {
        StateMachine::new(harness, events.clone())
    });

    // shared witness for codex's model-downgrade net: the state machine stamps it on a downgrade prompt, and the codex transport reads it to tell an involuntary tier drop from a deliberate `/model` switch.
    let downgrade_witness = Arc::new(AtomicU64::new(0));
    if harness == Harness::Codex {
        state_machine.set_downgrade_witness(Arc::clone(&downgrade_witness));
    }

    // wire the native transport (codex / claude only) alongside the PTY, feeding typed `activity.*` rows into the same events.jsonl; `launch_command` is the possibly rewritten argv given to the PTY.
    let activity_sink =
        ActivitySink::with_state_machine(events.clone(), Arc::clone(&state_machine))
            .with_session_id(session_id.clone())
            .with_cwd(child_cwd.clone());
    let mut native_transport = NativeTransport::none();
    // headless = no human at the keyboard; drives the session-record flag.
    let headless = !io::stdin().is_terminal();
    crate::note!("phase hook_bridge");
    laps.lap("config_and_authorization");
    let target_binding = crate::execution_target::Binding::from_env()?;
    if let Some(binding) = &target_binding {
        authorization_env.push((
            crate::execution_target::ENV.to_string(),
            serde_json::to_string(binding)?.into(),
        ));
    }
    let shell_hook = crate::execution_target::shell_hook(target_binding.as_ref(), &snapshot);
    let launch = setup_native_transport(
        harness,
        &session_id,
        &scope_name,
        &request.command,
        shell_hook.as_deref(),
        &child_cwd,
        &account_launch.env,
        &authorization_env,
        artifact_config.capture.provider_raw,
        activity_sink,
        &mut native_transport,
        Arc::clone(&downgrade_witness),
    )?;
    if let Some(contract) = verified_contract.as_deref() {
        let initial_path = crate::harness_contract::instruction_path(harness, &contract_env)?;
        for (key, value) in &launch.env {
            contract_env.insert(key.clone(), value.to_string_lossy().into_owned());
        }
        if initial_path != crate::harness_contract::instruction_path(harness, &contract_env)? {
            crate::harness_contract::verify_prepared(harness, &contract_env, contract)?;
        }
    }
    // keys the native transport rewrote (opencode merges its capture plugin into OPENCODE_CONFIG_CONTENT): the transport holds the merged value, so the raw launch value must not clobber it.
    let transport_env_keys: Vec<String> = launch.env.iter().map(|(key, _)| key.clone()).collect();
    events.set_native_user_message_capture(native_transport.captures_user_messages());

    let mut launch = finalize_launch(harness, launch, headless);
    append_account_env(&mut launch.env, &transport_env_keys, &account_launch.env);
    validate_claude_provider_env(harness)?;

    // strip the marker spawn.rs sets when it already ran prepareHome, so the harness never sees it and we do not run twice.
    launch.env.retain(|(key, _)| {
        if key == crate::commands::spawn::HARNESS_HOME_PREPARED_ENV {
            home_already_prepared = true;
            false
        } else {
            true
        }
    });

    // direct wrapper / `_session` Claude launches that bypassed spawn.rs still need workspace trust and headless startup gates seeded before the PTY opens.
    if !home_already_prepared && harness == Harness::Claude {
        let config_dir = launch
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == "CLAUDE_CONFIG_DIR")
            .map(|(_, value)| std::path::PathBuf::from(value))
            .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from));
        match crate::scripts::harness_prepare_home(
            "claude",
            config_dir.as_deref(),
            Some(&child_cwd),
            crate::scripts::HarnessPreparePurpose::Launch,
            false,
        ) {
            Ok(Some(prepared)) => {
                for key in &prepared.env_remove {
                    launch.env.retain(|(k, _)| k != key);
                }
                for (key, value) in prepared.env {
                    if !launch.env.iter().any(|(k, _)| k == &key) {
                        launch.env.push((key, value.into()));
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                crate::tm_eprintln!("warning: could not prepare claude home: {err:#}");
            }
        }
    }

    // materialize the project bundle into this harness's conventions (AGENTS.md -> CLAUDE.md import, skills -> .claude/skills, roles.md §8); non-destructive, removed on exit, no-op without `.team-machine/`.
    let bundle = crate::bundle::Materialization::apply(harness, &child_cwd);

    // open the child PTY at the local terminal size, or a roomy default when headless; the winsize negotiator takes over once a remote viewport attaches.
    let size = local_pty_size().unwrap_or(PtySize {
        rows: HEADLESS_DEFAULT_ROWS,
        cols: HEADLESS_DEFAULT_COLS,
        pixel_width: 0,
        pixel_height: 0,
    });
    let wrapper_terminal = Arc::new(WrapperTerminal::new(
        size.rows,
        size.cols,
        terminal_scrollback_bytes,
    )?);
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(size)
        .context("failed to open child pty")?;
    // waited inline commands capture output bytes verbatim: with post-processing on, ONLCR duplicates carriage returns under load and no reader can tell them from real CR LF pairs. termios is shared across both ends, so the master sets it before the child exists.
    if std::env::var_os("TM_PTY_RAW_OUTPUT").is_some()
        && let Err(error) = disable_pty_output_postprocessing(&*pair.master)
    {
        // the record reads the same env, so it stays honest about cooked capture.
        // safety: the wrapper is single-threaded until the proxy threads spawn below, so no env access races this.
        unsafe { std::env::remove_var("TM_PTY_RAW_OUTPUT") };
        crate::tm_eprintln!("warning: could not disable pty output processing: {error:#}");
    }

    // the runner's cpu ceiling: taskpolicy sets the QoS clamp and execs the harness in place, so the pid stays the harness's and its children inherit the clamp.
    let mut argv = launch.argv;
    argv = resolve_agent_argv0(harness, argv, raw_base_path.as_deref(), &child_cwd);
    let claude = match &native_transport {
        NativeTransport::Claude { .. } => argv.first().cloned(),
        _ => None,
    };
    if cfg!(target_os = "macos")
        && let Ok(clamp) = std::env::var(crate::commands::spawn::CPU_CLAMP_ENV)
    {
        let mut clamped: Vec<std::ffi::OsString> =
            vec!["/usr/sbin/taskpolicy".into(), "-c".into(), clamp.into()];
        clamped.extend(argv);
        argv = clamped;
    }
    let child_startup = crate::child_startup::ChildStartup::new()?;
    let output_capture = split_output
        .then(|| child_startup.capture_output())
        .transpose()?;
    let mut command = CommandBuilder::from_argv(child_startup.wrap(argv)?);
    command.env_remove(crate::child_startup::OUTPUT_DIRECTORY_ENV);
    command.env_remove(crate::reboot_recovery::REBOOT_ADOPTION_ENV);
    command.env_remove("TM_EXEC_SPLIT_ACTIVE");
    command.env_remove(crate::child_startup::SPLIT_OUTPUT_ENV);
    // a detached wrapper may opt out of its launcher's lifetime, but its agent always belongs to this new session.
    command.env_remove(crate::process_env::PROCESS_LIFETIME_ENV);
    command.env_remove(crate::authorization::LAUNCH_ACTOR_KIND_ENV);
    // the hidden marker describes this session only; an agent a hidden `tm exec` job starts with `tm run` is a normal visible session unless its caller marks it.
    command.env_remove(crate::session::ROSTER_HIDDEN_ENV);
    command.env_remove(crate::commands::spawn::HARNESS_HOME_PREPARED_ENV);
    // an outer agy session's shell hook belongs to it; this launch sets its own.
    command.env_remove(crate::activity::AGY_SHELL_HOOK_ENV);
    // detached launches can inherit TERM=dumb from a REST/CLI caller, but interactive harnesses refuse it inside a real PTY, so describe the PTY consistently.
    if headless {
        command.env("TERM", "xterm-256color");
    }
    // portable-pty defaults to $HOME when cwd is unset: pin the resolved child cwd.
    command.cwd(&child_cwd);
    for (key, value) in launch.env {
        command.env(&key, value);
    }
    for &(key, value) in harness.autoupdate_opt_out() {
        command.env(key, value);
    }
    for (key, value) in authorization_env {
        command.env(key, value);
    }
    // a session launched from inside Claude is a new process tree: parent Claude identity would make a later `claude` in this PTY look nested and disable transcript persistence. applied last so no resolver restores it.
    crate::process_env::scrub_claude_parent_identity(&mut command);
    // the wrapper's own roster hiding must not reach the wrapped command, or a `tm run` inside a `tm exec` shell launches hidden too; last, after every overlay.
    crate::process_env::scrub_wrapper_roster_hidden(&mut command);
    command.env_remove("TM_EXECUTION_ID");
    command.env_remove("TM_EXECUTION_OUTPUT_DIRECTORY");

    if split_output {
        command.env(
            crate::child_startup::OUTPUT_DIRECTORY_ENV,
            child_startup.output_directory(),
        );
        command.env("TM_EXEC_SPLIT_ACTIVE", "1");
    }

    let claude_commands = claude.map(|claude| {
        let env = command
            .iter_full_env_as_str()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        (claude, env)
    });

    crate::note!("phase pty_spawn");
    laps.lap("launch_setup");
    let mut child = pair
        .slave
        .spawn_command(command)
        .context("failed to start child command")?;
    let child_pid = child
        .process_id()
        .context("child process did not expose a process id")?;
    drop(pair.slave);

    let master = Arc::new(Mutex::new(pair.master));
    let writer = Arc::new(Mutex::new(
        master
            .lock()
            .expect("pty master lock poisoned")
            .take_writer()
            .context("failed to take pty writer")?,
    ));
    // dup'd master fd for lossless shell-prompt injection: the control listener holds the slave non-canonical across that write, and termios is shared across the pty so the master governs the slave's line discipline.
    let pty_master_fd: Option<Arc<OwnedFd>> = master
        .lock()
        .expect("pty master lock poisoned")
        .as_raw_fd()
        // safety: the master owns its fd for the wrapper's whole run, so borrowing it for the dup cannot race a close.
        .and_then(|fd| unsafe { BorrowedFd::borrow_raw(fd).try_clone_to_owned().ok() })
        .map(Arc::new);
    crate::note!("phase record_writes");
    laps.lap("pty_spawn");
    let (mut record, mut session_guard) =
        session::create_record_full_with_artifact_overrides_headless_and_launch_account(
            session_id.clone(),
            child_pid,
            &child_command,
            child_cwd.clone(),
            scope_name.clone(),
            harness,
            session::SessionKind::Worker,
            session::SessionBinding {
                agent: authorization.agent.clone(),
                permissions: Some(authorization.permissions.clone()),
                permission_override: authorization.permission_override.clone(),
                model_permission_floor: model_permission_floor.map(str::to_string),
                authorization_token_hash: Some(authorization.token_hash().to_string()),
                config_context: Some(config_cwd.to_string_lossy().to_string()),
            },
            parent_id,
            request.spawner_id.clone(),
            &request.artifact_overrides,
            headless,
            account_launch.metadata,
            request.sidecars_off,
            request.throttle_interval_ms,
            launch_actor_kind,
        )?;
    #[cfg(target_os = "linux")]
    let entered_managed_scope = if headless
        && harness == Harness::Shell
        && let Some(slice) = snapshot
            .engine
            .as_ref()
            .and_then(|engine| engine.value.execution.linux_shell_slice.as_deref())
    {
        match enter_daemon_shell_scope(&record, child_pid, slice) {
            Ok(entered) => entered,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
    } else {
        false
    };
    // record creation, the name claim and the per-record mutation can each wait on storage or another writer: report between them so the total is not read as one silent stall.
    crate::note!("phase record_published");
    if let Some((claude, env)) = claude_commands {
        crate::activity::record_claude_commands(session_id.clone(), claude, env, child_cwd.clone());
    }
    // the spawning parent waits for the record, so its writes and the reads under them stay bounded and visible until it is published.
    drop(startup_progress);
    // teardown writes the stop marker before sweeping live records, so a wrapper that published after the sweep must see it here (the earlier boot check can predate it); ending the child now closes the race.
    if let Some(run_id) = crate::commands::workflow::stopped_run_id_from_env() {
        end_process_group(child_pid);
        bail!("workflow run {run_id} was stopped during launch");
    }
    // drop the archived snapshot only after the live record exists and has copied the previous title/slug; deleting first made resume mint a new identity.
    if adopt_id.is_some()
        && let Ok(path) = crate::paths::archived_record_path(&scope_name, &session_id)
    {
        let _ = std::fs::remove_file(path);
    }

    let transcript = Transcript::create(record.pty_log_path.clone())?;
    let stream_logs = split_output
        .then(|| crate::transcript::create_command_streams(&record.pty_log_path))
        .transpose()?;
    // anchor this attempt before the output proxy starts: only bytes at or after this logical offset feed startup-failure classification, since a reused log keeps the previous attempt's bytes (see `read_attempt_pty_tail_stripped`). the durable record carries the anchor so the spawning parent classifies this attempt; captured before the handshake so no caller observes offset 0.
    let attempt_start = crate::transcript::logical_bounds(&record.pty_log_path)
        .map(|(_, head)| head)
        .unwrap_or(0);
    if attempt_start > 0 {
        record.pty_attempt_start_offset = attempt_start;
        session::mutate_record(&record.id, |durable| {
            durable.pty_attempt_start_offset = attempt_start;
        })
        .with_context(|| format!("persist pty attempt start offset for `{}`", record.id))?;
    }
    crate::names::pin_launch_slug(&mut record, request.slug.as_deref())?;
    if request.finish_notice_muted {
        record.finish_notice_muted = true;
        session::mutate_record(&record.id, |durable| {
            durable.finish_notice_muted = true;
        })
        .with_context(|| format!("persist finish-notice mute for `{}`", record.id))?;
    }
    // stamp the caller's launch token before the first announce so a lost spawn reply can be resolved against this record from the mirror.
    if let Some(token) = request
        .launch_token
        .as_ref()
        .filter(|token| !token.is_empty())
    {
        record.launch_token = Some(token.clone());
        session::mutate_record(&record.id, |durable| {
            durable.launch_token = Some(token.clone());
        })
        .with_context(|| format!("persist launch token for `{}`", record.id))?;
    }
    if record.tier_authority != request.tier_authority {
        record.tier_authority = request.tier_authority;
        session::mutate_record(&record.id, |durable| {
            durable.tier_authority = record.tier_authority.clone();
        })
        .with_context(|| format!("persist tier authority for `{}`", record.id))?;
    }
    crate::note!("phase record_executor_start");
    let execution = request
        .launch_token
        .as_deref()
        .map(|token| crate::execution_receipt::Executor::started(token, &record))
        .transpose()?;
    crate::note!("phase record_start_event");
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
    crate::note!("phase record_artifact_sync");
    let artifact_sync_guard = crate::artifacts::start_debounced_sync(record.clone())?;
    // terminal-lens winsize negotiation: the pty has one winsize, owned by the active attached viewport, else the launch terminal.
    let negotiator = Arc::new(WinsizeNegotiator::new(
        Arc::clone(&master),
        Arc::clone(&wrapper_terminal),
    ));

    let terminal_close = TerminalCloseGrace::new(
        record.id.clone(),
        record.scope.clone(),
        record.events_path.clone(),
        child_pid,
        terminal_close_grace,
        events.clone(),
    );
    let human_input = Arc::new(control::HumanInputState::default());
    let term_hooks = {
        let negotiator = Arc::clone(&negotiator);
        let terminal_close = terminal_close.clone();
        let attach_terminal = Arc::clone(&wrapper_terminal);
        let count_terminal = Arc::clone(&wrapper_terminal);
        control::TermHooks {
            resize: Arc::new(move |cols, rows| {
                if cols > 0 && rows > 0 {
                    terminal_close.reattach();
                }
                negotiator.set_remote(cols, rows);
            }),
            attach: Arc::new(move |stream, history, live| {
                WrapperTerminal::start_attach(&attach_terminal, stream, history, live);
            }),
            attached_clients: Arc::new(move || count_terminal.attached_client_count()),
            pty_master_fd,
            settings: None,
        }
    };
    crate::note!("phase control_hooks");
    laps.lap("record_publish");
    control::start_with_term_hooks(
        record.clone(),
        Arc::clone(&writer),
        events.clone(),
        Arc::clone(&state_machine),
        term_hooks,
        Arc::clone(&human_input),
        native_transport.codex_delivery(),
    )?;
    drop(adoption_guard);
    #[cfg(target_os = "linux")]
    if record.roster_hidden == Some(true) && !entered_managed_scope {
        let _ = enter_exec_session_scope(&record, child_pid, None);
    }
    let _child_startup = child_startup.release()?;
    laps.lap("control_and_release");
    if handshake {
        crate::note!(
            "wrapper startup phases session={} steps={}",
            session_id,
            laps.steps()
        );
    }
    drop(laps);
    // a successful spawn reply must name a published actor, transcript and control socket; phase notes keep slow setup visible before this handshake.
    crate::diag::session_ready(&session_id, &scope_name, handshake);
    crate::note!("phase ready");
    let launch_account = record
        .launch_account
        .as_ref()
        .and_then(crate::accounts::launch_account_banner_label);
    crate::diag::print_session_banner(&record.id, launch_account.as_deref());

    install_resize_forwarder(Arc::clone(&negotiator))?;

    // the activity decoder runs alongside the PTY, consuming the same decoded stream as the state machine and emitting typed `activity.*` rows into events.jsonl. for native-API harnesses (codex, claude) the PTY-side decoder is a no-op.
    let activity_decoder = ActivityDecoder::new(
        harness,
        ActivitySink::with_state_machine(events.clone(), Arc::clone(&state_machine)),
    );

    let raw_mode = RawMode::enter_if_terminal()?;
    // headless only: an attached human terminal answers capability probes itself, and a second answer would land in the child as typed input. replies bypass human_input.observe() as machine traffic, and the responder stays silent while a raw client is attached (see has_raw_client): launch-time gating misses a later viewer.
    let query_writer = (!raw_mode.enabled).then(|| Arc::clone(&writer));
    let output = spawn_output_proxy(
        ChildOutput {
            master: Arc::clone(&master),
            capture: output_capture,
            stream_logs,
            first_byte_session: handshake.then(|| session_id.clone()),
        },
        wrapper_terminal,
        transcript.clone(),
        Arc::clone(&state_machine),
        activity_decoder,
        record.launch_account.clone(),
        query_writer,
    )?;
    if raw_mode.enabled {
        spawn_input_proxy(
            Arc::clone(&writer),
            terminal_close.clone(),
            Arc::clone(&human_input),
        );
    }
    // a terminal HUP/EOF enters the recoverable close window; explicit TERM shuts down immediately and never resurrects a stopped worker.
    let session_cleanup_complete = Arc::new(AtomicBool::new(false));
    let wrapper_sigterm = Arc::new(Mutex::new(None));
    install_shutdown_handlers(
        record.id.clone(),
        child_pid,
        raw_mode.enabled.then(|| terminal_close.clone()),
        Arc::clone(&session_cleanup_complete),
        Arc::clone(&wrapper_sigterm),
    )?;
    // backstop: if the child dies but main's `child.wait()` stays wedged, force-exit so the wrapper does not linger holding the PTY and log fds. `child_reaped` tells the watchdog the instant `wait()` returns: past that the child's pid is recycled and polling pid_is_live would keep resetting the death timer (wrappers wedged in finalize never exited), so once reaped the watchdog trusts the flag.
    let child_reaped = Arc::new(AtomicBool::new(false));
    install_wedge_watchdog(child_pid, Arc::clone(&child_reaped), record.id.clone());
    spawn_state_ticker(
        Arc::clone(&state_machine),
        record.clone(),
        Arc::clone(&writer),
        harness,
        !raw_mode.enabled || !matches!(harness, Harness::Shell | Harness::Other),
        human_input,
        terminal_close.clone(),
        native_transport.codex_delivery(),
    );

    // hold the leader unreaped until its session peers are signalled: a background watch gets its own process group and is adopted by launchd once the leader exits, so the group kill never names it, but its session id stays the leader pid while unreaped.
    #[cfg(unix)]
    let status = wait_child_reaping_session_peers(&mut *child, |exit_code| {
        if !harness.has_conversation_turns()
            && let Err(error) = crate::session::publish_command_wait_status(&record.id, exit_code)
        {
            crate::note!("could not publish wait status for {}: {error:#}", record.id);
        }
    })?;
    #[cfg(not(unix))]
    let status = child.wait().context("failed while waiting for child")?;
    // the child is reaped; only finalize (output drain, event flush, artifact sync, transport teardown) remains: tell the watchdog to stop trusting the recyclable pid and force-exit if a teardown step wedges.
    child_reaped.store(true, Ordering::Relaxed);
    let exit_code: i32 = status.exit_code().try_into().unwrap_or(1);
    let signal = status.signal().map(|s| s.to_string());

    if let Err(error) = crate::commands::wait::cancel_jobs_for_session(&record.id) {
        crate::note!(
            "could not cancel waits for {} on exit: {error:#}",
            record.id
        );
    }

    // a command's process-group member that drops TM_SESSION (a deploy script's canary) and outlasts the pty hangup is invisible to the env sweep below, so end the group as `tm window run` does; the reaped leader's pid stays reserved while any member holds it as a group id.
    #[cfg(unix)]
    end_process_group(child_pid);
    // then reap processes that left the group (a job control shell's jobs) whose environment proves this session owns them.
    shutdown_session_processes(&record.id);

    match output.join() {
        Ok(result) => result.context("failed while copying child output")?,
        Err(_) => anyhow::bail!("output proxy thread panicked"),
    }

    // publish the reaped code before any exit signal (mark_exited, SessionEnd, finalize) so completion always carries its code even if the wrapper dies mid-teardown; the repair path converges on this receipt. the log is final after the join, so a code-carrying reader drains every byte first. best effort: finalize stays authoritative.
    if let Err(error) = crate::session::publish_exit_code(&record.id, exit_code) {
        crate::note!("could not publish exit code for {}: {error:#}", record.id);
    }

    if let Some(execution) = execution {
        execution.finish(exit_code, signal.clone())?;
    }

    // the output proxy has joined, so the pty log is flushed. name a fast or silent death (a codex startup gate: self-update, trust, login; or any exit within seconds) so a coordinator sees why a worker vanished. headless only: an interactive user watched their own session. emit-only: never changes exit_code or control flow.
    let exit_reason = if record.headless && harness.has_conversation_turns() {
        classify_silent_exit(
            harness,
            &record.pty_log_path,
            &record.events_path,
            exit_code,
            record.started_at_ms,
            record.pty_attempt_start_offset,
        )
    } else {
        None
    };
    if let Some(reason) = &exit_reason {
        // plain eprintln (not `note!`) so it always surfaces in run.log, which the spawning coordinator reads.
        crate::tm_eprintln!("worker {} exited early: {reason}", record.id);
        session_guard.record.exit_reason = Some(reason.clone());
        session_guard.record.startup_failed = true;
    }
    if terminal_close.expired() {
        session_guard.record.startup_failed = false;
        session_guard.record.exit_reason = Some(format!(
            "terminal window closed and the session stayed idle for {}",
            terminal_close.grace_label()
        ));
    }

    let mut host_shutdown = false;
    if crate::events::read_termination_attribution(&record.events_path)
        .ok()
        .flatten()
        .is_none()
    {
        let (mut cause, mut detail) = match &signal {
            Some(sig) => (
                crate::events::ActionCause::ExternalSignal {
                    signal: sig.clone(),
                },
                serde_json::json!({ "signal": sig }),
            ),
            None => (
                crate::events::ActionCause::ProcessExit { exit_code },
                serde_json::json!({ "exit_code": exit_code }),
            ),
        };
        // a SIGTERM delivered to this wrapper, as the kernel reported it; separate from the agent's own exit status, which may have come independently.
        let mut actor = crate::events::ActionActor::external("process_exit", signal.clone());
        if let Some(sigterm) = wrapper_sigterm.lock().ok().and_then(|slot| slot.clone()) {
            host_shutdown = record.harness.has_conversation_turns()
                && crate::reboot_recovery::system_sigterm(&sigterm)
                && crate::session::restart_window_note(&record).is_some();
            actor = crate::events::ActionActor::external(
                format!(
                    "wrapper sender pid {} uid {}",
                    sigterm["sender_pid"], sigterm["sender_uid"]
                ),
                Some("SIGTERM".into()),
            );
            cause = crate::events::ActionCause::ExternalSignal {
                signal: "SIGTERM".into(),
            };
            detail["wrapper_sigterm"] = sigterm;
        }
        let detail = Some(detail);
        let _ = crate::events::record_action(
            &record.id,
            &record.scope,
            &record.events_path,
            crate::events::SessionActionKind::UnattributedEnd,
            actor,
            cause,
            detail,
        );
    }

    // retire the native endpoint before publishing exit: a respawn can reuse this id once the record is finalized.
    native_transport.shutdown();
    state_machine.mark_exited(exit_code);
    let _ = events.write(&Event::SessionEnd {
        ts_ms: now_ms(),
        exit_code,
    });

    drop(raw_mode);
    drop(artifact_sync_guard);

    // retire the target record as soon as its agent exits: descendant cleanup takes seconds and callers should not wait on it. keep the result and finish every cleanup step even if finalization fails.
    let finalize_result = session_guard.finalize(exit_code);

    // a same-id resume may replace this launch the moment the record finalizes or during the scans below: re-check before each id-attributed teardown step so the replacement keeps its simulators, browsers, tmp dirs, descendants, bundle and worktree attachment.
    let cleanup = if session_replaced_by_relaunch(&record) {
        Default::default()
    } else {
        // resource scans take seconds: publish the drained command's exit before reclaiming its resources.
        crate::session_resources::cleanup_session_resources(
            &record,
            &crate::session_resources::live_session_ids(),
        )
    };
    crate::session_resources::log_cleanup(&record, &cleanup);
    if cleanup.did_anything() {
        crate::note!(
            "session {} exit freed {} simulator(s), {} browser(s), {} tmp dir(s)",
            record.id,
            cleanup.sims_shutdown.len(),
            cleanup.browsers_killed.len(),
            cleanup.tmp_removed.len()
        );
    }
    session_cleanup_complete.store(true, Ordering::Release);

    // this session is ending (agent exited, terminal closed, wrapper signalled), so end every sub-agent it spawned, or a parent's children outlive it as orphans. explicit stop also cascades before signalling the parent; host shutdown leaves descendants intact for the next boot's recovery.
    if !host_shutdown && !session_replaced_by_relaunch(&record) {
        let parent_actor = crate::events::ActionActor::agent_session(&record.id);
        let reaped = crate::commands::control_verbs::stop_descendants_with_cause(
            &record.id,
            &parent_actor,
            Some("parent exited"),
        );
        if !reaped.is_empty() {
            crate::note!(
                "ended {} sub-agent(s) spawned by {}: {}",
                reaped.len(),
                record.id,
                reaped.join(", ")
            );
        }
    }

    // remove what bundle materialization created (roles.md §8) and release a managed worktree this session owned. when replaced, the new launch re-materialized those paths and re-attached `record.id`, which `release_on_exit` would otherwise strip.
    if !host_shutdown && !session_replaced_by_relaunch(&record) {
        bundle.cleanup();
        cleanup_managed_worktree(&record);
    }
    finalize_result?;

    // closing bookend to the startup badge, only for a human at an interactive TTY (as `print_session_banner`).
    crate::diag::print_session_exit_banner(&record.id);

    Ok(exit_code)
}

/// configures Antigravity's first-launch choices before a headless worker starts: the TUI otherwise opens a color-scheme picker and never reaches the composer where `tm run --prompt` delivers its brief. initialized profiles stay byte-for-byte unchanged.
fn prepare_agy_headless_settings(home_override: Option<&Path>) -> Result<()> {
    let home = home_override
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))
        .context("agy headless launch requires HOME to preconfigure first-run settings")?;
    let config_dir = home.join(".gemini/antigravity-cli");
    let onboarding_path = config_dir.join("cache/onboarding.json");
    if let Ok(bytes) = std::fs::read(&onboarding_path)
        && serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("onboardingComplete")
                    .and_then(|value| value.as_bool())
            })
            == Some(true)
    {
        return Ok(());
    }

    let settings_path = config_dir.join("settings.json");
    let mut settings = match std::fs::read(&settings_path) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
            .with_context(|| format!("parse agy settings at {}", settings_path.display()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => serde_json::json!({}),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read agy settings at {}", settings_path.display()));
        }
    };
    let object = settings.as_object_mut().with_context(|| {
        format!(
            "agy settings at {} must contain a JSON object",
            settings_path.display()
        )
    })?;
    let mut changed = false;
    if !object.contains_key("colorScheme") {
        object.insert(
            "colorScheme".to_string(),
            serde_json::Value::String("terminal".to_string()),
        );
        changed = true;
    }
    if !object.contains_key("altScreenMode") {
        object.insert(
            "altScreenMode".to_string(),
            serde_json::Value::String("default".to_string()),
        );
        changed = true;
    }
    if !changed {
        return Ok(());
    }

    std::fs::create_dir_all(&config_dir)
        .with_context(|| format!("create agy config directory {}", config_dir.display()))?;
    let bytes = serde_json::to_vec_pretty(&settings).context("serialize agy first-run settings")?;
    crate::paths::atomic_write_private(&settings_path, &bytes).with_context(|| {
        format!(
            "write agy first-run settings at {}",
            settings_path.display()
        )
    })
}

/// releases a managed worktree this session ran in and removes leftover reviewer sandbox settings; best effort. reviewer isolation is a managed worktree, so this is the one release path: a second force-remove would override the release rules (a dirty tree is snapshotted and kept).
/// pins an agent harness's own binary before it launches under the shimmed PATH: resolves bare argv[0] against the pre-shim base so the agent runs the binary its PATH always named while its tool shells see the pinned toolchain. raw commands (`tm exec`, `tm run -- <cmd>`) resolve through the shims, keeping a bare argv[0].
fn resolve_agent_argv0(
    harness: Harness,
    mut argv: Vec<std::ffi::OsString>,
    base: Option<&std::ffi::OsStr>,
    child_cwd: &Path,
) -> Vec<std::ffi::OsString> {
    if !matches!(harness, Harness::Shell | Harness::Other)
        && let Some(first) = argv.first_mut()
    {
        *first = crate::process_env::resolve_harness_argv0(first.as_os_str(), base, child_cwd);
    }
    argv
}

/// whether a same-id replacement already owns `record`'s id (the live record carries a different launch receipt); reads without repairing, so a fresh replacement that has not bound its socket is never archived by asking.
fn session_replaced_by_relaunch(record: &crate::session::SessionRecord) -> bool {
    let Some(receipt) = record.launch_receipt.as_ref() else {
        return false;
    };
    crate::session::load_record_readonly(&record.id)
        .ok()
        .and_then(|current| current.launch_receipt)
        .is_some_and(|current| current != *receipt)
}

fn cleanup_managed_worktree(record: &crate::session::SessionRecord) {
    let cwd = std::env::var("TM_MANAGED_WORKTREE_PATH")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| record.cwd.clone());
    if let Err(error) = crate::worktree_lifecycle::on_session_exit(&record.id, Path::new(&cwd)) {
        crate::note!("could not release managed worktree {cwd}: {error:#}");
    }
    cleanup_review_settings();
}

fn cleanup_review_settings() {
    let Ok(settings) = std::env::var("TM_REVIEW_SETTINGS") else {
        return;
    };
    let settings = std::path::PathBuf::from(settings);
    let expected_settings_dir = crate::paths::state_dir()
        .ok()
        .map(|dir| dir.join("review-sandboxes"));
    if settings.parent() == expected_settings_dir.as_deref() {
        let _ = std::fs::remove_file(settings);
    }
}

pub(crate) fn detect_auth_or_startup_failure(
    harness: Harness,
    text: &str,
    typed: &[Vec<char>],
) -> Option<String> {
    let text = strip_typed(text, typed);
    for line in text.lines().rev().take(32) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if crate::harness_filter::is_usage_limit_banner(trimmed) {
            return Some(trimmed.to_string());
        }
        let lower = trimmed
            .trim_start_matches(['■', '●', '▪', '•', '⏺'])
            .trim_start()
            .to_ascii_lowercase();
        const AUTH_LEADS: &[&str] = &[
            "access token could not be refreshed",
            "your access token could not be refreshed",
            "please sign in again",
            "please log out and sign in again",
            "please run /login",
            "not logged in",
            // agy's splash always says "You are currently not signed in" while it loads the stored token, so that line is no signal; a missing token is refused before launch by the sign-in check and a dead one ends here.
            "no authentication methods available",
            "sign in to",
            "api error: 401",
            "invalid authentication credentials",
            "authentication failed",
            "unauthorized",
        ];
        // first-run onboarding opens a picker instead of the composer and the prompt's Enter answers it (agy's "Choose your color scheme", claude's "Choose the text style..." then "Select login method", where Enter opened a browser sign-in). claude draws these with cursor moves in place of spaces, so leads match with whitespace removed; leads are per-harness adapter data (agy draws "Select login method" in its sign-in spinner and never needs it answered). resumed tool history is new pty output too: only a message lead after its status decoration identifies a current auth banner.
        let auth_message = lower
            .strip_prefix("error:")
            .map(str::trim_start)
            .unwrap_or(&lower);
        if AUTH_LEADS.iter().any(|lead| auth_message.starts_with(lead)) {
            return Some(trimmed.to_string());
        }
        let squeezed: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
        if harness
            .onboarding_leads()
            .iter()
            .any(|lead| squeezed.contains(&lead.replace(' ', "")))
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// what tm typed into a session, split into the sentences [`strip_typed`] cuts from the screen: a brief saying "not logged in" echoes when pasted and, read as the harness talking, would stop a healthy worker.
pub(crate) fn typed_segments(events_path: &std::path::Path) -> Vec<Vec<char>> {
    typed_segments_from_events(&crate::events::read_all(events_path).unwrap_or_default())
}

pub(crate) fn typed_segments_from_events(events: &[crate::events::Event]) -> Vec<Vec<char>> {
    let mut segments = Vec::new();
    for event in events {
        if let crate::events::Event::Send { text, .. } = event {
            segments.extend(
                text.split(['\n', '.', '!', '?'])
                    .map(|segment| {
                        segment
                            .chars()
                            .filter(|c| !c.is_whitespace())
                            .map(|c| c.to_ascii_lowercase())
                            .collect::<Vec<_>>()
                    })
                    .filter(|segment| segment.len() >= 8),
            );
        }
    }
    segments
}

/// `text` without the stretches that echo typed text; the harness rewraps a pasted prompt, so matching ignores whitespace and case.
/// the longest typed sentence, the sentence typed beside it, and whether that neighbor follows. `None` for a single sentence.
fn longest_with_neighbor(typed: &[Vec<char>]) -> Option<(&Vec<char>, &Vec<char>, bool)> {
    let (at, longest) = typed.iter().enumerate().max_by_key(|(_, s)| s.len())?;
    match (
        typed.get(at + 1),
        at.checked_sub(1).and_then(|i| typed.get(i)),
    ) {
        (Some(next), _) => Some((longest, next, true)),
        (None, Some(previous)) => Some((longest, previous, false)),
        (None, None) => None,
    }
}

fn occurrences(visible: &[(usize, char)], segment: &[char]) -> usize {
    let (mut at, mut found) = (0, 0);
    while at + segment.len() <= visible.len() {
        if visible[at..at + segment.len()]
            .iter()
            .map(|(_, c)| *c)
            .eq(segment.iter().copied())
        {
            found += 1;
            at += segment.len();
        } else {
            at += 1;
        }
    }
    found
}

fn strip_typed(text: &str, typed: &[Vec<char>]) -> String {
    if typed.is_empty() {
        return text.to_string();
    }
    let visible: Vec<(usize, char)> = text
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .map(|(at, c)| (at, c.to_ascii_lowercase()))
        .collect();
    let mut cut = vec![false; visible.len()];
    // each typed segment echoes once per copy of the prompt the harness draws, so only that many matches are cut, earliest first; the rest is the harness talking (a brief quoting "Not logged in, please run /login" must not hide the real banner).
    let mut times_typed: std::collections::HashMap<&[char], usize> =
        std::collections::HashMap::new();
    for segment in typed {
        *times_typed.entry(segment.as_slice()).or_default() += 1;
    }
    // muse draws a submitted prompt twice; a copy is the longest sentence joined to the sentence typed next to it, while a lone banner has no neighbor, so a brief that is only a quoted banner counts one copy.
    let copies = longest_with_neighbor(typed)
        .map(|(longest, neighbor, after)| {
            let (first, second) = if after {
                (longest, neighbor)
            } else {
                (neighbor, longest)
            };
            let found: usize = [None, Some('.'), Some('!'), Some('?')]
                .into_iter()
                .map(|separator| {
                    let joined: Vec<char> = first
                        .iter()
                        .copied()
                        .chain(separator)
                        .chain(second.iter().copied())
                        .collect();
                    occurrences(&visible, &joined)
                })
                .sum();
            found.div_ceil(times_typed[longest.as_slice()]).max(1)
        })
        .unwrap_or(1);
    for (segment, typed_count) in times_typed {
        let mut remaining = typed_count * copies;
        let mut at = 0;
        while remaining > 0 && at + segment.len() <= visible.len() {
            if visible[at..at + segment.len()]
                .iter()
                .map(|(_, c)| *c)
                .eq(segment.iter().copied())
            {
                cut[at..at + segment.len()]
                    .iter_mut()
                    .for_each(|c| *c = true);
                at += segment.len();
                remaining -= 1;
            } else {
                at += 1;
            }
        }
    }
    let dropped: std::collections::HashSet<usize> = visible
        .iter()
        .zip(&cut)
        .filter(|(_, cut)| **cut)
        .map(|((at, _), _)| *at)
        .collect();
    text.char_indices()
        .filter(|(at, _)| !dropped.contains(at))
        .map(|(_, c)| c)
        .collect()
}

/// whether this attempt's PTY tail shows a turn running; attempt-scoped like the auth scan. only agy reports one: `Generating...` appears the moment a submitted prompt starts, before the first session-log step row on a cold start.
/// whether the harness drew its turn-started marker at or after `since` (a logical pty offset); a submission passes the head captured before writing, so an earlier turn's marker never confirms a paste that parked.
pub(crate) fn attempt_shows_turn_started(record: &session::SessionRecord, since: u64) -> bool {
    let tail = read_attempt_pty_tail_stripped(
        &record.pty_log_path,
        record.pty_attempt_start_offset.max(since),
        16 * 1024,
    );
    record.harness.shows_turn_started(&tail)
}

/// how much of a dying PTY line the silent-exit reason keeps: a TUI line can hold kilobytes of banner art, so the reason keeps the end, where the prompt or error lands.
const EXIT_SNIPPET_MAX_CHARS: usize = 500;

/// the logical head of a session's pty log, for [`attempt_shows_turn_started`].
pub(crate) fn pty_log_head(record: &session::SessionRecord) -> u64 {
    crate::transcript::logical_bounds(&record.pty_log_path)
        .map(|(_, head)| head)
        .unwrap_or(0)
}

/// names why a worker died fast or without doing work, from the tail of its pty log. a detached codex worker hitting an interactive startup gate (self-update, workspace-trust or login prompt) exits 0 with an empty run log, which reads as "the machine is broken". emit-only: never changes the exit path. `None` for a normal exit (over a minute, or a fast exit with no recognizable gate signature).
pub(crate) fn classify_silent_exit(
    harness: Harness,
    pty_log: &std::path::Path,
    events_path: &std::path::Path,
    exit_code: i32,
    started_at_ms: u64,
    attempt_start: u64,
) -> Option<String> {
    if !harness.has_conversation_turns() {
        return None;
    }
    let tail = read_attempt_pty_tail_stripped(pty_log, attempt_start, 16 * 1024);
    if let Some(auth_or_startup) =
        detect_auth_or_startup_failure(harness, &tail, &typed_segments(events_path))
    {
        return Some(format!(
            "{} worker failed auth or startup gate: {}",
            harness.as_str(),
            crate::redaction::redact(&auth_or_startup)
        ));
    }
    let ran_ms = now_ms().saturating_sub(started_at_ms);
    if ran_ms > 60_000 {
        return None;
    }
    if harness == Harness::Codex {
        if tail.contains("Update available") || tail.contains("Please restart Codex") {
            return Some(format!(
                "codex hit its interactive self-update gate on startup and exited (code {exit_code}) \
                 without running the task; the update is now applied, so re-spawn. headless workers \
                 now pass `-c check_for_update_on_startup=false` to skip this gate."
            ));
        }
        if tail.contains("Do you trust") || tail.contains("trust this folder") {
            return Some(format!(
                "codex exited (code {exit_code}) at the workspace-trust prompt — its cwd was not \
                 pre-trusted in ~/.codex/config.toml."
            ));
        }
        let lower = tail.to_lowercase();
        if lower.contains("sign in")
            || lower.contains("not logged in")
            || lower.contains("please login")
        {
            return Some(format!(
                "codex exited (code {exit_code}) needing login/auth — no valid credentials for this \
                 codex home."
            ));
        }
    }
    // classify only unexpected fast exits that failed (non-zero): an agent finishing in under 60s with exit 0 is a healthy success.
    // a full-screen TUI's last painted line is usually banner art (codex braille, box drawing), so prefer the last line with actual text.
    if exit_code != 0 && ran_ms < 60_000 {
        let snippet = tail
            .lines()
            .rev()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .find(|line| line.chars().any(|c| c.is_alphanumeric()))
            .or_else(|| {
                tail.lines()
                    .rev()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
            })
            .map(crate::redaction::redact)
            .map(|line| {
                let len = line.chars().count();
                if len > EXIT_SNIPPET_MAX_CHARS {
                    format!(
                        "…{}",
                        line.chars()
                            .skip(len - EXIT_SNIPPET_MAX_CHARS)
                            .collect::<String>()
                    )
                } else {
                    line
                }
            })
            .unwrap_or_default();
        if !snippet.is_empty() {
            return Some(format!(
                "{} worker exited in {}s (code {exit_code}) with no work — pty tail: {}",
                harness.as_str(),
                ran_ms / 1000,
                snippet
            ));
        }
        return Some(format!(
            "{} worker exited in {}s (code {exit_code}) with no work — likely an interactive startup \
             gate; inspect its pty log.",
            harness.as_str(),
            ran_ms / 1000
        ));
    }
    None
}

/// reads up to the last `max_bytes` of the pty bytes written by the current attempt (from `attempt_start`), drops NULs and strips ANSI so marker matching in [`classify_silent_exit`] sees plain text; an unreadable log yields an empty string.
/// the anchor matters when a session id is relaunched onto its old log: the plain tail would show the previous attempt's dying words (a `Not logged in` screen from hours ago) and classify every fresh attempt as failed before it painted a byte.
pub(crate) fn read_attempt_pty_tail_stripped(
    path: &std::path::Path,
    attempt_start: u64,
    max_bytes: usize,
) -> String {
    let Ok((retained_start, head)) = crate::transcript::logical_bounds(path) else {
        return String::new();
    };
    let start = head
        .saturating_sub(max_bytes as u64)
        .max(retained_start)
        .max(attempt_start);
    let Ok(range) = crate::transcript::read_logical_range(path, start, head) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&range.bytes).replace('\u{0}', "");
    crate::ansi::strip(&text)
}

struct DirectRunAccountLaunch {
    env: std::collections::BTreeMap<String, String>,
    metadata: Option<crate::accounts::LaunchAccountMetadata>,
}

fn resolved_run_account_environment() -> DirectRunAccountLaunch {
    let env = session::PROVIDER_ENV_KEYS
        .iter()
        .filter_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.is_empty())
                .map(|value| ((*key).to_string(), value))
        })
        .collect();
    DirectRunAccountLaunch {
        env,
        metadata: crate::accounts::metadata_from_env(),
    }
}

/// the live native activity transport for a session, if the harness has one: kept alive by `tm _session` for the session and torn down on exit. pi / shell / other harnesses use the PTY parser and carry [`NativeTransport::None`].
enum NativeTransport {
    None,
    /// codex: app-server relay for live deltas plus the session JSONL tailer (`codex_transport.rs`).
    Codex {
        relay: CodexAppServer,
        log: CodexSessionLogTransport,
    },
    /// claude: hook bridge plus a temp `--settings` file to clean up (`claude_transport.rs`).
    Claude {
        bridge: Box<HookBridge>,
        session_id: String,
    },
    /// isolated claude api worker whose safe mode disables hooks; its pinned transcript is the native activity source.
    ClaudeTranscript(ClaudeTranscriptTransport),
    /// opencode — injected local plugin + capture JSONL tailer.
    OpenCode(OpenCodeTransport),
    /// grok TUI — tails `updates.jsonl` and drops a project-local policy
    /// guard hook. Configured ACP sessions do not use this path.
    Grok {
        log: GrokSessionLogTransport,
        guard: Option<crate::activity::GrokTuiGuard>,
    },
    /// agy TUI — tails the conversation sqlite selected by the workspace hook.
    Agy(AgySessionLogTransport),
    /// muse — pre-tool policy hook + optional session log watcher and
    /// submit-hook mail bridge.
    Muse {
        watcher: Option<MuseSessionLogTransport>,
        mail_bridge: Option<MuseMailBridge>,
        session_id: String,
    },
    /// pi — a dropped policy guard extension (no activity transport; the PTY
    /// parser handles pi's lens). Cleaned up on exit.
    Pi(crate::activity::PiGuard),
}

impl NativeTransport {
    fn none() -> Self {
        NativeTransport::None
    }

    fn codex_delivery(&self) -> Option<CodexDeliveryControl> {
        match self {
            NativeTransport::Codex { relay, .. } => Some(relay.delivery_control()),
            _ => None,
        }
    }

    fn captures_user_messages(&self) -> bool {
        match self {
            NativeTransport::Codex { .. }
            | NativeTransport::Claude { .. }
            | NativeTransport::ClaudeTranscript(_)
            | NativeTransport::OpenCode(_)
            | NativeTransport::Grok { .. }
            | NativeTransport::Agy(_) => true,
            NativeTransport::Muse { watcher, .. } => watcher.is_some(),
            NativeTransport::Pi(_) | NativeTransport::None => false,
        }
    }

    fn shutdown(self) {
        match self {
            NativeTransport::None => {}
            NativeTransport::Codex { relay, log } => {
                relay.shutdown();
                log.shutdown();
            }
            NativeTransport::Claude { bridge, session_id } => {
                bridge.cleanup();
                crate::activity::cleanup_hook_settings(&session_id);
            }
            NativeTransport::ClaudeTranscript(transport) => transport.shutdown(),
            NativeTransport::OpenCode(transport) => transport.shutdown(),
            NativeTransport::Grok { log, guard } => {
                log.shutdown();
                if let Some(guard) = guard {
                    guard.shutdown();
                }
            }
            NativeTransport::Agy(log) => log.shutdown(),
            NativeTransport::Muse {
                watcher,
                mail_bridge,
                session_id,
            } => {
                if let Some(watcher) = watcher {
                    watcher.shutdown();
                }
                if let Some(bridge) = mail_bridge {
                    bridge.cleanup();
                }
                crate::activity::cleanup_muse_hook_settings(&session_id);
            }
            NativeTransport::Pi(guard) => guard.shutdown(),
        }
    }
}

struct NativeLaunch {
    argv: Vec<std::ffi::OsString>,
    env: Vec<(String, std::ffi::OsString)>,
}

impl NativeLaunch {
    fn argv(argv: Vec<std::ffi::OsString>) -> Self {
        Self {
            argv,
            env: Vec::new(),
        }
    }
}

/// wires the native activity transport for `harness` and returns the argv to launch.
/// - codex: routes the unchanged TUI through the app-server relay for live deltas and tails the session JSONL.
/// - claude: starts the hook bridge and injects `--settings <json>` as a top-level option, merged with the user's hooks.
/// - opencode: writes a temp local plugin, merges it into the launch's `OPENCODE_CONFIG_CONTENT` (model preserved) and tails its JSONL capture; the merged value replaces the raw one at spawn.
/// - grok: tails `updates.jsonl` for interactive TUI wrappers and drops a project-local policy guard hook; configured ACP sessions never reach here.
/// - agy: tails the conversation sqlite for interactive TUI wrappers and drops a workspace mail plugin registering the held-mail hook; print mode is not launched here.
/// - pi / shell / other: no native transport; the PTY parser handles activity and the command is unchanged.
///
/// a transport that fails to start is a hard error, with no degraded fallback lens (`r3-api-spike.md`).
#[allow(clippy::too_many_arguments)]
fn setup_native_transport(
    harness: Harness,
    session_id: &str,
    scope_name: &str,
    command: &[std::ffi::OsString],
    shell_hook: Option<&std::path::Path>,
    child_cwd: &std::path::Path,
    provider_env: &std::collections::BTreeMap<String, String>,
    authorization_env: &[(String, std::ffi::OsString)],
    capture_provider_raw: bool,
    sink: ActivitySink,
    transport: &mut NativeTransport,
    downgrade_witness: Arc<AtomicU64>,
) -> Result<NativeLaunch> {
    use std::ffi::OsString;
    match harness {
        Harness::Codex => {
            // policy runs pre-exec as codex's own synchronous PreToolUse hook (roles.md §4); injected before the interactive / non-interactive split so `codex exec` is gated too.
            let exe = crate::paths::running_binary()
                .context("failed to resolve the Team Machine binary for the codex policy hook")?;
            if !command_supports_codex_remote(command) {
                crate::note!("codex app-server relay skipped for non-interactive subcommand");
                return Ok(NativeLaunch::argv(codex_argv_with_policy_hook(
                    command, &exe, shell_hook,
                )));
            }
            let resumed_thread = codex_resumed_thread(command, provider_env);
            if let Some((_, metadata)) = &resumed_thread
                && metadata.history_mode.as_deref() == Some("paginated")
            {
                crate::external_codex::migrate_paginated_history_to_legacy(&metadata.path)
                    .context("failed to migrate paginated Codex history for resume")?;
                crate::note!("codex paginated history migrated to resumable legacy storage");
            }
            let (command, backend_command) = codex_resume_permission_flags_as_config(command);
            let command = command.as_slice();
            let (app_server_config_args, app_server_permission_profile) =
                codex_app_server_config(&backend_command, &exe, shell_hook);
            let dynamic_tools = std::env::var_os(crate::activity::MODEL_API_DYNAMIC_TOOLS_ENV)
                .filter(|value| !value.is_empty())
                .map(|value| {
                    serde_json::from_str::<Vec<serde_json::Value>>(&value.to_string_lossy())
                        .context("parse model-api Codex dynamic tools")
                })
                .transpose()?
                .unwrap_or_default();
            let has_model_api_tools = !dynamic_tools.is_empty();
            let model_api_tools = crate::activity::model_api_tool_names(&dynamic_tools);
            let relay = CodexAppServer::start(
                session_id,
                child_cwd,
                provider_env,
                authorization_env,
                app_server_config_args,
                app_server_permission_profile,
                dynamic_tools,
                Some(sink.clone()),
            )
            .context("failed to start the codex app-server relay")?;
            let native_session_id = relay.native_session_id();
            // a resumed thread's rollout already holds its history: tailing from the start would restamp old rows as new activity and fool the first-prompt confirmation.
            let watcher = if let Some((native_session_id, metadata)) = resumed_thread {
                CodexSessionLogTransport::start_resume(
                    session_id,
                    native_session_id,
                    metadata.path,
                    sink,
                    downgrade_witness,
                    has_model_api_tools,
                    model_api_tools.clone(),
                )
                .context("failed to start the resumed codex session-log watcher")?
            } else {
                CodexSessionLogTransport::start(
                    session_id,
                    provider_env,
                    native_session_id,
                    sink,
                    downgrade_witness,
                    has_model_api_tools,
                    model_api_tools,
                )
                .context("failed to start the codex session-log watcher")?
            };
            // `codex --remote` is only the TUI client; the app-server above executes tools, so only it receives the policy hook (giving it to the TUI stops codex on a hook-trust dialog).
            let mut argv = command.to_vec();
            argv.push(OsString::from("--remote"));
            argv.push(OsString::from(relay.remote_url()));
            crate::note!("codex activity via app-server relay {}", relay.remote_url());
            *transport = NativeTransport::Codex {
                relay,
                log: watcher,
            };
            Ok(NativeLaunch::argv(argv))
        }
        Harness::Claude => {
            if !command_supports_claude_settings(command) {
                crate::note!("claude hook bridge skipped for non-claude command");
                return Ok(NativeLaunch::argv(command.to_vec()));
            }
            if let Some(transcript_session_id) = std::env::var_os("TM_CLAUDE_TRANSCRIPT_SESSION_ID")
                .filter(|value| !value.is_empty())
            {
                let config_dir = provider_env
                    .get("CLAUDE_CONFIG_DIR")
                    .map(std::path::PathBuf::from)
                    .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from))
                    .context("isolated claude transcript capture requires CLAUDE_CONFIG_DIR")?;
                let transcript = ClaudeTranscriptTransport::start(
                    session_id,
                    &config_dir,
                    transcript_session_id.to_string_lossy().as_ref(),
                    sink,
                )
                .context("failed to start isolated claude transcript capture")?;
                crate::note!("claude activity via pinned transcript");
                *transport = NativeTransport::ClaudeTranscript(transcript);
                return Ok(NativeLaunch::argv(command.to_vec()));
            }
            let exe = crate::paths::running_binary()
                .context("failed to resolve the Team Machine binary for the claude hook bridge")?;
            let bridge = HookBridge::start(session_id, child_cwd, sink)
                .context("failed to start the claude hook bridge")?;
            let settings_path =
                crate::activity::write_hook_settings_file(&exe, session_id, shell_hook)
                    .context("failed to write the claude hook settings file")?;
            let argv = claude_argv_with_settings(command, OsString::from(settings_path));
            crate::note!("claude activity via hook bridge");
            *transport = NativeTransport::Claude {
                bridge: Box::new(bridge),
                session_id: session_id.to_string(),
            };
            Ok(NativeLaunch::argv(argv))
        }
        Harness::OpenCode => {
            let base_config = provider_env
                .get("OPENCODE_CONFIG_CONTENT")
                .map(String::as_str);
            let (transport_handle, env) =
                OpenCodeTransport::start(session_id, scope_name, base_config, sink)
                    .context("failed to start the opencode plugin capture")?;
            crate::note!("opencode activity via injected capture plugin");
            *transport = NativeTransport::OpenCode(transport_handle);
            Ok(NativeLaunch {
                argv: command.to_vec(),
                env,
            })
        }
        Harness::Grok => {
            if !crate::activity::command_supports_grok_session_log(command) {
                crate::note!("grok session-log tailer skipped for non-session command");
                return Ok(NativeLaunch::argv(command.to_vec()));
            }
            let watcher =
                GrokSessionLogTransport::start(session_id, child_cwd, provider_env, command, sink)
                    .context("failed to start the grok session-log watcher")?;
            crate::note!("grok activity via updates.jsonl");
            // the TUI runs tools itself, so it gets the policy guard as a project-local hook (roles.md §4), as pi does: a guard that can't install is a warning, and an untrusted folder skips project hooks silently (fail-open).
            let tui_guard = match crate::activity::GrokTuiGuard::install(session_id, child_cwd) {
                Ok(guard) => {
                    crate::note!("grok policy guard installed");
                    Some(guard)
                }
                Err(error) => {
                    crate::tm_eprintln!("grok policy guard not installed: {error:#}");
                    None
                }
            };
            *transport = NativeTransport::Grok {
                log: watcher,
                guard: tui_guard,
            };
            Ok(NativeLaunch::argv(command.to_vec()))
        }
        Harness::Pi => {
            // pi has no activity transport (the PTY parser handles its lens) but is block-capable: drop the policy guard extension (roles.md §4); a guard that can't install is a warning, not fatal (fail-open).
            match crate::activity::PiGuard::install(child_cwd) {
                Ok(guard) => {
                    crate::note!("pi policy guard installed");
                    *transport = NativeTransport::Pi(guard);
                }
                Err(e) => crate::tm_eprintln!("pi policy guard not installed: {e:#}"),
            }
            Ok(NativeLaunch::argv(maybe_add_pi_session_dir_args(
                command,
                scope_name,
                session_id,
                capture_provider_raw,
            )?))
        }
        Harness::Agy => {
            if !crate::activity::command_supports_agy_session_log(command) {
                crate::note!("agy session-log tailer skipped for non-session command");
                return Ok(NativeLaunch::argv(command.to_vec()));
            }
            crate::activity::install_agy_session_hooks(child_cwd)
                .context("failed to install the agy conversation hook")?;
            // the shell hook rides a second workspace plugin whose firings read the hook path agy's children inherit; a session bound to an execution target must not quietly run its shell here.
            let mut launch = NativeLaunch::argv(command.to_vec());
            if let Some(hook) = shell_hook {
                launch
                    .env
                    .push(crate::activity::agy_shell_env(child_cwd, hook)?);
            }
            let watcher =
                AgySessionLogTransport::start(session_id, scope_name, provider_env, command, sink)
                    .context("failed to start the agy session-log watcher")?;
            crate::note!("agy activity via conversation sqlite");
            *transport = NativeTransport::Agy(watcher);
            Ok(launch)
        }
        Harness::Muse => {
            let mut launch = NativeLaunch::argv(command.to_vec());
            // one-shot commands (`exec`) are probe runs never tailed, so only interactive sessions get the mail hook and bridge; the rest keep the policy hook alone and never claim held mail.
            let mailable = crate::activity::command_supports_muse_session_log(command);
            if crate::activity::command_supports_muse_policy_hook(command) {
                let exe = crate::paths::running_binary().context(
                    "failed to resolve the Team Machine binary for the muse policy hook",
                )?;
                let argv: Vec<String> = command
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect();
                let model = crate::launch_plan::model_from_command(&argv);
                match crate::activity::write_muse_hook_settings(
                    &exe,
                    session_id,
                    provider_env,
                    model.as_deref(),
                    mailable.then_some(session_id),
                ) {
                    Ok(config_dir) => {
                        launch
                            .env
                            .push(("XDG_CONFIG_HOME".to_string(), config_dir.into_os_string()));
                    }
                    Err(error) => {
                        crate::note!("failed to configure muse policy hook: {error:#}");
                    }
                }
            }
            let watcher = if mailable {
                match MuseSessionLogTransport::start(
                    session_id,
                    child_cwd,
                    provider_env,
                    command,
                    sink,
                ) {
                    Ok(watcher) => {
                        crate::note!("muse activity via session.jsonl");
                        Some(watcher)
                    }
                    Err(error) => {
                        crate::note!("failed to start the muse session-log watcher: {error:#}");
                        None
                    }
                }
            } else {
                crate::note!("muse session-log tailer skipped for non-session command");
                None
            };
            let mail_bridge = if mailable {
                match MuseMailBridge::start(session_id, child_cwd, provider_env) {
                    Ok(bridge) => {
                        crate::note!("muse mail via UserPromptSubmit hook");
                        Some(bridge)
                    }
                    Err(error) => {
                        crate::note!("failed to start the muse mail bridge: {error:#}");
                        None
                    }
                }
            } else {
                None
            };
            *transport = NativeTransport::Muse {
                watcher,
                mail_bridge,
                session_id: session_id.to_string(),
            };
            Ok(launch)
        }
        Harness::Fx => bail!("fx must run through the embedded session engine"),
        Harness::Shell | Harness::Other => Ok(NativeLaunch::argv(command.to_vec())),
    }
}

/// resolves the final launch: configured runners already encode every product choice, so this layer only keeps the shell-wrapper recursion guard and the headless Codex protocol guard.
fn finalize_launch(harness: Harness, launch: NativeLaunch, headless: bool) -> NativeLaunch {
    finalize_launch_inner(harness, launch, headless, |key| {
        std::env::var_os(key).is_some()
    })
}

/// pure core of [`finalize_launch`] (env read hoisted for unit tests): applies the resolved command override, then protocol-only arguments that do not select model, effort, approval or sandbox policy.
fn finalize_launch_inner(
    harness: Harness,
    launch: NativeLaunch,
    headless: bool,
    ambient_has: impl Fn(&str) -> bool,
) -> NativeLaunch {
    let mut launch = apply_headless_protocol_options(harness, launch, headless);
    // pass the sentinel to every child whose argv can resolve a harness name through the setup-shell PATH shim: the override runs an interactive shell that re-adds the shim dir, so `codex resume <id>` re-entered `tm _session` and the second PTY layer appended a second `--remote`, which codex rejects.
    // a shell session is excluded: its child is the user's shell, and an agent started inside it must still be wrapped into its own tracked session.
    if !matches!(harness, Harness::Shell | Harness::Other) {
        launch.env.push((
            crate::headless_cli::NO_WRAP_ENV.to_string(),
            std::ffi::OsString::from("1"),
        ));
    }
    // agent-spawned sessions must never open an interactive editor on the user's desktop: GIT_EDITOR=true and GIT_MERGE_AUTOEDIT=no fail safe when no -m message was given.
    if !matches!(harness, Harness::Shell) {
        if !launch.env.iter().any(|(k, _)| k == "GIT_EDITOR") {
            launch
                .env
                .push(("GIT_EDITOR".to_string(), std::ffi::OsString::from("true")));
        }
        if !launch.env.iter().any(|(k, _)| k == "GIT_MERGE_AUTOEDIT") {
            launch.env.push((
                "GIT_MERGE_AUTOEDIT".to_string(),
                std::ffi::OsString::from("no"),
            ));
        }
    }
    // nobody pages through output in a headless session or an agent's tool shell (a headless `git diff` sat an hour at less's `:` prompt); a human's interactive shell keeps its pager and an explicit value always wins, including a runner's env.
    if headless || !matches!(harness, Harness::Shell) {
        for key in ["GIT_PAGER", "PAGER"] {
            if !launch.env.iter().any(|(k, _)| k == key) && !ambient_has(key) {
                launch
                    .env
                    .push((key.to_string(), std::ffi::OsString::from("cat")));
            }
        }
    }
    // every Muse run must use the file credential backend: the macOS keychain holds one Meta credential per user, so the default backend migrates a profile's token into that shared item and makes every profile the same account (see `accounts::muse_profile_env`). account-routed launches carry the pin; this closes the bare `_session --harness muse` path.
    if harness == Harness::Muse {
        launch
            .env
            .retain(|(key, _)| key != "TBH_CREDENTIAL_BACKEND");
        launch.env.push((
            "TBH_CREDENTIAL_BACKEND".to_string(),
            std::ffi::OsString::from("file"),
        ));
    }
    launch
}

fn apply_headless_protocol_options(
    harness: Harness,
    launch: NativeLaunch,
    headless: bool,
) -> NativeLaunch {
    let NativeLaunch { mut argv, env } = launch;
    if harness == Harness::Codex
        && headless
        && Harness::detect(&argv) == Harness::Codex
        && !argv.iter().any(|arg| {
            arg.to_string_lossy()
                .contains("check_for_update_on_startup")
        })
    {
        argv.splice(
            1..1,
            [
                std::ffi::OsString::from("-c"),
                std::ffi::OsString::from("check_for_update_on_startup=false"),
            ],
        );
    }
    NativeLaunch { argv, env }
}

/// appends launch-plan env to the child env, except keys the native transport rewrote (opencode's config with the capture plugin) which the raw launch value must not clobber; finalize defaults like `GIT_EDITOR` still lose to an explicit launch value.
fn append_account_env(
    launch_env: &mut Vec<(String, std::ffi::OsString)>,
    transport_keys: &[String],
    account_env: &std::collections::BTreeMap<String, String>,
) {
    for (key, value) in account_env {
        if transport_keys.iter().any(|existing| existing == key) {
            continue;
        }
        launch_env.push((key.clone(), std::ffi::OsString::from(value)));
    }
}

fn validate_claude_provider_env(harness: Harness) -> Result<()> {
    if harness != Harness::Claude {
        return Ok(());
    }
    let Ok(base_url) = std::env::var("ANTHROPIC_BASE_URL") else {
        return Ok(());
    };
    if base_url.trim().is_empty() || session::is_anthropic_base_url(&base_url) {
        return Ok(());
    }

    if std::env::var_os(crate::commands::spawn::EXPLICIT_PROVIDER_ENV_MARKER).is_some() {
        crate::tm_eprintln!(
            "warning: launching claude with explicit non-Anthropic ANTHROPIC_BASE_URL={base_url}; session record will capture provider_env"
        );
        return Ok(());
    }

    // non-Anthropic provider env reached us without the explicit marker, a leak from a stale parent (an old daemon whose `spawn` predates `apply_spawn_provider_env`): scrub it so claude launches on its OAuth account rather than refusing the spawn, which would stall every claude dispatch.
    crate::tm_eprintln!(
        "warning: scrubbing leaked non-Anthropic provider env from claude launch (ANTHROPIC_BASE_URL={base_url}); set EXPLICIT_PROVIDER_ENV_MARKER on the spawn to keep it"
    );
    // SAFETY: `tm _session` mutates env serially before the PTY child execs; tests serialize via `machine::ENV_LOCK`; only a fixed set of provider keys is removed.
    unsafe {
        for key in session::PROVIDER_ENV_KEYS {
            std::env::remove_var(key);
        }
    }
    Ok(())
}

pub(crate) fn supports_execution_shell_hook(command: &[String]) -> bool {
    match Harness::detect(command) {
        Harness::Claude => true,
        Harness::Codex => codex_policy_hook_index(
            &command
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        )
        .is_some(),
        // only a session command loads the workspace plugin carrying the hook
        Harness::Agy => crate::activity::command_supports_agy_session_log(
            &command
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        ),
        _ => false,
    }
}

fn command_supports_claude_settings(command: &[std::ffi::OsString]) -> bool {
    Harness::detect(command) == Harness::Claude
}

#[derive(Clone, Copy)]
enum CodexOptionKind {
    Flag,
    Value,
    VariadicValue,
    Exit,
}

fn codex_option_name(arg: &str) -> &str {
    if arg.starts_with("--")
        && let Some((name, _)) = arg.split_once('=')
    {
        return name;
    }
    let bytes = arg.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'-' && bytes[1] != b'-' && bytes[1].is_ascii() {
        return &arg[..2];
    }
    arg
}

fn codex_option_has_inline_value(arg: &str) -> bool {
    let bytes = arg.as_bytes();
    (arg.starts_with("--") && arg.contains('='))
        || (bytes.len() > 2 && bytes[0] == b'-' && bytes[1] != b'-' && bytes[1].is_ascii())
}

fn codex_sets_explicit_permissions(arg: &str) -> bool {
    matches!(
        codex_option_name(arg),
        "-a" | "--ask-for-approval"
            | "-s"
            | "--sandbox"
            | "--full-auto"
            | "--dangerously-bypass-approvals-and-sandbox"
            | "--yolo"
    )
}

fn codex_option_kind(arg: &str) -> Option<CodexOptionKind> {
    let name = codex_option_name(arg);
    if codex_sets_explicit_permissions(arg) {
        return Some(
            if matches!(name, "-a" | "--ask-for-approval" | "-s" | "--sandbox") {
                CodexOptionKind::Value
            } else {
                CodexOptionKind::Flag
            },
        );
    }
    match name {
        "-c"
        | "--config"
        | "--enable"
        | "--disable"
        | "-m"
        | "--model"
        | "--local-provider"
        | "-p"
        | "--profile"
        | "-C"
        | "--cd"
        | "--add-dir"
        | "--remote"
        | "--remote-auth-token-env" => Some(CodexOptionKind::Value),
        "-i" | "--image" => Some(CodexOptionKind::VariadicValue),
        "--strict-config"
        | "--oss"
        | "--dangerously-bypass-hook-trust"
        | "--search"
        | "--no-alt-screen" => Some(CodexOptionKind::Flag),
        "-h" | "--help" | "-V" | "--version" => Some(CodexOptionKind::Exit),
        _ => None,
    }
}

/// how long codex waits for one `_policy-check` verdict: the probe is a short local process (~8.5 ms), so this only bounds a pathological stall; codex treats a timeout as a failed hook and runs the tool, the fail-open contract of every hook surface.
const CODEX_POLICY_HOOK_TIMEOUT_SECS: i64 = tm_policy::hooks::PROVIDER_WATCHDOG_SECS as i64;

/// injects the policy gate into a codex argv as global options ahead of any subcommand, so the interactive TUI (through the app-server relay) and `codex exec` follow the same rules.
/// codex will not run a hook from session flags until its normalized hash is trusted: register the exact hash beside the hook in the same session config, which trusts only the injected hook and avoids the review prompt and the blanket `--dangerously-bypass-hook-trust` (which stopped suppressing the prompt for remote app-server launches in codex 0.148).
/// every wrapped codex session gets it, human or not. the gate is on the model's tool calls, never on what a human types in their own shell, and enforces the destructive rules (`git reset`, `git stash`, `git clean -f`, `git checkout .`, `rm -rf`, force-push, `pkill -f`): instruction alone was ignored by workers that had the ban in context.
/// these are codex CLI options, so a non-codex argv (a configured wrapper, a test double) is left alone, as `command_supports_codex_remote` checks the argv rather than the declared harness.
/// the registration must land in the config scope of the process that runs the tools, and codex has two: a subcommand's `-c` replaces the root's rather than merging (codex 0.147: `codex -c HOOK exec -c model_reasoning_effort=low <prompt>` never fires the hook). a relay launch registers globally, which `codex_app_server_config` forwards into the backend app-server executing tools; a subcommand launch registers after the subcommand.
fn codex_argv_with_policy_hook(
    command: &[std::ffi::OsString],
    exe: &std::path::Path,
    shell_hook: Option<&std::path::Path>,
) -> Vec<std::ffi::OsString> {
    if Harness::detect(command) != Harness::Codex {
        return command.to_vec();
    }
    let Some(hook_at) = codex_policy_hook_index(command) else {
        return command.to_vec();
    };
    let mut argv = Vec::with_capacity(command.len() + 2);
    argv.extend(command.first().cloned());
    argv.extend(command[1..hook_at].iter().cloned());
    argv.push(std::ffi::OsString::from("-c"));
    argv.push(std::ffi::OsString::from(codex_policy_hook_config(
        exe, shell_hook,
    )));
    argv.extend(command[hook_at..].iter().cloned());
    argv
}

/// codex subcommands that run a model agent locally: their tool calls are worth gating and their own `-c` scope counts. other subcommands (`login`, `mcp`, `doctor`, `completion`, ...) run no model tools and several reject these options.
const CODEX_AGENT_SUBCOMMANDS: &[&str] = &["exec", "e", "review"];

/// where to register the policy hook in a codex argv, or `None` when the launch runs no model tools.
fn codex_policy_hook_index(command: &[std::ffi::OsString]) -> Option<usize> {
    match codex_launch(command) {
        CodexLaunch::Interactive => Some(1),
        CodexLaunch::Subcommand(index) => {
            let name = command[index].to_string_lossy();
            CODEX_AGENT_SUBCOMMANDS
                .contains(&name.as_ref())
                .then_some(index + 1)
        }
        // never silently: an argv this walk cannot classify is the shape that would go ungated unnoticed.
        CodexLaunch::Unparsed => {
            crate::note!("codex policy hook skipped: could not classify the launch argv");
            None
        }
    }
}

/// the `-c` value registering the policy hook; carries no `matcher`, so every tool codex routes through the hook path reaches the policy, as in the claude settings shim.
fn codex_policy_hook_config(exe: &std::path::Path, shell_hook: Option<&std::path::Path>) -> String {
    let policy = format!(
        "{} _policy-check --codex-hook",
        crate::activity::shell_quote(exe.to_string_lossy().as_ref())
    );
    // the configured shell hook gets its own group after the policy group;
    // codex lets a deny from any group win over its rewrite.
    let commands =
        std::iter::once(policy).chain(shell_hook.map(crate::activity::shell_hook_command));
    let mut groups = Vec::new();
    let mut state = toml::Table::new();
    for (index, command) in commands.enumerate() {
        // codex hashes the normalized TOML hook identity after converting it to canonical JSON: optional fields disappear in TOML serialization and `async = false` remains as the default.
        let identity = serde_json::json!({
            "event_name": "pre_tool_use",
            "hooks": [{
                "async": false,
                "command": command.clone(),
                "timeout": CODEX_POLICY_HOOK_TIMEOUT_SECS,
                "type": "command",
            }],
        });
        let trusted_hash = format!(
            "sha256:{}",
            crate::crypto::sha256_hex(
                serde_json::to_vec(&identity).expect("codex hook identity is serializable")
            )
        );
        let mut handler = toml::Table::new();
        handler.insert("type".to_string(), "command".into());
        handler.insert("command".to_string(), command.into());
        handler.insert("timeout".to_string(), CODEX_POLICY_HOOK_TIMEOUT_SECS.into());
        let mut group = toml::Table::new();
        group.insert(
            "hooks".to_string(),
            toml::Value::Array(vec![handler.into()]),
        );
        groups.push(toml::Value::Table(group));
        let mut trusted = toml::Table::new();
        trusted.insert("trusted_hash".to_string(), trusted_hash.into());
        state.insert(
            format!("/<session-flags>/config.toml:pre_tool_use:{index}:0"),
            trusted.into(),
        );
    }
    let mut hooks = toml::Table::new();
    hooks.insert("PreToolUse".to_string(), toml::Value::Array(groups));
    hooks.insert("state".to_string(), state.into());
    format!("hooks={}", toml::Value::Table(hooks))
}

/// keeps the backend app-server on the same config layer as its remote TUI: `codex --remote` is only a client and Team Machine starts the app-server itself, so process-level config flags would otherwise miss the process that builds tool sandboxes. forwards only flags `codex app-server` accepts; model and cwd travel over RPC.
fn codex_app_server_config(
    command: &[std::ffi::OsString],
    policy_exe: &std::path::Path,
    shell_hook: Option<&std::path::Path>,
) -> (Vec<std::ffi::OsString>, Option<String>) {
    let command = codex_argv_with_policy_hook(command, policy_exe, shell_hook);
    let mut forwarded = Vec::new();
    let mut permission_profile = None;
    let mut index = 1;
    while let Some(arg) = command.get(index) {
        let text = arg.to_string_lossy();
        let name = codex_option_name(&text);
        let accepted_value = matches!(name, "-c" | "--config" | "--enable" | "--disable");
        if accepted_value {
            forwarded.push(arg.clone());
            let config_value = if codex_option_has_inline_value(&text) {
                text.split_once('=').map(|(_, value)| value.to_string())
            } else {
                command
                    .get(index + 1)
                    .map(|value| value.to_string_lossy().into_owned())
            };
            if matches!(name, "-c" | "--config")
                && let Some((key, raw_value)) = config_value
                    .as_deref()
                    .and_then(|value| value.split_once('='))
                && key == "default_permissions"
                && let Ok(table) = toml::from_str::<toml::Table>(&format!("value = {raw_value}"))
                && let Some(value) = table.get("value").and_then(toml::Value::as_str)
            {
                permission_profile = Some(value.to_string());
            }
            if !codex_option_has_inline_value(&text) {
                let Some(value) = command.get(index + 1) else {
                    break;
                };
                forwarded.push(value.clone());
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if matches!(name, "--strict-config" | "--dangerously-bypass-hook-trust") {
            forwarded.push(arg.clone());
        }
        if text == "--" {
            break;
        }
        let Some(kind) = codex_option_kind(&text) else {
            index += 1;
            continue;
        };
        match kind {
            CodexOptionKind::Flag | CodexOptionKind::Exit => index += 1,
            CodexOptionKind::Value => {
                index += if codex_option_has_inline_value(&text) {
                    1
                } else {
                    2
                };
            }
            CodexOptionKind::VariadicValue => {
                let has_inline_value = codex_option_has_inline_value(&text);
                index += 1;
                while command
                    .get(index)
                    .is_some_and(|value| !value.to_string_lossy().starts_with('-'))
                {
                    index += 1;
                }
                if has_inline_value {
                    continue;
                }
            }
        }
    }
    (forwarded, permission_profile)
}

/// codex refuses permission overrides on a `resume` or `fork` run through `--remote`, as flags or session `-c` config, so the TUI argv carries neither; the remote TUI leaves the resume frame's permission fields empty and the app-server fills them from its own config. the flags move to the backend argv as `-c` config, which [`codex_app_server_config`] forwards; without it resumed tools run sandboxed, the daemon socket is unreachable and every actor check reports a revoked grant. returns the TUI argv and the backend argv.
fn codex_resume_permission_flags_as_config(
    command: &[std::ffi::OsString],
) -> (Vec<std::ffi::OsString>, Vec<std::ffi::OsString>) {
    let resumes = codex_first_positional(command)
        .ok()
        .flatten()
        .is_some_and(|index| {
            matches!(command[index].to_string_lossy().as_ref(), "resume" | "fork")
        });
    if !resumes {
        return (command.to_vec(), command.to_vec());
    }
    let mut argv = Vec::with_capacity(command.len());
    let mut config = Vec::new();
    let mut set = |key: &str, value: &str| {
        // a valueless flag means the original argv was malformed (codex would reject it): emit nothing rather than an invalid override.
        if !value.trim().is_empty() {
            config.push(std::ffi::OsString::from("-c"));
            config.push(std::ffi::OsString::from(format!("{key}=\"{value}\"")));
        }
    };
    argv.extend(command.first().cloned());
    let mut index = 1;
    while let Some(arg) = command.get(index) {
        let text = arg.to_string_lossy();
        if text == "--" {
            argv.extend(command[index..].iter().cloned());
            break;
        }
        let name = codex_option_name(&text);
        if !codex_sets_explicit_permissions(&text) {
            argv.push(arg.clone());
            index += 1;
            // carry a value option's value along so it is never read as a flag
            if matches!(codex_option_kind(&text), Some(CodexOptionKind::Value))
                && !codex_option_has_inline_value(&text)
                && let Some(value) = command.get(index)
            {
                argv.push(value.clone());
                index += 1;
            }
            continue;
        }
        let value = if matches!(name, "-a" | "--ask-for-approval" | "-s" | "--sandbox") {
            let value = if codex_option_has_inline_value(&text) {
                if text.starts_with("--") {
                    text.split_once('=').map(|(_, value)| value.to_string())
                } else {
                    Some(text[2..].to_string())
                }
            } else {
                index += 1;
                command
                    .get(index)
                    .map(|value| value.to_string_lossy().into_owned())
            };
            value.unwrap_or_default()
        } else {
            String::new()
        };
        index += 1;
        match name {
            "-a" | "--ask-for-approval" => set("approval_policy", &value),
            "-s" | "--sandbox" => set("sandbox_mode", &value),
            "--full-auto" => {
                set("approval_policy", "on-request");
                set("sandbox_mode", "workspace-write");
            }
            _ => {
                set("approval_policy", "never");
                set("sandbox_mode", "danger-full-access");
            }
        }
    }
    // global position keeps the thread id the first positional.
    let mut backend = argv.clone();
    backend.splice(1..1, config);
    (argv, backend)
}

/// What kind of codex launch an argv describes.
enum CodexLaunch {
    /// the interactive TUI, with or without a prompt positional; `resume` and `fork` accept `--remote` and run through the relay like a bare launch.
    Interactive,
    /// a subcommand at this argv index; it rejects `--remote`, so codex runs tools itself instead of through the relay.
    Subcommand(usize),
    /// `--help`, `--version`, or an argv this walk cannot classify.
    Unparsed,
}

/// Index of the first positional argument (a subcommand or prompt), `Ok(None)`
/// when there is none, `Err(())` when an option this walk does not know stops it.
fn codex_first_positional(command: &[std::ffi::OsString]) -> Result<Option<usize>, ()> {
    let mut index = 1;
    while let Some(arg) = command.get(index) {
        let arg = arg.to_string_lossy();
        if arg == "--" {
            return Ok(None);
        }
        if !arg.starts_with('-') {
            return Ok(Some(index));
        }
        let Some(kind) = codex_option_kind(&arg) else {
            return Err(());
        };
        match kind {
            CodexOptionKind::Flag => index += 1,
            CodexOptionKind::Exit => return Err(()),
            CodexOptionKind::Value => {
                if codex_option_has_inline_value(&arg) {
                    index += 1;
                } else if command.get(index + 1).is_some() {
                    index += 2;
                } else {
                    return Err(());
                }
            }
            CodexOptionKind::VariadicValue => {
                let has_inline_value = codex_option_has_inline_value(&arg);
                index += 1;
                let value_start = index;
                while command
                    .get(index)
                    .is_some_and(|value| !value.to_string_lossy().starts_with('-'))
                {
                    index += 1;
                }
                if !has_inline_value && index == value_start {
                    return Err(());
                }
            }
        }
    }
    Ok(None)
}

/// classifies a codex argv in one walk: whether the launch takes `--remote`, and where its config overrides live.
fn codex_launch(command: &[std::ffi::OsString]) -> CodexLaunch {
    let index = match codex_first_positional(command) {
        Err(()) => return CodexLaunch::Unparsed,
        Ok(None) => return CodexLaunch::Interactive,
        Ok(Some(index)) => index,
    };
    let arg = command[index].to_string_lossy();
    // keep in sync with codex's root clap Subcommand enum, including hidden aliases that reject --remote; unknown positionals are prompts because `codex [OPTIONS] [PROMPT]` is the primary TUI.
    if matches!(
        arg.as_ref(),
        "exec"
            | "e"
            | "review"
            | "login"
            | "logout"
            | "mcp"
            | "plugin"
            | "mcp-server"
            | "app-server"
            | "remote-control"
            | "app"
            | "completion"
            | "update"
            | "doctor"
            | "sandbox"
            | "debug"
            | "apply"
            | "a"
            | "archive"
            | "delete"
            | "unarchive"
            | "cloud"
            | "cloud-tasks"
            | "exec-server"
            | "execpolicy"
            | "features"
            | "responses-api-proxy"
            | "stdio-to-uds"
            | "help"
    ) {
        CodexLaunch::Subcommand(index)
    } else {
        CodexLaunch::Interactive
    }
}

/// codex exposes `--remote` only for its interactive TUI (including `resume`/`fork`); non-interactive subcommands reject it and launch on their own CLI path without the relay.
fn command_supports_codex_remote(command: &[std::ffi::OsString]) -> bool {
    Harness::detect(command) == Harness::Codex
        && matches!(codex_launch(command), CodexLaunch::Interactive)
}

fn codex_resumed_thread(
    command: &[std::ffi::OsString],
    provider_env: &std::collections::BTreeMap<String, String>,
) -> Option<(String, crate::external_codex::NativeCodexSessionMetadata)> {
    let native_session_id = extract_native_resume_id(Harness::Codex, command)?;
    let metadata =
        crate::external_codex::native_session_metadata(provider_env, &native_session_id)?;
    Some((native_session_id, metadata))
}

fn claude_argv_with_settings(
    command: &[std::ffi::OsString],
    settings_path: std::ffi::OsString,
) -> Vec<std::ffi::OsString> {
    let mut argv = Vec::with_capacity(command.len() + 2);
    if let Some((program, rest)) = command.split_first() {
        argv.push(program.clone());
        argv.push(std::ffi::OsString::from("--settings"));
        argv.push(settings_path);
        argv.extend(rest.iter().cloned());
    }
    argv
}

fn maybe_add_pi_session_dir_args(
    command: &[std::ffi::OsString],
    scope_name: &str,
    session_id: &str,
    capture_provider_raw: bool,
) -> Result<Vec<std::ffi::OsString>> {
    if !capture_provider_raw || pi_command_has_session_control(command) {
        return Ok(command.to_vec());
    }
    let mut argv = command.to_vec();
    argv.push(std::ffi::OsString::from("--session-dir"));
    argv.push(std::ffi::OsString::from(crate::paths::raw_session_dir(
        scope_name, session_id,
    )?));
    Ok(argv)
}

fn pi_command_has_session_control(command: &[std::ffi::OsString]) -> bool {
    command.iter().any(|arg| {
        let arg = arg.to_string_lossy();
        matches!(
            arg.as_ref(),
            "--session-dir"
                | "--session"
                | "--resume"
                | "-r"
                | "--continue"
                | "-c"
                | "--fork"
                | "--no-session"
                | "--export"
        ) || arg.starts_with("--session-dir=")
            || arg.starts_with("--session=")
            || arg.starts_with("--resume=")
    })
}

/// refuses an automatic reboot-recovery adoption that went stale between dispatch and record creation (the lane finished, exited or was desired-stopped), since adopting would recreate a running record and clear the finish. only recovery launches carry the marker env; manual resumes pass through. reads the live record raw, before any archiving load can finalize it, and runs before any record is written.
fn refuse_stale_recovery_adoption(session_id: &str) -> Result<()> {
    if std::env::var_os(crate::startup_recovery::RECOVERY_AUTO_RESUME_ENV).is_none() {
        return Ok(());
    }
    let record = session::read_live_record_raw(session_id)
        .with_context(|| format!("recovery cannot verify live session `{session_id}`"))?;
    crate::startup_recovery::refuse_stale_auto_adoption(&record)
}

/// resolves the Team Machine session id to adopt (continue), or `None` to mint a fresh one. an explicit id from `resume` wins and replaces the derived scope with the record's scope; otherwise a harness-native resume maps the native id it names back to the session that owns that conversation.
fn resolve_adopt_id(
    explicit: Option<&str>,
    harness: Harness,
    command: &[std::ffi::OsString],
    scope: &mut String,
) -> Result<Option<String>> {
    if let Some(id) = explicit.map(str::trim).filter(|id| !id.is_empty()) {
        paths::validate_session_id(id)?;
        let mut record = session::load_record_readonly(id)
            .with_context(|| format!("cannot adopt unknown session {id}"))?;
        if record.harness != harness {
            bail!(
                "session {id} uses harness {}, not {}",
                record.harness.as_str(),
                harness.as_str()
            );
        }
        // match the identity the daemon derives before assembling a resume.
        if record.harness_session_id.is_none() {
            session::enrich_derived_from_events(&mut record);
        }
        let native = extract_native_resume_id(harness, command);
        if let Some(native) = native {
            if record.harness_session_id.as_deref() != Some(native.as_str()) {
                bail!("session {id} does not own native session {native}");
            }
        } else if record.harness_session_id.is_some()
            && std::env::var_os(crate::commands::respawn::SUMMARY_RESUME_ENV).is_none()
        {
            bail!("session {id} adoption requires an explicit native resume id");
        }
        // an explicit resume continues the recorded timeline even when moving its checkout changed the scope derived from cwd: keep every record and artifact write in the original scope.
        *scope = record.scope;
        return Ok(Some(id.to_string()));
    }
    let Some(native) = extract_native_resume_id(harness, command) else {
        return Ok(None);
    };
    let Some(prior) = find_exited_by_native_id(scope, &native) else {
        return Ok(None);
    };
    // a finished lane stays finished: an implicit harness-native resume (a shell re-running `codex resume <native>`) rewrote the record with `finished_at_ms: None`, re-arming the idle nudge and re-firing finish in a loop. refuse instead; explicit `tm session resume <id>` remains the deliberate revive path.
    if prior.finished_at_ms.is_some() {
        bail!(
            "session {} already finished; a harness-native resume will not revive it — use `tm session resume {}` to deliberately resume it, or start fresh",
            prior.id,
            prior.id
        );
    }
    Ok(Some(prior.id))
}

/// the harness-native session id a resume command names, if any: only explicit-id forms map to a session; "resume the most recent" shorthands (`claude --continue`, `codex resume --last`) carry no id and return `None`.
fn extract_native_resume_id(harness: Harness, command: &[std::ffi::OsString]) -> Option<String> {
    harness.native_resume_id(command)
}

/// the most recent exited session in `scope` whose harness-native id matches `native`, so a launch resuming a harness conversation continues the right timeline; the caller refuses finished matches (see `resolve_adopt_id`).
fn find_exited_by_native_id(scope: &str, native: &str) -> Option<session::SessionRecord> {
    let filter = session::ScopeFilter {
        scope: Some(scope),
        all_scopes: false,
        include_exited: true,
    };
    let mut records = session::list_records(filter).ok()?;
    records.sort_by_key(|record| std::cmp::Reverse(record.last_state_change_ms));
    // a run with a committed successor is retired: its native thread belongs to later runs, so resuming starts a new run instead of reviving the superseded one.
    records.into_iter().find(|record| {
        !session::is_record_live(record)
            && record.successor_id.is_none()
            && record.harness_session_id.as_deref().map(str::trim) == Some(native)
    })
}

const SESSION_HUP_GRACE_SECS: u64 = 2;
const SESSION_TERM_GRACE_SECS: u64 = 10;
const SESSION_KILL_SETTLE_SECS: u64 = 1;
const SESSION_OWNERSHIP_DISCOVERY_GRACE: Duration = Duration::from_millis(250);

/// worst-case wall clock for the whole graceful teardown ladder (`shutdown_session_processes` / `shutdown_unix_target`: HUP grace, TERM grace, kill settle) plus the finalize grace a wrapper spends afterwards.
/// anything waiting on a teardown through the daemon must allow for this, derived from the graces rather than picked by hand: a caller with a shorter constant made a remote `tm stop` expire its ack deadline every time (a local stop measures ~11.5s) and report a timeout for a working stop.
pub(crate) const SESSION_TEARDOWN_WORST_CASE: Duration = Duration::from_secs(
    SESSION_HUP_GRACE_SECS
        + SESSION_TERM_GRACE_SECS
        + SESSION_KILL_SETTLE_SECS
        + SESSION_PEER_GRACE.as_secs()
        + 5,
);

/// worst case for a remote guardian to finish cleanup after SIGTERM: the sum of its finite phase allowances in `remote-process-guardian.ts` (docs/execution-policy.md): discovery, CONT and TERM 3s each, the 15s TERM grace plus its final census 3s, KILL 3s, reap 8s, containers 60s under one deadline, restoration 3s and receipt 3s. change them together.
const GUARDIAN_CLEANUP_BUDGET: Duration = Duration::from_secs(3 * 3 + 15 + 3 + 3 + 8 + 60 + 3 + 3);

/// how long the peers of an exited session leader get after SIGTERM before SIGKILL. a remote guardian is one, and a kill before its receipt leaves containers and the run's accounting unfinished, so it is the guardian's bound plus a margin; peers that exit sooner end the wait early.
pub(crate) const SESSION_PEER_GRACE: Duration =
    Duration::from_secs(GUARDIAN_CLEANUP_BUDGET.as_secs() + 10);

/// how long a finished command's process group gets after SIGTERM before
/// SIGKILL (`end_process_group`).
pub(crate) const PROCESS_GROUP_GRACE: Duration = Duration::from_secs(5);

#[cfg(unix)]
pub(crate) fn signal_process_group(pgid: u32, signal: i32) {
    // safety: signalling a process group this process created; failure means
    // it is gone.
    unsafe {
        libc::kill(-(pgid as i32), signal);
    }
}

/// whether any process remains in the group. EPERM means a member exists
/// under another user, which still counts.
#[cfg(unix)]
pub(crate) fn process_group_alive(pgid: u32) -> bool {
    if pgid <= 1 {
        return false;
    }
    // safety: signal 0 only probes for existence.
    let rc = unsafe { libc::kill(-(pgid as i32), 0) };
    let exists = rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    #[cfg(target_os = "macos")]
    if exists {
        unsafe extern "C" {
            fn tm_process_group_live(pgid: libc::pid_t) -> libc::c_int;
        }
        // safety: the native helper only reads the kernel's process census.
        match unsafe { tm_process_group_live(pgid as libc::pid_t) } {
            0 => return false,
            1 => return true,
            _ => {} // retain the group if the census failed
        }
    }
    exists
}

/// end everything left in a process group this process created: TERM, then
/// KILL after `PROCESS_GROUP_GRACE`, so a member that ignores TERM cannot
/// outlive its command.
#[cfg(unix)]
pub(crate) fn end_process_group(pgid: u32) {
    if !process_group_alive(pgid) {
        return;
    }
    signal_process_group(pgid, libc::SIGTERM);
    let until = std::time::Instant::now() + PROCESS_GROUP_GRACE;
    while process_group_alive(pgid) && std::time::Instant::now() < until {
        thread::sleep(Duration::from_millis(100));
    }
    if process_group_alive(pgid) {
        signal_process_group(pgid, libc::SIGKILL);
    }
}

/// one row of the process census [`owned_tree_members`] walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(unix)]
pub(crate) struct ProcLink {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub uid: u32,
}

/// every visible process's parent, group and owner, read from the kernel: `ps` reads each process's arguments and can block for minutes behind one wedged process, while this census reads only BSD process records.
#[cfg(target_os = "macos")]
fn process_links() -> Result<Vec<ProcLink>> {
    Ok(
        crate::session::proc_bsdinfo_census(crate::process_env::all_pids()?)
            .into_iter()
            .map(|(pid, info)| ProcLink {
                pid,
                ppid: info.pbi_ppid,
                pgid: info.pbi_pgid,
                uid: info.pbi_uid,
            })
            .collect(),
    )
}

#[cfg(target_os = "linux")]
fn process_links() -> Result<Vec<ProcLink>> {
    use std::os::unix::fs::MetadataExt;
    let mut stat = String::new();
    Ok(crate::process_env::all_pids()?
        .into_iter()
        .filter_map(|pid| {
            crate::process_env::read_linux_proc_text(pid, "stat", &mut stat).ok()?;
            let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
            parse_linux_stat_link(pid, &stat, uid)
        })
        .collect())
}

/// ppid and pgrp are the second and third fields after the parenthesized
/// command name in `/proc/<pid>/stat`; the name itself may hold spaces or `)`.
#[cfg(target_os = "linux")]
fn parse_linux_stat_link(pid: u32, stat: &str, uid: u32) -> Option<ProcLink> {
    let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace().skip(1);
    Some(ProcLink {
        pid,
        ppid: fields.next()?.parse().ok()?,
        pgid: fields.next()?.parse().ok()?,
        uid,
    })
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn process_links() -> Result<Vec<ProcLink>> {
    bail!("process census is unsupported on this platform")
}

/// the members of the tree rooted at `root` in one census snapshot: `root` and everything descending from it through parent links; pure over the snapshot so the ownership edge is unit-testable. a root missing from the snapshot owns nothing.
#[cfg(unix)]
pub(crate) fn owned_tree_members(root: u32, rows: &[ProcLink]) -> Vec<ProcLink> {
    let by_pid: HashMap<u32, &ProcLink> = rows.iter().map(|row| (row.pid, row)).collect();
    if !by_pid.contains_key(&root) {
        return Vec::new();
    }
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for row in rows {
        children.entry(row.ppid).or_default().push(row.pid);
    }
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    let mut members = Vec::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(row) = by_pid.get(&pid) {
            members.push(**row);
        }
        if let Some(next) = children.get(&pid) {
            stack.extend(next.iter());
        }
    }
    members.sort_by_key(|row| row.pid);
    members
}

/// one process in a window-command census. `sid` is the process session id.
/// `cwd_dev` and `cwd_ino` are the working directory's identity. zero means
/// that read was not needed or did not succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(unix)]
pub(crate) struct WindowProc {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub sid: u32,
    pub cwd_dev: u64,
    pub cwd_ino: u64,
    pub start_ms: u64,
}

/// processes a window command owns in one census snapshot: a row is owned when it shares the root's uid and either descends from the root through parent links, or its session id is a descendant that leads that session and whose working directory is that leader's or the root's (the root's own login session is not a session it leads). a root missing from the snapshot owns nothing.
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn anchored_window_members(root: u32, rows: &[WindowProc]) -> Vec<(u32, u64)> {
    if root <= 1 {
        return Vec::new();
    }
    let Some(root_row) = rows.iter().find(|row| row.pid == root) else {
        return Vec::new();
    };
    let tree = window_tree(root, rows);
    let mut leaders: HashMap<u32, (u64, u64)> = HashMap::new();
    for row in rows {
        if tree.contains(&row.pid) && row.sid == row.pid && row.cwd_ino != 0 {
            leaders.insert(row.pid, (row.cwd_dev, row.cwd_ino));
        }
    }
    let root_cwd = (root_row.cwd_dev, root_row.cwd_ino);
    let mut members = Vec::new();
    for row in rows {
        if row.uid != root_row.uid || row.pid <= 1 {
            continue;
        }
        let in_tree = tree.contains(&row.pid);
        let in_session = leaders.get(&row.sid).is_some_and(|leader_cwd| {
            row.cwd_ino != 0
                && ((row.cwd_dev, row.cwd_ino) == *leader_cwd
                    || (root_cwd.1 != 0 && (row.cwd_dev, row.cwd_ino) == root_cwd))
        });
        if in_tree || in_session {
            members.push((row.pid, row.start_ms));
        }
    }
    members.sort_unstable();
    members.dedup();
    members
}

/// pid set reachable from `root` through same-uid parent links, root included
/// when it is present.
#[cfg(all(unix, not(target_os = "macos")))]
fn window_tree(root: u32, rows: &[WindowProc]) -> HashSet<u32> {
    let Some(root_row) = rows.iter().find(|row| row.pid == root) else {
        return HashSet::new();
    };
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for row in rows {
        if row.uid == root_row.uid {
            children.entry(row.ppid).or_default().push(row.pid);
        }
    }
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(next) = children.get(&pid) {
            stack.extend(next.iter().copied());
        }
    }
    seen
}

/// the window command's current descendants, anchored on `known_start_ms`. session and directory reads happen only for a descendant that leads its own session and for processes in that session; a changed root authorizes no result. the caller keeps identities from earlier samples: a double-fork exits the session leader before timeout and the grandchild's parent is then pid 1, so one snapshot no longer contains the link.
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn anchored_window_processes(root: u32, known_start_ms: u64) -> Option<Vec<(u32, u64)>> {
    if root <= 1 || crate::windows::process_started_ms(root) != Some(known_start_ms) {
        return None;
    }
    #[cfg(target_os = "linux")]
    if let Some(rows) = window_tree_rows_linux(root) {
        if crate::windows::process_started_ms(root) != Some(known_start_ms) {
            return None;
        }
        let mut members: Vec<(u32, u64)> = rows
            .into_iter()
            .filter(|row| row.pid > 1)
            .map(|row| (row.pid, row.start_ms))
            .collect();
        members.sort_unstable();
        members.dedup();
        return members
            .iter()
            .any(|&(pid, start)| pid == root && start == known_start_ms)
            .then_some(members);
    }
    let mut rows = window_proc_rows();
    annotate_window_rows(root, &mut rows);
    if crate::windows::process_started_ms(root) != Some(known_start_ms) {
        return None;
    }
    let members = anchored_window_members(root, &rows);
    members
        .iter()
        .any(|&(pid, start)| pid == root && start == known_start_ms)
        .then_some(members)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn annotate_window_rows(root: u32, rows: &mut [WindowProc]) {
    let tree = window_tree(root, rows);
    let leaders: HashSet<u32> = rows
        .iter()
        .filter(|row| tree.contains(&row.pid) && row.sid == row.pid && row.pid > 1)
        .map(|row| row.pid)
        .collect();
    if leaders.is_empty() {
        return;
    }
    for row in rows.iter_mut() {
        let wanted = if tree.contains(&row.pid) {
            leaders.contains(&row.pid) || row.pid == root
        } else {
            leaders.contains(&row.sid)
        };
        if wanted && let Some((dev, ino)) = process_cwd_id(row.pid) {
            row.cwd_dev = dev;
            row.cwd_ino = ino;
        }
    }
}

#[cfg(target_os = "macos")]
fn process_sid(pid: u32) -> Option<u32> {
    // safety: getsid only reads the process's session id.
    let sid = unsafe { libc::getsid(pid as i32) };
    (sid > 0).then_some(sid as u32)
}

#[cfg(target_os = "macos")]
fn process_cwd_id(pid: u32) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // safety: proc_pidinfo writes into `info` and does not retain it.
    let wrote = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if wrote != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let stat = info.pvi_cdir.vip_vi.vi_stat;
    (stat.vst_ino != 0).then_some((u64::from(stat.vst_dev), stat.vst_ino))
}

#[cfg(target_os = "linux")]
fn process_cwd_id(pid: u32) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(format!("/proc/{pid}/cwd")).ok()?;
    let ino = meta.ino();
    (ino != 0).then_some((meta.dev(), ino))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_cwd_id(_pid: u32) -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "macos")]
fn window_proc_rows() -> Vec<WindowProc> {
    // safety: plain uid query on this process.
    let own_uid = unsafe { libc::getuid() };
    let Ok(pids) = crate::process_env::all_pids() else {
        return Vec::new();
    };
    crate::session::proc_bsdinfo_census(pids)
        .into_iter()
        .filter_map(|(pid, info)| {
            if info.pbi_uid != own_uid {
                return None;
            }
            Some(WindowProc {
                pid,
                ppid: info.pbi_ppid,
                uid: info.pbi_uid,
                sid: 0,
                cwd_dev: 0,
                cwd_ino: 0,
                start_ms: info
                    .pbi_start_tvsec
                    .saturating_mul(1_000)
                    .saturating_add(info.pbi_start_tvusec / 1_000),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn read_linux_window_proc(pid: u32, own_uid: u32, stat: &mut String) -> Option<WindowProc> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
    if uid != own_uid {
        return None;
    }
    crate::process_env::read_linux_proc_text(pid, "stat", stat).ok()?;
    // after comm (field 2), take ppid (4), session (6) and starttime (22).
    let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace();
    Some(WindowProc {
        pid,
        ppid: fields.nth(1)?.parse().ok()?,
        uid,
        sid: fields.nth(1)?.parse().ok()?,
        cwd_dev: 0,
        cwd_ino: 0,
        start_ms: fields.nth(15)?.parse().ok()?,
    })
}

#[cfg(target_os = "linux")]
fn linux_proc_children_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let pid = std::process::id();
        std::path::Path::new(&format!("/proc/{pid}/task/{pid}/children")).exists()
    })
}

/// walks only `/proc/<pid>/task/*/children` from `root` so held windows do not scan all system PIDs every 400ms.
/// returns `None` if a descendant leads its own session (caller falls back to a full scan to find reparented session members) or if proc children files are unavailable.
#[cfg(target_os = "linux")]
fn window_tree_rows_linux(root: u32) -> Option<Vec<WindowProc>> {
    use std::io::Read;
    if root <= 1 || !linux_proc_children_supported() {
        return None;
    }
    // safety: plain uid query on this process.
    let own_uid = unsafe { libc::getuid() };
    let mut stat = String::new();
    let mut children_buf = String::new();
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    let mut rows = Vec::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        let Some(row) = read_linux_window_proc(pid, own_uid, &mut stat) else {
            continue;
        };
        if pid > 1 && row.sid == row.pid {
            return None;
        }
        rows.push(row);
        let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            continue;
        };
        for entry in entries.flatten() {
            let mut path = entry.path();
            path.push("children");
            children_buf.clear();
            let Ok(mut file) = std::fs::File::open(&path) else {
                continue;
            };
            if file.read_to_string(&mut children_buf).is_err() {
                continue;
            }
            for token in children_buf.split_whitespace() {
                if let Ok(child_pid) = token.parse::<u32>() {
                    stack.push(child_pid);
                }
            }
        }
    }
    Some(rows)
}

#[cfg(target_os = "linux")]
fn window_proc_rows() -> Vec<WindowProc> {
    let mut stat = String::new();
    // safety: plain uid query on this process.
    let own_uid = unsafe { libc::getuid() };
    crate::process_env::all_pids()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pid| read_linux_window_proc(pid, own_uid, &mut stat))
        .collect()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn window_proc_rows() -> Vec<WindowProc> {
    Vec::new()
}

/// watches a window command for forks and remembers each child's kernel start time: a double-fork exits the intermediate before the next census and the grandchild's parent is then pid 1, so the timeout walk has nothing to follow unless the fork was recorded.
pub(crate) struct ForkWatch {
    stop_write: Option<i32>,
    stop_flag: Option<Arc<AtomicBool>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ForkWatch {
    fn inactive() -> Self {
        Self {
            stop_write: None,
            stop_flag: None,
            thread: None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn is_running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    /// one last child listing, then the caller can signal the remembered set. the join is bounded: a directory read stuck on a wedged mount must not keep the timeout from signaling recorded identities.
    pub(crate) fn stop(&mut self) {
        if let Some(flag) = &self.stop_flag {
            flag.store(true, Ordering::Release);
        }
        if let Some(fd) = self.stop_write.take() {
            let byte = [0u8];
            // safety: the watch pipe's write end, closed after the byte.
            unsafe {
                libc::write(fd, byte.as_ptr().cast(), 1);
                libc::close(fd);
            }
        }
        if let Some(thread) = self.thread.take() {
            let (tx, rx) = std::sync::mpsc::channel();
            let joiner = thread::Builder::new()
                .name("window-fork-join".into())
                .spawn(move || {
                    let _ = thread.join();
                    let _ = tx.send(());
                });
            if joiner.is_err() {
                return;
            }
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    }
}

impl Drop for ForkWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn cloexec_pipe() -> Option<(i32, i32)> {
    let mut fds = [0; 2];
    // safety: pipe writes two fds into `fds`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    for fd in fds {
        // safety: fcntl only changes this fd's close-on-exec flag.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags >= 0 {
            unsafe {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
    Some((fds[0], fds[1]))
}

/// fd the hold shell reads before it execs the real command; the shell line below names this number.
#[cfg(target_os = "macos")]
pub(crate) const FORK_WATCH_HOLD_FD: libc::c_int = 253;

/// move the hold pipe's read end onto [`FORK_WATCH_HOLD_FD`] and keep it across exec. async-signal-safe and non-blocking: `Command::spawn` waits until exec, so a `pre_exec` that read the pipe would never let spawn return.
#[cfg(target_os = "macos")]
pub(crate) fn adopt_fork_watch_hold(reader: i32, writer: i32) -> io::Result<()> {
    unsafe {
        libc::close(writer);
        if reader != FORK_WATCH_HOLD_FD && libc::dup2(reader, FORK_WATCH_HOLD_FD) < 0 {
            return Err(io::Error::last_os_error());
        }
        if reader != FORK_WATCH_HOLD_FD {
            libc::close(reader);
        }
        let flags = libc::fcntl(FORK_WATCH_HOLD_FD, libc::F_GETFD);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(FORK_WATCH_HOLD_FD, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// `/bin/sh` execs first and blocks on [`FORK_WATCH_HOLD_FD`]; closing the returned write end lets the shell exec `program` with the same pid, so a fork watch armed on the shell sees the command's forks. the read end stays open in the parent until the caller closes it.
#[cfg(target_os = "macos")]
pub(crate) fn command_with_fork_watch_hold<S: AsRef<std::ffi::OsStr>>(
    program: &std::ffi::OsStr,
    args: &[S],
    take_tty: bool,
) -> (std::process::Command, Option<(i32, i32)>) {
    use std::os::unix::process::CommandExt;
    let hold = cloexec_pipe();
    let mut command = match hold {
        Some(_) => {
            let mut command = std::process::Command::new("/bin/sh");
            command.arg("-c");
            command.arg(format!(
                "read _ <&{fd} || true; exec {fd}<&-; exec \"$0\" \"$@\"",
                fd = FORK_WATCH_HOLD_FD
            ));
            command.arg(program);
            command.args(args);
            command
        }
        None => {
            let mut command = std::process::Command::new(program);
            command.args(args);
            command
        }
    };
    if let Some((reader, writer)) = hold {
        unsafe {
            command.pre_exec(move || {
                adopt_fork_watch_hold(reader, writer)?;
                if take_tty {
                    let previous = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                    libc::tcsetpgrp(0, libc::getpgrp());
                    libc::signal(libc::SIGTTOU, previous);
                }
                Ok(())
            });
        }
    } else if take_tty {
        unsafe {
            command.pre_exec(|| {
                let previous = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                libc::tcsetpgrp(0, libc::getpgrp());
                libc::signal(libc::SIGTTOU, previous);
                Ok(())
            });
        }
    }
    (command, hold)
}

#[cfg(target_os = "macos")]
fn child_pids(pid: u32) -> Vec<u32> {
    let mut cap = 64usize;
    loop {
        let mut buf = vec![0i32; cap];
        let bytes = (buf.len() * std::mem::size_of::<i32>()) as libc::c_int;
        // safety: proc_listchildpids writes pids into `buf` and does not retain it.
        let count =
            unsafe { libc::proc_listchildpids(pid as libc::pid_t, buf.as_mut_ptr().cast(), bytes) };
        if count <= 0 {
            return Vec::new();
        }
        let count = count as usize;
        // a short buffer reports how many pids exist; the filled prefix is still the children that fit, so stop growing past 4096.
        if count > buf.len() {
            if cap >= 4096 {
                return buf
                    .iter()
                    .copied()
                    .filter(|pid| *pid > 1)
                    .map(|pid| pid as u32)
                    .collect();
            }
            cap = count.min(4096);
            continue;
        }
        if count == buf.len() && cap < 4096 {
            cap *= 2;
            continue;
        }
        return buf[..count]
            .iter()
            .copied()
            .filter(|pid| *pid > 1)
            .map(|pid| pid as u32)
            .collect();
    }
}

#[cfg(target_os = "macos")]
fn watch_proc(kq: i32, pid: u32) {
    let event = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_CLEAR,
        fflags: libc::NOTE_FORK | libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // safety: kevent registers a process filter; it does not retain `event`.
    unsafe {
        libc::kevent(
            kq,
            std::ptr::from_ref(&event),
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        );
    }
}

/// the leader pid still names the session we recorded. a dead pid has not been
/// reused; a live pid must still have the captured start time.
#[cfg(target_os = "macos")]
fn leader_sid_still_names(pid: u32, start: u64) -> bool {
    match crate::windows::process_started_ms(pid) {
        Some(current) => current == start,
        None => true,
    }
}

/// children of remembered processes, plus processes in a descendant session whose working directory is that leader's or the root's: parent and session links are the evidence, and the directory keeps a reused session id from adopting an unrelated process.
#[cfg(target_os = "macos")]
fn record_forked_descendants(
    root: u32,
    event_pid: u32,
    known: &mut Vec<(u32, u64)>,
    anchored: &Mutex<HashMap<u32, u64>>,
) {
    let mut leaders = Vec::new();
    if process_sid(event_pid) == Some(event_pid) {
        leaders.push(event_pid);
    }
    let mut index = 0;
    while index < known.len() {
        let (pid, start) = known[index];
        index += 1;
        let current = crate::session::read_proc_bsdinfo_once(pid)
            .ok()
            .flatten()
            .map(|info| crate::windows::bsdinfo_started_ms(&info));
        if start == 0 {
            // a pid-only leader from an unreaped child: evidence while the pid names no live process, void once reused.
            if current.is_none() {
                leaders.push(pid);
            }
            continue;
        }
        if current != Some(start) {
            // a recorded descendant that exited keeps its session as evidence: reparented members still name this pid as their session (the sweep skips the pid if reused), and without it an intermediate reaped between listings drops its grandchild from the timeout set.
            if current.is_none() {
                leaders.push(pid);
            }
            continue;
        }
        // a descendant can call setsid after the fork that first recorded it; the session it then leads is evidence for already-reparented children while this pid still has the captured start.
        if process_sid(pid) == Some(pid) {
            leaders.push(pid);
        }
        let children = child_pids(pid);
        let child_starts: HashMap<u32, u64> = crate::session::proc_bsdinfo_census(children.clone())
            .into_iter()
            .map(|(pid, info)| (pid, crate::windows::bsdinfo_started_ms(&info)))
            .collect();
        for child in children {
            if child == std::process::id() {
                continue;
            }
            let Some(&child_start) = child_starts.get(&child) else {
                // an unreaped zombie child is still ours by parent link but has no start record: remember the pid so the session sweep can find the grandchildren it left once they reparent. a zero start never authorizes a signal.
                if !known.iter().any(|(known_pid, _)| *known_pid == child) {
                    known.push((child, 0));
                }
                leaders.push(child);
                continue;
            };
            if let Some(slot) = known.iter_mut().find(|(known_pid, _)| *known_pid == child) {
                if slot.1 != child_start {
                    *slot = (child, child_start);
                }
                continue;
            }
            known.push((child, child_start));
            if process_sid(child) == Some(child) {
                leaders.push(child);
            }
        }
    }
    // publish parent-link identities before the session sweep: the sweep reads every working directory in that session, and a stuck vnode must not hide children already listed.
    {
        let mut map = anchored.lock().unwrap_or_else(|err| err.into_inner());
        for &(pid, start) in known.iter() {
            map.insert(pid, start);
        }
    }
    leaders.sort_unstable();
    leaders.dedup();
    if !leaders.is_empty() {
        let known_map: HashMap<u32, u64> = known.iter().copied().collect();
        let candidate_leaders: HashMap<u32, u64> = leaders
            .into_iter()
            .filter_map(|leader| known_map.get(&leader).copied().map(|start| (leader, start)))
            .collect();
        if !candidate_leaders.is_empty() {
            let root_cwd = process_cwd_id(root);
            let rows = window_proc_rows();
            let self_pid = std::process::id();
            let mut verified_leaders = HashMap::new();
            let mut seen_pids: HashSet<u32> = known_map.keys().copied().collect();
            for row in &rows {
                if row.pid <= 1 || row.pid == self_pid || seen_pids.contains(&row.pid) {
                    continue;
                }
                let Some(sid) = process_sid(row.pid) else {
                    continue;
                };
                let Some(&start) = candidate_leaders.get(&sid) else {
                    continue;
                };
                let leader_cwd = match verified_leaders.entry(sid) {
                    std::collections::hash_map::Entry::Occupied(entry) => match *entry.get() {
                        Some(cwd) => cwd,
                        None => continue,
                    },
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        if leader_sid_still_names(sid, start) {
                            let cwd = process_cwd_id(sid);
                            entry.insert(Some(cwd));
                            cwd
                        } else {
                            entry.insert(None);
                            continue;
                        }
                    }
                };
                let Some(cwd) = process_cwd_id(row.pid) else {
                    continue;
                };
                let same_directory = leader_cwd.is_some_and(|dir| dir == cwd)
                    || root_cwd.is_some_and(|dir| dir == cwd);
                if same_directory {
                    seen_pids.insert(row.pid);
                    known.push((row.pid, row.start_ms));
                }
            }
        }
    }
    let mut map = anchored.lock().unwrap_or_else(|err| err.into_inner());
    for &(pid, start) in known.iter() {
        map.insert(pid, start);
    }
}

/// blocks in `kevent` until `root` forks or exits; `anchored` collects every child whose start time was read while the parent link or descendant session still identified it.
#[cfg(target_os = "macos")]
pub(crate) fn arm_fork_watch(root: u32, anchored: Arc<Mutex<HashMap<u32, u64>>>) -> ForkWatch {
    if root <= 1 {
        return ForkWatch::inactive();
    }
    let Some((control_read, control_write)) = cloexec_pipe() else {
        return ForkWatch::inactive();
    };
    let Some((ack_read, ack_write)) = cloexec_pipe() else {
        unsafe {
            libc::close(control_read);
            libc::close(control_write);
        }
        return ForkWatch::inactive();
    };
    let state = Arc::new(AtomicU8::new(0));
    let thread_state = Arc::clone(&state);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);
    let thread_anchored = Arc::clone(&anchored);
    let spawned = thread::Builder::new()
        .name("window-fork-watch".into())
        .spawn(move || {
            // the watch lists children when a fork wakes it; a late wakeup finds the intermediate already reaped and loses the grandchild, so run interactive so the fork notice preempts promptly.
            // safety: qos change on this thread only; the result is advisory.
            unsafe {
                libc::pthread_set_qos_class_self_np(
                    libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                    0,
                );
            }
            // safety: kqueue returns a new queue fd.
            let kq = unsafe { libc::kqueue() };
            if kq < 0 {
                thread_state.store(2, Ordering::Release);
                unsafe {
                    libc::close(control_read);
                    libc::close(ack_write);
                }
                return;
            }
            watch_proc(kq, root);
            let control_event = libc::kevent {
                ident: control_read as libc::uintptr_t,
                filter: libc::EVFILT_READ,
                flags: libc::EV_ADD,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            // safety: registers the shutdown pipe on `kq`.
            unsafe {
                libc::kevent(
                    kq,
                    std::ptr::from_ref(&control_event),
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                );
            }
            let mut known = Vec::new();
            if let Some(start) = crate::windows::process_started_ms(root) {
                known.push((root, start));
                thread_anchored
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .insert(root, start);
            }
            let mut watched = HashSet::new();
            watched.insert(root);
            let mut acked = false;
            thread_state.store(1, Ordering::Release);
            loop {
                let mut event = libc::kevent {
                    ident: 0,
                    filter: 0,
                    flags: 0,
                    fflags: 0,
                    data: 0,
                    udata: std::ptr::null_mut(),
                };
                let timeout = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 200_000_000,
                };
                // safety: waits for a fork, an exit, the control pipe, or 200ms.
                let ready = unsafe {
                    libc::kevent(
                        kq,
                        std::ptr::null(),
                        0,
                        std::ptr::from_mut(&mut event),
                        1,
                        std::ptr::from_ref(&timeout),
                    )
                };
                if ready == 0 {
                    if thread_stop.load(Ordering::Acquire) {
                        record_forked_descendants(root, root, &mut known, &thread_anchored);
                        break;
                    }
                    continue;
                }
                if ready < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                let mut stop = false;
                let mut ping = false;
                if event.filter == libc::EVFILT_READ {
                    let mut bytes = [0u8; 8];
                    // safety: reads the control pipe this thread owns.
                    let n =
                        unsafe { libc::read(control_read, bytes.as_mut_ptr().cast(), bytes.len()) };
                    if n <= 0 {
                        stop = true;
                    } else {
                        let bytes = &bytes[..n as usize];
                        ping = bytes.contains(&1) && !acked;
                        if bytes.contains(&0) {
                            stop = true;
                        }
                    }
                }
                let event_pid = if event.filter == libc::EVFILT_PROC {
                    event.ident as u32
                } else {
                    root
                };
                // list, arm the new pids, then list again: a fork between proc_listchildpids and EV_ADD is a child on the second pass, and one after EV_ADD arrives as NOTE_FORK.
                for _ in 0..8 {
                    let before = known.len();
                    record_forked_descendants(root, event_pid, &mut known, &thread_anchored);
                    let mut armed_new = false;
                    for &(pid, _) in &known {
                        if watched.insert(pid) {
                            watch_proc(kq, pid);
                            armed_new = true;
                        }
                    }
                    if !armed_new || known.len() == before {
                        break;
                    }
                }
                if ping {
                    let ack = [1u8];
                    // safety: one byte so the parent can release the command.
                    unsafe {
                        libc::write(ack_write, ack.as_ptr().cast(), 1);
                    }
                    acked = true;
                }
                if stop || thread_stop.load(Ordering::Acquire) {
                    break;
                }
            }
            unsafe {
                libc::close(kq);
                libc::close(control_read);
                libc::close(ack_write);
            }
        });
    let Ok(thread) = spawned else {
        unsafe {
            libc::close(control_read);
            libc::close(control_write);
            libc::close(ack_read);
            libc::close(ack_write);
        }
        return ForkWatch::inactive();
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while state.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    let watch = ForkWatch {
        stop_write: Some(control_write),
        stop_flag: Some(stop_flag),
        thread: Some(thread),
    };
    if state.load(Ordering::Acquire) != 1 {
        unsafe {
            libc::close(ack_read);
        }
        return watch;
    }
    let ping = [1u8];
    // safety: one byte on the control pipe the watcher is blocked on.
    unsafe {
        libc::write(control_write, ping.as_ptr().cast(), 1);
    }
    let mut poll_fd = libc::pollfd {
        fd: ack_read,
        events: libc::POLLIN,
        revents: 0,
    };
    // safety: poll waits for the watcher's ack and does not retain `poll_fd`.
    let polled = unsafe { libc::poll(std::ptr::from_mut(&mut poll_fd), 1, 2000) };
    if polled > 0 {
        let mut ack = [0u8; 1];
        unsafe {
            libc::read(ack_read, ack.as_mut_ptr().cast(), 1);
        }
    }
    unsafe {
        libc::close(ack_read);
    }
    thread::yield_now();
    watch
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn arm_fork_watch(_root: u32, _anchored: Arc<Mutex<HashMap<u32, u64>>>) -> ForkWatch {
    ForkWatch::inactive()
}

/// ends the captured descendants of a waited command, TERM then KILL after `PROCESS_GROUP_GRACE`. group membership does not prove ownership (a child can join a foreign group), so every signal names one process whose kernel start identity still matches; captured descendants stay owned after reparenting, and an unknown or changed root authorizes nothing. only the macos ssh owner ends a shell this way.
#[cfg(target_os = "macos")]
pub(crate) fn end_process_tree(root_pid: u32, known_start_ms: Option<u64>) {
    let Some(known) = known_start_ms else {
        return;
    };
    end_owned_processes(root_pid, known, false, false);
}

/// a wait owns the session it created, never descendants that started their own session.
#[cfg(unix)]
pub(crate) fn end_wait_process_tree(root_pid: u32, known_start_ms: Option<u64>) {
    if let Some(known) = known_start_ms
        && crate::windows::process_started_ms(root_pid) == Some(known)
        // safety: a read-only query verifies this is the wait's own group.
        && unsafe { libc::getpgid(root_pid as i32) } == root_pid as i32
    {
        end_wait_process_group(root_pid);
    }
}

/// a wait child leads its own session, so every member descends from the waited command, including a `tm window` command that took its own process group for admission; a deadline ends all of them (the unreaped child pins its group even as a zombie). an independent window is a separate session and stays untouched.
#[cfg(unix)]
pub(crate) fn end_wait_process_group(pgid: u32) {
    // a waited tm exec must finish stopping its remote session before its caller is killed, including the full budget for an unavailable route.
    let term_grace = crate::commands::spawn::EXEC_CLEANUP_TIMEOUT + Duration::from_secs(5);
    let session_groups = || -> Vec<u32> {
        let mut groups = vec![pgid];
        for row in process_links().unwrap_or_default() {
            // safety: a read-only query for the session of a census row.
            if row.pgid != pgid
                && unsafe { libc::getsid(row.pid as i32) } == pgid as i32
                && !groups.contains(&row.pgid)
            {
                groups.push(row.pgid);
            }
        }
        groups
    };
    let is_live = || {
        process_links().unwrap_or_default().iter().any(|row| {
            crate::session::pid_is_live(row.pid)
                && (row.pgid == pgid
                    // safety: a read-only query for the session of a census row.
                    || unsafe { libc::getsid(row.pid as i32) } == pgid as i32)
        })
    };
    for (sig, grace) in [
        (libc::SIGTERM, term_grace),
        (libc::SIGHUP, Duration::from_secs(SESSION_HUP_GRACE_SECS)),
        (libc::SIGKILL, Duration::from_secs(SESSION_KILL_SETTLE_SECS)),
    ] {
        if !is_live() {
            return;
        }
        // continue a paused member so its own teardown runs before the next signal.
        for group in session_groups() {
            unsafe {
                libc::kill(-(group as i32), sig);
                libc::kill(-(group as i32), libc::SIGCONT);
            }
        }
        let until = std::time::Instant::now() + grace;
        while is_live() && std::time::Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// identities whose ownership an independent admitted window has taken: a detached session is required so reparented members stay in that owner's session, never the observer's; neither environment nor group name qualifies.
#[cfg(unix)]
fn independent_window_members(root_pid: u32) -> Result<HashSet<(u32, u64)>> {
    let grants = crate::windows::independent_grants()?;
    if grants.is_empty() {
        return Ok(HashSet::new());
    }
    let uid = unsafe { libc::getuid() };
    let mut rows = process_links()?;
    rows.retain(|row| row.uid == uid);
    let mut protected = HashSet::new();
    for grant in grants {
        if grant.holder_pid == root_pid {
            continue;
        }
        let Some(command) = grant.pgid else { continue };
        let Some(owner) = &grant.independent else {
            continue;
        };
        // safety: read-only session queries, validated again after the census.
        if unsafe { libc::getsid(grant.holder_pid as i32) } != grant.holder_pid as i32
            || !rows
                .iter()
                .any(|row| row.pid == command && row.ppid == grant.holder_pid)
        {
            continue;
        }
        let tree: HashSet<_> = owned_tree_members(grant.holder_pid, &rows)
            .into_iter()
            .map(|row| row.pid)
            .collect();
        // an ancestor's grant cannot excuse this owner's own command from its deadline; only a separate producer can take work from it.
        if tree.contains(&root_pid) {
            continue;
        }
        let members: Vec<_> = rows
            .iter()
            .filter(|row| {
                tree.contains(&row.pid)
                    || unsafe { libc::getsid(row.pid as i32) } == grant.holder_pid as i32
            })
            .filter_map(|row| {
                crate::windows::process_started_ms(row.pid).map(|start| (row.pid, start))
            })
            .collect();
        if crate::windows::holder_alive(grant.holder_pid, grant.holder_started_ms)
            && crate::windows::holder_alive(command, owner.command_started_ms)
        {
            protected.extend(members);
        }
    }
    Ok(protected)
}

/// the peer guardian uses the same admitted ownership boundary as wait cleanup.
/// a failed census is an error, never permission to signal a transferred owner.
#[cfg(unix)]
pub(crate) fn transferred_window_pids(root_pid: u32) -> Result<Vec<u32>> {
    let mut pids: Vec<_> = independent_window_members(root_pid)?
        .into_iter()
        .filter(|(pid, start)| crate::windows::holder_alive(*pid, *start))
        .map(|(pid, _)| pid)
        .collect();
    pids.sort_unstable();
    Ok(pids)
}

/// a finishing observer window may have recorded a child that was later transferred to another owner in its fork watch; only another live admitted owner can take it, and this window's own grant never exempts its command from its deadline or cleanup.
#[cfg(unix)]
pub(crate) fn end_window_descendants(
    owner_pid: u32,
    pgid: u32,
    starts: &[(u32, u64)],
    signal: i32,
    grace: Duration,
) -> bool {
    if starts.is_empty() {
        end_processes_with_grace(starts, Some(pgid), signal, grace);
        return true;
    }
    let protected = match independent_window_members(owner_pid) {
        Ok(protected) => protected,
        Err(error) => {
            eprintln!("[tm window] descendant cleanup unconfirmed: {error:#}");
            end_processes_with_grace(&[], Some(pgid), signal, grace);
            return false;
        }
    };
    let owned: Vec<_> = starts
        .iter()
        .copied()
        .filter(|identity| !protected.contains(identity))
        .collect();
    end_processes_with_grace(&owned, Some(pgid), signal, grace);
    true
}

/// signal same-session peers of an exited leader, sparing the leader itself
/// so the caller can reap it. the leader pid must still be unreaped: that is
/// what makes the session id name this leader and not a later process.
#[cfg(unix)]
pub(crate) fn end_session_peers(root_pid: u32, known_start_ms: u64) -> bool {
    if end_owned_processes(root_pid, known_start_ms, true, true) {
        return true;
    }
    // macOS drops the BSD record of a zombie (`proc_pidinfo` returns ESRCH) while `kill(0)` still sees the pid, so the anchored census cannot re-read the start time captured while the leader lived; the pid cannot be reused until this process reaps it.
    if !crate::session::pid_is_defunct(root_pid) {
        return false;
    }
    let starts = session_peer_starts(root_pid);
    if !crate::session::pid_is_defunct(root_pid) || starts.is_empty() {
        return false;
    }
    end_captured_processes_with_grace(&starts, SESSION_PEER_GRACE);
    true
}

#[cfg(unix)]
fn end_owned_processes(root_pid: u32, known: u64, include_session: bool, spare_root: bool) -> bool {
    let starts = capture_anchored_processes(
        root_pid,
        known,
        || crate::windows::process_started_ms(root_pid),
        || {
            // safety: plain uid query on this process.
            let own_uid = unsafe { libc::getuid() };
            let rows: Vec<ProcLink> = process_links()
                .unwrap_or_default()
                .into_iter()
                .filter(|row| row.uid == own_uid)
                .collect();
            let tree: HashSet<u32> = owned_tree_members(root_pid, &rows)
                .into_iter()
                .map(|row| row.pid)
                .collect();
            rows.into_iter()
                .filter(|row| include_session || tree.contains(&row.pid))
                .filter_map(|row| {
                    let start = crate::windows::process_started_ms(row.pid)?;
                    // read identity before session membership, so a pid reused
                    // during getsid cannot donate its replacement's identity.
                    let in_session = include_session
                        // safety: getsid only reads the process's session id.
                        && unsafe { libc::getsid(row.pid as i32) } == root_pid as i32;
                    (tree.contains(&row.pid) || in_session).then_some((row.pid, start))
                })
                .collect()
        },
    );
    let Some(mut starts) = starts else {
        return false;
    };
    if spare_root {
        starts.retain(|(pid, _)| *pid != root_pid);
        if starts.is_empty() {
            return false;
        }
    }
    end_captured_processes_with_grace(
        &starts,
        if include_session {
            SESSION_PEER_GRACE
        } else {
            PROCESS_GROUP_GRACE
        },
    );
    true
}

/// block until `pid` has exited without reaping it, so its pid still names
/// the session it led.
#[cfg(unix)]
fn wait_until_exited(pid: u32) -> io::Result<i32> {
    if pid <= 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pid is not a session leader",
        ));
    }
    loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // safety: waitid on our own child, WNOWAIT leaves it unreaped.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            // both platforms initialize siginfo on a successful blocking waitid.
            let info = unsafe { info.assume_init() };
            return match info.si_code {
                libc::CLD_EXITED => Ok(unsafe { info.si_status() }),
                // portable_pty reports code 1 for a signalled child.
                libc::CLD_KILLED | libc::CLD_DUMPED => Ok(1),
                _ => Err(io::Error::other("waitid returned no child exit")),
            };
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

/// reap the child, and before that reap processes that left its process group
/// but stayed in its session (a shell background watch that launchd adopts).
#[cfg(unix)]
fn wait_child_reaping_session_peers(
    child: &mut dyn portable_pty::Child,
    observe_exit: impl FnOnce(i32),
) -> Result<portable_pty::ExitStatus> {
    let pid = child
        .process_id()
        .context("child process did not expose a process id")?;
    let started = crate::windows::process_started_ms(pid);
    if let Ok(code) = wait_until_exited(pid) {
        observe_exit(code);
        if let Some(started) = started {
            let _ = end_session_peers(pid, started);
        } else {
            end_session_members(pid);
        }
    } else {
        crate::note!(
            "could not observe child {pid} before reap; session peers stay for the group and env sweeps"
        );
        let status = child.wait().context("failed while waiting for child")?;
        observe_exit(status.exit_code().try_into().unwrap_or(1));
        return Ok(status);
    }
    child.wait().context("failed while waiting for child")
}

/// validate the leader on both sides of the census, before any signal.
#[cfg(unix)]
fn capture_anchored_processes(
    root_pid: u32,
    known: u64,
    mut identity: impl FnMut() -> Option<u64>,
    census: impl FnOnce() -> Vec<(u32, u64)>,
) -> Option<Vec<(u32, u64)>> {
    if root_pid <= 1 || identity() != Some(known) {
        return None;
    }
    let starts = census();
    if identity() != Some(known) || !starts.contains(&(root_pid, known)) {
        return None;
    }
    Some(starts)
}

/// end processes captured with their kernel start identity, TERM then KILL
/// after `PROCESS_GROUP_GRACE`; a pid whose identity changed is never signalled.
#[cfg(target_os = "macos")]
pub(crate) fn end_captured_processes(starts: &[(u32, u64)]) {
    end_captured_processes_with_grace(starts, PROCESS_GROUP_GRACE);
}

#[cfg(unix)]
fn end_captured_processes_with_grace(starts: &[(u32, u64)], grace: Duration) {
    end_processes_with_grace(starts, None, libc::SIGTERM, grace);
}

#[cfg(unix)]
fn end_processes_with_grace(
    starts: &[(u32, u64)],
    group: Option<u32>,
    stop_signal: i32,
    grace: Duration,
) {
    let mut owned = still_owned(starts);
    for signal in [stop_signal, libc::SIGKILL] {
        if let Some(pgid) = group
            && (signal == libc::SIGKILL || !grace.is_zero())
        {
            signal_process_group(pgid, signal);
        }
        for &(pid, _) in &owned {
            if pid > 1 && pid != std::process::id() {
                // safety: positive pid, revalidated against its captured identity.
                unsafe {
                    if group.is_none_or(|pgid| libc::getpgid(pid as i32) != pgid as i32) {
                        libc::kill(pid as i32, signal);
                    }
                }
            }
        }
        if signal != libc::SIGKILL {
            let until = std::time::Instant::now() + grace;
            loop {
                owned = still_owned(&owned);
                if owned.is_empty() && !group.is_some_and(process_group_alive) {
                    return;
                }
                if std::time::Instant::now() >= until {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// the captured identities still running; an exited pid has no record for good, so one census retries every miss together (a pause per pid held a window's release ~10 s after a job forked a few hundred processes).
#[cfg(target_os = "macos")]
fn still_owned(starts: &[(u32, u64)]) -> Vec<(u32, u64)> {
    let live: HashMap<u32, u64> =
        crate::session::proc_bsdinfo_census(starts.iter().map(|&(pid, _)| pid).collect())
            .into_iter()
            .filter(|(_, info)| !crate::session::bsdinfo_is_defunct(info))
            .map(|(pid, info)| (pid, crate::windows::bsdinfo_started_ms(&info)))
            .collect();
    starts
        .iter()
        .copied()
        .filter(|(pid, start)| live.get(pid) == Some(start))
        .collect()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn still_owned(starts: &[(u32, u64)]) -> Vec<(u32, u64)> {
    starts
        .iter()
        .copied()
        .filter(|&(pid, start)| {
            crate::windows::process_started_ms(pid) == Some(start)
                && crate::session::pid_is_live(pid)
        })
        .collect()
}

#[cfg(not(unix))]
pub(crate) fn anchored_window_processes(
    _root_pid: u32,
    _known_start_ms: u64,
) -> Option<Vec<(u32, u64)>> {
    None
}

#[cfg(not(unix))]
pub(crate) fn end_wait_process_tree(_root_pid: u32, _known_start_ms: Option<u64>) {}

#[cfg(not(unix))]
pub(crate) fn end_window_descendants(
    _owner_pid: u32,
    _pgid: u32,
    _starts: &[(u32, u64)],
    _signal: i32,
    _grace: Duration,
) -> bool {
    false
}

/// this user's processes in the session `leader` leads, other than the leader.
/// only meaningful while the caller holds the leader unreaped, so its pid
/// cannot name a newer session.
#[cfg(unix)]
fn session_peer_starts(leader: u32) -> Vec<(u32, u64)> {
    if leader <= 1 {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    let pids = crate::process_env::same_user_pids().unwrap_or_default();
    #[cfg(not(target_os = "macos"))]
    let pids: Vec<_> = {
        let own_uid = unsafe { libc::getuid() };
        process_links()
            .unwrap_or_default()
            .into_iter()
            .filter(|row| row.uid == own_uid)
            .map(|row| row.pid)
            .collect()
    };
    pids.into_iter()
        .filter(|&pid| pid != leader)
        // safety: getsid reads another process's session id and changes nothing.
        .filter(|&pid| unsafe { libc::getsid(pid as i32) } == leader as i32)
        .filter_map(|pid| crate::windows::process_started_ms(pid).map(|start| (pid, start)))
        .collect()
}

/// end this user's processes in the session `leader` leads, other than the
/// leader itself. only meaningful while the caller holds the leader unreaped,
/// so its pid cannot name a newer session.
#[cfg(unix)]
pub(crate) fn end_session_members(leader: u32) {
    end_captured_processes_with_grace(&session_peer_starts(leader), SESSION_PEER_GRACE);
}

#[cfg(unix)]
pub(crate) fn end_session_members_with_grace(leader: u32, grace: Duration) {
    let peers = session_peer_starts(leader);
    // an interrupted teardown must not leave a peer stopped.
    for &(pid, start) in &peers {
        if crate::windows::process_started_ms(pid) == Some(start) {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
                libc::kill(pid as i32, libc::SIGCONT);
            }
        }
    }
    end_captured_processes_with_grace(&peers, grace);
    // a terminating helper can spawn another process before it exits.
    let remaining = session_peer_starts(leader);
    end_captured_processes_with_grace(&remaining, Duration::ZERO);
}

#[cfg(not(unix))]
pub(crate) fn end_session_members(_leader: u32) {}

#[cfg(unix)]
fn shutdown_unix_target(target: i32, mut is_live: impl FnMut() -> bool) -> bool {
    shutdown_unix_target_with_term_grace(
        target,
        Duration::from_secs(SESSION_TERM_GRACE_SECS),
        &mut is_live,
    )
}

#[cfg(unix)]
fn shutdown_unix_target_with_term_grace(
    target: i32,
    term_grace: Duration,
    mut is_live: impl FnMut() -> bool,
) -> bool {
    for (sig, grace) in [
        (libc::SIGTERM, term_grace),
        (libc::SIGHUP, Duration::from_secs(SESSION_HUP_GRACE_SECS)),
        (libc::SIGKILL, Duration::from_secs(SESSION_KILL_SETTLE_SECS)),
    ] {
        if !is_live() {
            return true;
        }
        // a stopped process (a load-governor pause) holds TERM and HUP pending and would sit out every grace until KILL: continue it so its own teardown, such as a guardian's cleanup receipt, runs first.
        unsafe {
            libc::kill(target, sig);
            libc::kill(target, libc::SIGCONT);
        }
        let step = Duration::from_millis(50);
        let mut waited = Duration::ZERO;
        while waited < grace {
            thread::sleep(step);
            waited += step;
            if !is_live() {
                return true;
            }
        }
    }
    !is_live()
}

/// terminate one process while its caller-provided identity still matches.
#[cfg(unix)]
pub(crate) fn shutdown_process_if(pid: u32, is_owned: impl FnMut() -> bool) {
    let Ok(target) = i32::try_from(pid) else {
        return;
    };
    let _ = shutdown_unix_target(target, is_owned);
}

/// terminates the live PTY leader only while it is still provably this session's (see `process_env::process_is_session_leader`); once wait returns, exact session-process cleanup handles every descendant.
/// `proven_wrapper` is the `tm _session` process that owns the session when the caller can vouch for it: `Some(std::process::id())` from inside the wrapper, `process_env::proven_session_wrapper(record)` from outside.
#[cfg(unix)]
pub(crate) fn shutdown_live_session_leader(
    session_id: &str,
    leader_pid: u32,
    proven_wrapper: Option<u32>,
) -> bool {
    let Ok(leader) = i32::try_from(leader_pid) else {
        return false;
    };
    let owns_process =
        || crate::process_env::process_is_session_leader(leader_pid, session_id, proven_wrapper);
    let discovery_deadline = std::time::Instant::now() + SESSION_OWNERSHIP_DISCOVERY_GRACE;
    while !owns_process() {
        if !crate::session::pid_is_live(leader_pid) {
            return false;
        }
        if std::time::Instant::now() >= discovery_deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    shutdown_unix_target(leader, owns_process)
}

/// terminate every process whose current environment proves session ownership.
/// no numeric pid/pgid is accepted from a stale record, and ownership is
/// revalidated immediately before every signal. returns whether any owned
/// process was found.
#[cfg(unix)]
pub(crate) fn shutdown_session_processes(session_id: &str) -> bool {
    let own_pid = std::process::id();
    let discovery_deadline = std::time::Instant::now() + SESSION_OWNERSHIP_DISCOVERY_GRACE;
    let mut discovered_owned_process = false;
    for (signal, grace) in [
        (libc::SIGHUP, Duration::from_secs(SESSION_HUP_GRACE_SECS)),
        (libc::SIGTERM, Duration::from_secs(SESSION_TERM_GRACE_SECS)),
        (libc::SIGKILL, Duration::from_secs(SESSION_KILL_SETTLE_SECS)),
    ] {
        let deadline = std::time::Instant::now() + grace;
        let mut signalled = HashSet::new();
        loop {
            let owned = crate::process_env::session_owned_pids(session_id)
                .into_iter()
                .filter(|pid| *pid != own_pid)
                .collect::<Vec<_>>();
            if owned.is_empty() {
                // a freshly spawned process can be live before the OS exposes its exact environment: only an initial empty scan gets this bounded retry; once ownership has been observed, empty means done.
                if !discovered_owned_process && std::time::Instant::now() < discovery_deadline {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                return discovered_owned_process;
            }
            discovered_owned_process = true;
            for pid in owned {
                if signalled.insert(pid)
                    && crate::process_env::process_is_owned_by_session(pid, session_id)
                    && let Ok(pid) = i32::try_from(pid)
                {
                    // continue a paused member, as in `shutdown_unix_target`.
                    unsafe {
                        libc::kill(pid, signal);
                        libc::kill(pid, libc::SIGCONT);
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    discovered_owned_process
}

#[cfg(not(unix))]
pub(crate) fn shutdown_process_if(_pid: u32, _is_owned: impl FnMut() -> bool) {}

#[cfg(not(unix))]
pub(crate) fn shutdown_live_session_leader(
    _session_id: &str,
    _leader_pid: u32,
    _proven_wrapper: Option<u32>,
) -> bool {
    false
}

#[cfg(not(unix))]
pub(crate) fn shutdown_session_processes(_session_id: &str) -> bool {
    false
}

/// default grid for a headless worker (no controlling TTY, no remote viewport), roomy enough for a full-screen TUI unattended; a terminal-lens viewport that attaches resizes the PTY to it.
const HEADLESS_DEFAULT_COLS: u16 = 120;
const HEADLESS_DEFAULT_ROWS: u16 = 40;
pub(crate) const LOCAL_SESSION_STATUS_KEY: &[u8] = b"\x1b[23~";
pub(crate) const LOCAL_SESSION_STATUS_VISIBLE: Duration = Duration::from_secs(3);
pub(crate) const LOCAL_TERMINAL_TITLE_POLL: Duration = Duration::from_millis(750);
const TITLE_STACK_PUSH: &[u8] = b"\x1b[22;2t";
const TITLE_STACK_POP: &[u8] = b"\x1b[23;2t";

/// the local terminal's size, or `None` without a controlling tty (a daemon-spawned worker); only the fallback while no attached viewport is active.
fn local_pty_size() -> Option<PtySize> {
    if !io::stdout().is_terminal() {
        return None;
    }
    let (cols, rows) = terminal::size().ok()?;
    Some(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

pub(crate) fn terminal_session_title(session_id: &str) -> String {
    let title = session::load_record(session_id)
        .map(|mut record| {
            if record.slug.is_none() {
                session::enrich_derived_from_events(&mut record);
            }
            record.slug.unwrap_or_else(|| session_id.to_string())
        })
        .unwrap_or_else(|_| session_id.to_string());
    sanitize_terminal_title(&title)
}

pub(crate) fn terminal_session_status_banner(
    session_id: &str,
    title: &str,
    current_state: &str,
) -> String {
    let identity = if title == session_id {
        title.to_string()
    } else {
        format!("{title} ({session_id})")
    };
    let mut records = session::list_stored_live_records(session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .unwrap_or_default();
    let edges = records
        .iter()
        .map(|record| (record.id.as_str(), record.parent_id.as_deref()))
        .collect::<Vec<_>>();
    let depths = session::descendant_depths(session_id, &edges)
        .into_iter()
        .collect::<HashMap<_, _>>();
    records.retain(|record| {
        record.kind == session::SessionKind::Worker && depths.contains_key(&record.id)
    });
    records.sort_by_key(|record| {
        (
            depths.get(&record.id).copied().unwrap_or(usize::MAX),
            record.started_at_ms,
        )
    });

    let mut child_labels = Vec::with_capacity(records.len());
    for mut record in records {
        if record.slug.is_none() {
            session::enrich_derived_from_events(&mut record);
        }
        child_labels.push(format!(
            "{} {}",
            record.slug.as_deref().unwrap_or(&record.id),
            record.state.as_str()
        ));
    }
    let detail = if child_labels.is_empty() {
        format!("{current_state} · no sub-agents")
    } else {
        let count = child_labels.len();
        format!(
            "{current_state} · {count} sub-agent{}: {}",
            if count == 1 { "" } else { "s" },
            child_labels.join(" · ")
        )
    };
    fit_session_status_banner(
        &identity,
        &detail,
        terminal::size()
            .ok()
            .map(|(cols, _)| cols)
            .filter(|cols| *cols > 0)
            .unwrap_or(120),
        std::env::var_os("NO_COLOR").is_none(),
    )
}

fn sanitize_terminal_title(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(120)
        .collect()
}

pub(crate) fn write_terminal_title(stdout: &mut impl Write, title: &str) -> io::Result<()> {
    write!(stdout, "\x1b]2;{title}\x1b\\")
}

pub(crate) fn push_terminal_title(stdout: &mut impl Write, title: &str) -> io::Result<()> {
    stdout.write_all(TITLE_STACK_PUSH)?;
    write_terminal_title(stdout, title)
}

pub(crate) fn pop_terminal_title(stdout: &mut impl Write) -> io::Result<()> {
    stdout.write_all(TITLE_STACK_POP)
}

pub(crate) fn write_status_overlay(
    stdout: &mut impl Write,
    banner: &str,
    active_state: &[u8],
) -> io::Result<()> {
    stdout.write_all(b"\x1b[?25l\x1b[?6l\x1b[1;1H\x1b[2K\x1b[0m")?;
    stdout.write_all(banner.as_bytes())?;
    // no DECSC/DECRC: applications own the terminal's one saved cursor slot. the authoritative model restores cursor position and shape, origin mode, visibility and active SGR without touching it.
    stdout.write_all(active_state)
}

fn fit_session_status_banner(identity: &str, detail: &str, cols: u16, color: bool) -> String {
    let cols = usize::from(cols);
    let empty = crate::diag::render_session_banner(identity, color, Some(""));
    let fixed_width = UnicodeWidthStr::width(crate::ansi::strip(&empty).as_str());
    let detail = ellipsize(detail, cols.saturating_sub(fixed_width));
    crate::diag::render_session_banner(identity, color, Some(&detail))
}

fn ellipsize(value: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(value) <= max_width {
        return value.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let content_width = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut width = 0usize;
    for ch in value.chars() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width.saturating_add(ch_width) > content_width {
            break;
        }
        out.push(ch);
        width = width.saturating_add(ch_width);
    }
    out.push('…');
    out
}

struct ChildOutput {
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    capture: Option<crate::child_startup::OutputCapture>,
    stream_logs: Option<[Transcript; 2]>,
    first_byte_session: Option<String>,
}

fn spawn_output_proxy(
    output: ChildOutput,
    terminal: Arc<WrapperTerminal>,
    transcript: Transcript,
    state_machine: Arc<StateMachine>,
    mut activity_decoder: ActivityDecoder,
    launch_account: Option<crate::accounts::LaunchAccountMetadata>,
    query_writer: Option<Arc<Mutex<Box<dyn Write + Send>>>>,
) -> Result<thread::JoinHandle<io::Result<()>>> {
    let ChildOutput {
        master,
        capture,
        stream_logs,
        mut first_byte_session,
    } = output;
    let reader = master
        .lock()
        .expect("pty master lock poisoned")
        .try_clone_reader()
        .context("failed to clone pty reader")?;

    let pty_fd = master
        .lock()
        .expect("pty master lock poisoned")
        .as_raw_fd()
        .context("pty master exposes no fd")?;
    let mut reader = crate::child_startup::OutputReader::new(reader, pty_fd, capture);
    Ok(thread::spawn(move || {
        let mut stdout = io::stdout().lock();
        let mut stdout_connected = true;
        let mut buffer = [0_u8; 8192];
        let mut account_health = LaunchAccountHealthDetector::new(launch_account);
        let mut query_responder =
            query_writer.map(|writer| (writer, TerminalQueryResponder::new()));

        loop {
            match reader.read(&mut buffer) {
                Ok((0, _)) => break,
                Ok((count, source)) => {
                    let chunk = &buffer[..count];
                    if let Some(index) = source
                        && stream_logs.as_ref().expect("command stream logs")[index]
                            .write(chunk)
                            .is_none()
                    {
                        return Err(io::Error::other("command stream capture failed"));
                    }
                    // capture and parse before touching local stdout: once a terminal window closes, stdout fails permanently but the worker may stay alive for its recovery window, so keep draining the PTY so it never blocks on a full buffer and its history stays current.
                    let pty_offset = transcript.write(chunk);
                    if let Some(id) = first_byte_session.take() {
                        crate::note!("first PTY byte session={id} at_ms={}", now_ms());
                    }
                    if stream_logs.is_some() && pty_offset.is_none() {
                        return Err(io::Error::other("command transcript capture failed"));
                    }
                    terminal.feed(chunk, pty_offset);
                    state_machine.handle_chunk(chunk);
                    account_health.handle_chunk(chunk);
                    activity_decoder.handle_chunk(chunk);
                    if let Some((writer, responder)) = query_responder.as_mut() {
                        responder.handle_chunk(chunk, writer, terminal.has_raw_client(), &|| {
                            terminal.cursor_position()
                        });
                    }
                    if stdout_connected
                        && (stdout.write_all(chunk).is_err() || stdout.flush().is_err())
                    {
                        stdout_connected = false;
                    }
                }
                Err(error) => {
                    if is_pty_closed_error(&error) {
                        break;
                    }
                    activity_decoder.finish();
                    return Err(error);
                }
            }
        }

        // flush buffered tail activity (trailing tool-call close / assistant message) before the proxy thread exits.
        activity_decoder.finish();
        Ok(())
    }))
}

pub(crate) const TERMINAL_ATTACH_QUEUE_FRAMES: usize = 256;
const TERMINAL_SCROLLBACK_CHUNK_ROWS: usize = 64;
const TERMINAL_ATTACH_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// fastest a screen-mode client is re-rendered; bounds render cost (one `rehydrate` under the terminal lock) and wire bytes: however often the child repaints within an interval the client sees one screen, and none when it did not change.
pub(crate) const TERMINAL_SCREEN_FRAME_INTERVAL: Duration = Duration::from_millis(100);

/// the session wrapper's terminal model: feeding and registration share one lock so an attaching client gets a state frame and ready marker before the first raw byte after that state. live output uses bounded non-blocking queues: socket i/o never holds the lock and a slow client is disconnected to restart the cheap handshake.
pub(crate) struct WrapperTerminal {
    state: Mutex<WrapperTerminalState>,
}

struct WrapperTerminalState {
    engine: TerminalEngine,
    clients: HashMap<u64, AttachClient>,
    next_client_id: u64,
    layout_epoch: u64,
    pty_offset: u64,
}

/// one attached client's live delivery: a raw client is fed exact PTY bytes through its bounded queue; a screen client is only marked dirty here and its writer thread renders at [`TERMINAL_SCREEN_FRAME_INTERVAL`], so the PTY reader never pays for a screen render under the terminal lock.
struct AttachClient {
    frames: SyncSender<control::TermAttachFrame>,
    live: control::TermLiveMode,
    dirty: Arc<AtomicBool>,
}

impl WrapperTerminal {
    pub(crate) fn new(rows: u16, cols: u16, scrollback_bytes: usize) -> Result<Self> {
        let engine = TerminalEngine::new(rows, cols, scrollback_bytes)
            .map_err(anyhow::Error::msg)
            .context("failed to create wrapper terminal engine")?;
        Ok(Self {
            state: Mutex::new(WrapperTerminalState {
                engine,
                clients: HashMap::new(),
                next_client_id: 1,
                layout_epoch: 0,
                pty_offset: 0,
            }),
        })
    }

    pub(crate) fn attached_client_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clients
            .len()
    }

    /// true while a raw attached client exists: a real terminal emulator holding the wrapper's state answers the child's capability queries itself, so the headless responder must stay silent or its second answer lands in the child as typed input. screen clients render server-side and answer nothing.
    pub(crate) fn has_raw_client(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clients
            .values()
            .any(|client| client.live == control::TermLiveMode::Raw)
    }

    /// the live 1-based cursor position for CPR answers, or `None` when the render state cannot be read (callers fall back to the origin).
    pub(crate) fn cursor_position(&self) -> Option<(u16, u16)> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.engine.snapshot().map(|snapshot| {
            (
                snapshot.cursor.0.saturating_add(1),
                snapshot.cursor.1.saturating_add(1),
            )
        })
    }

    pub(crate) fn feed(&self, bytes: &[u8], pty_offset: Option<u64>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.engine.feed(bytes);
        if let Some(pty_offset) = pty_offset {
            state.pty_offset = pty_offset;
        }
        if state.clients.is_empty() {
            return;
        }
        state.clients.retain(|_, client| match client.live {
            control::TermLiveMode::Raw => {
                match client
                    .frames
                    .try_send(control::TermAttachFrame::Output(bytes.to_vec()))
                {
                    Ok(()) => true,
                    Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
                }
            }
            control::TermLiveMode::Screen => {
                client.dirty.store(true, Ordering::Relaxed);
                true
            }
        });
    }

    pub(crate) fn resize(&self, rows: u16, cols: u16) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.engine.resize(rows, cols) {
            return;
        }
        state.layout_epoch = state.layout_epoch.wrapping_add(1);
        state.clients.retain(|_, client| {
            // a screen client is also dirtied: the next render carries the new geometry, so it never paints a frame at the old layout.
            client.dirty.store(true, Ordering::Relaxed);
            match client
                .frames
                .try_send(control::TermAttachFrame::Resize { cols, rows })
            {
                Ok(()) => true,
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    /// hands one client the O(screen) baseline and then the live PTY tee.
    /// `history` is the client's statement of whether it renders retained scrollback: a client that does not (the daemon's REST snapshot) gets no backfill, since formatting the retention costs a pass per 64-row chunk under the lock `feed` takes and stalled the live tee at the 8 MiB cap.
    /// `live` is how everything after the baseline reaches the client; see [`control::TermLiveMode`] for why `tm attach` cannot take raw bytes.
    pub(crate) fn start_attach(
        terminal: &Arc<Self>,
        stream: std::os::unix::net::UnixStream,
        history: bool,
        live: control::TermLiveMode,
    ) {
        let (sender, receiver) = sync_channel(TERMINAL_ATTACH_QUEUE_FRAMES);
        let dirty = Arc::new(AtomicBool::new(false));
        let (client_id, backfill) = {
            // holding the same lock as `feed` pauses only this client's tail; state and ready enter its queue before registration, so there is no byte gap and no raw frame overtakes the baseline.
            let mut state = terminal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rehydrate = state
                .engine
                .rehydrate()
                .ok_or_else(|| "failed to render wrapper terminal rehydration state".to_string());
            let scrollback =
                if history {
                    state.engine.scrollback_state().map(Some).map_err(|error| {
                        format!("failed to read wrapper terminal scrollback: {error}")
                    })
                } else {
                    Ok(None)
                };
            let (rehydrate, scrollback) = match (rehydrate, scrollback) {
                (Ok(rehydrate), Ok(scrollback)) => (rehydrate, scrollback),
                (Err(message), _) | (_, Err(message)) => {
                    tracing::warn!("{message}");
                    drop(state);
                    let mut stream = stream;
                    let _ = stream.set_write_timeout(Some(TERMINAL_ATTACH_WRITE_TIMEOUT));
                    let _ = control::write_term_attach_prelude(&mut stream);
                    let _ = control::write_term_attach_frame(
                        &mut stream,
                        &control::TermAttachFrame::Error(message),
                    );
                    return;
                }
            };
            let client_id = state.next_client_id;
            state.next_client_id = state.next_client_id.wrapping_add(1).max(1);
            sender
                .send(control::TermAttachFrame::State {
                    cols: rehydrate.cols,
                    rows: rehydrate.rows,
                    scrollback_rows: rehydrate.scrollback_rows as u64,
                    pty_offset: state.pty_offset,
                    ansi: rehydrate.ansi,
                })
                .expect("new terminal attach receiver is connected");
            sender
                .send(control::TermAttachFrame::Ready)
                .expect("new terminal attach receiver is connected");
            state.clients.insert(
                client_id,
                AttachClient {
                    frames: sender,
                    live,
                    dirty: Arc::clone(&dirty),
                },
            );
            let layout_epoch = state.layout_epoch;
            (
                client_id,
                scrollback.map(|scrollback| ScrollbackBackfill {
                    screen: scrollback.screen,
                    layout_epoch,
                    oldest_generation: scrollback.generation.saturating_sub(scrollback.rows as u64),
                    next_generation: scrollback.generation,
                }),
            )
        };

        let writer_terminal = Arc::clone(terminal);
        let spawn = thread::Builder::new()
            .name(format!("term-attach-{client_id}"))
            .spawn(move || {
                if let Err(error) =
                    writer_terminal.write_attach_stream(stream, receiver, backfill, live, &dirty)
                {
                    tracing::debug!("terminal attach stream ended: {error}");
                }
                writer_terminal.remove_client(client_id);
            });
        if let Err(error) = spawn {
            terminal.remove_client(client_id);
            tracing::warn!("failed to start terminal attach writer: {error}");
        }
    }

    fn write_attach_stream(
        &self,
        mut stream: std::os::unix::net::UnixStream,
        receiver: Receiver<control::TermAttachFrame>,
        mut backfill: Option<ScrollbackBackfill>,
        live: control::TermLiveMode,
        dirty: &AtomicBool,
    ) -> io::Result<()> {
        stream.set_write_timeout(Some(TERMINAL_ATTACH_WRITE_TIMEOUT))?;
        control::write_term_attach_prelude(&mut stream)?;
        let mut backfill_finished = false;
        // the last screen this client was shown, so an unchanged render is not resent; seeded from the baseline as relayed below, otherwise a child repainting the same screen forever would turn a small delta stream into a full screen every interval.
        let mut shown: Option<(u16, u16, Vec<u8>)> = None;
        loop {
            // raw PTY output always wins over background history; the initial state and ready frames are already at the head of this queue.
            loop {
                match receiver.try_recv() {
                    Ok(frame) => {
                        if let control::TermAttachFrame::State {
                            cols, rows, ansi, ..
                        } = &frame
                        {
                            shown = Some((*cols, *rows, ansi.clone()));
                        }
                        control::write_term_attach_frame(&mut stream, &frame)?;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }

            if !backfill_finished {
                // `None` is a client that does not render history; it still gets the terminating frame so every client runs the same baseline, history, live state machine.
                if let Some(backfill) = backfill.as_mut()
                    && backfill.next_generation > backfill.oldest_generation
                {
                    // the terminal is locked only while one small retained chunk is resolved and formatted; history can go stale without invalidating the ready live tee, so abandon only the optional backfill then.
                    let end_generation = backfill.next_generation;
                    let start_generation = end_generation
                        .saturating_sub(TERMINAL_SCROLLBACK_CHUNK_ROWS as u64)
                        .max(backfill.oldest_generation);
                    let chunk = 'backfill: {
                        let state = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let current = match state.engine.scrollback_state() {
                            Ok(current) => current,
                            Err(error) => {
                                tracing::debug!(
                                    "terminal attach stopped history backfill: {error}"
                                );
                                break 'backfill None;
                            }
                        };
                        let current_oldest = current.generation.saturating_sub(current.rows as u64);
                        if state.layout_epoch != backfill.layout_epoch
                            || current.screen != backfill.screen
                            || end_generation > current.generation
                            || start_generation < current_oldest
                        {
                            tracing::debug!(
                                "terminal attach stopped stale history backfill after layout or retention changed"
                            );
                            break 'backfill None;
                        }
                        let Ok(end_row) =
                            usize::try_from(end_generation.saturating_sub(current_oldest))
                        else {
                            tracing::debug!(
                                "terminal attach stopped history backfill: cursor exceeds usize"
                            );
                            break 'backfill None;
                        };
                        let Ok(rows) =
                            usize::try_from(end_generation.saturating_sub(start_generation))
                        else {
                            tracing::debug!(
                                "terminal attach stopped history backfill: chunk exceeds usize"
                            );
                            break 'backfill None;
                        };
                        match state.engine.scrollback_chunk(end_row, rows) {
                            Ok(Some(chunk)) => Some((chunk, current_oldest)),
                            Ok(None) => {
                                tracing::debug!(
                                    "terminal attach stopped history backfill: rows disappeared"
                                );
                                None
                            }
                            Err(error) => {
                                tracing::debug!(
                                    "terminal attach stopped history backfill: {error}"
                                );
                                None
                            }
                        }
                    };
                    let Some((chunk, current_oldest)) = chunk else {
                        control::write_term_attach_frame(
                            &mut stream,
                            &control::TermAttachFrame::ScrollbackEnd,
                        )?;
                        backfill_finished = true;
                        continue;
                    };
                    backfill.next_generation = start_generation;
                    let retained_row_offset =
                        current_oldest.saturating_sub(backfill.oldest_generation);
                    control::write_term_attach_frame(
                        &mut stream,
                        &control::TermAttachFrame::Scrollback {
                            start_row: retained_row_offset.saturating_add(chunk.start_row as u64),
                            end_row: retained_row_offset.saturating_add(chunk.end_row as u64),
                            ansi: chunk.ansi,
                        },
                    )?;
                    continue;
                }
                control::write_term_attach_frame(
                    &mut stream,
                    &control::TermAttachFrame::ScrollbackEnd,
                )?;
                backfill_finished = true;
                continue;
            }

            if live == control::TermLiveMode::Screen {
                // wake on a control frame or the frame interval, then render at most one screen per interval; rendering here rather than in `feed` keeps the PTY reader off the render path and coalesces a burst of repaints into one render.
                match receiver.recv_timeout(TERMINAL_SCREEN_FRAME_INTERVAL) {
                    Ok(frame) => control::write_term_attach_frame(&mut stream, &frame)?,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return Ok(()),
                }
                if dirty.swap(false, Ordering::Relaxed) {
                    let rendered = {
                        let mut state = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state
                            .engine
                            .rehydrate()
                            .map(|rehydrate| (rehydrate, state.pty_offset))
                    };
                    let Some((rehydrate, pty_offset)) = rendered else {
                        // a screen we cannot render is not a reason to drop a live client; the next interval tries again.
                        dirty.store(true, Ordering::Relaxed);
                        continue;
                    };
                    // equality is the screen itself: `pty_offset` advances with every byte the child writes, so including it would defeat the point for a child that repaints unchanged.
                    let next = (rehydrate.cols, rehydrate.rows, rehydrate.ansi);
                    if shown.as_ref() == Some(&next) {
                        continue;
                    }
                    let (cols, rows, ansi) = next;
                    control::write_term_attach_frame(
                        &mut stream,
                        &control::TermAttachFrame::State {
                            cols,
                            rows,
                            scrollback_rows: rehydrate.scrollback_rows as u64,
                            pty_offset,
                            ansi: ansi.clone(),
                        },
                    )?;
                    shown = Some((cols, rows, ansi));
                }
                continue;
            }

            match receiver.recv() {
                Ok(frame) => control::write_term_attach_frame(&mut stream, &frame)?,
                Err(_) => return Ok(()),
            }
        }
    }

    fn remove_client(&self, client_id: u64) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clients
            .remove(&client_id);
    }
}

struct ScrollbackBackfill {
    screen: i32,
    layout_epoch: u64,
    oldest_generation: u64,
    next_generation: u64,
}

struct LaunchAccountHealthDetector {
    metadata: Option<crate::accounts::LaunchAccountMetadata>,
    stripper: crate::ansi::Stripper,
    recent_text: String,
    last_status: Option<crate::accounts::AccountStatus>,
}

impl LaunchAccountHealthDetector {
    fn new(metadata: Option<crate::accounts::LaunchAccountMetadata>) -> Self {
        Self {
            metadata,
            stripper: crate::ansi::Stripper::default(),
            recent_text: String::new(),
            last_status: None,
        }
    }

    fn handle_chunk(&mut self, chunk: &[u8]) {
        if self.metadata.is_none() {
            return;
        }
        let decoded = String::from_utf8_lossy(chunk);
        // the stripper holds its state across reads: pty reads split anywhere, and stripping each chunk fresh reads an orphaned escape as text, leaking fragments like `[31m` into the recorded reason.
        let stripped = self.stripper.push(&decoded);
        self.recent_text.push_str(&stripped);
        if self.recent_text.len() > 4096 {
            let cut = self.recent_text.len() - 4096;
            let safe = round_up_to_char_boundary(&self.recent_text, cut);
            self.recent_text = self.recent_text[safe..].to_string();
        }
        let Some((status, reason)) = classify_launch_account_health(&self.recent_text) else {
            return;
        };
        if self.last_status == Some(status) {
            return;
        }
        self.last_status = Some(status);
        if let Some(metadata) = self.metadata.as_ref() {
            crate::accounts::record_launch_output_health(metadata, status, reason);
        }
    }
}

pub(crate) fn classify_launch_account_health(
    text: &str,
) -> Option<(crate::accounts::AccountStatus, String)> {
    for line in text.lines().rev().take(24) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if crate::harness_filter::is_usage_limit_banner(trimmed) {
            return Some((
                crate::accounts::AccountStatus::QuotaExceeded,
                trimmed.to_string(),
            ));
        }
        let lower = trimmed
            .trim_start_matches(['■', '●', '▪', '•'])
            .trim_start()
            .to_ascii_lowercase();
        const AUTH_LEADS: &[&str] = &[
            "access token could not be refreshed",
            "your access token could not be refreshed",
            "please sign in again",
            "please run /login",
            "not logged in",
            "api error: 401",
            "invalid authentication credentials",
        ];
        // codex's logger prefixes a timestamp and target to the same sentence
        if AUTH_LEADS.iter().any(|lead| lower.starts_with(lead))
            || lower.contains("codex_login::auth::manager: failed to refresh token: your access token could not be refreshed")
        {
            return Some((
                crate::accounts::AccountStatus::SignedOut,
                trimmed.to_string(),
            ));
        }
        if lower.starts_with("rate limit exceeded")
            || lower.starts_with("you are being rate limited")
            || lower.starts_with("too many requests")
            || lower.starts_with("api error: 429")
            // codex's terminal line after its n/5 reconnect attempts; the turn never fails, so this screen text is the only signal the account is refusing work.
            || (lower.starts_with("exceeded retry limit") && lower.contains("429"))
            // the reconnect widget writes cursor-addressed fragments with no newlines, so the stripped stream has no clean line at any line start ("exceeded rety limit, last tatus:429to many requests"): match its stable core; the interrupt hint keeps prose about 429s from marking the account.
            || (lower.contains("reconnecting")
                && lower.contains("429")
                && lower.contains("esc to interrupt"))
        {
            return Some((
                crate::accounts::AccountStatus::RateLimited,
                trimmed.to_string(),
            ));
        }
    }
    None
}

fn round_up_to_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

/// copies the local terminal's input into the child PTY: Ctrl-C is an ordinary byte here and stays a child SIGINT. EOF/EIO means the launching terminal disappeared and enters the recoverable close window, not an intentional interrupt or stop.
fn spawn_input_proxy(
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    terminal_close: TerminalCloseGrace,
    human_input: Arc<control::HumanInputState>,
) {
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0_u8; 8192];

        loop {
            match stdin.read(&mut buffer) {
                Ok(0) => {
                    terminal_close.detach("stdin_eof");
                    break;
                }
                Ok(count) => {
                    // observe under the same writer lock as the write, like the `TermInput` path: the send hold-check and the submit clearing are both under it, so a keystroke wins the hold or is tracked after the submit, never observed-then-wiped.
                    let mut writer = writer.lock().expect("pty writer lock poisoned");
                    // a write failure means the child PTY is already closed; `child.wait()` returns on its own, so stop forwarding without re-signalling.
                    if writer.write_all(&buffer[..count]).is_err() {
                        break;
                    }
                    if writer.flush().is_err() {
                        break;
                    }
                    human_input.observe(&buffer[..count]);
                }
                Err(error) => {
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    // EIO etc. on stdin is the same hangup as EOF on this platform's pty teardown.
                    terminal_close.detach("stdin_error");
                    break;
                }
            }
        }
    });
}

type CpuBoundarySample = (u64, HashMap<(u32, u64), u64>);

/// tracks how long a headless agent has been continuously idle and decides when to reap it; separate from the ticker loop so the reset logic and grace threshold are unit-testable without a PTY. the mailbox check is lazy so it runs only once the grace has elapsed.
struct IdleReaper {
    reap_after_ms: u64,
    /// start of the current idle stretch; `None` whenever the agent is doing anything but idling at an empty prompt.
    idle_since_ms: Option<u64>,
    descendant_cpu_baseline: Option<CpuBoundarySample>,
    descendant_cpu_due_sample: Option<CpuBoundarySample>,
}

impl IdleReaper {
    fn new(reap_after_ms: u64) -> Self {
        Self {
            reap_after_ms,
            idle_since_ms: None,
            descendant_cpu_baseline: None,
            descendant_cpu_due_sample: None,
        }
    }

    /// `true` means reap now; disabled (`reap_after_ms == 0`) never reaps and anything but idle-and-not-awaiting resets the clock. `mail_allows_reap` is false only while unread mail is inside its grace window.
    fn tick(
        &mut self,
        state: state::State,
        awaiting_answer: bool,
        now_ms: u64,
        mail_allows_reap: impl FnOnce() -> bool,
    ) -> bool {
        if self.reap_after_ms == 0 {
            return false;
        }
        // `errored` is a parked turn, as idle for reaping an unattended worker: nothing runs and no human is there to change that.
        if matches!(state, state::State::Idle | state::State::Errored) && !awaiting_answer {
            let since = *self.idle_since_ms.get_or_insert(now_ms);
            now_ms.saturating_sub(since) >= self.reap_after_ms && mail_allows_reap()
        } else {
            self.reset();
            false
        }
    }

    fn reset(&mut self) {
        self.idle_since_ms = None;
        self.descendant_cpu_baseline = None;
        self.descendant_cpu_due_sample = None;
    }

    /// the wrapper cannot see the daemon's process hygiene snapshot: sample at the idle boundary and when reap becomes due; a working descendant restarts the idle window, while an idle helper uses too little CPU to keep the session forever.
    fn tick_with_descendant_cpu(
        &mut self,
        state: state::State,
        awaiting_answer: bool,
        now_ms: u64,
        mail_allows_reap: impl FnOnce() -> bool,
        session_id: &str,
        harness_pid: u32,
    ) -> bool {
        let due = self.tick(state, awaiting_answer, now_ms, mail_allows_reap);
        if self.idle_since_ms.is_none() || self.reap_after_ms == 0 {
            return false;
        }
        let wrapper_pid = std::process::id();
        if self.descendant_cpu_baseline.is_none() {
            if let Ok(sample) =
                crate::process_hygiene::sample_descendant_cpu(session_id, harness_pid, wrapper_pid)
            {
                self.descendant_cpu_baseline = Some((now_ms, sample));
            }
            return false;
        }
        if !due {
            return false;
        }
        if let Some((sampled_at, _)) = &self.descendant_cpu_due_sample
            && now_ms.saturating_sub(*sampled_at) < self.reap_after_ms.min(5_000)
        {
            return false;
        }
        let Ok(current) =
            crate::process_hygiene::sample_descendant_cpu(session_id, harness_pid, wrapper_pid)
        else {
            return false;
        };
        let Some((since, baseline)) = &self.descendant_cpu_baseline else {
            return false;
        };
        if crate::process_hygiene::descendants_worked_between(baseline, &current, *since, now_ms) {
            self.reset();
            return false;
        }
        if let Some((sampled_at, previous)) = &self.descendant_cpu_due_sample {
            // a job could have started near the end of a long idle window; five seconds of fresh CPU history catches it without a poller.
            if crate::process_hygiene::descendants_worked_between(
                previous,
                &current,
                *sampled_at,
                now_ms,
            ) {
                self.reset();
                return false;
            }
            true
        } else {
            self.descendant_cpu_due_sample = Some((now_ms, current));
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_state_ticker(
    state_machine: Arc<StateMachine>,
    record: session::SessionRecord,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    harness: Harness,
    mail_nudge: bool,
    human_input: Arc<control::HumanInputState>,
    terminal_close: TerminalCloseGrace,
    codex_delivery: Option<crate::activity::CodexDeliveryControl>,
) {
    // `mail_nudge` is true for agent harnesses, including interactive ones.
    // a foreground agent still needs durable coordination delivered after its human input clears; plain shells stay human-owned and never auto-submit mail. idle reaping stays limited to eligible headless records below.
    let idle_reap_ms = if crate::idle_sessions::eligible(&record) {
        0
    } else if session::is_idle_headless_auto_reap_eligible(&record) {
        config::Config::load()
            .map(|c| c.session.idle_reap_minutes.saturating_mul(60_000))
            .unwrap_or(0)
    } else {
        0
    };
    let events_log = terminal_close.events.clone();
    let mut mail = mail_nudge.then(|| {
        crate::mail_nudge::MailNudge::new(
            record.clone(),
            events_log.clone(),
            Arc::clone(&state_machine),
            Arc::clone(&writer),
            Arc::clone(&human_input),
            harness,
            codex_delivery,
            true,
        )
    });
    thread::spawn(move || {
        // the wedge whose refusal is already on the account, by detection time and reset.
        let mut recorded_wedge: Option<(u64, Option<u64>)> = None;
        let mut reaper = IdleReaper::new(idle_reap_ms);
        // the directory holding this session's socket and live record: once gone nothing can list, message or stop the session, so it ends itself (test homes deleted under a running session leaked them for days).
        let sessions_dir = record.socket_path.parent().map(Path::to_path_buf);
        let mut bootstrap_reported = false;
        crate::bootstrap_namespace::drop_previous_notices(&record.scope, &record.id);
        loop {
            thread::sleep(Duration::from_millis(500));
            if sessions_dir.as_deref().is_some_and(|dir| !dir.exists()) {
                crate::note!("ending {}: its state home was removed", record.id);
                shutdown_live_session_leader(&record.id, record.pid, Some(std::process::id()));
                break;
            }
            state_machine.tick();
            if !bootstrap_reported && crate::bootstrap_namespace::is_dead() {
                let message = crate::bootstrap_namespace::recovery_message(&record.id);
                crate::tm_eprintln!("warning: {message}");
                // use the durable system-mail path: the idle nudge respects turns and human drafts and the daemon projects delivery without another health authority.
                let notice_key = format!("bootstrap-dead:{}:{}", record.id, record.started_at_ms);
                match mailbox::deliver(
                    &record.scope,
                    "system:bootstrap",
                    &record.id,
                    &message,
                    Some(&notice_key),
                    None,
                ) {
                    Ok(_) => bootstrap_reported = true,
                    Err(error) => crate::tm_eprintln!("cannot record bootstrap warning: {error:#}"),
                }
            }
            let mut snapshot = state_machine.snapshot();
            terminal_close.tick(snapshot.state, snapshot.awaiting_answer, now_ms());

            if let Some(mail) = mail.as_mut() {
                mail.observe_acknowledgement(&snapshot);
            }

            if matches!(snapshot.state, state::State::Exited) {
                for pending in state_machine.queued_sends() {
                    if let Some(message_id) = pending.client_message_id.as_deref() {
                        events_log.cancel_expected_user_message(message_id);
                    }
                }
                state_machine.clear_queued_sends();
                break;
            }

            // clean up queued mid-turn sends whose user-message has appeared in events (the harness auto-submitted the text when the turn ended).
            let mut submitted_attachments = Vec::new();
            state_machine.retain_queued_sends(|pending| {
                let submitted_at = crate::events::user_message_timestamp_after_offset(
                    &record.events_path,
                    harness,
                    &pending.text,
                    pending.events_offset,
                );
                if let Some(ts_ms) = submitted_at
                    && crate::share::has_staged_attachment_reference(&pending.text)
                {
                    submitted_attachments.push((
                        pending.text.clone(),
                        pending.client_message_id.clone(),
                        ts_ms,
                    ));
                }
                submitted_at.is_none()
            });
            for (text, id, ts_ms) in submitted_attachments {
                crate::control::record_injection_at(
                    &events_log,
                    "send",
                    &text,
                    true,
                    id.as_deref(),
                    None,
                    ts_ms,
                );
            }

            // a human draft in the composer cancels queued sends: Enter would submit or conflict with the draft.
            if crate::control::composer_holds_unsubmitted_human_input(&human_input)
                && state_machine.has_queued_sends()
            {
                for pending in state_machine.queued_sends() {
                    if let Some(msg_id) = pending.client_message_id.as_deref() {
                        events_log.cancel_expected_user_message(msg_id);
                    }
                }
                state_machine.clear_queued_sends();
                crate::note!(
                    "[SEND:QUEUED-CANCELLED] session={} composer holds human input; cancelled queued send retry",
                    record.id
                );
            }

            // a queued send's turn ended and the session is stably Idle without the user-message appearing: the harness dropped the submit Enter mid-turn, so press Enter again and confirm-and-retry.
            let retry_queued_send = state_machine.has_queued_sends()
                && matches!(snapshot.state, state::State::Idle)
                && !snapshot.awaiting_answer
                && snapshot.provider_limit_wedge.is_none()
                && !crate::control::composer_holds_unsubmitted_human_input(&human_input)
                && now_ms().saturating_sub(snapshot.last_change_ms) >= 500;
            if retry_queued_send
                && let Some(pending) = state_machine.queued_sends().into_iter().next()
                && (state_machine.idle_epoch() > pending.idle_epoch_at_injection
                    || now_ms().saturating_sub(pending.injected_at_ms) >= 5000)
            {
                crate::note!(
                    "[SEND:QUEUED-RETRY] session={} turn ended without user message; retrying Enter for queued send",
                    record.id
                );
                let retry_at = crate::control::SubmittedAt {
                    events: pending.events_offset,
                    pty: pty_log_head(&record),
                };
                let write_ok = crate::control::write_submitted_turn_unless_human_input(
                    &writer,
                    &human_input,
                    harness,
                    "",
                    true,
                )
                .is_ok();
                let mut confirmed = write_ok
                    && crate::control::confirm_submitted_turn(
                        &record,
                        &writer,
                        &human_input,
                        &state_machine,
                        harness,
                        &pending.text,
                        retry_at,
                        false,
                    );
                if !confirmed
                    && write_ok
                    && harness == Harness::Agy
                    && (!matches!(state_machine.snapshot().state, state::State::Idle)
                        || attempt_shows_turn_started(&record, retry_at.pty))
                {
                    confirmed = matches!(
                        crate::control::agy_slow_confirm(
                            &record,
                            &state_machine,
                            &pending.text,
                            retry_at,
                            crate::events::OpenToolSnapshot::from_path(&record.events_path),
                            crate::control::AGY_SLOW_CONFIRM_WINDOW,
                        ),
                        crate::control::AgySlowOutcome::Confirmed
                            | crate::control::AgySlowOutcome::TurnRunning
                    );
                }
                if !confirmed && matches!(state_machine.snapshot().state, state::State::Idle) {
                    let reinject_at = crate::control::SubmittedAt {
                        events: pending.events_offset,
                        pty: pty_log_head(&record),
                    };
                    if crate::control::reinject_queued_send_unless_human_input(
                        &writer,
                        &human_input,
                        &state_machine,
                        &record,
                        &pending.text,
                        pending.events_offset,
                    )
                    .unwrap_or(false)
                    {
                        crate::note!(
                            "[SEND:QUEUED-RETRY-REINJECT] session={} bare Enter did not start turn; re-injected queued send at idle",
                            record.id
                        );
                        confirmed = crate::control::confirm_submitted_turn(
                            &record,
                            &writer,
                            &human_input,
                            &state_machine,
                            harness,
                            &pending.text,
                            reinject_at,
                            harness == Harness::Agy,
                        );
                        if !confirmed && harness == Harness::Agy {
                            confirmed = matches!(
                                crate::control::agy_slow_confirm(
                                    &record,
                                    &state_machine,
                                    &pending.text,
                                    reinject_at,
                                    crate::events::OpenToolSnapshot::from_path(&record.events_path),
                                    crate::control::AGY_SLOW_CONFIRM_WINDOW,
                                ),
                                crate::control::AgySlowOutcome::Confirmed
                                    | crate::control::AgySlowOutcome::TurnRunning
                            );
                        }
                    }
                }
                if confirmed {
                    if crate::share::has_staged_attachment_reference(&pending.text) {
                        let ts_ms = crate::events::user_message_timestamp_after_offset(
                            &record.events_path,
                            harness,
                            &pending.text,
                            pending.events_offset,
                        )
                        .unwrap_or_else(now_ms);
                        crate::control::record_injection_at(
                            &events_log,
                            "send",
                            &pending.text,
                            true,
                            pending.client_message_id.as_deref(),
                            None,
                            ts_ms,
                        );
                    }
                    crate::note!(
                        "[SEND:QUEUED-RETRY-CONFIRMED] session={} queued send confirmed after Enter retry",
                        record.id
                    );
                } else {
                    crate::note!(
                        "[SEND:QUEUED-RETRY-FAILED] session={} queued send failed to start turn after Enter retry",
                        record.id
                    );
                    if let Some(msg_id) = pending.client_message_id.as_deref() {
                        events_log.cancel_expected_user_message(msg_id);
                    }
                }
                state_machine.remove_queued_send(&pending);
            }

            if let Some(wedge) = snapshot.provider_limit_wedge.as_ref() {
                let now = now_ms();
                // put the limit on the account whatever the harness: until it is there, "no limit" reads as recovered, the session is told its limit reset the moment it wedged, and launches keep routing to the spent account.
                if recorded_wedge != Some((wedge.detected_at_ms, wedge.reset_at_ms))
                    && (wedge.provider_event
                        || (record.harness != Harness::Claude
                            && crate::harness_filter::is_hard_provider_limit(&wedge.reason)))
                {
                    recorded_wedge = Some((wedge.detected_at_ms, wedge.reset_at_ms));
                    if let Err(error) = session::record_quota_refusal_for_session_with_reset(
                        &record.id,
                        &wedge.reason,
                        wedge.provider_event,
                        wedge.reset_at_ms,
                    ) {
                        crate::note!(
                            "could not record the provider limit on the account: {error:#}"
                        );
                    }
                }
                let model = crate::launch_plan::model_from_command(&record.command);
                if wedge.reset_at_ms.is_none()
                    && let Some(reset_at) = record.launch_account.as_ref().and_then(|launch| {
                        crate::accounts::launch_account_reset_at_ms(launch, model.as_deref())
                    })
                {
                    state_machine.update_provider_limit_reset(reset_at);
                }
                let reset_passed = wedge.reset_at_ms.is_some_and(|reset_at| now >= reset_at);
                let account_recovered = record.launch_account.as_ref().is_some_and(|acc| {
                    crate::accounts::launch_account_quota_recovered(
                        acc,
                        model.as_deref(),
                        wedge.detected_at_ms,
                    )
                });
                if reset_passed || account_recovered {
                    crate::note!(
                        "provider limit for {} has reset (reset_passed={}, account_recovered={}); recovering session",
                        record.id,
                        reset_passed,
                        account_recovered
                    );
                    state_machine.mark_provider_limit_recovered();
                    snapshot = state_machine.snapshot();
                    if let Some(mail) = mail.as_mut() {
                        mail.recheck_now();
                    }

                    let has_unread = mailbox::read_unread(&record.scope, &record.id)
                        .map(|m| !m.is_empty())
                        .unwrap_or(false);
                    if !has_unread && matches!(snapshot.state, state::State::Idle) {
                        let _ = crate::mailbox::deliver(
                            &record.scope,
                            "team-machine",
                            &record.id,
                            "Provider limit has reset. Continue the task you were working on when the limit was reached; do not repeat work that is already complete.",
                            None,
                            None,
                        );
                    }
                }
            }

            state::persist_state_to_record(&record, &snapshot);

            if state_machine.take_provider_limit_alert() {
                let session_id = record.id.clone();
                thread::spawn(move || {
                    let Ok(record) = session::load_record(&session_id) else {
                        return;
                    };
                    let Some(mut wedge) = record.provider_limit_wedge.clone() else {
                        return;
                    };
                    let model = crate::launch_plan::model_from_command(&record.command);
                    if wedge.reset_at_ms.is_none()
                        && let Some(reset_at) = record.launch_account.as_ref().and_then(|launch| {
                            crate::accounts::launch_account_reset_at_ms(launch, model.as_deref())
                        })
                    {
                        wedge.reset_at_ms = Some(reset_at);
                    }
                    let now = crate::events::now_ms();
                    // the parent notice is the daemon sweep's job (one path for every harness); this thread keeps only the owner's informational alert.
                    let (title, message) =
                        crate::commands::finish::format_provider_limit_alert(&wedge, &record, now);
                    let mut request = crate::commands::alert::AlertRequest {
                        require_coordinator: false,
                        title,
                        message,
                        tier: crate::commands::alert::AlertTier::Subtle,
                        // provider limits are informational; the parent is notified above.
                        severity: None,
                        reference: None,
                        session_id: Some(session_id),
                        session_label: None,
                        machine: None,
                        project: None,
                    };
                    let _ = crate::commands::alert::deliver(&mut request, true);
                });
            }

            // auto-decline a codex model-downgrade prompt (rate-limit "switch to a mini model" or "additional safety checks / retry with a faster model"): left alone these default to the downgrade, so a stray Enter or codex itself drops the session onto a cheaper model mid-work. injecting the "keep the capable model" option resolves the dialog safely; the generic send/nudge suppression (awaiting_answer) still guards the race window.
            // `take_downgrade_decline` returns the dialog at most once per appearance and only while a live render shows it, so keystrokes never reach a composer the dialog already left.
            if let Some(downgrade) = state_machine.take_downgrade_decline() {
                match crate::commands::input::parse_keys(&downgrade.decline_key_tokens()) {
                    Ok(bytes) => {
                        let wrote = {
                            let mut w = writer.lock().expect("pty writer lock poisoned");
                            w.write_all(&bytes).and_then(|()| w.flush())
                        };
                        match wrote {
                            Ok(()) => crate::note!(
                                "auto-declined codex model-downgrade prompt for {} — kept the capable model (picked \"{}\", rejected \"{}\")",
                                record.id,
                                downgrade.keep_label,
                                downgrade.downgrade_label
                            ),
                            Err(error) => crate::note!(
                                "failed to auto-decline codex downgrade prompt for {}: {error:#}",
                                record.id
                            ),
                        }
                    }
                    Err(error) => crate::note!(
                        "could not encode codex downgrade decline keys for {}: {error:#}",
                        record.id
                    ),
                }
            }

            if state_machine.take_agy_trust_confirmation() {
                let wrote = {
                    let mut w = writer.lock().expect("pty writer lock poisoned");
                    w.write_all(b"\r").and_then(|()| w.flush())
                };
                match wrote {
                    Ok(()) => crate::note!(
                        "auto-confirmed agy workspace trust prompt for {}",
                        record.id
                    ),
                    Err(error) => crate::note!(
                        "failed to auto-confirm agy workspace trust prompt for {}: {error:#}",
                        record.id
                    ),
                }
            }

            // idle-headless-agent reaper: the continuous-idle stretch is tracked from cheap state flags and the mailbox read is lazy, so it runs only past the grace; fresh mail delays reaping long enough for the nudge below to wake the agent, stale unread mail is not a permanent pin.
            let now = now_ms();
            if reaper.tick_with_descendant_cpu(
                snapshot.state,
                snapshot.awaiting_answer,
                now,
                || {
                    !session::idle_cleanup_held(&record)
                        && mailbox::unread_empty_or_stale(
                            &record.scope,
                            &record.id,
                            now,
                            idle_reap_ms,
                        )
                        .unwrap_or(false)
                },
                &record.id,
                record.pid,
            ) {
                // a session whose first prompt has not started a turn is still starting, never idle: reaping here kills a startup the spawn path is still delivering. fail closed toward keeping the session when the gate is unreadable.
                let gate_armed = session::startup_prompt_pending(&record.id).unwrap_or(true);
                let age_ms = now.saturating_sub(record.started_at_ms);
                if session::startup_reap_exempt(gate_armed, age_ms) {
                    crate::note!(
                        "idle reaper spares {}: first prompt still starting (age {}s)",
                        record.id,
                        age_ms / 1000
                    );
                    continue;
                }
                crate::note!(
                    "reaping idle headless agent {} (idle {}m, no terminal)",
                    record.id,
                    idle_reap_ms / 60_000
                );
                let _ = crate::events::record_action(
                    &record.id,
                    &record.scope,
                    &record.events_path,
                    crate::events::SessionActionKind::Stop,
                    crate::events::ActionActor::system("idle_reaper"),
                    crate::events::ActionCause::IdleTimeout {
                        idle_duration_ms: idle_reap_ms,
                    },
                    Some(serde_json::json!({
                        "idle_minutes": idle_reap_ms / 60_000,
                    })),
                );
                shutdown_live_session_leader(&record.id, record.pid, Some(std::process::id()));
                break;
            }

            // idle-gated mail nudge: due durable mail reaches the harness at its idle edge or parked prompt through the same submission path manager sends use.
            if let Some(mail) = mail.as_mut() {
                mail.deliver_due(&snapshot);
            }
        }
    });
}

/// owns the single pty winsize and reconciles its two inputs: the local launch terminal (SIGWINCH) and the active attached viewport (`term.resize` over the control socket); an attached viewport drives the pty and the local terminal is the fallback after detach.
struct WinsizeNegotiator {
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    terminal: Arc<WrapperTerminal>,
    apply_lock: Mutex<()>,
    /// packed `(cols << 16) | rows`; `remote == 0` means no remote attached, so the pty tracks the local terminal alone.
    local: AtomicU32,
    remote: AtomicU32,
}

fn pack_size(cols: u16, rows: u16) -> u32 {
    ((cols as u32) << 16) | rows as u32
}
/// packed local size for the negotiator: the real terminal size when we own a
/// tty, else the `0` "no local terminal" sentinel.
fn packed_local() -> u32 {
    match local_pty_size() {
        Some(size) => pack_size(size.cols, size.rows),
        None => 0,
    }
}
fn unpack_size(packed: u32) -> (u16, u16) {
    ((packed >> 16) as u16, (packed & 0xffff) as u16)
}

impl WinsizeNegotiator {
    fn new(master: Arc<Mutex<Box<dyn MasterPty + Send>>>, terminal: Arc<WrapperTerminal>) -> Self {
        Self {
            master,
            terminal,
            apply_lock: Mutex::new(()),
            local: AtomicU32::new(packed_local()),
            remote: AtomicU32::new(0),
        }
    }

    /// Re-read the local terminal size (SIGWINCH handler) and re-apply.
    fn refresh_local(&self) {
        self.local.store(packed_local(), Ordering::SeqCst);
        self.apply();
    }

    /// record the active attached viewport. `0/0` clears it (last remote
    /// detached -> revert to the local terminal).
    fn set_remote(&self, cols: u16, rows: u16) {
        let packed = if cols == 0 || rows == 0 {
            0
        } else {
            pack_size(cols, rows)
        };
        self.remote.store(packed, Ordering::SeqCst);
        self.apply();
    }

    fn apply(&self) {
        let _apply = self
            .apply_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let local = self.local.load(Ordering::SeqCst);
        let remote = self.remote.load(Ordering::SeqCst);
        let (cols, rows) = effective_winsize(local, remote);
        // update the model and attached clients before the child can observe the new geometry and write bytes laid out at that size.
        self.terminal.resize(rows, cols);
        let _ = self
            .master
            .lock()
            .expect("pty master lock poisoned")
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
    }
}

/// attached viewport wins. `remote == 0` means no lens attached, so track the
/// local terminal; `local == 0` means no controlling tty. when both are absent
/// we fall back to the headless default grid. dimensions are clamped to >= 1
/// so we never resize the PTY to zero.
fn effective_winsize(local: u32, remote: u32) -> (u16, u16) {
    match (local, remote) {
        (0, 0) => (HEADLESS_DEFAULT_COLS, HEADLESS_DEFAULT_ROWS),
        (0, _) => {
            let (rc, rr) = unpack_size(remote);
            (rc.max(1), rr.max(1))
        }
        (_, 0) => unpack_size(local),
        (_, _) => {
            let (rc, rr) = unpack_size(remote);
            (rc.max(1), rr.max(1))
        }
    }
}

#[cfg(unix)]
fn install_resize_forwarder(negotiator: Arc<WinsizeNegotiator>) -> Result<()> {
    use signal_hook::consts::signal::SIGWINCH;
    use signal_hook::iterator::Signals;

    let mut signals =
        Signals::new([SIGWINCH]).context("failed to install resize signal handler")?;

    thread::spawn(move || {
        for _ in signals.forever() {
            negotiator.refresh_local();
        }
    });

    Ok(())
}

#[cfg(not(unix))]
fn install_resize_forwarder(_negotiator: Arc<WinsizeNegotiator>) -> Result<()> {
    Ok(())
}

const CLOSE_ATTACHED: u8 = 0;
const CLOSE_DETACHED: u8 = 1;
const CLOSE_REATTACHED: u8 = 2;
const CLOSE_EXPIRED: u8 = 3;

#[derive(Clone)]
struct TerminalCloseGrace {
    session_id: String,
    scope: String,
    events_path: std::path::PathBuf,
    child_pid: u32,
    grace: Option<Duration>,
    phase: Arc<AtomicU8>,
    idle_reaper: Arc<Mutex<IdleReaper>>,
    events: EventLog,
}

impl TerminalCloseGrace {
    fn new(
        session_id: String,
        scope: String,
        events_path: std::path::PathBuf,
        child_pid: u32,
        grace: Option<Duration>,
        events: EventLog,
    ) -> Self {
        Self {
            session_id,
            scope,
            events_path,
            child_pid,
            grace,
            phase: Arc::new(AtomicU8::new(CLOSE_ATTACHED)),
            idle_reaper: Arc::new(Mutex::new(IdleReaper::new(
                grace
                    .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
                    .unwrap_or(0),
            ))),
            events,
        }
    }

    /// records the terminal-close stop through the canonical receipt writer, so it lands in the events log and scope action log like every other stop path.
    fn record_terminal_close_stop(&self, grace_ms: u64, reason: String) {
        let _ = crate::events::record_action(
            &self.session_id,
            &self.scope,
            &self.events_path,
            crate::events::SessionActionKind::Stop,
            crate::events::ActionActor::system("terminal_close_grace"),
            crate::events::ActionCause::TerminalClosed { grace_ms },
            Some(serde_json::json!({ "reason": reason })),
        );
    }

    fn detach(&self, source: &str) {
        if self
            .phase
            .compare_exchange(
                CLOSE_ATTACHED,
                CLOSE_DETACHED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        let _ = self.events.write(&Event::TerminalDetached {
            ts_ms: now_ms(),
            source: source.to_string(),
        });
        let Some(grace) = self.grace else {
            return;
        };
        if grace.is_zero()
            && self
                .phase
                .compare_exchange(
                    CLOSE_DETACHED,
                    CLOSE_EXPIRED,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
        {
            self.record_terminal_close_stop(0, "terminal detached with zero grace".to_string());
            shutdown_live_session_leader(
                &self.session_id,
                self.child_pid,
                Some(std::process::id()),
            );
        }
    }

    fn tick(&self, state: state::State, awaiting_answer: bool, now_ms: u64) {
        if self.phase.load(Ordering::SeqCst) != CLOSE_DETACHED
            || self.grace.is_none_or(|grace| grace.is_zero())
        {
            return;
        }
        let expire = self
            .idle_reaper
            .lock()
            .expect("terminal-close idle reaper poisoned")
            .tick_with_descendant_cpu(
                state,
                awaiting_answer,
                now_ms,
                || true,
                &self.session_id,
                self.child_pid,
            );
        if expire
            && self
                .phase
                .compare_exchange(
                    CLOSE_DETACHED,
                    CLOSE_EXPIRED,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
        {
            let grace_ms = self.grace.map(|d| d.as_millis() as u64).unwrap_or(0);
            self.record_terminal_close_stop(
                grace_ms,
                format!("terminal detached and idle for {}s", grace_ms / 1000),
            );
            shutdown_live_session_leader(
                &self.session_id,
                self.child_pid,
                Some(std::process::id()),
            );
        }
    }

    fn reattach(&self) {
        if self
            .phase
            .compare_exchange(
                CLOSE_DETACHED,
                CLOSE_REATTACHED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            self.idle_reaper
                .lock()
                .expect("terminal-close idle reaper poisoned")
                .reset();
            let _ = self
                .events
                .write(&Event::TerminalReattached { ts_ms: now_ms() });
        }
    }

    fn expired(&self) -> bool {
        self.phase.load(Ordering::SeqCst) == CLOSE_EXPIRED
    }

    fn grace_label(&self) -> String {
        match self.grace {
            None => "indefinite".to_string(),
            Some(duration) => crate::commands::format_age(duration.as_millis() as u64),
        }
    }
}

/// SIGHUP is the terminal-close signal and enters the configured recovery window; SIGTERM is an explicit outside stop and stays immediate, which keeps Ctrl-C/stop from becoming unwanted resurrection.
/// after SIGTERM-driven teardown, give the normal exit path a short grace and then force-exit: the trap absorbs SIGTERM, so without this `kill <wrapper>` silently does nothing and wrappers accumulate.
/// the sender pid and uid the kernel reports with the SIGTERM land in `wrapper_sigterm` for the exit receipt; only those siginfo fields are kept, since a later pid lookup could name a recycled process. it is evidence about the wrapper's signal, never a cause of the agent's exit or a recovery authorization.
#[cfg(unix)]
fn install_shutdown_handlers(
    session_id: String,
    child_pid: u32,
    terminal_close: Option<TerminalCloseGrace>,
    session_cleanup_complete: Arc<AtomicBool>,
    wrapper_sigterm: Arc<Mutex<Option<serde_json::Value>>>,
) -> Result<()> {
    use signal_hook::consts::signal::{SIGHUP, SIGTERM};
    use signal_hook::iterator::SignalsInfo;
    use signal_hook::iterator::exfiltrator::WithOrigin;

    // time the normal finalize path has after owned-process cleanup; cleanup has its own bound derived from its signal graces, so the force-exit thread can never cut it short.
    const POST_SIGNAL_GRACE: Duration = Duration::from_secs(5);
    const CLEANUP_WAIT: Duration = SESSION_TEARDOWN_WORST_CASE;

    let mut hangups = SignalsInfo::<WithOrigin>::new([SIGHUP])
        .context("failed to install hangup signal handler")?;
    let mut terminations = SignalsInfo::<WithOrigin>::new([SIGTERM])
        .context("failed to install termination signal handler")?;

    let hangup_session_id = session_id.clone();
    thread::spawn(move || {
        for origin in hangups.forever() {
            if let Some(terminal_close) = &terminal_close {
                terminal_close.detach("sighup");
            } else {
                if let Ok(record) = session::load_record(&hangup_session_id) {
                    let sender = origin
                        .process
                        .map(|p| format!("wrapper sender pid {} uid {}", p.pid, p.uid))
                        .unwrap_or_else(|| "wrapper signal sender unknown".into());
                    let _ = crate::events::record_action(
                        &record.id,
                        &record.scope,
                        &record.events_path,
                        crate::events::SessionActionKind::UnattributedEnd,
                        crate::events::ActionActor::external(sender, Some("SIGHUP".into())),
                        crate::events::ActionCause::ExternalSignal {
                            signal: "SIGHUP".into(),
                        },
                        None,
                    );
                }
                // a headless worker has no launching terminal to recover: its HUP is administrative and terminal.
                shutdown_live_session_leader(
                    &hangup_session_id,
                    child_pid,
                    Some(std::process::id()),
                );
            }
        }
    });

    thread::spawn(move || {
        if let Some(origin) = terminations.forever().next() {
            let sender = match origin.process {
                Some(process) => {
                    serde_json::json!({ "sender_pid": process.pid, "sender_uid": process.uid })
                }
                None => serde_json::json!({ "sender_pid": null }),
            };
            if let Ok(mut slot) = wrapper_sigterm.lock() {
                *slot = Some(sender);
            }
            shutdown_live_session_leader(&session_id, child_pid, Some(std::process::id()));
            let cleanup_deadline = std::time::Instant::now() + CLEANUP_WAIT;
            while !session_cleanup_complete.load(Ordering::Acquire)
                && std::time::Instant::now() < cleanup_deadline
            {
                thread::sleep(Duration::from_millis(50));
            }
            thread::sleep(POST_SIGNAL_GRACE);
            let _ = crate::tm_writeln!(
                io::stderr().lock(),
                "wrapper still alive after cleanup and {}s finalize grace — force-exiting",
                POST_SIGNAL_GRACE.as_secs()
            );
            // this force-exit bypasses `drop(raw_mode)`: restore the terminal here too, or the returned shell keeps the agent's raw/CSI-u/mouse modes and echoes garbage.
            restore_terminal_modes();
            std::process::exit(143);
        }
    });

    Ok(())
}

#[cfg(not(unix))]
fn install_shutdown_handlers(
    _session_id: String,
    _child_pid: u32,
    _terminal_close: Option<TerminalCloseGrace>,
    _session_cleanup_complete: Arc<AtomicBool>,
    _wrapper_sigterm: Arc<Mutex<Option<serde_json::Value>>>,
) -> Result<()> {
    Ok(())
}

/// backstop for the wrapper outliving its agent without a signal: force-exits after a generous grace once the child is dead, which means either:
/// - `child_reaped` is set (main's `child.wait()` returned): authoritative, since the freed pid is recycled and a pid probe is noise.
/// - pre-reap, `pid_is_live` probes dead/zombie, covering a `wait()` that never returns (closed lid, `waitpid` on a zombie it should have reaped); the pid is still pinned so the probe is trustworthy.
///
/// the pre-reap grace includes session-peer cleanup while the leader is pinned; finalization gets a fresh grace after the reap.
#[cfg(unix)]
fn install_wedge_watchdog(child_pid: u32, child_reaped: Arc<AtomicBool>, session_id: String) {
    use std::time::Instant;

    const FINALIZE_GRACE: Duration = Duration::from_secs(60);
    const POLL_INTERVAL: Duration = Duration::from_secs(2);

    thread::spawn(move || {
        let mut child_died_at: Option<Instant> = None;
        let mut was_reaped = false;
        let mut orphan_monitor = crate::session::OrphanMonitor::new();
        loop {
            thread::sleep(POLL_INTERVAL);
            let reaped = child_reaped.load(Ordering::Relaxed);
            if reaped && !was_reaped {
                child_died_at = None;
                was_reaped = true;
            }
            let child_alive =
                child_alive_for_watchdog(reaped, crate::session::pid_is_live(child_pid));
            let grace = if reaped {
                FINALIZE_GRACE
            } else {
                SESSION_PEER_GRACE + FINALIZE_GRACE
            };
            if should_force_exit_on_wedge(child_alive, &mut child_died_at, Instant::now(), grace) {
                let _ = crate::tm_writeln!(
                    io::stderr().lock(),
                    "child pid {child_pid} gone but `tm _session` never finalized \
                     within {}s — force-exiting wrapper",
                    grace.as_secs()
                );
                // bypasses `drop(raw_mode)`: restore the terminal so the shell isn't left in the agent's raw/CSI-u/mouse modes.
                restore_terminal_modes();
                std::process::exit(143);
            }
            // a wrapper whose session is gone exits instead of lingering reparented to pid 1: the record was archived from under it (stop/reaper raced a stuck teardown) and nothing will finalize it. only while the child is unreaped, since finalize archives the record itself. the shared monitor throttles probes and requires consecutive misses, as in the embedded runners.
            if !reaped && orphan_monitor.poll(&session_id) {
                let _ = crate::tm_writeln!(
                    io::stderr().lock(),
                    "session {session_id} record is gone; stopping orphaned wrapper"
                );
                shutdown_session_processes(&session_id);
                restore_terminal_modes();
                std::process::exit(143);
            }
        }
    });
}

#[cfg(not(unix))]
fn install_wedge_watchdog(_child_pid: u32, _child_reaped: Arc<AtomicBool>, _session_id: String) {}

/// the child is alive for watchdog purposes only if main hasn't reaped it and the pid still probes live: after reap the freed pid is recyclable, so the reaped flag wins. separate so recycle-immunity is unit-testable.
#[cfg(unix)]
fn child_alive_for_watchdog(child_reaped: bool, pid_probe_live: bool) -> bool {
    !child_reaped && pid_probe_live
}

/// pure rule for the wedge watchdog: child dead too long ago means exit; separate so the threshold and reset are unit-testable without a real child or sleeps. resets the timer whenever the child looks alive again.
#[cfg(unix)]
fn should_force_exit_on_wedge(
    child_alive: bool,
    child_died_at: &mut Option<std::time::Instant>,
    now: std::time::Instant,
    grace: Duration,
) -> bool {
    if child_alive {
        *child_died_at = None;
        return false;
    }
    let dead_since = *child_died_at.get_or_insert(now);
    now.duration_since(dead_since) >= grace
}

pub fn is_pty_closed_error(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        if error.raw_os_error() == Some(libc_eio()) {
            return true;
        }
    }

    error.kind() == io::ErrorKind::UnexpectedEof
}

#[cfg(unix)]
fn libc_eio() -> i32 {
    5
}

struct RawMode {
    enabled: bool,
}

impl RawMode {
    fn enter_if_terminal() -> Result<Self> {
        if io::stdin().is_terminal() {
            terminal::enable_raw_mode().context("failed to enter raw terminal mode")?;
            Ok(Self { enabled: true })
        } else {
            Ok(Self { enabled: false })
        }
    }
}

/// restores the controlling terminal to a sane state at session exit. a TUI (claude/codex) enables ANSI input modes (kitty / CSI-u keyboard, bracketed paste, mouse reporting) and a clean exit resets them, but app-close / detach / SIGTERM / wedge force-exit do not, leaving the returned shell echoing `;1:3u` on every keypress; so emit the resets, then leave raw mode.
/// runs only at session exit so it never strips a mode a live session needs; idempotent, and a no-op when stdout is not a terminal (headless workers write to /dev/null).
pub(crate) const TERMINAL_MODE_RESET: &[u8] =
    b"\x1b[<u\x1b[>4;0m\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1006l\x1b[?1015l\x1b[?2031l\x1b[?25h";

fn restore_terminal_modes() {
    use std::io::Write;
    if std::io::stdout().is_terminal() {
        // disable the keyboard, paste, focus, mouse and graphics input modes enabled by the supported harnesses, then show the cursor.
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(TERMINAL_MODE_RESET);
        let _ = out.flush();
    }
    let _ = terminal::disable_raw_mode();
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if self.enabled {
            restore_terminal_modes();
        }
    }
}

/// launchd starts the daemon, and so every session, with a soft limit of 256 open files, which a burst of scheduled commands or a long agent session's watchers reach; every tm process raises it at startup so the daemon, its children and each agent inherit the room. 10240 is macOS's OPEN_MAX; the hard limit caps it where lower.
pub(crate) fn raise_open_file_limit() {
    const TARGET: libc::rlim_t = 10240;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit/setrlimit only read and write the struct passed in.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 || limit.rlim_cur >= TARGET {
            return;
        }
        limit.rlim_cur = TARGET.min(limit.rlim_max);
        libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
    }
}

#[cfg(target_os = "linux")]
fn sanitize_exec_scope_token(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut out = String::with_capacity(mapped.len());
    let mut prev_dash = false;
    for ch in mapped.chars() {
        if ch == '-' {
            if !prev_dash {
                out.push('-');
            }
            prev_dash = true;
        } else {
            out.push(ch);
            prev_dash = false;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "local".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

#[cfg(target_os = "linux")]
fn exec_scope_unit_name(record: &session::SessionRecord, child_pid: u32) -> String {
    let sender = record
        .privilege_origin
        .as_ref()
        .map(|origin| origin.session.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            record
                .spawner_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| record.parent_id.as_deref().filter(|s| !s.trim().is_empty()))
        .map(sanitize_exec_scope_token)
        .unwrap_or_else(|| "local".to_string());
    let exec_id = sanitize_exec_scope_token(&record.id);
    format!("tmexec-{sender}--{exec_id}-{child_pid}.scope")
}

#[cfg(target_os = "linux")]
fn enter_daemon_shell_scope(
    record: &session::SessionRecord,
    child_pid: u32,
    slice: &str,
) -> Result<bool> {
    let group = std::fs::read_to_string(format!("/proc/{child_pid}/cgroup"))
        .context("read daemon shell cgroup before launch")?;
    if group.trim_end().rsplit('/').next() != Some(crate::commands::daemon_systemd::UNIT_NAME) {
        return Ok(false);
    }
    enter_exec_session_scope(record, child_pid, Some(slice))
        .with_context(|| format!("refusing to start shell outside memory-capped slice {slice}"))?;
    Ok(true)
}

#[cfg(target_os = "linux")]
fn enter_exec_session_scope(
    record: &session::SessionRecord,
    child_pid: u32,
    slice: Option<&str>,
) -> Result<()> {
    let uid = unsafe { libc::geteuid() };
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
        .unwrap_or_else(|| format!("/run/user/{uid}"));
    if !std::path::Path::new(&runtime_dir).is_dir() {
        bail!("missing systemd user runtime directory");
    }
    let cgroup_path = format!("/proc/{child_pid}/cgroup");
    let initial_cgroup = std::fs::read_to_string(&cgroup_path)?;
    if !initial_cgroup.trim().starts_with("0::/user.slice/")
        || initial_cgroup.contains("/tmexec-")
        || initial_cgroup.contains("/remoteshell-")
    {
        bail!("child is outside a movable systemd user cgroup");
    }
    let unit = exec_scope_unit_name(record, child_pid);
    let pid_arg = child_pid.to_string();
    // an execution gets an agent shell's cpu budget; more takes a `tm run --window heavy --cores` grant.
    let cores = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8);
    let quota = (cores * 1_000_000).to_string();
    let mut cmd = std::process::Command::new("busctl");
    cmd.env("XDG_RUNTIME_DIR", &runtime_dir).args([
        "--user",
        "call",
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "StartTransientUnit",
        "ssa(sv)a(sa(sv))",
        &unit,
        "fail",
        if slice.is_some() { "3" } else { "2" },
        "PIDs",
        "au",
        "1",
        &pid_arg,
        "CPUQuotaPerSecUSec",
        "t",
        &quota,
    ]);
    if let Some(slice) = slice {
        cmd.args(["Slice", "s", slice]);
    }
    cmd.arg("0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let result =
        crate::session_resources::run_command_with_timeout(cmd, std::time::Duration::from_secs(2))?;
    if !result.status.success() {
        bail!(
            "systemd rejected scope {unit}: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    for _ in 0..40 {
        let group = std::fs::read_to_string(&cgroup_path)?;
        if let Some(group) = group.trim_end().strip_prefix("0::")
            && let Some((parent, leaf)) = group.rsplit_once('/')
            && leaf == unit
        {
            if let Some(slice) = slice {
                let parent_name = parent.rsplit('/').next();
                if parent_name != Some(slice) {
                    bail!("scope {unit} entered the wrong slice");
                }
                let limit = std::fs::read_to_string(format!("/sys/fs/cgroup{parent}/memory.max"))?;
                limit
                    .trim()
                    .parse::<u64>()
                    .with_context(|| format!("slice {slice} has no hard memory limit"))?;
            }
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    bail!("systemd did not move the child into scope {unit}")
}

#[cfg(test)]
mod tests {

    use super::*;
    use std::ffi::OsString;
    use std::os::unix::net::UnixStream;

    #[test]
    fn startup_output_detects_real_provider_failures_across_terminal_chunks() {
        {
            fn detector() -> LaunchAccountHealthDetector {
                LaunchAccountHealthDetector::new(Some(crate::accounts::LaunchAccountMetadata {
                    provider: "claude".to_string(),
                    requested: "active".to_string(),
                    strategy: crate::accounts::AccountRoutingStrategy::RoundRobin,
                    pool: Vec::new(),
                    name: Some("work".to_string()),
                    home: None,
                    service_tier: None,
                    fallback_reason: None,
                    status_at_start: crate::accounts::AccountStatus::Active,
                    project_id: None,
                }))
            }
            // pty reads split anywhere, including mid-escape: stripping each chunk with a fresh state reads the orphaned tail as text and the fragment lands in the recorded reason `tm account status` prints.
            let mut split_at_esc = detector();
            split_at_esc.handle_chunk(b"plain \x1b");
            split_at_esc.handle_chunk(b"[31mred text\n");
            assert_eq!(split_at_esc.recent_text, "plain red text\n");

            let mut split_mid_csi = detector();
            split_mid_csi.handle_chunk(b"plain \x1b[3");
            split_mid_csi.handle_chunk(b"1mok\n");
            assert_eq!(split_mid_csi.recent_text, "plain ok\n");
        }

        {
            {
                let text = "2026-09-18 10:00:00 [info] booting\n■ Your access token could not be refreshed. Please log out and sign in again.\n";
                let detected = detect_auth_or_startup_failure(Harness::Other, text, &[]);
                assert!(detected.is_some());
                assert!(
                    detected
                        .unwrap()
                        .contains("Your access token could not be refreshed")
                );
            }
            {
                // muse drew the brief twice, and the second copy's "sign in to prod" failed a session that was already Thinking.
                let events = tempfile::NamedTempFile::new().expect("events");
                let prompt = "P1 compositor crash. Reported by the mobile lead, RAN 4 times on main: \
                          Repro: fresh sim, sign in to prod with scripts/ops/login-prod-mobile.ts, open the deeplink. \
                          Within two seconds the frame worker is lost.";
                std::fs::write(
                events.path(),
                format!(
                    "{}\n",
                    serde_json::json!({"kind": "send", "ts_ms": 1, "text": prompt, "enter": true})
                ),
            )
            .expect("write events");
                let typed = typed_segments(events.path());
                let echo = "❯ P1 compositor crash. Reported by the mobile lead, RAN 4 times on main:\n  Repro: fresh sim, sign in to prod with scripts/ops/login-prod-mobile.ts, open the\n  deeplink. Within two seconds the frame worker is lost.\n";
                let screen = format!("{echo}◈ Working (0s · esc to interrupt){echo}◈ Thinking\n");
                assert!(detect_auth_or_startup_failure(Harness::Muse, &screen, &typed).is_none());
                // the real banner after both copies still ends the launch.
                let refused = format!("{screen}Not logged in. Run muse again to log in.\n");
                assert!(detect_auth_or_startup_failure(Harness::Muse, &refused, &typed).is_some());
            }
            {
                // the brief described signed-out boxes, and the pasted echo read as the harness refusing to sign in.
                let events = tempfile::NamedTempFile::new().expect("events");
                let prompt = "As of 07:40, compute-64 had no Claude login, Codex personal signed out, \
                          agy not logged in, and Muse paused. Make each box run.";
                std::fs::write(
                events.path(),
                format!(
                    "{}\n",
                    serde_json::json!({"kind": "send", "ts_ms": 1, "text": prompt, "enter": true})
                ),
            )
            .expect("write events");
                let typed = typed_segments(events.path());
                // rewrapped at 60 columns with an indent, the way the TUI shows it.
                let screen = "❯ As of 07:40, compute-64 had no Claude login, Codex personal signed\n   out, agy not logged in, and Muse paused. Make each box run.   ✻Incubating…\n";
                assert!(detect_auth_or_startup_failure(Harness::Claude, screen, &typed).is_none());
                let refused = format!("{screen}Not logged in, please run /login\n");
                assert!(
                    detect_auth_or_startup_failure(Harness::Claude, &refused, &typed).is_some()
                );

                // a brief quoting the banner as its own line hides only its own echo.
                let quoting = vec![
                    "Not logged in, please run /login"
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .map(|c| c.to_ascii_lowercase())
                        .collect::<Vec<_>>(),
                ];
                let echo = "❯ The dashboard said:\n  Not logged in, please run /login\n";
                assert!(detect_auth_or_startup_failure(Harness::Claude, echo, &quoting).is_none());
                let refused = format!("{echo}booting...\nNot logged in, please run /login\n");
                assert!(
                    detect_auth_or_startup_failure(Harness::Claude, &refused, &quoting).is_some()
                );
            }
            {
                // an account that never signed in, spaces drawn as cursor moves.
                let theme = "Let'sgetstarted.\nChoosethetextstylethatlooksbestwithyourterminal\n❯2.Darkmode✔\n";
                assert!(detect_auth_or_startup_failure(Harness::Claude, theme, &[]).is_some());
                let login = "Claude Code can be used with your Claude subscription.Select login method:❯1. Claude account\n";
                assert!(detect_auth_or_startup_failure(Harness::Claude, login, &[]).is_some());
            }
            {
                // a signed-in agy's splash, caught before and after its spinner, then it reached the composer.
                let splash =
                    "▄▀▀▄\n Welcome to the Antigravity CLI. You are currently not signed in.\n";
                assert!(detect_auth_or_startup_failure(Harness::Agy, splash, &[]).is_none());
                let spinning = format!("{splash} ⣾  Signing in...\r ⣷ \r ⣯ \n");
                assert!(detect_auth_or_startup_failure(Harness::Agy, &spinning, &[]).is_none());
                let refused = format!("{spinning}No authentication methods available.\n");
                assert!(detect_auth_or_startup_failure(Harness::Agy, &refused, &[]).is_some());
            }
            {
                let text = "Welcome to Antigravity CLI!\nChoose your color scheme: terminal\n";
                let detected = detect_auth_or_startup_failure(Harness::Agy, text, &[]);
                assert!(detected.is_some());
                assert!(detected.unwrap().contains("Choose your color scheme"));
            }
            {
                // a signed-in agy draws "Select login method" transiently inside its sign-in spinner, then reaches the composer with no input sent; the same screen is a stuck gate for claude.
                let text = "Welcome to the Antigravity CLI. You are currently not signed in.\n⣾  Signing in...\r ⣷ \r Select login method\n> 1. Google OAuth\n2. Use a Google Cloud project\n";
                assert!(detect_auth_or_startup_failure(Harness::Agy, text, &[]).is_none());
                assert!(detect_auth_or_startup_failure(Harness::Claude, text, &[]).is_some());
            }
            {
                let text = "Starting server on port 3000\nCompiling src/main.rs\nDone in 2.3s\n";
                assert!(detect_auth_or_startup_failure(Harness::Other, text, &[]).is_none());
            }
        }
    }

    #[cfg(unix)]
    const OWNED_PROCESS_FIXTURE_TEST: &str = "pty::tests::owned_process_fixture";
    #[cfg(unix)]
    const RUN_OWNED_PROCESS_FIXTURE_ENV: &str = "TM_TEST_RUN_OWNED_PROCESS_FIXTURE";
    #[cfg(unix)]
    const DETACHED_PID_PATH_ENV: &str = "TM_TEST_DETACHED_PID_PATH";

    #[cfg(unix)]
    fn owned_process_fixture_command() -> std::process::Command {
        let mut command = std::process::Command::new(
            std::env::current_exe().expect("resolve current test executable"),
        );
        command
            .args(["--exact", OWNED_PROCESS_FIXTURE_TEST])
            .env(RUN_OWNED_PROCESS_FIXTURE_ENV, "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    }

    #[cfg(unix)]
    #[test]
    fn owned_process_fixture() {
        if std::env::var_os(RUN_OWNED_PROCESS_FIXTURE_ENV).is_none() {
            return;
        }
        if let Some(pid_path) = std::env::var_os(DETACHED_PID_PATH_ENV) {
            let mut descendant = owned_process_fixture_command();
            descendant.env_remove(DETACHED_PID_PATH_ENV);
            let descendant = descendant.spawn().expect("spawn detached descendant");
            std::fs::write(pid_path, descendant.id().to_string())
                .expect("write detached descendant pid");
            return;
        }
        // live until the spawning test process is gone: a fixed lifetime let a slow process scan on a loaded runner outlast the fixture.
        let parent = std::os::unix::process::parent_id();
        while std::os::unix::process::parent_id() == parent {
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    #[cfg(unix)]
    fn spawn_process_group(mut command: std::process::Command) -> std::process::Child {
        use std::os::unix::process::CommandExt;

        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.spawn().expect("spawn process group")
    }

    #[cfg(unix)]
    fn mark_session_owned(command: &mut std::process::Command, session_id: &str) {
        command
            .env("TM_SESSION", session_id)
            .env_remove(crate::process_env::PROCESS_LIFETIME_ENV);
        if let Some(machine_id) = crate::machine::this_machine_id() {
            command.env(crate::process_env::PROCESS_MACHINE_ENV, machine_id);
        }
    }

    #[cfg(unix)]
    fn spawn_process_group_sleep(session_id: &str) -> std::process::Child {
        let mut command = owned_process_fixture_command();
        mark_session_owned(&mut command, session_id);
        spawn_process_group(command)
    }

    fn argv(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn pty_adoption_requires_its_native_session_and_effective_config() {
        {
            let (mut env, home) = crate::test_env::EnvGuard::temp_state_home();
            let record: crate::session::SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "ab-adopt",
                "pid": 999999,
                "command": ["claude"],
                "cwd": "/tmp/repo",
                "scope": "repo",
                "harness": "claude",
                "state": "exited",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": home.path().join("adopt.sock"),
                "pty_log_path": home.path().join("adopt.pty.log"),
                "events_path": home.path().join("adopt.events.jsonl"),
                "summary_path": home.path().join("adopt.md"),
                "harness_session_id": "native-1"
            }))
            .expect("record");
            crate::session::write_record(&record).expect("write record");

            assert_eq!(
                resolve_adopt_id(
                    Some("ab-adopt"),
                    Harness::Claude,
                    &argv(&["claude", "--resume", "native-1"]),
                    &mut "repo".to_string(),
                )
                .expect("matching adoption"),
                Some("ab-adopt".to_string())
            );
            assert!(
                resolve_adopt_id(
                    Some("ab-adopt"),
                    Harness::Claude,
                    &argv(&["claude", "--resume", "other-native"]),
                    &mut "repo".to_string(),
                )
                .unwrap_err()
                .to_string()
                .contains("does not own native session")
            );
            let mut derived_scope = "other-scope".to_string();
            assert_eq!(
                resolve_adopt_id(
                    Some("ab-adopt"),
                    Harness::Claude,
                    &argv(&["claude", "--resume", "native-1"]),
                    &mut derived_scope,
                )
                .expect("explicit resume trusts the record despite a changed cwd scope"),
                Some("ab-adopt".to_string())
            );
            assert_eq!(derived_scope, "repo");
            assert_eq!(
                crate::session::load_record("ab-adopt").unwrap().scope,
                "repo"
            );
            assert!(
                resolve_adopt_id(
                    Some("ab-adopt"),
                    Harness::Codex,
                    &argv(&["codex", "resume", "native-1"]),
                    &mut "other-scope".to_string(),
                )
                .unwrap_err()
                .to_string()
                .contains("uses harness")
            );

            assert!(
                resolve_adopt_id(
                    Some("ab-adopt"),
                    Harness::Claude,
                    &argv(&["claude"]),
                    &mut derived_scope
                )
                .is_err()
            );
            env.set_var(crate::commands::respawn::SUMMARY_RESUME_ENV, "1");
            assert_eq!(
                resolve_adopt_id(
                    Some("ab-adopt"),
                    Harness::Claude,
                    &argv(&["claude"]),
                    &mut derived_scope
                )
                .unwrap(),
                Some("ab-adopt".into())
            );
            assert_eq!(derived_scope, "repo");
            env.remove_var(crate::commands::respawn::SUMMARY_RESUME_ENV);

            let fresh_record: crate::session::SessionRecord =
                serde_json::from_value(serde_json::json!({
                    "id": "ab-never-prompted",
                    "pid": 2,
                    "command": ["claude"],
                    "cwd": home.path(),
                    "scope": "repo",
                    "harness": "claude",
                    "state": "exited",
                    "awaiting_answer": false,
                    "started_at_ms": 1,
                    "socket_path": home.path().join("fresh.sock"),
                    "pty_log_path": home.path().join("fresh.pty.log"),
                    "events_path": home.path().join("fresh.events.jsonl"),
                    "summary_path": home.path().join("fresh.md")
                }))
                .expect("fresh record");
            crate::session::write_record(&fresh_record).expect("write fresh record");

            assert_eq!(
                resolve_adopt_id(
                    Some("ab-never-prompted"),
                    Harness::Claude,
                    &argv(&["claude"]),
                    &mut "repo".to_string(),
                )
                .expect("adopting never-prompted session"),
                Some("ab-never-prompted".to_string())
            );
        }

        {
            let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
            for (id, native, finished) in [
                ("ab-done", "native-done", true),
                ("ab-open", "native-open", false),
            ] {
                let mut value = serde_json::json!({
                    "id": id,
                    "pid": 999999,
                    "command": ["codex", "resume", native],
                    "cwd": "/tmp/repo",
                    "scope": "repo",
                    "harness": "codex",
                    "state": "exited",
                    "awaiting_answer": false,
                    "started_at_ms": 1,
                    "socket_path": home.path().join(format!("{id}.sock")),
                    "pty_log_path": home.path().join(format!("{id}.pty.log")),
                    "events_path": home.path().join(format!("{id}.events.jsonl")),
                    "summary_path": home.path().join(format!("{id}.md")),
                    "harness_session_id": native
                });
                if finished {
                    value["finished_at_ms"] = serde_json::json!(2);
                }
                let record: crate::session::SessionRecord =
                    serde_json::from_value(value).expect("record");
                crate::session::write_record(&record).expect("write record");
            }

            // an unfinished exited lane still adopts by native id.
            assert_eq!(
                resolve_adopt_id(
                    None,
                    Harness::Codex,
                    &argv(&["codex", "resume", "native-open"]),
                    &mut "repo".to_string(),
                )
                .expect("unfinished adoption"),
                Some("ab-open".to_string())
            );
            // a finished lane refuses instead of reviving: adopting would rewrite
            // the record with `finished_at_ms: None`, re-arming the idle nudge.
            let error = resolve_adopt_id(
                None,
                Harness::Codex,
                &argv(&["codex", "resume", "native-done"]),
                &mut "repo".to_string(),
            )
            .expect_err("finished lane must not adopt implicitly");
            let message = error.to_string();
            assert!(
                message.contains("already finished")
                    && message.contains("tm session resume ab-done"),
                "unexpected refusal: {message}"
            );
            // the deliberate path still works: explicit `tm session resume <id>` adopts a
            // finished lane, so a finished session stays resumable.
            assert_eq!(
                resolve_adopt_id(
                    Some("ab-done"),
                    Harness::Codex,
                    &argv(&["codex", "resume", "native-done"]),
                    &mut "repo".to_string(),
                )
                .expect("explicit adoption of a finished lane"),
                Some("ab-done".to_string())
            );
        }

        // placement is a contract with codex, measured rather than reasoned: on codex 0.147 a subcommand's `-c` replaces the root's, so `codex -c HOOK exec -c effort=low <prompt>` ran the guarded command with the hook never firing. these assert that rule; the proof it gates a command is a live control in `docs/codex-policy-hook.md`, since an argv-order test alone let the ungated `exec` ship.
        {
            let exe = std::path::Path::new("/opt/tm/bin/tm");
            let hook = codex_policy_hook_config(exe, None);

            // relay launch: the backend app-server executes the tools, and
            // `codex_app_server_config` forwards only what precedes a subcommand.
            let tui = argv(&[
                "codex",
                "-m",
                "gpt-5.6-sol",
                "--dangerously-bypass-approvals-and-sandbox",
            ]);
            assert_eq!(
                codex_argv_with_policy_hook(&tui, exe, None),
                argv(&[
                    "codex",
                    "-c",
                    &hook,
                    "-m",
                    "gpt-5.6-sol",
                    "--dangerously-bypass-approvals-and-sandbox",
                ])
            );
            let (forwarded, _) = codex_app_server_config(&tui, exe, None);
            assert_eq!(
                forwarded,
                argv(&["-c", &hook]),
                "the app-server is the process that runs a relay launch's tools"
            );

            // the shape that shipped ungated: `exec` carrying its own `-c`; the hook and its exact trust state must land after `exec`.
            let exec = codex_argv_with_policy_hook(
                &argv(&[
                    "codex",
                    "exec",
                    "-m",
                    "gpt-5.6-luna",
                    "-c",
                    "model_reasoning_effort=low",
                    "--dangerously-bypass-approvals-and-sandbox",
                    "do it",
                ]),
                exe,
                None,
            );
            assert_eq!(
                exec,
                argv(&[
                    "codex",
                    "exec",
                    "-c",
                    &hook,
                    "-m",
                    "gpt-5.6-luna",
                    "-c",
                    "model_reasoning_effort=low",
                    "--dangerously-bypass-approvals-and-sandbox",
                    "do it",
                ])
            );
        }

        {
            // codex rejects permission flags and session config on a remote resume,
            // and a dropped bypass leaves the resumed tools sandboxed (no daemon
            // socket, revoked grant), so the TUI argv drops them and the backend
            // argv carries them as `-c` ahead of `resume`.
            let resumed = argv(&[
                "codex",
                "resume",
                "01a0de11",
                "-m",
                "gpt-6-sol",
                "-s",
                "workspace-write",
                "--dangerously-bypass-approvals-and-sandbox",
            ]);
            let (tui, backend) = codex_resume_permission_flags_as_config(&resumed);
            assert_eq!(
                tui,
                argv(&["codex", "resume", "01a0de11", "-m", "gpt-6-sol"])
            );
            assert_eq!(
                backend,
                argv(&[
                    "codex",
                    "-c",
                    "sandbox_mode=\"workspace-write\"",
                    "-c",
                    "approval_policy=\"never\"",
                    "-c",
                    "sandbox_mode=\"danger-full-access\"",
                    "resume",
                    "01a0de11",
                    "-m",
                    "gpt-6-sol",
                ])
            );
            // ask-for-approval and fork translate the same way
            let fork = argv(&["codex", "fork", "01a0de12", "-a", "never"]);
            assert_eq!(
                codex_resume_permission_flags_as_config(&fork).1,
                argv(&[
                    "codex",
                    "-c",
                    "approval_policy=\"never\"",
                    "fork",
                    "01a0de12",
                ])
            );
            // a fresh launch keeps its flags on the TUI, which accepts them
            let fresh = argv(&["codex", "--yolo", "do it"]);
            assert_eq!(
                codex_resume_permission_flags_as_config(&fresh),
                (fresh.clone(), fresh)
            );
        }
    }

    #[test]
    fn idle_reaper_restarts_grace_on_activity_and_exempts_questions() {
        let mut r = IdleReaper::new(60_000);
        assert!(!r.tick(state::State::Idle, false, 0, || true));
        // a Running tick clears the idle clock...
        assert!(!r.tick(state::State::Running, false, 30_000, || true));
        // ...so the idle stretch restarts at this tick (t=61_000)
        assert!(!r.tick(state::State::Idle, false, 61_000, || true));
        // partway through the new grace is NOT yet due
        assert!(!r.tick(state::State::Idle, false, 90_000, || true));
        // only a full grace measured from the restart (61_000 + 60_000) reaps
        assert!(r.tick(state::State::Idle, false, 121_000, || true));

        let mut r = IdleReaper::new(60_000);
        // an agent waiting on an answer a human might give is never reaped,
        // and that also keeps the idle clock from accumulating
        assert!(!r.tick(state::State::Idle, true, 0, || true));
        assert!(!r.tick(state::State::Idle, true, 120_000, || true));
    }

    #[cfg(unix)]
    #[cfg(unix)]
    #[cfg(unix)]
    #[test]
    fn wedge_watchdog_fires_after_reap_despite_pid_recycling() {
        // after `child.wait()` reaps the agent its freed pid is recycled and keeps probing "live"; fed straight in, the timer reset every tick and never fired. with the reaped flag authoritative the timer arms and fires.
        use std::time::Instant;
        let grace = Duration::from_secs(60);
        let mut died_at: Option<Instant> = None;
        let t0 = Instant::now();
        let reaped = true;
        for secs in [0u64, 2, 4, 30, 58] {
            // recycled pid keeps probing live (the failure condition).
            let alive = super::child_alive_for_watchdog(reaped, true);
            assert!(
                !super::should_force_exit_on_wedge(
                    alive,
                    &mut died_at,
                    t0 + Duration::from_secs(secs),
                    grace,
                ),
                "must not fire before the grace elapses"
            );
        }
        let alive = super::child_alive_for_watchdog(reaped, true);
        assert!(
            super::should_force_exit_on_wedge(alive, &mut died_at, t0 + grace, grace),
            "must fire at grace even though the recycled pid keeps probing live"
        );
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_session_processes_finds_a_detached_tool_group_by_env() {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        use std::os::unix::process::CommandExt;

        let dir = tempfile::tempdir().expect("temp dir");
        let descendant_path = dir.path().join("detached.pid");
        let session_id = format!("ab-test-owned-group-{}", std::process::id());
        let mut leader = owned_process_fixture_command();
        leader.env(DETACHED_PID_PATH_ENV, &descendant_path);
        mark_session_owned(&mut leader, &session_id);
        unsafe {
            leader.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut leader = leader.spawn().expect("spawn detached tool group");
        let pgid = leader.id();
        assert!(leader.wait().expect("wait for tool leader").success());
        let descendant_pid = std::fs::read_to_string(&descendant_path)
            .expect("read detached pid")
            .trim()
            .parse::<u32>()
            .expect("parse detached pid");
        assert!(crate::session::pid_is_live(descendant_pid));

        shutdown_session_processes(&session_id);
        for _ in 0..40 {
            if !crate::session::pid_is_live(descendant_pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let descendant_survived = crate::session::pid_is_live(descendant_pid);
        unsafe {
            libc::kill(-(pgid as i32), libc::SIGKILL);
        }
        assert!(
            !descendant_survived,
            "session teardown must find reparented tool groups by ownership marker"
        );
    }

    #[cfg(unix)]
    #[test]
    fn independent_lifetime_process_survives_session_cleanup() {
        let _env = crate::test_env::EnvGuard::new();
        let session_id = format!("ab-test-independent-{}", std::process::id());
        let mut command = owned_process_fixture_command();
        mark_session_owned(&mut command, &session_id);
        crate::process_env::mark_independent(&mut command);
        let mut child = spawn_process_group(command);

        shutdown_session_processes(&session_id);
        assert!(
            child
                .try_wait()
                .expect("poll independent fixture")
                .is_none(),
            "an explicit independent lifetime must outlive its launching session"
        );
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn session_cleanup_never_signals_another_sessions_process() {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let owner_a = format!("ab-test-owner-a-{}", std::process::id());
        let owner_b = format!("ab-test-owner-b-{}", std::process::id());
        let mut child_a = spawn_process_group_sleep(&owner_a);
        let mut child_b = spawn_process_group_sleep(&owner_b);

        shutdown_session_processes(&owner_a);
        assert!(
            child_a.try_wait().expect("poll owned fixture").is_some(),
            "the target sessions process should exit"
        );
        assert!(
            child_b
                .try_wait()
                .expect("poll cross-session fixture")
                .is_none(),
            "cleanup must not cross the exact session environment boundary"
        );
        unsafe {
            libc::kill(-(child_b.id() as i32), libc::SIGKILL);
        }
        let _ = child_b.wait();
    }

    #[test]
    fn wrapper_terminal_attaches_state_before_live_output_and_pages_history_newest_first() {
        let terminal =
            Arc::new(WrapperTerminal::new(4, 20, 1024 * 1024).expect("wrapper terminal"));
        for line in 0..200 {
            terminal.feed(
                format!("line-{line:03}\r\n").as_bytes(),
                Some((line + 1) * 10),
            );
        }

        let (mut client, server) = UnixStream::pair().expect("terminal attach socket pair");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set terminal attach read timeout");
        WrapperTerminal::start_attach(&terminal, server, true, control::TermLiveMode::Raw);
        terminal.feed(b"live-tail", Some(4096));

        let mut prelude = vec![0u8; control::TERM_ATTACH_MAGIC.len()];
        client
            .read_exact(&mut prelude)
            .expect("read terminal attach prelude");
        assert_eq!(prelude, control::TERM_ATTACH_MAGIC);

        let state = control::read_term_attach_frame(&mut client)
            .expect("read terminal state")
            .expect("terminal state frame");
        let mut restored = TerminalEngine::new(4, 20, 1024 * 1024).expect("restored terminal");
        let scrollback_rows = match state {
            control::TermAttachFrame::State {
                cols,
                rows,
                scrollback_rows,
                pty_offset,
                ansi,
            } => {
                assert_eq!((cols, rows), (20, 4));
                assert!(ansi.starts_with(b"\x1bc"));
                assert!(scrollback_rows > TERMINAL_SCROLLBACK_CHUNK_ROWS as u64);
                assert_eq!(pty_offset, 2000);
                restored.feed(&ansi);
                scrollback_rows
            }
            frame => panic!("expected state first, got {frame:?}"),
        };
        assert_eq!(
            control::read_term_attach_frame(&mut client).expect("read terminal ready"),
            Some(control::TermAttachFrame::Ready)
        );

        let mut saw_live = false;
        let mut saw_scrollback_end = false;
        let mut prior_start = scrollback_rows;
        for _ in 0..16 {
            let Some(frame) =
                control::read_term_attach_frame(&mut client).expect("read terminal attach frame")
            else {
                break;
            };
            match frame {
                control::TermAttachFrame::Output(bytes) if bytes == b"live-tail" => {
                    restored.feed(&bytes);
                    saw_live = true;
                    if saw_scrollback_end {
                        break;
                    }
                }
                control::TermAttachFrame::Scrollback {
                    start_row,
                    end_row,
                    ansi,
                } => {
                    assert_eq!(end_row, prior_start);
                    assert!(start_row < end_row);
                    assert!(!ansi.is_empty());
                    prior_start = start_row;
                }
                control::TermAttachFrame::ScrollbackEnd => {
                    saw_scrollback_end = true;
                    if saw_live {
                        break;
                    }
                }
                frame => panic!("unexpected terminal attach frame: {frame:?}"),
            }
        }
        assert!(saw_live, "raw output must resume after ready");
        assert!(saw_scrollback_end, "history backfill must terminate");
        assert_eq!(prior_start, 0);
        let expected = terminal
            .state
            .lock()
            .expect("wrapper terminal lock")
            .engine
            .snapshot()
            .expect("wrapper terminal snapshot");
        assert_eq!(
            restored
                .snapshot()
                .expect("rehydrated terminal snapshot")
                .screen_rows,
            expected.screen_rows,
            "state plus raw tee must reconstruct the authoritative grid"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_orphan_census_ends_reparented_session_members_only() {
        use std::os::unix::process::CommandExt;
        struct OwnedChild(std::process::Child);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let dir = tempfile::tempdir().expect("fixture");
        let pidfile = dir.path().join("orphan.pid");
        let mut command = std::process::Command::new("sh");
        command
            .args([
                "-c",
                "sh -c 'sleep 120 & echo $! > \"$1\"' sh \"$1\"; exec sleep 120",
                "sh",
            ])
            .arg(&pidfile);
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let root = OwnedChild(command.spawn().expect("session leader"));
        let outside = OwnedChild(
            std::process::Command::new("sleep")
                .arg("120")
                .spawn()
                .expect("outside"),
        );
        let known = crate::windows::process_started_ms(root.0.id()).expect("leader identity");
        struct OwnedOrphan(u32, u64);
        impl Drop for OwnedOrphan {
            fn drop(&mut self) {
                super::end_captured_processes_with_grace(
                    &[(self.0, self.1)],
                    super::PROCESS_GROUP_GRACE,
                );
            }
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let orphan = loop {
            if let Ok(text) = std::fs::read_to_string(&pidfile)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                break OwnedOrphan(
                    pid,
                    crate::windows::process_started_ms(pid).expect("orphan identity"),
                );
            }
            assert!(
                std::time::Instant::now() < until,
                "fixture never published its session member"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        loop {
            let rows = super::process_links().expect("census");
            if rows.iter().any(|row| row.pid == orphan.0)
                && !super::owned_tree_members(root.0.id(), &rows)
                    .iter()
                    .any(|row| row.pid == orphan.0)
            {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "fixture member never left the leader's descendant tree"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // safety: read-only check proves the detached member's session.
        assert_eq!(unsafe { libc::getsid(orphan.0 as i32) }, root.0.id() as i32);
        assert!(!super::end_owned_processes(
            root.0.id(),
            known + 1,
            true,
            false
        ));
        assert!(crate::session::pid_is_live(root.0.id()));
        assert!(crate::session::pid_is_live(orphan.0));
        assert!(super::end_owned_processes(root.0.id(), known, true, false));
        assert!(!crate::session::pid_is_live(root.0.id()));
        assert!(
            !crate::session::pid_is_live(orphan.0),
            "reparented session member survived"
        );
        assert!(crate::session::pid_is_live(outside.0.id()));
    }

    #[cfg(unix)]
    #[test]
    fn raw_output_disables_opost_and_keeps_input_cooked() {
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open test pty");
        super::disable_pty_output_postprocessing(&*pair.master).expect("disable opost");
        let fd = pair.master.as_raw_fd().expect("master fd");
        // safety: tcgetattr only reads the tty's termios.
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(fd, &mut termios) }, 0);
        assert_eq!(termios.c_oflag & (libc::OPOST as libc::tcflag_t), 0);
        assert_eq!(termios.c_oflag & (libc::ONLCR as libc::tcflag_t), 0);
        assert_ne!(termios.c_lflag & (libc::ECHO as libc::tcflag_t), 0);
        assert_ne!(termios.c_lflag & (libc::ICANON as libc::tcflag_t), 0);
        assert_ne!(termios.c_lflag & (libc::ISIG as libc::tcflag_t), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_window_tree_fast_path_matches_full_scan() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30 & wait"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn child tree");
        let root = child.id();
        let known = crate::windows::process_started_ms(root).expect("root start");
        // wait briefly for the background sleep grandchild to appear.
        let mut fast = Vec::new();
        for _ in 0..40 {
            if let Some(found) = super::anchored_window_processes(root, known)
                && found.len() >= 2
            {
                fast = found;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut full_rows = super::window_proc_rows();
        super::annotate_window_rows(root, &mut full_rows);
        let full = super::anchored_window_members(root, &full_rows);
        assert!(
            super::window_tree_rows_linux(root).is_some(),
            "expected Linux /proc/<pid>/task/*/children fast path"
        );
        let fast_after = super::anchored_window_processes(root, known).expect("fast census");
        assert!(
            fast.len() >= 2,
            "expected child and grandchild, got {fast:?}"
        );
        assert_eq!(fast_after, full);
        super::end_window_descendants(
            std::process::id(),
            root,
            &fast_after,
            libc::SIGKILL,
            Duration::ZERO,
        );
        let _ = child.kill();
        let _ = child.wait();
    }
}
