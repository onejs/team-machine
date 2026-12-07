//! macOS charges a privacy (TCC) check to the caller's *responsible* process,
//! which a child inherits from its spawner. Once that process exits, macOS
//! charges the child to itself. Sessions used to inherit the daemon, so every
//! daemon roll moved each live session off the granted `.deploy/tm` identity
//! onto its harness binary (`claude`, `codex`), a path that changes with every
//! harness update: grants showed as approved in System Settings yet no longer
//! applied, and macOS asked again.
//!
//! A session wrapper owns responsibility for its tree for its entire lifetime.
//! Sessions granted `computer.use` use `.deploy/tm`; other sessions use the
//! separately signed `.deploy/tm-agent` with its own macOS grants. Harnesses
//! inherit that stable agent identity, so
//! updating a harness no longer creates another TCC client. The child still
//! checks live authority and disclaims if its responsible process is not the
//! agent identity and it has no computer-use grant.

#[cfg(target_os = "macos")]
use std::ffi::OsStr;
use std::ffi::OsString;

#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::Result;

#[cfg(target_os = "macos")]
const REEXEC_ENV: &str = "TM_TCC_RESPONSIBLE_PID";

#[cfg(target_os = "macos")]
pub(crate) fn is_responsibility_reexec() -> bool {
    std::env::var(REEXEC_ENV).ok() == Some(std::process::id().to_string())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn is_responsibility_reexec() -> bool {
    false
}

/// Whether this session may run agent processes under Team Machine's macOS
/// grants. A session that cannot be verified may not.
pub(crate) fn session_may_use_computer(session: &str, token: &str) -> bool {
    session_may_perform(session, token, crate::authorization::Action::ComputerUse)
}

pub(crate) fn session_may_perform(
    session: &str,
    token: &str,
    action: crate::authorization::Action,
) -> bool {
    let now_ms = crate::events::now_ms();
    let Ok(actor) = crate::authorization::verified_session_actor(session, token, now_ms) else {
        return false;
    };
    let Ok(record) = crate::session::load_record(&actor.id) else {
        return false;
    };
    actor_may_perform(
        &actor,
        action,
        crate::session::config_resolution_cwd(&record),
        &record.runner_options,
        &record.command,
        now_ms,
    )
}

// both pre-record wrapper selection and the verified child use this decision.
fn actor_may_perform(
    actor: &crate::authorization::Actor,
    action: crate::authorization::Action,
    config_cwd: &std::path::Path,
    options: &std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    command: &[String],
    now_ms: u64,
) -> bool {
    let machine =
        crate::authorization::Resource::machine(actor.machine_id.clone().unwrap_or_default());
    if !crate::authorization::authorize(actor, action, &machine, now_ms).allowed {
        return false;
    }
    let model = match options.get("model") {
        Some(crate::config_engine::OptionValue::String(model)) => Some(model.clone()),
        _ => crate::launch_plan::model_from_command(command),
    };
    let Ok(rules) = crate::policy::load_withheld_actions_for(config_cwd) else {
        return false;
    };
    // a misspelled action would withhold nothing, so it withholds everything
    if rules
        .iter()
        .flat_map(|rule| &rule.actions)
        .any(|action| action.parse::<crate::authorization::Action>().is_err())
    {
        return false;
    }
    !rules.iter().any(|rule| {
        rule.actions
            .iter()
            .any(|withheld| withheld == action.as_str())
            && model.as_deref().is_some_and(|model| {
                regex::Regex::new(&rule.model_regex).is_ok_and(|regex| regex.is_match(model))
            })
    })
}

#[cfg(target_os = "macos")]
const AGENT_SIGN_IDENTIFIER: &str = "dev.team-machine.agent";

#[cfg(target_os = "macos")]
fn request_may_use_computer(request: &crate::cli::RunRequest) -> Result<bool> {
    use crate::authorization::{Action, Actor, ActorGrant, ActorKind};

    let cwd = request.cwd.clone().unwrap_or(std::env::current_dir()?);
    let config_cwd = request.config_cwd.as_deref().unwrap_or(&cwd);
    crate::diag::startup_path("responsibility_config", config_cwd);
    // an image that macOS still holds responsible for must re-execute, so its
    // snapshot dies with it: read only the authorization inputs, and leave the
    // requested revision to the final image, which loads the full snapshot.
    let snapshot = if responsible_pid(std::process::id()) != std::process::id() {
        crate::config_engine::startup_authorization_snapshot(config_cwd)?
    } else {
        match request.config_revision.as_deref() {
            Some(revision) => {
                crate::config_engine::runtime_snapshot_at_revision(config_cwd, revision)?
            }
            None => crate::config_engine::runtime_snapshot(config_cwd)?,
        }
    };
    let binding = crate::authorization::resolve_session_binding(
        &snapshot,
        request.agent.as_deref(),
        request.permissions.as_deref(),
    )?;
    let permissions =
        crate::commands::spawn::wrapper_model_permission_floor(&snapshot, &request.command, &cwd)?
            .and_then(|group| {
                crate::authorization::resolve_model_permission_floor(
                    &snapshot,
                    group,
                    &binding.permissions.value,
                    binding.agent.map(|agent| agent.scope),
                )
            })
            .unwrap_or(binding.permissions);
    let now_ms = crate::events::now_ms();
    let machine = crate::machine::Machine::load_or_init()?;
    let mut actor = Actor::unprivileged(ActorKind::AgentSession, "session-startup", now_ms);
    actor.machine_id = Some(machine.id().to_string());
    actor.grants = permissions
        .value
        .grants
        .iter()
        .map(|grant| ActorGrant {
            action: grant.action.clone(),
            scope: grant.scope.clone(),
        })
        .collect();
    let options: std::collections::BTreeMap<String, crate::config_engine::OptionValue> =
        match std::env::var("TM_RUNNER_OPTIONS") {
            Ok(raw) => serde_json::from_str(&raw)?,
            Err(std::env::VarError::NotPresent) => Default::default(),
            Err(error) => return Err(error.into()),
        };
    let command: Vec<String> = request
        .command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    Ok(actor_may_perform(
        &actor,
        Action::ComputerUse,
        config_cwd,
        &options,
        &command,
        now_ms,
    ))
}

/// whether this process's responsible executable is the stable agent sibling.
/// use the kernel path and signed identity rather than argv or an environment marker.
#[cfg(target_os = "macos")]
pub(crate) fn responsible_is_agent() -> bool {
    let Some(path) =
        crate::session_resources::process_exe_path(responsible_pid(std::process::id()))
    else {
        return false;
    };
    // current_exe preserves aliases such as /tmp while proc_pidpath names
    // /private/tmp. compare two kernel paths so a signed sibling still matches.
    let Ok(canonical_current) = std::fs::canonicalize(std::env::current_exe().unwrap_or_default())
    else {
        return false;
    };
    // the responsible process's path should match the tm-agent sibling of our
    // canonical exe location, not our current exe (which might be via a symlink).
    let expected_agent = canonical_current.with_file_name("tm-agent");
    if std::path::Path::new(&path) != expected_agent {
        return false;
    }
    std::process::Command::new("/usr/bin/codesign")
        .arg("--verify")
        .arg(format!("-R=identifier \"{AGENT_SIGN_IDENTIFIER}\""))
        .arg(path)
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn responsible_is_agent() -> bool {
    false
}

/// Make this process responsible for itself, re-executing it in place with the
/// same pid, arguments, and environment when its spawner still is.
#[cfg(target_os = "macos")]
pub(crate) fn own_responsibility(request: &crate::cli::RunRequest) -> Result<()> {
    let pid = std::process::id();
    let responsible = responsible_pid(pid);
    // reading config charges the volume access to the responsible process.
    // while a spawner is responsible (or has exited, so macOS charges this
    // image's own ungranted executable) the read fails on external volumes, as
    // when a daemon roll lands mid-launch. become the data identity first and
    // read config only as that.
    if responsible != pid {
        let executable = std::env::current_exe()?.canonicalize()?;
        if executable.file_name() == Some(OsStr::new("tm-agent")) && running_data_identity() {
            return own_executable_responsibility(pid, responsible, &executable, &executable);
        }
        return own_daemon_responsibility();
    }
    // the previous stage already read config and chose this image. reading it
    // again here charges the volume to this image, which is the computer-use
    // executable and has no grant on external volumes, so the second read
    // fails with EPERM and the launch dies after the first stage succeeded.
    if is_responsibility_reexec() {
        return Ok(());
    }
    // current_exe keeps the invoked path, so `tm` reached through the
    // ~/.local/bin symlink would look for a sibling tm-agent there.
    let executable = std::env::current_exe()?.canonicalize()?;
    crate::diag::startup_path("responsibility_executable", &executable);
    let target = if request_may_use_computer(request)? {
        if executable.file_name() == Some(OsStr::new("tm-agent")) {
            executable.with_file_name("tm")
        } else {
            executable.clone()
        }
    } else {
        crate::commands::daemon::prepare_release_agent(&executable)?;
        executable.with_file_name("tm-agent")
    };
    own_executable_responsibility(pid, responsible, &executable, &target)
}

#[cfg(target_os = "macos")]
fn running_data_identity() -> bool {
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::string::{CFString, CFStringRef};

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecCodeCopySelf(flags: u32, code: *mut CFTypeRef) -> i32;
        fn SecCodeCopyDesignatedRequirement(
            code: CFTypeRef,
            flags: u32,
            requirement: *mut CFTypeRef,
        ) -> i32;
        fn SecCodeCheckValidity(code: CFTypeRef, flags: u32, requirement: CFTypeRef) -> i32;
        fn SecRequirementCopyString(
            requirement: CFTypeRef,
            flags: u32,
            string: *mut CFStringRef,
        ) -> i32;
    }

    // safety: the security framework returns retained references on success.
    unsafe {
        let mut code = std::ptr::null();
        if SecCodeCopySelf(0, &mut code) != 0 {
            return false;
        }
        let code = CFType::wrap_under_create_rule(code);
        let mut requirement = std::ptr::null();
        if SecCodeCopyDesignatedRequirement(code.as_CFTypeRef(), 0, &mut requirement) != 0 {
            return false;
        }
        let requirement = CFType::wrap_under_create_rule(requirement);
        let mut text = std::ptr::null();
        if SecRequirementCopyString(requirement.as_CFTypeRef(), 0, &mut text) != 0 {
            return false;
        }
        let text = CFString::wrap_under_create_rule(text);
        // dynamic validation binds the signed requirement to this running image,
        // including when a daemon roll replaces the pathname.
        text == CFString::new(&format!("identifier \"{AGENT_SIGN_IDENTIFIER}\""))
            && SecCodeCheckValidity(code.as_CFTypeRef(), 0, requirement.as_CFTypeRef()) == 0
    }
}

/// `tm window run` starts its command as a child, so the command is charged to
/// whatever is responsible for the caller. a launchd agent that runs bun is
/// responsible for itself and has no grant on external volumes, so every build
/// it windows fails with EPERM on them. adopt the data identity unless the
/// caller already runs under `tm` or `tm-agent`; a build with no `tm-agent`
/// sibling (cargo target dirs) has no identity to adopt.
#[cfg(target_os = "macos")]
pub(crate) fn adopt_data_responsibility() -> Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    if !executable.with_file_name("tm-agent").exists() {
        return Ok(());
    }
    let granted = [
        executable.with_file_name("tm"),
        executable.with_file_name("tm-agent"),
    ];
    let responsible =
        crate::session_resources::process_exe_path(responsible_pid(std::process::id()));
    if responsible.is_some_and(|path| {
        granted
            .iter()
            .any(|granted| granted == std::path::Path::new(&path))
    }) {
        return Ok(());
    }
    own_daemon_responsibility()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn adopt_data_responsibility() -> Result<()> {
    Ok(())
}

/// daemon filesystem work uses the data identity.
#[cfg(target_os = "macos")]
pub(crate) fn own_daemon_responsibility() -> Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    crate::commands::daemon::prepare_release_agent(&executable)?;
    let target = executable.with_file_name("tm-agent");
    anyhow::ensure!(
        target.is_file(),
        "Team Machine is missing {}. Reinstall from https://teammachine.sh/install.sh or use the deployed checkout binary.",
        target.display()
    );
    let output = std::process::Command::new("/usr/bin/codesign")
        .arg("--verify")
        .arg(format!("-R=identifier \"{AGENT_SIGN_IDENTIFIER}\""))
        .arg(&target)
        .output()
        .context("verify daemon data executable")?;
    anyhow::ensure!(
        output.status.success(),
        "invalid daemon data executable {}: {}",
        target.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    crate::commands::daemon::verify_designated_requirement(&target, AGENT_SIGN_IDENTIFIER)?;
    let pid = std::process::id();
    own_executable_responsibility(pid, responsible_pid(pid), &executable, &target)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn own_daemon_responsibility() -> Result<()> {
    Ok(())
}

/// maintenance and peer updates replace the cli image and its agent sibling.
/// the daemon's data identity must not change which artifact is promoted.
pub(crate) fn cli_executable() -> Result<std::path::PathBuf> {
    let executable = std::env::current_exe()?.canonicalize()?;
    #[cfg(target_os = "macos")]
    if executable.file_name() == Some(OsStr::new("tm-agent")) {
        return Ok(executable.with_file_name("tm"));
    }
    Ok(executable)
}

#[cfg(target_os = "macos")]
fn own_executable_responsibility(
    pid: u32,
    responsible: u32,
    executable: &std::path::Path,
    target: &std::path::Path,
) -> Result<()> {
    if responsible == pid && executable == target {
        return Ok(());
    }
    // the marker names this pid, so a descendant that inherits it never
    // mistakes itself for the re-executed image.
    if executable == target && std::env::var(REEXEC_ENV).ok() == Some(pid.to_string()) {
        anyhow::bail!("macOS kept {responsible} responsible for {pid} after it disclaimed");
    }
    // report a missing deployed sibling before entering the exec syscall.
    std::fs::metadata(target)
        .with_context(|| format!("open responsibility executable {}", target.display()))?;
    let argv: Vec<OsString> = std::env::args_os().collect();
    let env = std::env::vars_os()
        .filter(|(key, _)| key != REEXEC_ENV)
        .chain([(REEXEC_ENV.into(), pid.to_string().into())]);
    let exec = DisclaimedExec::new(target.as_os_str(), &argv, env)?;
    Err(anyhow::Error::new(exec.exec()).context(format!(
        "execute responsibility executable {}",
        target.display()
    )))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn own_responsibility(_request: &crate::cli::RunRequest) -> Result<()> {
    Ok(())
}

/// Replace this process with `argv`, responsible for itself rather than for
/// whatever spawned it. Returns only on failure.
#[cfg(target_os = "macos")]
pub(crate) fn exec_disclaimed(argv: &[OsString]) -> anyhow::Error {
    match DisclaimedExec::new(&argv[0], argv, std::env::vars_os()) {
        Ok(exec) => anyhow::Error::new(exec.exec()).context(format!(
            "execute {} responsible for itself",
            argv[0].display()
        )),
        Err(error) => error,
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn exec_disclaimed(argv: &[OsString]) -> anyhow::Error {
    use std::os::unix::process::CommandExt;

    let error = std::process::Command::new(&argv[0]).args(&argv[1..]).exec();
    anyhow::Error::new(error).context(format!("execute {}", argv[0].display()))
}

/// Make `command` start responsible for itself. Everything is prepared here,
/// so the forked child only makes the exec system call.
#[cfg(target_os = "macos")]
pub(crate) fn disclaim_on_exec(command: &mut std::process::Command) -> Result<()> {
    use std::os::unix::process::CommandExt;

    let mut env: std::collections::BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => env.insert(key.into(), value.into()),
            None => env.remove(key),
        };
    }
    let argv: Vec<OsString> = std::iter::once(command.get_program().to_os_string())
        .chain(command.get_args().map(OsStr::to_os_string))
        .collect();
    let exec = DisclaimedExec::new(command.get_program(), &argv, env.into_iter())?;
    // SAFETY: the hook only calls posix_spawn on memory prepared before fork.
    unsafe {
        command.pre_exec(move || Err(exec.exec()));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn disclaim_on_exec(_command: &mut std::process::Command) -> Result<()> {
    Ok(())
}

/// An exec in place (`POSIX_SPAWN_SETEXEC`) that disclaims responsibility,
/// with every string and attribute allocated up front.
#[cfg(target_os = "macos")]
struct DisclaimedExec {
    program: std::ffi::CString,
    _strings: Vec<std::ffi::CString>,
    argv: Vec<*mut libc::c_char>,
    env: Vec<*mut libc::c_char>,
    attrs: libc::posix_spawnattr_t,
}

// SAFETY: the pointers refer to strings this value owns and never mutates.
#[cfg(target_os = "macos")]
unsafe impl Send for DisclaimedExec {}
#[cfg(target_os = "macos")]
unsafe impl Sync for DisclaimedExec {}

#[cfg(target_os = "macos")]
impl DisclaimedExec {
    fn new(
        program: &OsStr,
        argv: &[OsString],
        env: impl Iterator<Item = (OsString, OsString)>,
    ) -> Result<Self> {
        use std::ffi::CString;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        unsafe extern "C" {
            fn responsibility_spawnattrs_setdisclaim(
                attrs: *mut libc::posix_spawnattr_t,
                disclaim: libc::c_int,
            ) -> libc::c_int;
        }

        let env: Vec<(OsString, OsString)> = env.collect();
        // posix_spawn takes a path, so search PATH as execvp would, here
        // rather than in a forked child.
        let path = env
            .iter()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| value.clone());
        let program = if program.as_bytes().contains(&b'/') {
            program.to_os_string()
        } else {
            std::env::split_paths(path.as_deref().unwrap_or(OsStr::new("/usr/bin:/bin")))
                .map(|dir| dir.join(program))
                .find(|candidate| {
                    std::fs::metadata(candidate).is_ok_and(|meta| {
                        meta.is_file()
                            && std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111
                                != 0
                    })
                })
                .map(std::path::PathBuf::into_os_string)
                .ok_or_else(|| anyhow::anyhow!("{} not found on PATH", program.display()))?
        };
        let program = CString::new(program.into_vec())?;
        let argv: Vec<CString> = argv
            .iter()
            .map(|arg| CString::new(arg.as_bytes()))
            .collect::<Result<_, _>>()?;
        let env: Vec<CString> = env
            .into_iter()
            .map(|(key, value)| {
                let mut entry = key.into_vec();
                entry.push(b'=');
                entry.extend(value.into_vec());
                CString::new(entry)
            })
            .collect::<Result<_, _>>()?;
        let pointers = |strings: &[CString]| -> Vec<*mut libc::c_char> {
            strings
                .iter()
                .map(|string| string.as_ptr().cast_mut())
                .chain(std::iter::once(std::ptr::null_mut()))
                .collect()
        };
        let (argv_pointers, env_pointers) = (pointers(&argv), pointers(&env));
        let mut attrs: libc::posix_spawnattr_t = std::ptr::null_mut();
        let check = |error: libc::c_int| match error {
            0 => Ok(()),
            error => Err(std::io::Error::from_raw_os_error(error)),
        };
        unsafe {
            check(libc::posix_spawnattr_init(&mut attrs))?;
            // match std's exec: libstd ignores SIGPIPE and a blocked signal
            // would otherwise leak into the new image.
            let mut empty: libc::sigset_t = 0;
            let mut pipe: libc::sigset_t = 0;
            libc::sigemptyset(&mut empty);
            libc::sigemptyset(&mut pipe);
            libc::sigaddset(&mut pipe, libc::SIGPIPE);
            let flags = libc::POSIX_SPAWN_SETEXEC
                | libc::POSIX_SPAWN_SETSIGMASK
                | libc::POSIX_SPAWN_SETSIGDEF;
            let prepared = check(libc::posix_spawnattr_setsigmask(&mut attrs, &empty))
                .and(check(libc::posix_spawnattr_setsigdefault(
                    &mut attrs, &pipe,
                )))
                .and(check(libc::posix_spawnattr_setflags(
                    &mut attrs,
                    flags as libc::c_short,
                )))
                .and(check(responsibility_spawnattrs_setdisclaim(&mut attrs, 1)));
            if let Err(error) = prepared {
                libc::posix_spawnattr_destroy(&mut attrs);
                return Err(error.into());
            }
        }
        let mut strings = argv;
        strings.extend(env);
        Ok(Self {
            program,
            _strings: strings,
            argv: argv_pointers,
            env: env_pointers,
            attrs,
        })
    }

    /// Returns only on failure.
    fn exec(&self) -> std::io::Error {
        let error = unsafe {
            libc::posix_spawn(
                std::ptr::null_mut(),
                self.program.as_ptr(),
                std::ptr::null(),
                &self.attrs,
                self.argv.as_ptr(),
                self.env.as_ptr(),
            )
        };
        std::io::Error::from_raw_os_error(error)
    }
}

#[cfg(target_os = "macos")]
impl Drop for DisclaimedExec {
    fn drop(&mut self) {
        unsafe { libc::posix_spawnattr_destroy(&mut self.attrs) };
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn responsible_pid(pid: u32) -> u32 {
    unsafe extern "C" {
        fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
    }
    unsafe { responsibility_get_pid_responsible_for_pid(pid as libc::pid_t) as u32 }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn request(cwd: &std::path::Path, permissions: &str) -> crate::cli::RunRequest {
        let invocation = crate::cli::parse_from([
            "tm",
            "_session",
            "--cwd",
            cwd.to_str().unwrap(),
            "--permissions",
            permissions,
            "--",
            "/bin/bash",
            "--model",
            "allowed-probe",
        ])
        .unwrap();
        let crate::cli::Invocation::Session(request) = invocation else {
            panic!("expected session");
        };
        request
    }

    #[test]
    fn wrapper_selection_honors_permission_binding_and_withheld_model() {
        let (mut env, home) = crate::test_env::EnvGuard::temp_state_home();
        std::fs::create_dir_all(home.join("config/permissions")).unwrap();
        std::fs::write(
            home.join("config/permissions/basic.yaml"),
            "schema: 1\ngrants: []\n",
        )
        .unwrap();
        std::fs::write(
            home.join("config/permissions/computer.yaml"),
            "schema: 1\ngrants:\n  - action: computer.use\n    scope: network\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".git")).unwrap();
        std::fs::create_dir_all(home.join(".team-machine")).unwrap();
        std::fs::create_dir_all(home.join(".team-machine/rules")).unwrap();
        let policy = home.join(".team-machine/rules/tool-call.ts");
        std::fs::write(&policy,
            "import { defineRule } from 'team-machine'\nexport default defineRule({ runner: { withheld_actions: [{ name: 'probe', model_regex: '^withheld-probe$', actions: ['computer.use'] }] } })\n").unwrap();
        assert!(!request_may_use_computer(&request(&home, "global:basic")).unwrap());
        let request = request(&home, "global:computer");
        assert!(request_may_use_computer(&request).unwrap());
        env.set_var("TM_RUNNER_OPTIONS", r#"{"model":"withheld-probe"}"#);
        assert!(
            !request_may_use_computer(&request).unwrap(),
            "typed model overrides the command"
        );
        env.remove_var("TM_RUNNER_OPTIONS");
        assert!(request_may_use_computer(&request).unwrap());
        std::fs::write(&policy,
            "import { defineRule } from 'team-machine'\nexport default defineRule({ runner: { withheld_actions: [{ name: 'probe', model_regex: '^unrelated$', actions: ['computer.ues'] }] } })\n").unwrap();
        assert!(
            !request_may_use_computer(&request).unwrap(),
            "unknown actions fail closed for every model"
        );
        std::fs::write(&policy, "export default [").unwrap();
        // a repository tree that does not compile refuses the launch outright
        assert!(
            !request_may_use_computer(&request).unwrap_or(false),
            "unreadable policy fails closed"
        );
    }
}
