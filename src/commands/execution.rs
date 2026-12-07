//! `tm exec`: one entry point, three routes.
//!
//! An explicit peer target (positional `MACHINE` or `--machine`) without
//! `--kind` keeps the original peer exec: a terminal spawn on that machine
//! in the mapped project checkout. Everything else is automatic execution:
//! when engine configuration names an `execution.dispatcher` executable,
//! this process is replaced by that executable with the request in
//! `TM_EXEC_REQUEST` and the original command argv appended untouched.
//! Without a dispatcher, automatic execution runs here under the existing
//! local heavy admission, and an explicit `--kind` fails instead of being
//! silently ignored. No routing or job policy lives here: the dispatcher
//! and its own configuration own every such decision.

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

/// one parsed `tm exec` request; both machine syntaxes share the peer route.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub machine: Option<String>,
    pub pool: Option<String>,
    pub local: bool,
    pub cores: Option<u32>,
    pub kind: Option<String>,
    pub params: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub timeout: Option<String>,
    /// The direct `exec --timeout` cap when the command runs locally.
    pub local_command_timeout: Option<String>,
    pub permissions: Option<String>,
    /// `--stdin`: wait for piped stdin to reach EOF instead of skipping a
    /// pipe that stays silent.
    pub wait_stdin: bool,
    pub command: Vec<String>,
}

/// the JSON control record handed to the configured dispatcher in
/// `TM_EXEC_REQUEST`. optional fields are omitted when absent; `params`
/// always rides along (possibly empty) so extra policy knobs never need a
/// new flag here.
fn request_json(request: &ExecRequest, cwd: &std::path::Path) -> Result<String> {
    let mut record = serde_json::Map::new();
    record.insert("schema".into(), serde_json::json!(1));
    record.insert(
        "receipt_settings".into(),
        serde_json::to_value(crate::execution_receipt::settings()?)?,
    );
    if let Some(machine) = &request.machine {
        record.insert("machine".into(), serde_json::json!(machine));
    }
    record.insert("local".into(), serde_json::json!(request.local));
    if let Some(cores) = request.cores {
        record.insert("cores".into(), serde_json::json!(cores));
    }
    if let Some(kind) = &request.kind {
        record.insert("kind".into(), serde_json::json!(kind));
    }
    if let Some(timeout) = &request.timeout {
        let timeout_ms = crate::timeutil::parse_duration_ms(timeout)?;
        record.insert("timeout_ms".into(), serde_json::json!(timeout_ms));
    }
    if let Some(timeout) = &request.local_command_timeout {
        let timeout_ms = crate::timeutil::parse_duration_ms(timeout)?;
        record.insert(
            "local_command_timeout_ms".into(),
            serde_json::json!(timeout_ms),
        );
    }
    record.insert(
        "cwd".into(),
        serde_json::json!(cwd.to_string_lossy().into_owned()),
    );
    if let Some(permissions) = &request.permissions {
        record.insert("permissions".into(), serde_json::json!(permissions));
    }
    record.insert("params".into(), serde_json::json!(request.params));
    Ok(serde_json::Value::Object(record).to_string())
}

pub(crate) fn configured_dispatcher() -> Result<Option<PathBuf>> {
    Ok(crate::config_engine::runtime_global_engine()?
        .execution
        .dispatcher_path())
}

fn absolute_cwd(request: &ExecRequest) -> Result<PathBuf> {
    let cwd = match &request.cwd {
        Some(cwd) if cwd.is_absolute() => cwd.clone(),
        Some(cwd) => std::env::current_dir()?.join(cwd),
        None => std::env::current_dir()?,
    };
    Ok(cwd)
}

/// set on the command of `tm window run heavy --wait`: a nested exec queues for
/// its dispatcher as the outer caller asked, instead of exiting 75.
pub(crate) const NESTED_WAIT_ENV: &str = "TM_WINDOW_WAIT";

/// set on a command `tm exec <machine>` starts on that machine: the caller
/// named it, so a temporary script probe inside it stays there instead of
/// moving to an automatically chosen builder.
pub(crate) const NAMED_MACHINE_ENV: &str = "TM_EXEC_MACHINE";
pub(crate) const POOL_ENV: &str = "TM_POOL";
pub(crate) const NARROW_START_ENV: &str = "TM_EXEC_NARROW_START";

/// replace this process with the dispatcher: argv, cwd, stdio and signals
/// are the dispatcher's from that moment, exactly as if the caller had run
/// it directly. the original command argv is appended untouched, never
/// reparsed through a shell.
fn run_dispatcher(dispatcher: &std::path::Path, request: &ExecRequest) -> Result<i32> {
    let cwd = absolute_cwd(request)?;
    // a missing working directory fails the exec with the same ENOENT a missing dispatcher gives
    anyhow::ensure!(
        cwd.is_dir(),
        "exec working directory {} does not exist",
        cwd.display()
    );
    let mut request = request.clone();
    if std::env::var_os(NESTED_WAIT_ENV).is_some() {
        request
            .params
            .entry("wait".into())
            .or_insert_with(|| "true".into());
    }
    let record = request_json(&request, &cwd)?;
    let mut command = std::process::Command::new(dispatcher);
    command
        .args(&request.command)
        .current_dir(&cwd)
        .env("TM_EXEC_REQUEST", record);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        Err(error).with_context(|| format!("exec execution dispatcher {}", dispatcher.display()))
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .with_context(|| format!("run execution dispatcher {}", dispatcher.display()))?;
        Ok(status.code().unwrap_or(1))
    }
}

/// automatic execution with no dispatcher configured: run here under the
/// existing local heavy admission. no project default picks a kind or a
/// machine on the caller's behalf.
fn run_local(request: &ExecRequest) -> Result<i32> {
    if let Some(cwd) = &request.cwd {
        std::env::set_current_dir(cwd).with_context(|| format!("enter --cwd {}", cwd.display()))?;
    }
    let duration = |key: &str| request.params.get(key).map(|ms| format!("{ms}ms"));
    crate::commands::window::run(crate::commands::window::WindowRequest::Run {
        kind: crate::windows::WindowKind::Heavy,
        local: true,
        cores: request.cores.unwrap_or(0),
        narrow: false,
        no_cpu_pause: false,
        independent: false,
        service: false,
        wait: false,
        timeout: duration("admission_timeout_ms").or_else(|| {
            if request.local_command_timeout.is_none() {
                request.timeout.clone()
            } else {
                None
            }
        }),
        max: duration("max_ms").or_else(|| request.local_command_timeout.clone()),
        min_idle: None,
        max_gpu_busy: None,
        terms: Default::default(),
        command: request.command.clone(),
    })
}

/// takes the builder workspace lease (a shared flock on the `ws-<name>.lock`
/// the builders' idle prune and workspace acquisition try to take exclusively)
/// and execs the command with it inherited, so it lasts as long as any
/// descendant. a workspace removed while the lease was awaited refuses the
/// command before it starts.
const WORKSPACE_LEASE_PERL: &str = r#"$^F = 255;
my ($name, $cwd, @command) = @ARGV;
open(my $lease, ">>", "$ENV{HOME}/builders/locks/ws-$name.lock") or die "workspace lease: $!\n";
flock($lease, 1) or die "workspace lease: $!\n";
chdir($cwd) or do { print STDERR "builder workspace $name is gone; command not started\n"; exit 75 };
exec @command or die "workspace lease exec: $!\n";"#;

/// how long past the caller's deadline the peer lets a command run before
/// its own alarm ends it.
const PEER_DEADLINE_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// `<name>` of a cwd at or below `.../builders/ws/<name>`.
fn builder_workspace_name(cwd: &std::path::Path) -> Option<String> {
    let parts: Vec<_> = cwd.components().map(|part| part.as_os_str()).collect();
    parts
        .windows(3)
        .find(|window| window[0] == "builders" && window[1] == "ws")
        .map(|window| window[2].to_string_lossy().into_owned())
}

/// admission timeout forwarded to the peer's `tm window run`. for quiet jobs
/// bounded by `--max`, reserve that execution budget out of the caller's
/// deadline so a late admission does not get killed mid-measurement.
fn peer_window_admission_timeout(
    window: crate::windows::WindowKind,
    timeout: Option<std::time::Duration>,
    max_ms: Option<u64>,
    raw_timeout: Option<&str>,
) -> Option<String> {
    let raw = raw_timeout?;
    if window == crate::windows::WindowKind::Quiet
        && let (Some(total), Some(max_ms)) = (timeout, max_ms)
    {
        let total_ms = u64::try_from(total.as_millis()).unwrap_or(u64::MAX);
        if total_ms > max_ms {
            return Some(format!("{}s", (total_ms - max_ms).div_ceil(1000)));
        }
    }
    Some(raw.to_string())
}

/// what a peer's reported window counts say will delay a new request in
/// `window`, or `None` when admission looks clear.
fn window_contention(
    window: crate::windows::WindowKind,
    narrow: bool,
    quiet_admits_narrow: bool,
    summary: &crate::machine::WindowSummary,
) -> Option<String> {
    let mut parts = Vec::new();
    if summary.quiet && !(narrow && quiet_admits_narrow) {
        parts.push("a quiet window held".to_string());
    }
    // a waiting quiet request only holds heavy work back while it is first in line.
    if !narrow
        && summary.quiet_waiting
        && (window == crate::windows::WindowKind::Quiet
            || summary.quiet_blocks_heavy != Some(false))
    {
        parts.push("a quiet request waiting".to_string());
    }
    match window {
        crate::windows::WindowKind::Quiet => {
            if summary.heavy_held > 0 {
                parts.push(format!(
                    "{} heavy window(s) held to drain",
                    summary.heavy_held
                ));
            }
        }
        crate::windows::WindowKind::Heavy if !narrow => {
            if summary.heavy_waiting > 0 {
                parts.push(format!(
                    "{} heavy request(s) waiting",
                    summary.heavy_waiting
                ));
            }
            if summary
                .heavy_slots
                .is_some_and(|slots| summary.heavy_held >= slots)
            {
                parts.push(format!("all {} heavy slots held", summary.heavy_held));
            }
        }
        crate::windows::WindowKind::Heavy => {}
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// the explicit peer route, unchanged: a terminal spawn on the target
/// machine, caller cwd mapped onto its checkout of this project, piped
/// stdin staged for the command, output streamed back.
fn run_peer(request: &ExecRequest, machine: String, pool: Option<&str>) -> Result<i32> {
    use crate::windows::WindowKind;
    let wait = match request.params.get("wait").map(String::as_str) {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => bail!("peer execution parameter wait must be true or false"),
    };
    // the caller names the phase its command is: setup declares narrow, a heavy
    // grant that shares its slot. it still waits for an earlier quiet request
    // unless the machine sets quiet_admits_narrow.
    let declared = match request.params.get("window").map(String::as_str) {
        None => None,
        Some("narrow") => Some((WindowKind::Heavy, true)),
        Some("heavy") => Some((WindowKind::Heavy, false)),
        Some("quiet") => Some((WindowKind::Quiet, false)),
        Some(other) => {
            bail!("peer execution parameter window must be narrow, heavy or quiet, not {other}")
        }
    };
    let max_ms = request
        .params
        .get("max_ms")
        .map(|value| {
            value
                .parse::<u64>()
                .ok()
                .filter(|ms| *ms > 0)
                .with_context(|| {
                    format!(
                        "peer execution parameter max_ms must be a positive integer, not {value}"
                    )
                })
        })
        .transpose()?;
    let local_cwd = std::env::current_dir()?;
    let timeout = request
        .timeout
        .as_deref()
        .map(crate::timeutil::parse_duration_ms)
        .transpose()?
        .map(std::time::Duration::from_millis);
    // every step before the spawn call shares the budget the spawn gives its
    // own prelaunch reads: a stalled coordinator read refuses with the
    // no-launch exit instead of outliving the caller's wait.
    let started = std::time::Instant::now();
    let prelaunch = timeout
        .unwrap_or(crate::commands::spawn::DEFAULT_EXEC_TIMEOUT)
        .min(std::time::Duration::from_secs(
            crate::execution_receipt::settings()?.acknowledgement_secs,
        ));
    let remaining = |phase: &str| -> Result<std::time::Duration> {
        let left = prelaunch.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err(crate::commands::spawn::no_launch_submitted_error(
                anyhow::anyhow!("{phase} did not finish within {prelaunch:?}; no launch submitted"),
            ));
        }
        Ok(left)
    };

    // an implicit exec cwd travels as the caller cwd: the target maps it
    // onto its own checkout of the same project by identity, or onto its
    // home when the caller cwd is outside a project. an explicit --cwd
    // names a peer path and stays exact — a missing one fails loudly on
    // the target.
    let cwd_implicit = request.cwd.is_none();
    let exec_explicit_cwd = !cwd_implicit;
    let mapped_cwd = request.cwd.clone().unwrap_or(local_cwd);

    let engine = crate::config_engine::runtime_global_engine()?;
    let command = &request.command;
    let script = match command.as_slice() {
        [script] => script.clone(),
        words => crate::commands::spawn::shell_words(words),
    };
    let explicit_profile = request.params.get("profile");
    let profile_records_screen = |name: &String| {
        engine
            .windows
            .profiles
            .get(name)
            .is_some_and(|profile| crate::windows::claims_screen_recording(&profile.scopes))
    };
    let needs_agent_screen_recording = tm_policy::needs_agent_screen_recording(&script);
    let target = if needs_agent_screen_recording
        || explicit_profile.is_some_and(profile_records_screen)
        || engine
            .machines
            .values()
            .chain(engine.machine_pools.values())
            .any(|entry| {
                entry.exec_window.is_some()
                    || entry.exec_profile.is_some()
                    || entry.quiet_lending.is_some()
            }) {
        let budget = remaining("exec window policy lookup")?;
        let machine_id =
            crate::commands::federated::resolve_machine_id_for_spawn(&machine, Some(budget))
                .and_then(|id| {
                    id.with_context(|| {
                        format!("cannot resolve machine `{machine}` for exec window policy")
                    })
                })
                .map_err(crate::commands::spawn::no_launch_submitted_error)?;
        let budget = remaining("exec window policy lookup")?;
        let client = crate::commands::federated::DaemonClient::load_fleet_for_spawn(Some(budget))
            .map_err(crate::commands::spawn::no_launch_submitted_error)?;
        let budget = remaining("exec window policy lookup")?;
        let machines = crate::commands::list::known_machines_for_spawn(&client, Some(budget))
            .map_err(crate::commands::spawn::no_launch_submitted_error)?;
        Some(
            machines
                .into_iter()
                .find(|target| target.machine_id == machine_id)
                .with_context(|| format!("no machine policy identity for `{machine}`"))?,
        )
    } else {
        None
    };
    let policy = target
        .as_ref()
        .map(|target| engine.machine_policy(&target.machine_id, &target.label));
    let reported_load = target.as_ref().and_then(|target| target.load.as_ref());
    let reported_windows = reported_load.and_then(|load| load.windows);
    let exec_lent = policy
        .as_ref()
        .is_some_and(|policy| policy.quiet_lending.is_some())
        && reported_load
            .and_then(|load| load.sampled_at_ms)
            .is_some_and(|at| {
                crate::events::now_ms().saturating_sub(at) <= crate::placement::MAX_LOAD_AGE_MS
            })
        && reported_windows.is_some_and(|windows| windows.quiet_lend_max_ms.is_some());
    let default_window = if exec_lent {
        Some(WindowKind::Heavy)
    } else {
        policy.as_ref().and_then(|policy| policy.exec_window)
    };
    // builder scripts which take their own window keep its resource terms.
    let explicit_window = (command
        .first()
        .and_then(|word| std::path::Path::new(word).file_name())
        .is_some_and(|name| name == "tm")
        && (command.get(1).is_some_and(|word| word == "window")
            || crate::windows::argv_window_kind(&command.join(" ")).is_some()))
        || command.iter().any(|word| {
            word.contains("tm window run")
                || word.contains("tm' 'window' 'run'")
                || word.contains("tm exec --local")
                || word.contains("tm run --window")
                || word.contains("tm run --here")
                || word.contains("'tm' 'run' '--window'")
                || word.contains("'tm' 'run' '--here'")
        });
    let prepare = request.params.get("prepare");
    let exec_profile = if explicit_window {
        explicit_profile
    } else {
        explicit_profile.or_else(|| policy.as_ref()?.exec_profile.as_ref())
    };
    let profile = exec_profile
        .map(|name| {
            engine
                .windows
                .profiles
                .get(name)
                .with_context(|| format!("no windows.profiles.{name} in configuration"))
        })
        .transpose()?;
    if (needs_agent_screen_recording || exec_profile.is_some_and(profile_records_screen))
        && let Some(reason) = crate::windows::screen_recording_refusal(
            reported_load.and_then(|load| load.agent_screen_recording),
        )
    {
        return Err(crate::commands::spawn::no_launch_submitted_error(
            anyhow::anyhow!("{machine}: {reason}"),
        ));
    }
    let declared = declared.or_else(|| {
        let profile = profile?;
        let kind = profile
            .window
            .or(profile.narrow.then_some(WindowKind::Heavy))?;
        Some((kind, kind == WindowKind::Heavy && profile.narrow))
    });
    let (exec_window, exec_narrow) = if let Some((kind, narrow)) = declared {
        (Some(kind), narrow)
    } else if let Some(window) = default_window.filter(|_| !explicit_window) {
        match tm_policy::window_command_placement(&script)? {
            tm_policy::WindowCommandPlacement::Exempt
                if explicit_profile.is_none() && prepare.is_none() =>
            {
                (None, false)
            }
            tm_policy::WindowCommandPlacement::Narrow => (Some(WindowKind::Heavy), true),
            _ => (Some(window), false),
        }
    } else if exec_profile.is_some() || prepare.is_some() {
        (Some(WindowKind::Heavy), false)
    } else {
        (None, false)
    };
    if max_ms.is_some() && exec_window.is_none() {
        bail!(
            "peer execution parameter max_ms bounds an admitted window; {machine} runs this command in none, so declare window=heavy, narrow or quiet"
        );
    }
    if exec_window == Some(WindowKind::Quiet)
        && let Some(requested_ms) = max_ms
    {
        let profile_limit = profile.and_then(|p| p.max_ms).map(|ms| ms.get());
        let host_limit = profile_limit.or_else(|| policy.as_ref().and_then(|p| p.quiet_max_ms));
        if let Some(limit_ms) =
            crate::windows::exclusive_limit(host_limit, engine.windows.quiet_max_ms)
            && requested_ms > limit_ms
        {
            let hint = if policy.as_ref().and_then(|p| p.pool.as_deref()) == Some("profiling") {
                ""
            } else {
                " (use --pool profiling for longer quiet leases)"
            };
            bail!(
                "quiet window lease must be positive and at most {}s on {machine}{hint}",
                limit_ms as f64 / 1000.0
            );
        }
    }
    if request.params.contains_key("wait") && exec_window != Some(WindowKind::Heavy) {
        bail!(
            "peer execution parameter wait requires an implicit heavy window; command not started"
        );
    }
    if request.cores.is_some() && exec_window.is_none() {
        bail!("--cores needs an admitted window; declare window=heavy or window=narrow");
    }
    let mut exec_command = vec!["/bin/sh".to_string(), "-c".to_string(), script];
    // piped caller input is the command's stdin: capture it now so it rides
    // the spawn to the target as `stdin_b64`, where the launcher stages it
    // for the shell to redirect fd 0 from. a terminal caller keeps the
    // interactive pty unchanged.
    let terminal_caller = std::io::stdin().is_terminal();
    let exec_stdin = if terminal_caller {
        None
    } else {
        crate::commands::spawn::capture_exec_stdin(
            timeout
                .unwrap_or(crate::commands::spawn::DEFAULT_EXEC_TIMEOUT)
                .saturating_sub(started.elapsed()),
            request.wait_stdin,
        )?
    };
    // the exec session owns a pty, so without this a prompt read on an
    // open-but-empty terminal blocks until the command deadline even when
    // the caller launched with stdin closed. with no terminal to interact
    // on and no input captured, run the shell with stdin already at eof:
    // reads see empty input at once and fd 0 is not a terminal.
    if !terminal_caller
        && exec_stdin.is_none()
        && let Some(script) = exec_command.get_mut(2)
    {
        script.insert_str(0, "exec </dev/null; ");
    }

    // the peer shell is the only carrier: a spawn request has no env for plain commands.
    if let Some(script) = exec_command.get_mut(2) {
        let mut exports = format!(
            "export {NAMED_MACHINE_ENV}='{}'; ",
            machine.replace('\'', "'\\''")
        );
        if let Some(pool) = pool {
            exports.push_str(&format!(
                "export {POOL_ENV}='{}'; ",
                pool.replace('\'', "'\\''")
            ));
        }
        script.insert_str(0, &exports);
    }

    if let Some(window) = exec_window {
        let kind = if exec_narrow {
            "narrow"
        } else {
            window.as_str()
        };
        let mut admitted = vec![
            "exec".into(),
            "tm".into(),
            "run".into(),
            "--here".into(),
            "--window".into(),
            kind.into(),
        ];
        if let Some(cores) = request.cores {
            admitted.extend(["--cores".into(), cores.to_string()]);
        }
        if let Some(prepare) = prepare {
            admitted.extend(["--prepare".into(), prepare.clone()]);
        }
        // heavy refuses at once without --wait; quiet always queues.
        if window == WindowKind::Heavy && wait {
            admitted.push("--wait".into());
        }
        // the gate prints its own wait reason once the shell starts; the
        // peer's reported counts let the caller see the contention first.
        let implicit_wait = window == WindowKind::Quiet
            || (window == WindowKind::Heavy && wait && !request.params.contains_key("wait"));
        if implicit_wait
            && let Some(summary) = reported_windows
            && let Some(contention) = window_contention(
                window,
                exec_narrow,
                policy
                    .as_ref()
                    .is_some_and(|policy| policy.quiet_admits_narrow),
                &summary,
            )
        {
            eprintln!(
                "[tm exec] {machine} reports {contention}; this {} window request waits behind it and stays pinned to {machine}{}",
                if exec_narrow {
                    "narrow"
                } else {
                    window.as_str()
                },
                if window == WindowKind::Heavy {
                    "; stop and rerun with --param wait=false to refuse immediately, or route to another host"
                } else {
                    "; stop to route to another host"
                },
            );
        }
        if let Some(profile) = exec_profile {
            admitted.extend(["--param".into(), format!("profile={profile}")]);
        }
        // --timeout opts heavy windows into waiting even without --wait.
        if (window == WindowKind::Quiet || wait)
            && let Some(admission_timeout) =
                peer_window_admission_timeout(window, timeout, max_ms, request.timeout.as_deref())
        {
            admitted.extend(["--wait-timeout".into(), admission_timeout]);
        }
        if let Some(max_ms) = max_ms {
            admitted.extend(["--max".into(), format!("{max_ms}ms")]);
        }
        admitted.push("--".into());
        admitted.extend(exec_command);
        exec_command = vec![
            "/bin/sh".into(),
            "-c".into(),
            crate::commands::spawn::shell_words(&admitted),
        ];
    }

    // a command run inside a builder workspace holds the same shared lease a
    // builder job holds, so the idle prune (which only removes a workspace
    // whose lock it can take) cannot delete the checkout under it.
    // both wrappers re-run the script in the shell the caller named: a `bash -c`
    // script under /bin/sh (dash on linux builders) failed cargo-remote's setup.
    let shell = exec_command[0].clone();
    if exec_explicit_cwd
        && let Some(name) = builder_workspace_name(&mapped_cwd)
        && let Some(script) = exec_command.get_mut(2)
    {
        *script = crate::commands::spawn::shell_words(&[
            "exec".to_string(),
            "perl".to_string(),
            "-e".to_string(),
            WORKSPACE_LEASE_PERL.to_string(),
            name,
            mapped_cwd.display().to_string(),
            shell.clone(),
            "-c".to_string(),
            script.clone(),
        ]);
    }

    // the caller stops the command at its deadline only while the caller
    // lives; one killed first (its own wait expired, its session ended) left
    // a hung command on the peer for days. the peer enforces the deadline
    // too: the alarm survives exec, ends the shell, and the session's process
    // group ends with it. the grace keeps a late acknowledgement's output
    // readable before the alarm fires.
    if let Some(script) = exec_command.get_mut(2) {
        let deadline =
            timeout.unwrap_or(crate::commands::spawn::DEFAULT_EXEC_TIMEOUT) + PEER_DEADLINE_GRACE;
        *script = crate::commands::spawn::shell_words(&[
            "exec".to_string(),
            "perl".to_string(),
            "-e".to_string(),
            r#"alarm shift; exec @ARGV or die "peer deadline exec: $!\n";"#.to_string(),
            deadline.as_secs().max(1).to_string(),
            shell,
            "-c".to_string(),
            script.clone(),
        ]);
    }

    if !terminal_caller && let Some(script) = exec_command.get_mut(2) {
        *script = format!(
            "test \"$TM_EXEC_SPLIT_ACTIVE\" = 1 || {{ printf '%s\\n' 'peer needs command stream capture support' >&2; exit 69; }}; {script}"
        );
    }
    let mut execution_env = BTreeMap::from([(
        crate::session::ROSTER_HIDDEN_ENV.to_string(),
        "1".to_string(),
    )]);
    if !terminal_caller {
        execution_env.insert(crate::child_startup::SPLIT_OUTPUT_ENV.into(), "1".into());
    }
    if exec_window.is_some()
        && (exec_narrow
            || prepare.is_some()
            || profile.is_some_and(|profile| profile.prepare.is_some()))
    {
        execution_env.insert(NARROW_START_ENV.into(), "1".into());
    }
    let spawn = crate::commands::spawn::SpawnRequest {
        launch: crate::commands::spawn::LaunchSpec {
            permissions: request.permissions.clone(),
            artifact_overrides: crate::config::ArtifactConfigOverrides::default(),
            in_place: true,
            ..Default::default()
        },
        finish_notice_muted: false,
        spawner_id: None,
        cwd: Some(mapped_cwd),
        target_cwd: None,
        cwd_implicit,
        exec_explicit_cwd,
        machine: Some(target.map_or(machine, |target| target.machine_id)),
        here: false,
        parent_id: None,
        adopt_session_id: None,
        kept_brief: None,
        command: exec_command,
        inline_mode: Some(crate::config_engine::RunnerMode::Terminal),
        inline_capture_provider_raw: Some(false),
        sidecars_off: true,
        throttle_interval_ms: None,
        lifecycle_managed: false,
        dry_run: false,
        json: false,
        quiet: true,
        // a remote shell job stays off the phone's session list
        env: execution_env,
        stdin_b64: exec_stdin.map(|bytes| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(bytes)
        }),
        pty_raw_output: false,
        idle: false,
        tier_via_named_agent: false,
        wait: true,
        wait_timeout: timeout.map(|limit| limit.saturating_sub(started.elapsed())),
        launch_account: None,
        privilege_origin: None,
        launch_token: None,
    };
    crate::commands::spawn::run_peer_exec(spawn)
}

fn run_local_pooled(request: &ExecRequest, label: &str, pool: &str) -> Result<i32> {
    use crate::windows::WindowKind;
    let cwd = absolute_cwd(request)?;
    anyhow::ensure!(
        cwd.is_dir(),
        "exec working directory {} does not exist",
        cwd.display()
    );
    let wait = match request.params.get("wait").map(String::as_str) {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => bail!("peer execution parameter wait must be true or false"),
    };
    let declared = match request.params.get("window").map(String::as_str) {
        None => None,
        Some("narrow") => Some((WindowKind::Heavy, true)),
        Some("heavy") => Some((WindowKind::Heavy, false)),
        Some("quiet") => Some((WindowKind::Quiet, false)),
        Some(other) => {
            bail!("peer execution parameter window must be narrow, heavy or quiet, not {other}")
        }
    };
    let profile_name = request.params.get("profile");
    let prepare = request.params.get("prepare");
    let max_ms = request
        .params
        .get("max_ms")
        .map(|value| {
            value
                .parse::<u64>()
                .ok()
                .filter(|ms| *ms > 0)
                .with_context(|| {
                    format!(
                        "peer execution parameter max_ms must be a positive integer, not {value}"
                    )
                })
        })
        .transpose()?;
    let (window, narrow) = if let Some((kind, narrow)) = declared {
        (kind, narrow)
    } else if let Some(name) = profile_name {
        let profile = crate::commands::window::configured_profile(name)?;
        let kind = profile.window.unwrap_or(WindowKind::Heavy);
        (kind, kind == WindowKind::Heavy && profile.narrow)
    } else {
        (WindowKind::Heavy, false)
    };
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    let kind = if narrow { "narrow" } else { window.as_str() };
    cmd.args(["run", "--here", "--window", kind])
        .current_dir(&cwd)
        .env(NAMED_MACHINE_ENV, label)
        .env(POOL_ENV, pool);
    if let Some(cores) = request.cores {
        cmd.args(["--cores", &cores.to_string()]);
    }
    if window == WindowKind::Heavy && wait {
        cmd.arg("--wait");
    }
    if (window == WindowKind::Quiet || wait)
        && let Some(timeout) = &request.timeout
    {
        cmd.args(["--wait-timeout", timeout]);
    }
    if let Some(max_ms) = max_ms {
        cmd.args(["--max", &format!("{max_ms}ms")]);
    }
    if let Some(profile) = profile_name {
        cmd.args(["--param", &format!("profile={profile}")]);
    }
    if let Some(prepare) = prepare {
        cmd.args(["--prepare", prepare]);
    }
    cmd.arg("--").args(&request.command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = cmd.exec();
        Err(error).context("exec local pooled window")
    }
    #[cfg(not(unix))]
    {
        let status = cmd.status().context("run local pooled window")?;
        Ok(status.code().unwrap_or(1))
    }
}

fn run_pooled(request: &ExecRequest, pool: &str) -> Result<i32> {
    use crate::windows::WindowKind;
    if request.params.keys().any(|key| {
        !["wait", "window", "max_ms", "profile", "prepare", "min_os"].contains(&key.as_str())
    }) {
        bail!(
            "only wait, window, max_ms, profile, prepare and min_os are accepted for a pooled job; use --kind for project parameters"
        );
    }
    let wait = match request.params.get("wait").map(String::as_str) {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => bail!("peer execution parameter wait must be true or false"),
    };
    let profile = request
        .params
        .get("profile")
        .map(|name| crate::commands::window::configured_profile(name))
        .transpose()?;
    let window = match request.params.get("window").map(String::as_str) {
        Some("quiet") => WindowKind::Quiet,
        Some("heavy") | Some("narrow") => WindowKind::Heavy,
        Some(other) => {
            bail!("peer execution parameter window must be narrow, heavy or quiet, not {other}")
        }
        None => profile
            .as_ref()
            .and_then(|profile| profile.window)
            .unwrap_or(WindowKind::Heavy),
    };
    let max_ms = request
        .params
        .get("max_ms")
        .map(|value| {
            value
                .parse::<u64>()
                .ok()
                .filter(|ms| *ms > 0)
                .with_context(|| {
                    format!(
                        "peer execution parameter max_ms must be a positive integer, not {value}"
                    )
                })
        })
        .transpose()?;
    let timeout = request
        .timeout
        .as_deref()
        .map(crate::timeutil::parse_duration_ms)
        .transpose()?
        .map(std::time::Duration::from_millis);
    let deadline = if window == WindowKind::Quiet || wait {
        Some(
            std::time::Instant::now()
                + timeout.unwrap_or(crate::commands::spawn::DEFAULT_EXEC_TIMEOUT),
        )
    } else {
        None
    };
    let min_os = request.params.get("min_os").cloned();
    if let Some(min_os) = min_os.as_deref() {
        anyhow::ensure!(
            crate::machine::parse_os_version(min_os).is_some(),
            "peer execution parameter min_os must be a numeric version such as 27.0, not {min_os}"
        );
    }
    let need = crate::commands::window::PlaceNeed {
        cores: f64::from(request.cores.unwrap_or(0)),
        max_ms,
        quiet_profile_max_ms: profile
            .as_ref()
            .and_then(|profile| profile.max_ms)
            .map(|ms| ms.get()),
        min_os,
        pooled: true,
        needs_agent_screen_recording: profile
            .as_ref()
            .is_some_and(|profile| crate::windows::claims_screen_recording(&profile.scopes))
            || tm_policy::needs_agent_screen_recording(&crate::commands::spawn::shell_words(
                &request.command,
            )),
        narrow: request.params.get("window").map(String::as_str) == Some("narrow"),
        ..Default::default()
    };
    let selected = crate::commands::window::select_pool_machine(pool, window, need, deadline)?;
    crate::tm_eprintln!(
        "[tm exec] pool {pool} selected {} ({})",
        selected.label,
        selected.reason
    );
    if selected.local {
        return run_local_pooled(request, &selected.label, pool);
    }
    match run_peer(request, selected.label, Some(pool)) {
        Err(error)
            if error
                .downcast_ref::<crate::commands::spawn::NoLaunchSubmitted>()
                .is_some() =>
        {
            crate::tm_eprintln!("{error:#}");
            Ok(crate::commands::spawn::EXIT_LAUNCH_NOT_STARTED)
        }
        other => other,
    }
}

pub fn run(request: ExecRequest) -> Result<i32> {
    if request.command.is_empty() {
        bail!("tm run job options need a command after --");
    }
    if request.local && (request.machine.is_some() || request.pool.is_some()) {
        bail!("tm run takes one target: --here, --pool, or --machine");
    }
    if request.machine.is_some() && request.pool.is_some() {
        bail!("tm run takes one target: --pool or --machine");
    }
    if let Some(pool) = request.pool.clone()
        && request.kind.is_none()
    {
        return run_pooled(&request, &pool);
    }
    // a job kind is a dispatched job even when it also pins a machine: the
    // dispatcher decides what the pin means for that kind.
    let automatic = request.kind.is_some() || request.machine.is_none() || request.local;
    if !automatic {
        if request
            .params
            .keys()
            .any(|key| !["wait", "window", "max_ms", "profile", "prepare"].contains(&key.as_str()))
        {
            bail!(
                "only wait, window, max_ms, profile and prepare are accepted for a direct peer job; use --kind for project parameters"
            );
        }
        let machine = request.machine.clone().expect("peer route has a machine");
        return match run_peer(&request, machine, None) {
            Err(error)
                if error
                    .downcast_ref::<crate::commands::spawn::NoLaunchSubmitted>()
                    .is_some() =>
            {
                crate::tm_eprintln!("{error:#}");
                Ok(crate::commands::spawn::EXIT_LAUNCH_NOT_STARTED)
            }
            other => other,
        };
    }
    match configured_dispatcher()? {
        Some(dispatcher) => run_dispatcher(&dispatcher, &request),
        None if request.kind.is_some() => bail!(
            "tm run --kind {} needs a configured execution dispatcher \
             (engine `execution.dispatcher`); none is configured, so the job was not run",
            request.kind.as_deref().unwrap_or_default()
        ),
        None if !request.params.is_empty() => bail!(
            "tm run --param needs a configured execution dispatcher (engine `execution.dispatcher`); none is configured, so the command was not run"
        ),
        None => run_local(&request),
    }
}
