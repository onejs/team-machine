use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) fn open_fd_path(fd: i32) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;

        let mut buf = [0u8; 1024];
        if unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
            return None;
        }
        let len = buf.iter().position(|byte| *byte == 0).unwrap_or(buf.len());
        Some(PathBuf::from(OsStr::from_bytes(&buf[..len])))
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()
    }
}

pub(crate) fn open_editor(path: &Path) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};

    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    let mut parts = editor.split_whitespace();
    let program = parts.next().context("VISUAL/EDITOR is empty")?;
    let status = std::process::Command::new(program)
        .args(parts)
        .arg(path)
        .status()
        .with_context(|| format!("open {} with {editor}", path.display()))?;
    ensure!(status.success(), "editor exited with {status}");
    Ok(())
}

pub const PROCESS_LIFETIME_ENV: &str = "TM_PROCESS_LIFETIME";
pub const PROCESS_LIFETIME_INDEPENDENT: &str = "independent";
/// asks only the process it is passed to for a session of its own; the entrypoint consumes it so descendants, which still inherit the lifetime marker, stay in their parent's session and process group.
pub const PROCESS_DETACH_ENV: &str = "TM_PROCESS_DETACH";
pub const PROCESS_MACHINE_ENV: &str = "TM_MACHINE_ID";

/// Claude process identity belongs to the process that created it: carrying these into a new session's PTY makes a later Claude launch look nested and disables transcripts.
pub(crate) const CLAUDE_PARENT_IDENTITY_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_BRIDGE_SESSION_ID",
    "CLAUDE_EFFORT",
];

pub(crate) fn scrub_claude_parent_identity(command: &mut portable_pty::CommandBuilder) {
    for key in CLAUDE_PARENT_IDENTITY_ENV {
        command.env_remove(key);
    }
}

/// roster hiding belongs to the wrapper's own record, never to the command it wraps. call after every child env overlay so none can restore the inherited flag.
pub(crate) fn scrub_wrapper_roster_hidden(command: &mut portable_pty::CommandBuilder) {
    command.env_remove(crate::session::ROSTER_HIDDEN_ENV);
}

/// mise's per-cwd shim directory. non-interactive children never run the `mise activate` hook, so without these shims first on PATH a repo's pinned toolchain (node, bun) resolves to something else. agents get them too, with their own binary resolved beforehand (see `resolve_harness_argv0`), since `codex` also has a shim.
pub(crate) fn mise_shims_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| tm_machine::paths::login_home_dir().ok())
        .map(|home| home.join(".local/share/mise/shims"))
}

pub(crate) fn prepend_mise_shims(base: Option<std::ffi::OsString>) -> Option<std::ffi::OsString> {
    let Some(shims) = mise_shims_dir() else {
        return base;
    };
    let rest = base
        .as_deref()
        .map(|path| std::env::split_paths(path).collect::<Vec<_>>())
        .unwrap_or_default();
    std::env::join_paths(std::iter::once(shims).chain(rest))
        .ok()
        .or(base)
}

pub(crate) const MISE_TRUSTED_CONFIG_PATHS_ENV: &str = "MISE_TRUSTED_CONFIG_PATHS";

pub(crate) fn mise_trusted_config_paths(dir: &Path) -> std::ffi::OsString {
    let mut paths: Vec<PathBuf> = std::env::var_os(MISE_TRUSTED_CONFIG_PATHS_ENV)
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    paths.retain(|path| !path.as_os_str().is_empty());
    if !paths.iter().any(|path| path == dir) {
        paths.push(dir.to_path_buf());
    }
    std::env::join_paths(paths).unwrap_or_else(|_| dir.as_os_str().to_owned())
}

pub(crate) fn session_tool_env(
    cwd: &Path,
    base_path: Option<&OsStr>,
) -> anyhow::Result<[(String, std::ffi::OsString); 3]> {
    let [path, guard] = crate::git_guard::session_env(base_path)?;
    Ok([
        path,
        guard,
        (
            MISE_TRUSTED_CONFIG_PATHS_ENV.to_string(),
            mise_trusted_config_paths(cwd),
        ),
    ])
}

/// resolve a bare agent-harness argv[0] against the base PATH before the shims go first, skipping the shims dir itself: a base that already carries it would name the `claude` shim, which fails under a cwd whose pinned node lacks the npm install. a pathed or unresolvable argv[0] comes back unchanged, so exec still falls back to PATH lookup.
pub(crate) fn resolve_harness_argv0(
    argv0: &OsStr,
    base_path: Option<&OsStr>,
    child_cwd: &Path,
) -> std::ffi::OsString {
    if argv0.to_string_lossy().contains('/') {
        return argv0.to_owned();
    }
    let Some(base) = base_path else {
        return argv0.to_owned();
    };
    find_on_path(argv0, base, mise_shims_dir().as_deref(), child_cwd)
        .map(|found| found.into_os_string())
        .unwrap_or_else(|| argv0.to_owned())
}

/// first executable `name` on `path`, skipping `skip`. relative entries join against `child_cwd`, never the wrapper's cwd, and come back absolute.
pub(crate) fn find_on_path(
    name: &OsStr,
    path: &OsStr,
    skip: Option<&Path>,
    child_cwd: &Path,
) -> Option<PathBuf> {
    let file = Path::new(name);
    std::env::split_paths(path)
        .filter(|dir| Some(dir.as_path()) != skip)
        .map(|dir| {
            let candidate = dir.join(file);
            if candidate.is_absolute() {
                candidate
            } else {
                child_cwd.join(candidate)
            }
        })
        .find(|candidate| is_executable_file(candidate))
}

const DIRECT_RUNTIME_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const WATCHER_DIRECT_RUNTIMES: &[(&str, &[&str])] = &[
    ("node", &["-p", "process.execPath"]),
    ("bun", &["-e", "console.log(process.execPath)"]),
];

/// insert the directories of the real `node` and `bun` for `cwd` ahead of `shims_dir`, when the shims intercept them. a `tm wait` watcher and its children inherit this PATH; mise shims re-exec or re-download runtimes when a child swaps HOME, hanging or breaking the job, so each runtime is resolved once here under the real HOME.
pub(crate) fn watcher_paths_with_direct_runtimes(
    cwd: &Path,
    shims_dir: &Path,
    paths: Vec<PathBuf>,
) -> Vec<PathBuf> {
    watcher_paths_with_direct_runtimes_timeout(cwd, shims_dir, paths, DIRECT_RUNTIME_PROBE_TIMEOUT)
}

fn watcher_paths_with_direct_runtimes_timeout(
    cwd: &Path,
    shims_dir: &Path,
    mut paths: Vec<PathBuf>,
    timeout: Duration,
) -> Vec<PathBuf> {
    let Some(mut shim_index) = paths.iter().position(|dir| dir.as_path() == shims_dir) else {
        return paths;
    };
    let Ok(full_path) = std::env::join_paths(paths.iter()) else {
        return paths;
    };
    for &(runtime, args) in WATCHER_DIRECT_RUNTIMES {
        if !is_executable_file(&shims_dir.join(runtime)) {
            continue;
        }
        let Some(resolved) = probe_runtime_exec_path(runtime, args, cwd, &full_path, timeout)
        else {
            continue;
        };
        let Some(parent) = resolved.parent().map(Path::to_path_buf) else {
            continue;
        };
        if parent == shims_dir || paths[..shim_index].contains(&parent) {
            continue;
        }
        let mise_managed = shims_dir
            .parent()
            .is_some_and(|data_dir| resolved.starts_with(data_dir));
        if !mise_managed && runtime_without_shims_matches(&paths, shims_dir, runtime, &resolved) {
            continue;
        }
        paths.insert(shim_index, parent);
        shim_index += 1;
    }
    paths
}

fn probe_runtime_exec_path(
    runtime: &str,
    args: &[&str],
    cwd: &Path,
    path: &OsStr,
    timeout: Duration,
) -> Option<PathBuf> {
    let mut child = std::process::Command::new(runtime)
        .args(args)
        .current_dir(cwd)
        .env("PATH", path)
        .env(
            MISE_TRUSTED_CONFIG_PATHS_ENV,
            mise_trusted_config_paths(cwd),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let output = collect_probe_stdout(&mut child, deadline);
    let _ = child.wait();
    let output = output?;
    if !status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output);
    let candidate = PathBuf::from(line.lines().next()?.trim());
    (candidate.is_absolute() && candidate.is_file()).then_some(candidate)
}

#[cfg(unix)]
const DIRECT_NODE_PROBE_OUTPUT_CAP: usize = 64 * 1024;

/// read the probe's stdout up to EOF but never past `deadline`: the shim may exit while a descendant keeps the pipe open, so a blocking collect would outlive the probe's budget. expiry, errors and over-cap output read as probe failure. no reader thread, and no signal to the holder, which is not ours to kill.
#[cfg(unix)]
fn collect_probe_stdout(child: &mut std::process::Child, deadline: Instant) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;
    let mut stdout = child.stdout.take()?;
    let fd = stdout.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return None;
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return None;
    }
    let mut collected = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => return Some(collected),
            Ok(read) => {
                if collected.len() + read > DIRECT_NODE_PROBE_OUTPUT_CAP {
                    return None;
                }
                collected.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !poll_pipe_readable(fd, deadline) {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(unix)]
fn poll_pipe_readable(fd: std::os::unix::io::RawFd, deadline: Instant) -> bool {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let mut waiting = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as i32;
        let ready = unsafe { libc::poll(&mut waiting as *mut libc::pollfd, 1, timeout_ms) };
        if ready > 0 {
            return waiting.revents & libc::POLLIN != 0;
        }
        if ready == 0 {
            return false;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return false;
    }
}

#[cfg(not(unix))]
fn collect_probe_stdout(child: &mut std::process::Child, _deadline: Instant) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut stdout = child.stdout.take()?;
    let mut collected = Vec::new();
    stdout.read_to_end(&mut collected).ok()?;
    Some(collected)
}

fn runtime_without_shims_matches(
    paths: &[PathBuf],
    shims_dir: &Path,
    runtime: &str,
    resolved: &Path,
) -> bool {
    let bare = paths
        .iter()
        .filter(|dir| dir.as_path() != shims_dir)
        .map(|dir| dir.join(runtime))
        .find(|candidate| is_executable_file(candidate));
    let Some(bare) = bare else {
        return false;
    };
    match (
        std::fs::canonicalize(&bare),
        std::fs::canonicalize(resolved),
    ) {
        (Ok(without), Ok(with)) => without == with,
        _ => false,
    }
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && path
            .metadata()
            .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

pub(crate) fn parent_pid(pid: u32) -> Option<u32> {
    crate::session::pid_parent(pid)
}

pub fn mark_independent(command: &mut std::process::Command) {
    command.env(PROCESS_LIFETIME_ENV, PROCESS_LIFETIME_INDEPENDENT);
}

/// a session of its own made by the `tm` binary it starts. a caller that makes the session in `pre_exec` uses `mark_independent`, since the lifetime marker also reaches descendants.
pub fn mark_detached(command: &mut std::process::Command) {
    mark_independent(command);
    command.env(PROCESS_DETACH_ENV, "1");
}

pub(crate) fn isolate_descriptors(command: &mut std::process::Command) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    #[cfg(target_os = "macos")]
    let max_fd = {
        let mut maximum = 0i32;
        let mut size = std::mem::size_of_val(&maximum);
        let result = unsafe {
            libc::sysctlbyname(
                c"kern.maxfilesperproc".as_ptr(),
                (&mut maximum as *mut i32).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error().into());
        }
        anyhow::ensure!(
            maximum > 2 && size == std::mem::size_of_val(&maximum),
            "invalid kernel descriptor limit"
        );
        for entry in std::fs::read_dir("/dev/fd")? {
            let fd = entry?.file_name().to_string_lossy().parse::<i32>()?;
            maximum = maximum.max(
                fd.checked_add(1)
                    .ok_or_else(|| io::Error::other("descriptor limit overflow"))?,
            );
        }
        maximum
    };
    unsafe {
        command.pre_exec(move || {
            #[cfg(target_os = "linux")]
            if libc::close_range(3, u32::MAX, libc::CLOSE_RANGE_CLOEXEC as i32) != 0 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "macos")]
            for fd in 3..max_fd {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::EBADF) {
                        continue;
                    }
                    return Err(error);
                }
                if flags & libc::FD_CLOEXEC == 0
                    && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(())
}

/// pids of admitted independent windows: they took ownership from the launching session and end themselves, so its teardown and liveness checks leave them alone though their environment still names it. read lazily; an unreadable registry proves no transfer.
struct TransferredWindows(Option<std::collections::HashSet<u32>>);

impl TransferredWindows {
    fn holds(&mut self, pid: u32) -> bool {
        self.0
            .get_or_insert_with(|| {
                crate::pty::transferred_window_pids(std::process::id())
                    .unwrap_or_default()
                    .into_iter()
                    .collect()
            })
            .contains(&pid)
    }
}

pub fn session_owned_pids(session_id: &str) -> Vec<u32> {
    let Some(machine_id) = expected_machine_id(session_id) else {
        return Vec::new();
    };
    let mut transferred = TransferredWindows(None);
    same_user_pids()
        .unwrap_or_default()
        .into_iter()
        .filter(|pid| {
            process_is_owned_by_session_on_machine(*pid, session_id, machine_id.as_deref())
                && crate::session::pid_is_live(*pid)
                && !transferred.holds(*pid)
        })
        .collect()
}

pub fn session_has_live_process(session_id: &str) -> bool {
    let Some(machine_id) = expected_machine_id(session_id) else {
        return true;
    };
    let mut transferred = TransferredWindows(None);
    same_user_pids()
        .map(|pids| {
            pids.into_iter().any(|pid| {
                process_is_owned_by_session_on_machine(pid, session_id, machine_id.as_deref())
                    && crate::session::pid_is_live(pid)
                    && !transferred.holds(pid)
            })
        })
        .unwrap_or(true)
}

pub fn process_is_owned_by_session(pid: u32, session_id: &str) -> bool {
    let Some(machine_id) = expected_machine_id(session_id) else {
        return false;
    };
    process_is_owned_by_session_on_machine(pid, session_id, machine_id.as_deref())
}

/// one environment value of a live process, for resource attribution. dead pids, unreadable environments and missing keys all mean "unattributed", never an error.
pub(crate) fn process_env_value(pid: u32, key: &[u8]) -> Option<String> {
    let [value] = process_env_values(pid, [key])?;
    value
}

/// read several environment values of a live process in a single kernel read, avoiding repeated `KERN_PROCARGS2` / `/proc/<pid>/environ` fetches and allocations.
pub(crate) fn process_env_values<const N: usize>(
    pid: u32,
    keys: [&[u8]; N],
) -> Option<[Option<String>; N]> {
    #[cfg(target_os = "macos")]
    {
        with_macos_procargs2(pid, |buffer| {
            let env = macos_procargs_env_iter(buffer)?;
            Ok(extract_env_values(env, keys))
        })
        .ok()
    }
    #[cfg(target_os = "linux")]
    {
        let bytes = process_environment(pid).ok()?;
        Some(extract_env_values(linux_proc_entries(&bytes), keys))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (pid, keys);
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn extract_env_values<'a, const N: usize>(
    entries: impl Iterator<Item = &'a [u8]>,
    keys: [&[u8]; N],
) -> [Option<String>; N] {
    let mut values: [Option<String>; N] = std::array::from_fn(|_| None);
    let mut remaining = N;
    if remaining == 0 {
        return values;
    }
    for entry in entries {
        for (slot, key) in values.iter_mut().zip(keys.iter()) {
            if slot.is_none()
                && let Some(raw) = entry_value(entry, key)
            {
                *slot = std::str::from_utf8(raw).ok().map(str::to_string);
                remaining -= 1;
                if remaining == 0 {
                    return values;
                }
            }
        }
    }
    values
}

/// the session a process claims via `TM_SESSION`, without the machine and lifetime checks of [`process_is_owned_by_session`]: a stale marker only protects, never authorizes a kill, since every kill revalidates through the strict path.
pub(crate) fn process_claimed_session(pid: u32) -> Option<String> {
    process_env_value(pid, b"TM_SESSION")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProcessMarkers {
    pub session: Option<String>,
    pub machine: Option<String>,
    pub independent: bool,
    pub user_owned: bool,
    pub test_app: bool,
    pub same_state_dir: bool,
    pub ssh_client: Option<String>,
}

pub(crate) fn process_markers(pid: u32) -> Option<ProcessMarkers> {
    let state_dir = crate::paths::state_dir().ok();
    #[cfg(target_os = "macos")]
    {
        with_macos_procargs2(pid, |buffer| {
            let mut env = macos_procargs_env_iter(buffer)?.peekable();
            let has_env = env.peek().is_some();
            let markers = markers_from_env_iter(env, state_dir.as_deref());
            if markers.session.is_none()
                && !markers.independent
                && !markers.user_owned
                && let Ok((executable, arguments)) = parse_macos_procargs_head(buffer)
                && let Some([session, machine, home]) = test_app_owner(executable, &arguments)
                && state_dir_matches(Some(home.as_bytes()), state_dir.as_deref())
                && crate::machine::this_machine_id().as_deref() == Some(machine.as_str())
            {
                return Ok(Some(ProcessMarkers {
                    session: Some(session),
                    machine: Some(machine),
                    same_state_dir: true,
                    test_app: true,
                    ..markers
                }));
            }
            Ok(has_env.then_some(markers))
        })
        .ok()
        .flatten()
    }
    #[cfg(target_os = "linux")]
    {
        let environment = process_environment(pid).ok()?;
        let mut env = linux_proc_entries(&environment).peekable();
        let has_env = env.peek().is_some();
        let markers = markers_from_env_iter(env, state_dir.as_deref());
        has_env.then_some(markers)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (pid, state_dir);
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn markers_from_env_iter<'a>(
    entries: impl Iterator<Item = &'a [u8]>,
    state_dir: Option<&Path>,
) -> ProcessMarkers {
    let mut session = None;
    let mut machine = None;
    let mut independent = false;
    let mut user_owned = false;
    let mut tm_home = None;
    let mut ssh_client = None;
    for entry in entries {
        if session.is_none()
            && let Some(value) = entry_value(entry, b"TM_SESSION")
        {
            session = std::str::from_utf8(value).ok().map(str::to_string);
        } else if machine.is_none()
            && let Some(value) = entry_value(entry, PROCESS_MACHINE_ENV.as_bytes())
        {
            machine = std::str::from_utf8(value).ok().map(str::to_string);
        } else if !independent
            && let Some(value) = entry_value(entry, PROCESS_LIFETIME_ENV.as_bytes())
        {
            independent = value == PROCESS_LIFETIME_INDEPENDENT.as_bytes();
        } else if !user_owned && let Some(value) = entry_value(entry, b"USER_OWNED_DO_NOT_KILL") {
            user_owned = !value.is_empty() && value != b"0";
        } else if tm_home.is_none()
            && let Some(value) = entry_value(entry, b"TM_HOME")
        {
            tm_home = Some(value);
        } else if ssh_client.is_none()
            && let Some(value) = entry_value(entry, b"SSH_CLIENT")
        {
            ssh_client = std::str::from_utf8(value)
                .ok()
                .and_then(|value| value.split_whitespace().next().map(str::to_string));
        }
    }
    ProcessMarkers {
        session,
        machine,
        independent,
        user_owned,
        test_app: false,
        same_state_dir: state_dir_matches(tm_home, state_dir),
        ssh_client,
    }
}

#[cfg(target_os = "macos")]
fn test_app_owner(executable: &[u8], arguments: &[&[u8]]) -> Option<[String; 3]> {
    use std::os::unix::ffi::OsStrExt;

    let [_, flag, payload, ..] = arguments else {
        return None;
    };
    if flag != b"-TeamMachineTestOwner" {
        return None;
    }
    let macos = Path::new(OsStr::from_bytes(executable)).parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    if !bundle.is_absolute()
        || bundle.extension()? != "app"
        || contents.file_name()? != "Contents"
        || macos.file_name()? != "MacOS"
    {
        return None;
    }
    let owner: [String; 3] = serde_json::from_slice(payload).ok()?;
    let [session, machine, home] = &owner;
    (!session.is_empty() && !machine.is_empty() && Path::new(home).is_absolute()).then_some(owner)
}

pub(crate) fn markers_owner<'a>(
    markers: &'a ProcessMarkers,
    this_machine: Option<&str>,
) -> Option<&'a str> {
    if markers.independent || markers.user_owned || !markers.same_state_dir {
        return None;
    }
    let session = markers.session.as_deref()?;
    if crate::session_id::parse(session).is_none() {
        return Some(session);
    }
    (this_machine.is_some() && markers.machine.as_deref() == this_machine).then_some(session)
}

/// a session's recorded PTY leader is still that process, so signalling the recorded pid is safe. two independent proofs, because XNU withholds the environment of a code-signing-restricted target (an Apple platform binary such as `/bin/sleep` on macOS 15) from unentitled callers. `proven_wrapper` is the surviving proof: `tm _session` forked this process and recorded its pid, argv and the parent link stay readable, and a recycled pid cannot become the child of the live wrapper that recorded it.
pub fn process_is_session_leader(pid: u32, session_id: &str, proven_wrapper: Option<u32>) -> bool {
    process_is_owned_by_session(pid, session_id)
        || proven_wrapper.is_some_and(|wrapper| {
            crate::session::pid_is_live(pid)
                && (pid == wrapper || crate::session::pid_parent(pid) == Some(wrapper))
        })
}

pub fn proven_session_wrapper(record: &crate::session::SessionRecord) -> Option<u32> {
    record
        .wrapper_pid
        .or_else(|| legacy_wrapper_pid_from_session_id(&record.id))
        .filter(|wrapper_pid| {
            process_is_session_wrapper(*wrapper_pid)
                && process_matches_session_start(*wrapper_pid, record.started_at_ms)
        })
}

fn legacy_wrapper_pid_from_session_id(session_id: &str) -> Option<u32> {
    session_id.rsplit_once('-')?.1.parse().ok()
}

/// reads the process's own argv instead of asking `ps`, which a session's process tree may not be allowed to execute, and `stop` runs inside those trees.
pub fn process_is_session_wrapper(pid: u32) -> bool {
    process_arguments(pid).is_ok_and(|arguments| arguments_are_session_wrapper(&arguments))
}

fn is_session_executable(path: &std::path::Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == crate::paths::BINARY_NAME || name == "tm-agent")
}

fn arguments_are_session_wrapper(arguments: &[Vec<u8>]) -> bool {
    arguments.len() >= 2
        && is_session_executable(std::path::Path::new(
            String::from_utf8_lossy(&arguments[0]).as_ref(),
        ))
        && arguments[1] == b"_session"
}

/// a wrapper starts, then writes its session record, so its kernel start time sits just before the session's; a recycled pid fails this.
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
const MAX_WRAPPER_STARTUP_MS: u64 = 30_000;

#[cfg(target_os = "macos")]
pub fn process_matches_session_start(pid: u32, session_started_at_ms: u64) -> bool {
    let Some(info) = crate::session::proc_bsdinfo(pid) else {
        return false;
    };
    let started_at_ms = info
        .pbi_start_tvsec
        .saturating_mul(1_000)
        .saturating_add(info.pbi_start_tvusec / 1_000);
    wrapper_start_proves_original_process(started_at_ms, session_started_at_ms)
}

#[cfg(target_os = "linux")]
pub fn process_matches_session_start(pid: u32, session_started_at_ms: u64) -> bool {
    let Some(boot_ms) = crate::startup_recovery::platform_boot_time_ms() else {
        return false;
    };
    let Some(start_ticks) = crate::windows::process_started_ms(pid) else {
        return false;
    };
    let ticks_per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let Ok(ticks_per_sec) = u64::try_from(ticks_per_sec) else {
        return false;
    };
    let Some(started_at_ms) =
        linux_process_start_ms_from_parts(boot_ms, start_ticks, ticks_per_sec)
    else {
        return false;
    };
    wrapper_start_proves_original_process(started_at_ms, session_started_at_ms)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn process_matches_session_start(_pid: u32, _session_started_at_ms: u64) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn linux_process_start_ms_from_parts(
    boot_ms: u64,
    start_ticks: u64,
    ticks_per_sec: u64,
) -> Option<u64> {
    if ticks_per_sec == 0 {
        return None;
    }
    let offset_ms =
        u64::try_from(u128::from(start_ticks).saturating_mul(1_000) / u128::from(ticks_per_sec))
            .ok()?;
    boot_ms.checked_add(offset_ms)
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn wrapper_start_proves_original_process(
    process_started_at_ms: u64,
    session_started_at_ms: u64,
) -> bool {
    process_started_at_ms <= session_started_at_ms
        && session_started_at_ms - process_started_at_ms <= MAX_WRAPPER_STARTUP_MS
}

fn process_is_owned_by_session_on_machine(
    pid: u32,
    session_id: &str,
    machine_id: Option<&str>,
) -> bool {
    let state_dir = crate::paths::state_dir().ok();
    #[cfg(target_os = "macos")]
    {
        with_macos_procargs2(pid, |buffer| {
            let env: Vec<&[u8]> = macos_procargs_env_iter(buffer)?.collect();
            Ok(
                environment_is_owned_by_session(&env, session_id, machine_id)
                    && state_dir_matches(environment_value(&env, b"TM_HOME"), state_dir.as_deref()),
            )
        })
        .unwrap_or(false)
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(environment) = process_environment(pid) else {
            return false;
        };
        let environment: Vec<_> = linux_proc_entries(&environment).collect();
        environment_is_owned_by_session(&environment, session_id, machine_id)
            && state_dir_matches(
                environment_value(&environment, b"TM_HOME"),
                state_dir.as_deref(),
            )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (pid, session_id, machine_id, state_dir);
        false
    }
}

/// a process's argv as reported by the kernel. macOS may withhold a foreign process's environment while still returning argv, so identity that must stay observable belongs in argv.
#[cfg(target_os = "macos")]
pub(crate) fn process_arguments(pid: u32) -> io::Result<Vec<Vec<u8>>> {
    with_macos_procargs2(pid, |buffer| {
        let (_, arguments) = parse_macos_procargs_head(buffer)?;
        Ok(arguments.into_iter().map(<[u8]>::to_vec).collect())
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn process_arguments(pid: u32) -> io::Result<Vec<Vec<u8>>> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline"))?;
    Ok(linux_proc_entries(&bytes).map(<[u8]>::to_vec).collect())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_arguments(_pid: u32) -> io::Result<Vec<Vec<u8>>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process argument lookup is unsupported",
    ))
}

fn expected_machine_id(session_id: &str) -> Option<Option<String>> {
    if crate::session_id::parse(session_id).is_some() {
        crate::machine::this_machine_id().map(Some)
    } else {
        Some(None)
    }
}

fn environment_is_owned_by_session(
    environment: &[impl AsRef<[u8]>],
    session_id: &str,
    machine_id: Option<&str>,
) -> bool {
    environment_value(environment, b"TM_SESSION") == Some(session_id.as_bytes())
        && machine_id.is_none_or(|expected| {
            environment_value(environment, PROCESS_MACHINE_ENV.as_bytes())
                == Some(expected.as_bytes())
        })
        && environment_value(environment, PROCESS_LIFETIME_ENV.as_bytes())
            != Some(PROCESS_LIFETIME_INDEPENDENT.as_bytes())
}

/// a process belongs to this Team Machine only when it resolves the same state directory: fixed ids such as `coordinator` carry no machine marker, so an isolated daemon under a temp `TM_HOME` would signal the real one. a process without `TM_HOME` uses the login user's default, never its own `HOME` (agy replaces it). an unresolvable state directory never matches: this gates signals.
fn state_dir_matches(theirs_env: Option<&[u8]>, ours: Option<&std::path::Path>) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(ours) = ours else {
        return false;
    };
    let canonical =
        |path: &std::path::Path| std::fs::canonicalize(path).unwrap_or(path.to_path_buf());
    static DEFAULT_STATE_DIRS: std::sync::OnceLock<
        Option<(std::path::PathBuf, std::path::PathBuf)>,
    > = std::sync::OnceLock::new();
    let default_dirs = DEFAULT_STATE_DIRS
        .get_or_init(|| {
            crate::paths::login_home_dir().ok().map(|home| {
                let raw = home.join(".team-machine");
                let canon = canonical(&raw);
                (raw, canon)
            })
        })
        .as_ref();
    if theirs_env.is_none()
        && let Some((default_raw, _)) = default_dirs
        && ours == default_raw.as_path()
    {
        return true;
    }
    let theirs_canonical = match theirs_env {
        Some(home) => canonical(std::path::Path::new(std::ffi::OsStr::from_bytes(home))),
        None => match default_dirs {
            Some((_, default_canon)) => default_canon.clone(),
            None => return false,
        },
    };
    let ours_canonical = match default_dirs {
        Some((default_raw, default_canon)) if ours == default_raw.as_path() => {
            default_canon.clone()
        }
        _ => canonical(ours),
    };
    theirs_canonical == ours_canonical
}

fn environment_value<'a>(environment: &'a [impl AsRef<[u8]>], key: &[u8]) -> Option<&'a [u8]> {
    environment
        .iter()
        .find_map(|entry| entry_value(entry.as_ref(), key))
}

fn entry_value<'a>(entry: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    entry.strip_prefix(key)?.strip_prefix(b"=")
}

#[cfg(target_os = "macos")]
pub(crate) fn all_pids() -> io::Result<Vec<u32>> {
    list_pids(PROC_ALL_PIDS, 0)
}

#[cfg(target_os = "macos")]
pub(crate) fn rusage(pid: u32) -> io::Result<libc::rusage_info_v2> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // safety: libproc writes exactly the requested rusage structure.
    let rc = unsafe {
        libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast())
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { info.assume_init() })
}

/// ratio of the kernel's CPU clock ticks to nanoseconds.
#[cfg(target_os = "macos")]
pub(crate) fn ticks_per_ns() -> Option<f64> {
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }
    let mut timebase = Timebase { numer: 0, denom: 0 };
    // safety: the kernel writes the platform's clock conversion ratio.
    let status = unsafe { mach_timebase_info(&mut timebase) };
    (status == 0 && timebase.numer != 0 && timebase.denom != 0)
        .then_some(f64::from(timebase.denom) / f64::from(timebase.numer))
}

/// own CPU plus that of reaped children, in centiseconds.
#[cfg(target_os = "macos")]
pub(crate) fn tree_cpu_cs(pid: u32) -> Option<u64> {
    let info = rusage(pid).ok()?;
    let ticks = info
        .ri_user_time
        .saturating_add(info.ri_system_time)
        .saturating_add(info.ri_child_user_time)
        .saturating_add(info.ri_child_system_time);
    Some((ticks as f64 / ticks_per_ns()? / 10_000_000.0) as u64)
}

// proc_info list types from <sys/proc_info.h>; libc does not export them.
#[cfg(target_os = "macos")]
const PROC_ALL_PIDS: u32 = 1;
#[cfg(target_os = "macos")]
const PROC_UID_ONLY: u32 = 4;

/// every pid, live or zombie, whose effective uid is ours. the kernel filters the list, so processes acting as another user never need a per-process read, which it would refuse.
#[cfg(target_os = "macos")]
pub(crate) fn same_user_pids() -> io::Result<Vec<u32>> {
    list_pids(PROC_UID_ONLY, unsafe { libc::geteuid() })
}

#[cfg(target_os = "macos")]
fn list_pids(kind: u32, info: u32) -> io::Result<Vec<u32>> {
    let size = std::mem::size_of::<i32>();
    let bytes = unsafe { libc::proc_listpids(kind, info, std::ptr::null_mut(), 0) };
    // libproc returns zero on error; these lists always include the caller.
    if bytes <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut capacity =
        usize::try_from(bytes).map_err(|_| io::Error::other("process count exceeds usize"))? / size;
    capacity = capacity.saturating_add(32).max(32);
    loop {
        let mut pids = vec![0_i32; capacity];
        let buffer_bytes = pids
            .len()
            .checked_mul(size)
            .and_then(|bytes| i32::try_from(bytes).ok())
            .ok_or_else(|| io::Error::other("process list buffer exceeds i32"))?;
        let listed =
            unsafe { libc::proc_listpids(kind, info, pids.as_mut_ptr().cast(), buffer_bytes) };
        if listed <= 0 {
            return Err(io::Error::last_os_error());
        }
        let listed = usize::try_from(listed)
            .map_err(|_| io::Error::other("listed process count exceeds usize"))?
            / size;
        if listed < pids.len() {
            pids.truncate(listed);
            return Ok(pids
                .into_iter()
                .filter_map(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid != 0)
                .collect());
        }
        capacity = capacity
            .checked_mul(2)
            .ok_or_else(|| io::Error::other("process list capacity overflow"))?;
    }
}

#[cfg(all(test, target_os = "macos"))]
struct CommandLine {
    executable: Vec<u8>,
    arguments: Vec<Vec<u8>>,
    environment: Vec<Vec<u8>>,
}

/// macOS `KERN_PROCARGS2` returns `KERN_ARGMAX` (~1 MiB) per call; pooling scratch buffers eliminates per-call large malloc/free cycles and `_xzm_fork_lock_wait` contention across concurrent process scans.
#[cfg(target_os = "macos")]
static PROCARGS2_SCRATCH: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());
#[cfg(target_os = "macos")]
const PROCARGS2_SCRATCH_MAX_KEEP: usize = 4 * 1024 * 1024;
#[cfg(target_os = "macos")]
const PROCARGS2_SCRATCH_MAX_POOLED: usize = 4;

#[cfg(target_os = "macos")]
fn with_macos_procargs2<T>(pid: u32, parse: impl FnOnce(&[u8]) -> io::Result<T>) -> io::Result<T> {
    // XNU omits environment variables for code-signing-restricted targets unless the caller has a private entitlement; ownership is only established when the marker is present in the returned data.
    let raw_pid = pid;
    let pid = i32::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid exceeds pid_t"))?;
    let mut buffer = {
        let mut guard = PROCARGS2_SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
        guard.pop().unwrap_or_default()
    };
    // KERN_PROCARGS2 is a size-then-fetch pair whose region is rewritten while the target execs, so a fetch in that window returns EIO for a healthy process. retry with backoff to span the microsecond-wide window, because callers treat "unreadable" as a real answer.
    let result = (|| {
        for attempt in 0..5 {
            match read_procargs2_into(pid, &mut buffer) {
                Ok(written) => return parse(&buffer[..written]),
                Err(error) if attempt < 4 && procargs2_retryable(raw_pid, &error) => {}
                Err(error) => return Err(error),
            }
            std::thread::sleep(std::time::Duration::from_millis(2 << attempt));
        }
        unreachable!("the final procargs2 attempt returns its error")
    })();
    if buffer.capacity() > 0 && buffer.capacity() <= PROCARGS2_SCRATCH_MAX_KEEP {
        let mut guard = PROCARGS2_SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < PROCARGS2_SCRATCH_MAX_POOLED {
            guard.push(buffer);
        }
    }
    result
}

#[cfg(target_os = "macos")]
fn procargs2_retryable(pid: u32, error: &io::Error) -> bool {
    if !matches!(error.raw_os_error(), Some(libc::EIO | libc::EINVAL)) {
        return false;
    }
    // kernel returns EINVAL permanently for other users, zombies, and exiting
    // processes; probe once so callers do not pay 30ms of retry sleep per pid.
    let Ok(Some(info)) = crate::session::read_proc_bsdinfo_once(pid) else {
        return false;
    };
    bsdinfo_allows_procargs_retry(&info, unsafe { libc::geteuid() })
}

#[cfg(target_os = "macos")]
fn bsdinfo_allows_procargs_retry(info: &libc::proc_bsdinfo, effective_uid: u32) -> bool {
    !crate::session::bsdinfo_is_defunct(info) && info.pbi_uid == effective_uid
}

#[cfg(target_os = "macos")]
fn read_procargs2_into(pid: i32, buffer: &mut Vec<u8>) -> io::Result<usize> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = 0usize;
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let needed = size.saturating_add(4096);
    if buffer.len() < needed {
        buffer.resize(needed, 0);
    }
    let mut written = buffer.len();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            buffer.as_mut_ptr().cast(),
            &mut written,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(written)
}

#[cfg(target_os = "macos")]
fn macos_procargs_env_offset(buffer: &[u8]) -> io::Result<usize> {
    let argc_bytes: [u8; std::mem::size_of::<i32>()] = buffer
        .get(..std::mem::size_of::<i32>())
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing argc"))?;
    let argc = i32::from_ne_bytes(argc_bytes);
    if argc < 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "negative argc"));
    }
    let mut offset = std::mem::size_of::<i32>();
    skip_c_string(buffer, &mut offset)?;
    skip_nuls(buffer, &mut offset);
    for _ in 0..argc {
        skip_c_string(buffer, &mut offset)?;
    }
    Ok(offset)
}

#[cfg(target_os = "macos")]
fn macos_procargs_env_iter(buffer: &[u8]) -> io::Result<impl Iterator<Item = &[u8]>> {
    let mut offset = macos_procargs_env_offset(buffer)?;
    Ok(std::iter::from_fn(move || {
        while offset < buffer.len() && buffer[offset] == 0 {
            offset += 1;
        }
        if offset >= buffer.len() {
            return None;
        }
        let start = offset;
        skip_c_string(buffer, &mut offset).ok()?;
        let entry = &buffer[start..offset - 1];
        skip_nuls(buffer, &mut offset);
        Some(entry)
    }))
}

#[cfg(target_os = "macos")]
fn parse_macos_procargs_head(buffer: &[u8]) -> io::Result<(&[u8], Vec<&[u8]>)> {
    let argc_bytes: [u8; std::mem::size_of::<i32>()] = buffer
        .get(..std::mem::size_of::<i32>())
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing argc"))?;
    let argc = i32::from_ne_bytes(argc_bytes);
    if argc < 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "negative argc"));
    }

    let mut offset = std::mem::size_of::<i32>();
    let executable_start = offset;
    skip_c_string(buffer, &mut offset)?;
    let executable = &buffer[executable_start..offset - 1];
    skip_nuls(buffer, &mut offset);
    let mut arguments = Vec::with_capacity(argc as usize);
    for _ in 0..argc {
        let start = offset;
        skip_c_string(buffer, &mut offset)?;
        arguments.push(&buffer[start..offset - 1]);
    }
    Ok((executable, arguments))
}

#[cfg(all(test, target_os = "macos"))]
fn parse_macos_procargs(buffer: &[u8]) -> io::Result<CommandLine> {
    let (executable, arguments) = parse_macos_procargs_head(buffer)?;
    let environment = macos_procargs_env_iter(buffer)?
        .map(<[u8]>::to_vec)
        .collect();
    Ok(CommandLine {
        executable: executable.to_vec(),
        arguments: arguments.into_iter().map(<[u8]>::to_vec).collect(),
        environment,
    })
}

#[cfg(target_os = "macos")]
fn skip_c_string(buffer: &[u8], offset: &mut usize) -> io::Result<()> {
    let Some(relative_end) = buffer
        .get(*offset..)
        .and_then(|tail| tail.iter().position(|b| *b == 0))
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unterminated procargs string",
        ));
    };
    *offset += relative_end + 1;
    Ok(())
}

#[cfg(target_os = "macos")]
fn skip_nuls(buffer: &[u8], offset: &mut usize) {
    while buffer.get(*offset) == Some(&0) {
        *offset += 1;
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn all_pids() -> io::Result<Vec<u32>> {
    Ok(std::fs::read_dir("/proc")?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect())
}

#[cfg(target_os = "linux")]
pub(crate) fn same_user_pids() -> io::Result<Vec<u32>> {
    use std::os::unix::fs::MetadataExt;

    let effective = unsafe { libc::geteuid() };
    let mut pids = Vec::new();
    for pid in all_pids()? {
        // the mode-0555 pid directory reports the effective uid even for
        // nondumpable processes; the files inside it can be owned by root.
        match std::fs::metadata(format!("/proc/{pid}")) {
            Ok(metadata) if metadata.uid() == effective => pids.push(pid),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(pids)
}

#[cfg(target_os = "linux")]
pub(crate) fn read_linux_proc_text(pid: u32, file: &str, buffer: &mut String) -> io::Result<()> {
    use std::io::Read;

    buffer.clear();
    let mut handle = std::fs::File::open(format!("/proc/{pid}/{file}"))?;
    // a pid reaped after open fails the read with ESRCH, which std leaves uncategorized;
    // map it to the same kind a reap before open gives, so a census skips the pid.
    handle.read_to_string(buffer).map_err(|error| {
        if error.raw_os_error() == Some(libc::ESRCH) {
            io::Error::from(io::ErrorKind::NotFound)
        } else {
            error
        }
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn process_environment(pid: u32) -> io::Result<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/environ"))
}

#[cfg(target_os = "linux")]
fn linux_proc_entries(mut bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        // use the standard library's nul search and retain a final unterminated procfs field.
        let entry = std::ffi::CStr::from_bytes_until_nul(bytes).map_or(bytes, |s| s.to_bytes());
        bytes = bytes.get(entry.len() + 1..).unwrap_or_default();
        Some(entry)
    })
    .filter(|entry| !entry.is_empty())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn all_pids() -> io::Result<Vec<u32>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process listing is unsupported",
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn same_user_pids() -> io::Result<Vec<u32>> {
    all_pids()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_environment(_pid: u32) -> io::Result<Vec<Vec<u8>>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "exact process environment lookup is unsupported",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn ownership_requires_exact_session_environment() {
        let environment = vec![b"PATH=/bin".to_vec(), b"TM_SESSION=ab-owned".to_vec()];
        assert!(environment_is_owned_by_session(
            &environment,
            "ab-owned",
            None
        ));
        assert!(!environment_is_owned_by_session(
            &environment,
            "ab-other",
            None
        ));
        let compact = vec![
            b"TM_SESSION=m000".to_vec(),
            b"TM_MACHINE_ID=mc-local".to_vec(),
        ];
        assert!(environment_is_owned_by_session(
            &compact,
            "m000",
            Some("mc-local")
        ));
        assert!(!environment_is_owned_by_session(
            &compact,
            "m000",
            Some("mc-other")
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn procargs_parser_never_confuses_argv_with_environment() {
        let mut buffer = (3i32).to_ne_bytes().to_vec();
        buffer.extend_from_slice(
            b"/bin/tool\0\0tool\0rg\0TM_SESSION=ab-target\0PATH=/bin\0TM_SESSION=ab-other\0\0",
        );
        let parsed = parse_macos_procargs(&buffer).expect("parse procargs");
        assert_eq!(parsed.executable, b"/bin/tool");
        assert_eq!(
            parsed.arguments,
            vec![
                b"tool".to_vec(),
                b"rg".to_vec(),
                b"TM_SESSION=ab-target".to_vec(),
            ]
        );
        let environment = parsed.environment;
        assert_eq!(
            environment_value(&environment, b"TM_SESSION"),
            Some(b"ab-other".as_slice())
        );
        assert!(!environment_is_owned_by_session(
            &environment,
            "ab-target",
            None
        ));
        let extracted = extract_env_values(
            macos_procargs_env_iter(&buffer).expect("env iter"),
            [b"TM_SESSION", b"PATH", b"MISSING"],
        );
        assert_eq!(
            extracted,
            [Some("ab-other".to_string()), Some("/bin".to_string()), None,]
        );
    }

    #[test]
    fn recycled_wrapper_pid_cannot_match_the_original_session_start() {
        let session_started_at_ms = 1_000_000;
        assert!(wrapper_start_proves_original_process(
            session_started_at_ms - 500,
            session_started_at_ms,
        ));
        assert!(!wrapper_start_proves_original_process(
            session_started_at_ms + 1,
            session_started_at_ms,
        ));
        assert!(!wrapper_start_proves_original_process(
            session_started_at_ms - MAX_WRAPPER_STARTUP_MS - 1,
            session_started_at_ms,
        ));
    }

    #[cfg(unix)]
    #[test]
    fn watcher_paths_unwraps_both_node_and_bun_shims_ahead_of_shims() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let mise_data = dir.path().join("mise");
        let shims = mise_data.join("shims");
        let node_dir = mise_data.join("installs/node/22/bin");
        let bun_dir = mise_data.join("installs/bun/1.5.0/bin");
        for d in [&shims, &node_dir, &bun_dir] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let write_exec = |path: &Path, body: &str| {
            std::fs::write(path, body).expect("write");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        };
        let real_node = node_dir.join("node");
        let real_bun = bun_dir.join("bun");
        write_exec(
            &real_node,
            &format!("#!/bin/sh\necho {}\n", real_node.display()),
        );
        write_exec(
            &real_bun,
            &format!("#!/bin/sh\necho {}\n", real_bun.display()),
        );
        write_exec(
            &shims.join("node"),
            &format!("#!/bin/sh\nexec {} \"$@\"\n", real_node.display()),
        );
        write_exec(
            &shims.join("bun"),
            &format!("#!/bin/sh\nexec {} \"$@\"\n", real_bun.display()),
        );

        // even when bun_dir already sits after shims on PATH, it must move ahead of shims.
        let paths = watcher_paths_with_direct_runtimes(
            dir.path(),
            &shims,
            vec![shims.clone(), bun_dir.clone()],
        );
        let shim_pos = paths
            .iter()
            .position(|p| p == &shims)
            .expect("shims present");
        let node_pos = paths
            .iter()
            .position(|p| p == &node_dir)
            .expect("node_dir present");
        let bun_pos = paths
            .iter()
            .position(|p| p == &bun_dir)
            .expect("bun_dir present");
        assert!(
            node_pos < shim_pos,
            "node_dir must precede shims: {paths:?}"
        );
        assert!(bun_pos < shim_pos, "bun_dir must precede shims: {paths:?}");
    }
}
