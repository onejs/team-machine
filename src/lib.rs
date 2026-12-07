#![allow(clippy::disallowed_methods)] // denied per module that must not hold pipes (see clippy.toml)
mod account_credentials;
mod accounts;
pub mod activity;
mod agent_desired_state;
mod agent_holder;
mod agent_quota_hold;
mod agent_tabs;
mod agents;
mod ansi;
mod answer;
mod artifacts;
mod attribution;
mod authorization;
mod bootstrap_namespace;
mod budget;
mod build_info;
mod bundle;
mod checkpoint;
mod child_startup;
mod chunks;
mod cli;
mod cloud_content_reader;
mod cloud_devices;
mod cloud_fleet;
mod cloud_launch_authority;
mod cloud_outbox;
mod cloud_row;
mod cloud_spawn_privilege;
mod codex_modal;
mod codex_refresh;
mod codex_trust;
pub mod commands;
mod computer;
mod config;
mod config_engine;
mod context_notice;
mod control;
mod conversation;
mod crypto;
mod cursors;
mod daemon_restart;
mod delivery;
mod delivery_policy;
mod diag;
mod disk_cache;
mod drift;
mod embedded_session;
mod emulators;
pub mod events;
mod execution_receipt;
mod execution_target;
mod external_codex;
mod federation;
mod fleet;
mod fleet_loop_leases;
mod fleet_policies;
mod fleet_state;
mod fx_compatible;
mod fx_core;
mod git;
mod git_guard;
pub mod git_operations;
pub mod git_ref_cleanup;
mod global_context;
mod harness;
mod harness_contract;
mod harness_filter;
mod home_layout;
pub mod human_auth;
mod idle_sessions;
mod inbox;
mod landing_check;
mod launch_attempt;
mod launch_plan;
mod launch_policy;
mod launch_receipt;
pub(crate) mod launch_shorthand;
mod local_health;
mod local_servers;
mod pause;
pub(crate) mod spawn_inventory;
pub(crate) use tm_machine::{admission, log_rotation, machine, paths, session_id};
mod http;
mod mail_nudge;
mod mailbox;
mod measurement_guard;
pub(crate) mod model_selection;
mod names;
mod netif;
mod owner_status;
pub use tm_policy as policy;
pub(crate) mod governor;
mod headless_cli;
mod hooks;
mod placement;
mod placement_blockers;
mod policy_command;
pub(crate) mod process_classifier;
mod process_env;
mod process_exit;
mod process_hygiene;
mod projection;
mod projects;
mod provider_threads;
mod pty;
mod qr;
mod quiet_pause;
mod reaper;
mod reasoning_effort;
mod reboot_recovery;
mod recent_sends;
pub mod recovery;
mod redaction;
mod relevance;
mod respawn_policy;
mod retention;
mod route_authorization;
mod routes;
mod scheduled_commands;
mod scope;
mod scripts;
mod search_index;
mod serve;
mod service_credentials;
mod service_sender;
mod session;
mod session_move;
mod session_placement;
mod session_relocate;
mod session_resources;
mod session_skills;
mod share;
mod shell_argv;
mod sidecar_api;
mod sites;
mod source_identity;
mod ssh_owner;
mod startup_progress;
mod startup_recovery;
mod state;
mod storage_admission;
mod succession;
mod supervisor;
mod sync;
mod task_custody;
mod task_ref_locks;
mod task_slots;
mod task_store;
mod task_store_local;
mod tasks;
mod tcc;
mod terminal_engine;
mod terminal_query;
pub mod terminal_wire;
#[cfg(test)]
pub(crate) mod test_env;
#[cfg(test)]
mod test_loopback;
pub(crate) mod tier_admission;
mod timeutil;
mod title;
mod transcript;
mod tree;
mod tui;
mod turns;
mod url_encoding;
mod voice;
mod web_assets;
mod window_policy;
mod windows;
mod worktree_delete_guard;
mod worktree_hydrate;
mod worktree_lifecycle;
mod worktrees;

use anyhow::{Context, Result};

/// every test process wires policy to the engine before its first test, as
/// `entrypoint` does for the binary, so no test depends on which ran first
#[cfg(test)]
#[used]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
static REGISTER_TEST_ENGINE: extern "C" fn() = {
    extern "C" fn register() {
        tm_policy::set_layer_source(tree::policy_layers);
    }
    register
};

pub fn entrypoint(build_identity: Option<&str>) {
    build_info::initialize(build_identity);
    tm_policy::set_layer_source(tree::policy_layers);
    #[cfg(unix)]
    if std::env::var_os(process_env::PROCESS_DETACH_ENV).is_some() {
        // safety: the entrypoint runs before any thread starts.
        unsafe {
            if libc::setsid() == -1 && libc::getsid(0) != libc::getpid() {
                eprintln!(
                    "Team Machine: detach process: {}",
                    std::io::Error::last_os_error()
                );
                std::process::exit(1);
            }
            std::env::remove_var(process_env::PROCESS_DETACH_ENV);
        }
    }

    if worktree_delete_guard::is_invocation(std::env::args_os().nth(1).as_deref()) {
        std::process::exit(worktree_delete_guard::run(
            std::env::args_os().skip(2).collect(),
        ));
    }

    // rustls 0.23 refuses to guess a crypto provider when more than one backend
    // is compiled in, and two are: reqwest brings aws-lc-rs and
    // tokio-tungstenite brings ring. Without an explicit choice the first TLS
    // handshake *panics* rather than returning an error, so `tm attach` against
    // an `https://` coordinator aborted the process before any traffic flowed.
    // Installed once here so every TLS client in the binary shares it.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    install_broken_pipe_handler();
    restore_blocking_output();
    for (name, value) in serve::path_with_existing_direct_git().into_iter().flatten() {
        // safety: no other thread has started yet.
        unsafe { std::env::set_var(name, value) };
    }

    let result = run();
    if let Err(error) = &result {
        if let Some(refusal) = error.downcast_ref::<config_engine::ConfigRevisionChanged>() {
            crate::note!("{}", refusal.startup_diagnostic());
        }
        eprintln!("Team Machine: {error:#}");
    }

    commands::account::finish_pending_shares(std::time::Duration::from_secs(10));
    std::process::exit(command_exit_code(&result));
}

fn command_exit_code(result: &Result<i32>) -> i32 {
    match result {
        Ok(code) => *code,
        // only the stdout panic handler identifies a closed output pipe.
        // returned broken pipes can belong to a failed daemon/control request.
        Err(error) => error
            .downcast_ref::<fleet::FleetError>()
            .or_else(|| {
                error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<fleet::FleetError>())
            })
            .map(|error| error.code.cli_exit())
            .unwrap_or(1),
    }
}

/// stdout and stderr are file descriptions shared with the shell and every
/// tool before this one; a tool that left them non-blocking makes a large
/// print meet EAGAIN, which `println!` turns into a panic. tm writes its
/// output with blocking semantics, so it clears the flag before writing.
fn restore_blocking_output() {
    #[cfg(unix)]
    for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags >= 0 && flags & libc::O_NONBLOCK != 0 {
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
        }
    }
}

fn install_broken_pipe_handler() {
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if is_stdout_broken_pipe_panic(info) {
            std::process::exit(0);
        }
        prev_hook(info);
    }));
}

fn is_stdout_broken_pipe_panic(info: &std::panic::PanicHookInfo<'_>) -> bool {
    let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
        *s
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.as_str()
    } else {
        return false;
    };

    is_stdout_broken_pipe_message(message)
}

fn is_stdout_broken_pipe_message(message: &str) -> bool {
    if !message.starts_with("failed printing to stdout") {
        return false;
    }
    message.contains("Broken pipe")
        || message.contains("broken pipe")
        || message.contains("os error 32")
        || message.contains("os error 109")
        || message.contains("The pipe has been ended")
}

#[cfg(test)]
pub(crate) fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
            || cause
                .downcast_ref::<serde_json::Error>()
                .and_then(serde_json::Error::io_error_kind)
                == Some(std::io::ErrorKind::BrokenPipe)
    })
}

fn send_to_children(request: &cli::SendRequest, subtree: bool) -> Result<i32> {
    let (targets, complete) =
        commands::list::live_worker_children(request.session.clone(), subtree)?;
    if !complete {
        crate::tm_eprintln!("fleet view incomplete; some live recipients may be missing");
    }
    if targets.is_empty() {
        crate::tm_println!("no live worker recipients under {}", request.session);
    }
    let mut exit = i32::from(!complete);
    for target in targets {
        let id = request
            .client_message_id
            .as_ref()
            .map(|id| format!("{id}:{target}"));
        match send_to_session(request, &target, id.as_deref()) {
            Ok(code) => exit = exit.max(code),
            Err(error) => {
                crate::tm_eprintln!("not delivered to {target}: {error:#}");
                exit = exit.max(1);
            }
        }
    }
    Ok(exit)
}

fn send_to_session(
    request: &cli::SendRequest,
    session: &str,
    message_id: Option<&str>,
) -> Result<i32> {
    let mut text = std::borrow::Cow::Borrowed(request.text.as_str());
    if !request.attachments.is_empty() {
        let client = commands::federated::DaemonClient::load_for_session(session)
            .with_context(|| format!("not delivered to {session}: its daemon is unavailable"))?;
        let staged = commands::attachments::stage_for_send(&client, session, &request.attachments)
            .with_context(|| {
                format!("attach {} file(s) for {session}", request.attachments.len())
            })?;
        // the stored path is on the target's machine, not this one, so
        // say where each file actually landed.
        for path in staged.paths() {
            crate::tm_println!("attached on {session}'s machine: {path}");
        }
        text = staged.into_message(&text).into();
    }
    let delivery = commands::federated::post_send(
        session,
        request.machine.as_deref(),
        &text,
        request.enter,
        request.source_session.as_deref(),
        message_id,
        request.priority,
        request.wake_cold,
    );
    match delivery {
        Ok(delivery) => {
            delivery.print_cli_receipt(session, message_id);
            Ok(delivery.exit_code())
        }
        Err(error) => {
            eprintln!("{}", crate::tm_message!("{error:#}"));
            Ok(
                if error
                    .downcast_ref::<commands::federated::SendUnconfirmed>()
                    .is_some()
                {
                    delivery::SEND_UNCONFIRMED_EXIT
                } else {
                    delivery::SendOutcome::NotDelivered.exit_code()
                },
            )
        }
    }
}

/// Stale project agent files warn on read-only commands instead of failing
/// them; only a launch that selects the invalid agent fails, at resolution
/// time. Remote-targeted reads skip local checkout warnings, and `run` and
/// `context check` already emit warnings for the snapshot they resolve.
fn warn_for_stale_project_agents(invocation: &cli::Invocation) {
    let local = match invocation {
        cli::Invocation::List(request) => request.machine.is_none(),
        cli::Invocation::Status(request) => request.machine.is_none(),
        cli::Invocation::Context(request) => request.machine.is_none(),
        cli::Invocation::Turns(request) => request.machine.is_none(),
        cli::Invocation::Output(request) => request.machine.is_none(),
        cli::Invocation::Mail(_) => true,
        cli::Invocation::Changes(request) => request.machine.is_none(),
        cli::Invocation::Prompts(_) => true,
        cli::Invocation::Summary(request) => request.machine.is_none(),
        cli::Invocation::Send(request) => request.machine.is_none(),
        // the detached supervisor's stderr is the job log; repeating cwd
        // warnings there fills completion previews. the arming `tm wait`
        // still reports them, and `tm wait <id> --full` keeps the log.
        cli::Invocation::Wait(request) => !matches!(
            request,
            crate::commands::wait::WaitRequest::Supervise { .. }
        ),
        _ => false,
    };
    if !local {
        return;
    }
    if let Ok(cwd) = std::env::current_dir() {
        crate::config_engine::warn_for_cwd_best_effort(&cwd);
    }
}

fn run() -> Result<i32> {
    tm_policy::set_hook_evaluator(hooks::evaluate);
    tm_policy::set_session_ended(|id| match session::load_record_readonly(id) {
        Ok(record) => session::session_has_ended(&record),
        Err(error) => error.is::<session::SessionNotFound>(),
    });
    tm_policy::set_pressure_offer(|| {
        let session_id = authorization::current_session()?;
        execution_target::pressure_offer(&session_id)
    });
    let invocation = cli::parse()?;
    let cli_origin = match &invocation {
        cli::Invocation::Run(_)
            if std::env::var_os(scheduled_commands::COMMAND_ID_ENV)
                .is_some_and(|id| !id.is_empty()) =>
        {
            Some(authorization::SCHEDULED_RUN_ORIGIN)
        }
        cli::Invocation::Run(_) => Some("run"),
        cli::Invocation::Resume(_) => Some("resume"),
        cli::Invocation::Respawn(_) => Some("respawn"),
        cli::Invocation::Organize(_) => Some("organize"),
        _ => None,
    };
    if let Some(origin) = cli_origin {
        let _ = authorization::CLI_ORIGIN.set(origin);
    }
    pty::raise_open_file_limit();
    if bootstrap_namespace::is_dead() {
        let session = std::env::var("TM_SESSION").unwrap_or_else(|_| "<session>".into());
        crate::tm_eprintln!(
            "warning: {}",
            bootstrap_namespace::recovery_message(&session)
        );
    }
    if std::env::var_os("TM_SERVICE_ENDPOINT").is_some()
        || std::env::var_os("TM_SERVICE_TOKEN").is_some()
    {
        return match invocation {
            cli::Invocation::Send(request) => service_credentials::send(request),
            _ => anyhow::bail!("service credentials permit only tm send --service"),
        };
    }
    // A reboot leaves dead-but-running records on disk, and the first
    // in-process reader archives them. Select reboot-recovery candidates here,
    // before any reader runs: selection claims its ids, so every later reader
    // (including early boot) leaves them for the resume pass. Daemonless and
    // blocking; the boot hook takes the stash instead of selecting again.
    let mut inherited_listeners = None;
    let _serve_gate = if let cli::Invocation::Serve(request) = &invocation {
        serve::require_serve_build(request)?;
        if !request.isolated {
            tcc::own_daemon_responsibility()?;
        }
        inherited_listeners = daemon_restart::InheritedListeners::take(serve::parse_bind(
            &request.bind,
            request.port,
        )?)?;
        let gate = serve::acquire_serve_gate()?;
        if inherited_listeners.is_none() {
            serve::ensure_serve_pidfile_available()?;
        }
        let home = paths::home_dir()?;
        home_layout::migrate_live(&home, request.isolated)?;
        home_layout::set_serve_home(home);
        let boot_started_at_ms = crate::session::now_ms();
        let candidates = crate::startup_recovery::select_boot_candidates(boot_started_at_ms);
        crate::startup_recovery::stash_boot_preselection(candidates);
        startup_progress::publish(
            startup_progress::Phase::Starting,
            Some("opening configuration layout".into()),
        );
        home_layout::migrate(&paths::home_dir()?)?;
        home_layout::migrate_tree(&paths::config_dir()?)?;
        Some(gate)
    } else {
        None
    };
    if invocation.bootstraps_state_dir() {
        paths::create_state_dir()?;
    } else if invocation.requires_state_dir() {
        paths::require_state_dir()?;
    }
    warn_for_stale_project_agents(&invocation);
    match invocation {
        cli::Invocation::Run(request) => commands::spawn::run(*request),
        cli::Invocation::Exec(request) => commands::execution::run(*request),
        cli::Invocation::LandingCheck(args) => landing_check::run(args),
        cli::Invocation::Source(request) => commands::source::run(request),
        cli::Invocation::New(request) => commands::new::run(request),
        cli::Invocation::Session(request) => {
            let mut laps =
                commands::spawn::Laps::new("session wrapper", request.session_id.as_deref());
            let handshake = std::env::var_os(diag::WRAPPER_HANDSHAKE_ENV).is_some();
            if handshake
                && !tcc::is_responsibility_reexec()
                && request.embedded_engine.is_none()
                && let Some(id) = &request.session_id
            {
                paths::validate_session_id(id)?;
                crate::note!("identity {id}");
                diag::wake_wrapper_launcher();
            }
            // select the session's stable macos identity before owning its
            // tree, so daemon rolls and harness updates keep attribution. (src/tcc.rs).
            crate::note!("phase session_responsibility");
            diag::with_startup_progress(|| tcc::own_responsibility(&request))?;
            laps.lap("responsibility");
            // safety: neither wrapper has started any threads yet.
            unsafe { std::env::remove_var(diag::WRAPPER_HANDSHAKE_ENV) };
            if request.embedded_engine.is_some() {
                embedded_session::run(request, handshake)
            } else {
                pty::run(request, handshake, laps)
            }
        }
        cli::Invocation::SessionChild {
            ready_socket,
            command,
        } => child_startup::run(&ready_socket, &command),
        cli::Invocation::SpawnDelivery { id, file } => {
            commands::spawn::run_spawn_delivery(&id, &file)
        }
        cli::Invocation::LaunchExecutor => serve::launch_executor::run(),
        cli::Invocation::CleanupSession(id) => commands::control_verbs::run_cleanup_session(&id),
        cli::Invocation::ResourceStop(resource) => {
            session_resources::stop_observed_resource(resource)
        }
        cli::Invocation::TaskSync {
            git_dir,
            remote,
            global,
            ids,
        } => Ok(tasks::task_sync_worker_in(
            tasks::TaskLaneScope::of_global(global),
            &git_dir,
            remote.as_deref(),
            &ids,
        )),
        cli::Invocation::List(request) => commands::list::run(request),
        cli::Invocation::Canary(request) => commands::canary::run(request),
        cli::Invocation::Doctor(request) => commands::doctor::run(request),
        cli::Invocation::Alert(request) if request.agents => {
            commands::alert::run_for_agents(request.request, request.json)
        }
        cli::Invocation::Alert(request) => commands::alert::run(
            request.request,
            request.local,
            request.json,
            request.require_handled,
        ),
        cli::Invocation::Send(mut request) => {
            authorization::verify_send_process_identity(request.unverified)?;
            if request.read_stdin {
                use std::io::Read;

                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                request.text = text.trim_end_matches(['\r', '\n']).to_string();
                if request.text.is_empty() {
                    anyhow::bail!("tm send --stdin received an empty message");
                }
            }
            let local_machine = machine::Machine::load_or_init()?;
            let is_agent = authorization::current_session().is_some();
            let is_service = request
                .source_session
                .as_deref()
                .is_some_and(|source| source.starts_with("service:"));
            if is_service && is_agent {
                anyhow::bail!("tm send --service requires a sessionless process");
            }
            if !is_agent
                && !is_service
                && !request.unverified
                && std::env::var("TM_SEND_UNVERIFIED").as_deref() != Ok("1")
            {
                crate::human_auth::verify_human_presence("Team Machine send verification")?;
                request.source_session = None;
            } else if request.source_session.is_none() {
                request.source_session = Some(match authorization::current_session() {
                    Some(session) => session::reply_target(&session),
                    None => format!("cli@{}", local_machine.label),
                });
            }
            if request.client_message_id.is_none() {
                request.client_message_id = Some(format!(
                    "local:cli:{}:{}:{}",
                    local_machine.id(),
                    session::now_ms(),
                    federation::random_hex(6),
                ));
            }
            if let Some(subtree) = request.children_recursive {
                return send_to_children(&request, subtree);
            }
            send_to_session(
                &request,
                &request.session,
                request.client_message_id.as_deref(),
            )
        }
        cli::Invocation::Pin(request) => commands::pin::run(request),
        cli::Invocation::ServiceToken(command) => service_credentials::run(command),
        cli::Invocation::Wait(request) => commands::wait::run(request),
        cli::Invocation::Wake(request) => commands::wait::run_wake(request),
        cli::Invocation::Command(request) => {
            let session = request.session.clone();
            commands::federated::ensure_local_session_machine(
                &session,
                request.machine.as_deref(),
            )?;
            commands::federated::ensure_warm_target(&session, 0, request.wake_cold)?;
            let code = match control::command(request.clone()) {
                Ok(code) => code,
                Err(local_err) => {
                    let client = commands::federated::DaemonClient::load_for_session(&session)?;
                    commands::federated::session_lookup_context(
                        commands::federated::get_session_view_with_client(
                            &client,
                            &session,
                            request.machine.as_deref(),
                        ),
                        &session,
                        Some(&local_err),
                    )?;
                    let path = commands::federated::session_path(&session, "command");
                    let _: serde_json::Value = client.post_json(
                        &path,
                        &serde_json::json!({
                            "text": request.text,
                            "enter": request.enter,
                        }),
                    )?;
                    0
                }
            };
            if code == 0 {
                crate::tm_println!("command sent to {session}");
            }
            Ok(code)
        }
        cli::Invocation::Answer(request) => {
            let session = request.session.clone();
            commands::federated::ensure_local_session_machine(
                &session,
                request.machine.as_deref(),
            )?;
            commands::federated::ensure_warm_target(&session, 0, request.wake_cold)?;
            let code = match control::answer(request.clone()) {
                Ok(code) => code,
                Err(local_err) => {
                    let client = commands::federated::DaemonClient::load_for_session(&session)?;
                    commands::federated::session_lookup_context(
                        commands::federated::get_session_view_with_client(
                            &client,
                            &session,
                            request.machine.as_deref(),
                        ),
                        &session,
                        Some(&local_err),
                    )?;
                    let body = match request.selection {
                        answer::AnswerSelection::Text(text) => serde_json::json!({
                            "text": text,
                            "enter": request.enter,
                        }),
                        answer::AnswerSelection::OptionIndex(option_index) => serde_json::json!({
                            "option_index": option_index,
                            "enter": request.enter,
                        }),
                        answer::AnswerSelection::OptionLabel(option_label) => serde_json::json!({
                            "option_label": option_label,
                            "enter": request.enter,
                        }),
                    };
                    let path = commands::federated::session_path(&session, "answer");
                    let _: serde_json::Value = client.post_json(&path, &body)?;
                    0
                }
            };
            if code == 0 {
                crate::tm_println!("answer sent to {session}");
            }
            Ok(code)
        }
        cli::Invocation::Input(request) => commands::input::run(request),
        cli::Invocation::Status(request) => commands::status::run(request),
        cli::Invocation::LaunchToken(request) => {
            commands::status::run_launch_token(&request.token, request.repair, request.as_record)
        }
        cli::Invocation::Context(request) => commands::context::run(request),
        cli::Invocation::GlobalContext(request) => commands::context_manager::run(request),
        cli::Invocation::Slug(request) => {
            let client = commands::federated::DaemonClient::load_for_session(&request.session)?;
            let path = commands::federated::session_path(&request.session, "slug");
            let record: session::SessionRecord =
                client.post_json(&path, &serde_json::json!({ "name": request.name }))?;
            crate::tm_println!(
                "{} renamed to {}",
                record.id,
                record.slug.as_deref().unwrap_or(&record.id)
            );
            Ok(0)
        }
        cli::Invocation::Attach(request) => commands::attach::run(request),
        cli::Invocation::Resume(request) => {
            // resume reads the stored project's config before the restored
            // session launches, so read it as the data identity the daemon
            // uses; the launched session wrapper still selects its own grants.
            diag::with_startup_progress(tcc::own_daemon_responsibility)?;
            commands::resume::run(request)
        }
        cli::Invocation::Tail(request) => commands::tail::run(request),
        cli::Invocation::Transcript(request) => commands::transcript::run(request),
        cli::Invocation::Summary(request) => commands::summary::run(request),
        cli::Invocation::Turns(request) => commands::turns::run(request),
        cli::Invocation::Output(request) => commands::output::run(request),
        cli::Invocation::Changes(request) => commands::changes::run(request),
        cli::Invocation::Search(request) => commands::search::run(request),
        cli::Invocation::Drift(request) => commands::drift::run(request),
        cli::Invocation::Worktree(request) => commands::worktree::run(request),
        cli::Invocation::Retention(request) => commands::retention::run(request),
        cli::Invocation::Config(request) => config_engine::run_command(request),
        cli::Invocation::Prompts(request) => commands::prompts::run(request),
        cli::Invocation::Skills(request) => commands::skills::run(request),
        cli::Invocation::Update(request) => commands::inbox::run_markdown_post(request),
        cli::Invocation::Inbox(request) => commands::inbox::run(request),
        cli::Invocation::Secret(request) => commands::secret::run(request),
        cli::Invocation::Share(request) => commands::share::run(request),
        cli::Invocation::Task(request) => commands::tasks::run(request),
        cli::Invocation::Workflow(request) => commands::workflow::run(request),
        cli::Invocation::Agent(request) => agents::run_command(request),
        cli::Invocation::Why(request) => commands::attribution::run_why(request),
        cli::Invocation::Explain(request) => commands::attribution::run_explain(request),
        cli::Invocation::Origin(request) => commands::origin::run(request),
        cli::Invocation::Commits(request) => commands::attribution::run_commits(request),
        cli::Invocation::Checkpoint(request) => commands::checkpoint::run(request),
        cli::Invocation::Recovery(request) => commands::recovery::run(request),
        cli::Invocation::Interrupt(request) => commands::control_verbs::run_interrupt(request),
        cli::Invocation::Continue(request) => commands::control_verbs::run_continue(request),
        cli::Invocation::Stop(request) => commands::control_verbs::run_stop(request),
        cli::Invocation::Detach(request) => commands::control_verbs::run_detach(request),
        cli::Invocation::Organize(request) => commands::control_verbs::run_organize(request),
        cli::Invocation::Respawn(request) => commands::respawn::run(request),
        cli::Invocation::RespawnSettle {
            session,
            request_id,
        } => commands::respawn::run_settle(&session, &request_id),
        cli::Invocation::RespawnAbandon {
            session,
            request_id,
            reason,
        } => commands::respawn::run_abandon(&session, &request_id, &reason),
        cli::Invocation::Handoff(request) => commands::handoff::run(request),
        cli::Invocation::Window(request) => commands::window::run(request),
        cli::Invocation::Account(request) => commands::account::run(request),
        cli::Invocation::Policy(request) => fleet_policies::run_command(request),
        cli::Invocation::History(request) => commands::history::run(request),
        cli::Invocation::Latest => commands::latest::run(),
        cli::Invocation::Mail(request) => commands::mail::run(request),
        cli::Invocation::CompactAt(request) => commands::compact_at::run(request),
        cli::Invocation::FinishNotice(request) => commands::finish_notice::run(request),
        cli::Invocation::Throttle(request) => commands::throttle::run(request),
        cli::Invocation::Pause(request) => commands::pause::run(request),
        cli::Invocation::HarnessHook { session_id } => {
            Ok(activity::forward_hook_payload(&session_id))
        }
        cli::Invocation::MuseMailHook { session_id } => {
            Ok(activity::forward_muse_mail_payload(&session_id))
        }
        cli::Invocation::AgyHook => Ok(activity::run_agy_hook()),
        cli::Invocation::ShellEnvCheck => Ok(commands::setup_shell::check_actor_environment()),
        cli::Invocation::GitSshCommand { profile } => git_operations::run_git_ssh_command(&profile),
        cli::Invocation::SshOwner {
            shell,
            transport,
            watch,
        } => ssh_owner::run(shell, transport, watch),
        cli::Invocation::AutomationProbe {
            bundle_id,
            ask,
            action,
        } => agent_tabs::run_automation_probe(&bundle_id, ask, action.as_deref()),
        cli::Invocation::SessionJobProbe { session_id } => {
            process_hygiene::run_session_job_probe(&session_id)
        }
        cli::Invocation::CommitOwner { with_model } => {
            commands::setup_git::print_commit_owner(with_model);
            Ok(0)
        }
        cli::Invocation::ClearDirtyOwner { paths, session } => {
            if paths.as_slice() == ["--post-commit"] {
                commands::setup_git::reconcile_post_commit()?;
                return Ok(0);
            }
            let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            if let Some(repo_root) = policy::find_primary_repo_root(&cwd) {
                let env_session = std::env::var("TM_SESSION").ok();
                let session = session.as_deref().or(env_session.as_deref());
                for p in paths {
                    let abs = cwd.join(&p);
                    if let Ok(rel) = abs.strip_prefix(&repo_root) {
                        let _ =
                            policy::clear_dirty_owner(&repo_root, &rel.to_string_lossy(), session);
                    } else {
                        let _ = policy::clear_dirty_owner(&repo_root, &p, session);
                    }
                }
            }
            Ok(0)
        }
        cli::Invocation::PolicyCheck {
            privilege_shim,
            codex_hook,
            grok_hook,
            env_read,
            event,
            tool,
            cwd,
        } => Ok(if let Some(args) = privilege_shim {
            measurement_guard::shim_check(&args)
                .unwrap_or_else(|| policy::run_privilege_shim_check(&args))
        } else if codex_hook {
            policy::run_codex_hook_check()
        } else if grok_hook {
            policy::run_grok_hook_check()
        } else if env_read {
            policy::run_env_read_check()
        } else {
            policy::run_policy_check(&event, tool.as_deref(), cwd.as_deref())
        }),
        cli::Invocation::Serve(request) => {
            session::require_compatible_wrapper_protocols()?;
            tasks::publish_in_process();
            serve::run(request, inherited_listeners)
        }
        cli::Invocation::Daemon(request) => commands::daemon::run(request),
        cli::Invocation::Mcp { http } => commands::mcp::run(http),
        cli::Invocation::Permissions { grant } => commands::permissions::run(grant),
        cli::Invocation::CloudWriter(code) => Ok(code),
        cli::Invocation::Messenger(request) => commands::messenger::run(request),
        cli::Invocation::Cloud(code) => Ok(code),
        cli::Invocation::Setup { yes } => commands::setup::run(yes),
        cli::Invocation::SetupShell(request) => commands::setup_shell::run(request),
        cli::Invocation::SetupGit(request) => commands::setup_git::run(request),
        cli::Invocation::Machine(request) => commands::machine::run(request),
        cli::Invocation::Hooks(command) => hooks::run(command),
        cli::Invocation::ScheduledCommands(request) => commands::scheduled_commands::run(request),
        cli::Invocation::ModelApi(request) => commands::model_api::run(request),
        cli::Invocation::Network(request) => commands::network::run(request),
        cli::Invocation::Connect(request) => commands::connect::run(request),
        cli::Invocation::Artifacts(request) => commands::artifacts::run(request),
        cli::Invocation::Gui(request) => commands::gui::run(request),
        cli::Invocation::ReleaseUpdate(channel) => commands::release_update::run(channel),
        cli::Invocation::Load(request) => commands::load::run(request),
        cli::Invocation::Shell(target) => execution_target::switch_shell(&target),
        cli::Invocation::Disk(command) => disk_cache::run(command),
        cli::Invocation::DiskRefresh {
            force,
            continuation,
        } => disk_cache::refresh(force, continuation).map(|()| 0),
        cli::Invocation::Whoami(request) => commands::whoami::run(request),
        cli::Invocation::Usage(request) => commands::usage::run(request),
        cli::Invocation::Classify(args) => {
            let is_truthy = |s: &str| matches!(s.trim(), "1" | "true" | "yes" | "y");
            let classification = process_classifier::classify(
                &args.comm,
                &args.args,
                args.uid,
                is_truthy(&args.sim_ancestor),
                is_truthy(&args.tm_ancestor),
                is_truthy(&args.interactive_ancestor),
                &args.ancestor_comms,
            );
            let killable = if classification.killable { 1 } else { 0 };
            println!(
                "{}\t{}\t{}",
                classification.class.as_str(),
                classification.reason,
                killable
            );
            Ok(0)
        }
        cli::Invocation::RunLocal(request) => run_local_command(request),
        cli::Invocation::Exit(code) => Ok(code),
    }
}

fn run_local_command(request: cli::RunLocalRequest) -> Result<i32> {
    use anyhow::Context;
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;

    let mut command = if let Some(script) = request.shell_command {
        let mut cmd = std::process::Command::new("/bin/bash");
        cmd.arg("-c").arg(script);
        if !request.argv.is_empty() {
            cmd.arg("--").args(request.argv);
        }
        cmd
    } else {
        let (program, args) = request
            .argv
            .split_first()
            .context("tm run local requires a command")?;
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        cmd
    };
    let status = command
        .env("TM_REMOTE_SHELL", "off")
        .status()
        .context("failed to run local command")?;
    if let Some(code) = status.code() {
        return Ok(code);
    }
    #[cfg(unix)]
    if let Some(signal) = status.signal() {
        return Ok(128 + signal);
    }
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_serve_gate_excludes_competing_daemons_before_selection() {
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
        let first = serve::acquire_serve_gate().unwrap();
        assert!(serve::acquire_serve_gate().is_err());
        drop(first);
        let _second = serve::acquire_serve_gate().unwrap();
        std::fs::write(home.join("serve.pid"), std::process::id().to_string()).unwrap();
        assert!(serve::ensure_serve_pidfile_available().is_err());
    }

    #[test]
    fn cli_entrypoint_preserves_execution_mode_and_exit_status() {
        {
            let pipe = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
                .context("daemon did not acknowledge respawn");
            assert_eq!(command_exit_code(&Err(pipe)), 1);
            let pipe = serde_json::Error::io(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
            assert_eq!(command_exit_code(&Err(pipe.into())), 1);
            let fleet = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
                .context(fleet::FleetError::new(
                    fleet::FleetErrorCode::RouteUnavailable,
                    "owner unreachable",
                ));
            assert_eq!(command_exit_code(&Err(fleet)), 40);
            assert_eq!(command_exit_code(&Ok(0)), 0);
            assert_eq!(command_exit_code(&Ok(12)), 12);
        }

        {
            let code = run_local_command(cli::RunLocalRequest {
                shell_command: Some("test \"$TM_REMOTE_SHELL\" = off && exit 7".to_string()),
                argv: vec![],
            })
            .unwrap();
            assert_eq!(code, 7);
        }
    }
}

#[cfg(test)]
pub(crate) mod test_policy;
