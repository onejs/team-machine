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
/// asks only the process it is passed to for a session of its own. the
/// entrypoint consumes it so that descendants, which still inherit the
/// lifetime marker, stay in their parent's session and process group.
pub const PROCESS_DETACH_ENV: &str = "TM_PROCESS_DETACH";
pub const PROCESS_MACHINE_ENV: &str = "TM_MACHINE_ID";

/// Claude process identity belongs to the Claude process that created it. A
/// Team Machine session is a new process tree, so carrying these values into
/// its PTY makes a later Claude launch look nested and disables transcripts.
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

/// roster hiding belongs to the wrapper's own record (a `tm exec` shell, a
/// deploy canary), never to the command it wraps: an ordinary `tm run` inside
/// that shell must stay visible. call after every child env overlay so none
/// can restore the inherited flag; the wrapper keeps its own.
pub(crate) fn scrub_wrapper_roster_hidden(command: &mut portable_pty::CommandBuilder) {
    command.env_remove(crate::session::ROSTER_HIDDEN_ENV);
}

/// mise's per-cwd shim directory. A non-interactive child (a `tm wait`
/// watcher, a raw-command session, an agent's tool shell) never runs the
/// interactive `mise activate` hook, so without these shims first on PATH a
/// repo's pinned toolchain (node, bun) resolves to whatever else is on PATH.
/// Agents get the shims too, with their own binary resolved beforehand (see
/// `resolve_harness_argv0`): `codex` has a shim as well, and a bare argv[0]
/// would start running it instead of the provider binary.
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

/// mise reads this child-only list without changing its global trust store.
pub(crate) const MISE_TRUSTED_CONFIG_PATHS_ENV: &str = "MISE_TRUSTED_CONFIG_PATHS";

/// the child's mise trust list: the ambient list plus `dir`, so a
/// worktree outside the trusted config paths still runs its shims.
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

/// session tools and the harness app-server inherit the same toolchain trust.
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

/// Resolve a bare agent-harness argv[0] against the base PATH, before the
/// shims go first for its children, skipping the shims dir itself: a base that
/// already carries it (a respawn from a session shell) would otherwise name the
/// `claude` shim, which fails under a cwd whose pinned node lacks the npm
/// install. What comes back is the binary the old PATH named; anything already pathed (contains `/`), or unresolvable on the
/// base (a mise-only install), comes back unchanged, so the later exec still
/// falls back to PATH lookup instead of failing here.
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

/// First executable `name` on `path`, skipping `skip` (the mise shims dir when
/// resolving the harness binary itself out of an already-shimmed PATH).
/// Relative entries join against `child_cwd` (the directory the child will
/// run in), never the wrapper's cwd, and come back absolute; absolute entries
/// behave exactly as before. No global chdir.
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

/// How long the wait supervisor waits for one `node -p process.execPath`
/// probe before keeping the shim-only PATH it always built.
const DIRECT_NODE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Insert the directory of the real `node` for `cwd` ahead of `shims_dir`
/// in `paths`, when the shims change what `node` resolves to.
///
/// A `tm wait` watcher inherits this PATH, and so does every child it spawns.
/// mise's `node` shim resolves the cwd's pinned toolchain on every exec, but
/// any child that swaps HOME makes affected mise
/// versions re-exec the shim instead of the runtime, hanging the job.
/// Resolving node once here, under the real HOME, names the runtime directory
/// directly, so the watcher and its children never touch the shim.
///
/// Only `node` (and the siblings installed beside it) moves: when the shims
/// change nothing about `node` — unresolvable, or the same file as without
/// them — the paths come back unchanged, and every other tool keeps resolving
/// through the shims per cwd. Any probe failure (timeout, bad output, missing
/// runtime) also keeps the previous PATH: no fallback chain, just the old
/// behavior.
pub(crate) fn watcher_paths_with_direct_node(
    cwd: &Path,
    shims_dir: &Path,
    paths: Vec<PathBuf>,
) -> Vec<PathBuf> {
    watcher_paths_with_direct_node_timeout(cwd, shims_dir, paths, DIRECT_NODE_PROBE_TIMEOUT)
}

fn watcher_paths_with_direct_node_timeout(
    cwd: &Path,
    shims_dir: &Path,
    mut paths: Vec<PathBuf>,
    timeout: Duration,
) -> Vec<PathBuf> {
    let Some(shim_index) = paths.iter().position(|dir| dir.as_path() == shims_dir) else {
        return paths;
    };
    let Ok(full_path) = std::env::join_paths(paths.iter()) else {
        return paths;
    };
    let Some(resolved) = probe_node_exec_path(cwd, &full_path, timeout) else {
        return paths;
    };
    let Some(parent) = resolved.parent().map(Path::to_path_buf) else {
        return paths;
    };
    if node_without_shims_matches(&paths, shims_dir, &resolved) {
        return paths;
    }
    paths.insert(shim_index, parent);
    paths
}

/// Run `node -p process.execPath` under `path` in `cwd`: through the mise
/// shim when it names node, the shim resolves the pinned runtime once under
/// the current (real) HOME and node prints its own executable.
fn probe_node_exec_path(cwd: &Path, path: &OsStr, timeout: Duration) -> Option<PathBuf> {
    let mut child = std::process::Command::new("node")
        .arg("-p")
        .arg("process.execPath")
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

/// the answer is one path line, so anything past this is a misbehaving shim,
/// not a runtime.
#[cfg(unix)]
const DIRECT_NODE_PROBE_OUTPUT_CAP: usize = 64 * 1024;

/// read the probe's stdout up to EOF, but never past `deadline`: the shim may
/// exit while a descendant it spawned keeps the pipe open (review r86214), in
/// which case EOF never arrives and a blocking collect would outlive the
/// probe's whole budget. expiry, errors, and over-cap output all read as probe
/// failure, like every other misbehaving probe. no reader thread (nothing to
/// leak past the deadline) and no descendant signal: the holder is not ours
/// to kill, we just stop listening.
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

/// wait until `fd` is readable or `deadline` passes. true only when a read
/// may now succeed; a timeout, hangup, or error reads as failure.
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

/// non-unix targets have no poll above, so keep the previous blocking
/// collect. the daemon runs on macOS and Linux, where collection is
/// deadline-bounded.
#[cfg(not(unix))]
fn collect_probe_stdout(child: &mut std::process::Child, _deadline: Instant) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut stdout = child.stdout.take()?;
    let mut collected = Vec::new();
    stdout.read_to_end(&mut collected).ok()?;
    Some(collected)
}

/// Whether `node` resolves to `resolved` without the shims: then inserting
/// the runtime directory would only reorder other tools' winners.
fn node_without_shims_matches(paths: &[PathBuf], shims_dir: &Path, resolved: &Path) -> bool {
    let bare = paths
        .iter()
        .filter(|dir| dir.as_path() != shims_dir)
        .map(|dir| dir.join("node"))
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

/// parent pid of a live process, `None` when it cannot be read.
pub(crate) fn parent_pid(pid: u32) -> Option<u32> {
    crate::session::pid_parent(pid)
}

pub fn mark_independent(command: &mut std::process::Command) {
    command.env(PROCESS_LIFETIME_ENV, PROCESS_LIFETIME_INDEPENDENT);
}

/// independent, and a session of its own made by the `tm` binary it starts.
/// a caller that already makes the session in `pre_exec` uses
/// `mark_independent`, since the lifetime marker also reaches its descendants.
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

/// pids of admitted independent windows. they took ownership from the session
/// that launched them and end themselves at their own deadline, so that
/// session's teardown and liveness checks leave them alone even though their
/// environment still names it. read lazily: only a pid already owned by the
/// session needs the census. an unreadable registry proves no transfer.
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

/// one environment value of a live process, for resource attribution (which
/// session owns this browser, which simulator a `launchd_sim` booted). `None`
/// covers dead pids, unreadable environments, and missing keys alike — all
/// three mean "unattributed", never an error, so callers can scan the table.
pub(crate) fn process_env_value(pid: u32, key: &[u8]) -> Option<String> {
    let environment = process_environment(pid).ok()?;
    environment_value(&environment, key)
        .and_then(|value| std::str::from_utf8(value).ok())
        .map(str::to_string)
}

/// the session a process claims via `TM_SESSION`, without the machine and
/// lifetime checks of [`process_is_owned_by_session`]. attribution input for
/// resource cleanup, where a stale marker only ever protects (skip) rather
/// than authorizes a kill — every kill revalidates through the strict path.
pub(crate) fn process_claimed_session(pid: u32) -> Option<String> {
    process_env_value(pid, b"TM_SESSION")
}

/// the ownership markers of one process, read with a single kernel snapshot
/// for the daemon's process-hygiene scan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProcessMarkers {
    pub session: Option<String>,
    pub machine: Option<String>,
    pub independent: bool,
    pub user_owned: bool,
    pub test_app: bool,
    /// resolves this daemon's state directory (see [`state_dir_matches`]).
    pub same_state_dir: bool,
    /// first field of `SSH_CLIENT`: the peer that launched this over ssh.
    pub ssh_client: Option<String>,
}

/// `None` when the kernel returned neither an environment nor a test-app owner.
pub(crate) fn process_markers(pid: u32) -> Option<ProcessMarkers> {
    #[cfg(target_os = "macos")]
    let command = process_command_line(pid).ok()?;
    #[cfg(target_os = "macos")]
    let environment = command.environment;
    #[cfg(not(target_os = "macos"))]
    let environment = process_environment(pid).ok()?;
    let text = |key: &[u8]| {
        environment_value(&environment, key)
            .and_then(|value| std::str::from_utf8(value).ok())
            .map(str::to_string)
    };
    let state_dir = crate::paths::state_dir().ok();
    let markers = ProcessMarkers {
        session: text(b"TM_SESSION"),
        machine: text(PROCESS_MACHINE_ENV.as_bytes()),
        independent: environment_value(&environment, PROCESS_LIFETIME_ENV.as_bytes())
            == Some(PROCESS_LIFETIME_INDEPENDENT.as_bytes()),
        user_owned: environment_value(&environment, b"USER_OWNED_DO_NOT_KILL")
            .is_some_and(|value| !value.is_empty() && value != b"0"),
        test_app: false,
        same_state_dir: state_dir_matches(
            environment_value(&environment, b"TM_HOME"),
            state_dir.as_deref(),
        ),
        ssh_client: text(b"SSH_CLIENT")
            .and_then(|value| value.split_whitespace().next().map(str::to_string)),
    };
    #[cfg(target_os = "macos")]
    if markers.session.is_none()
        && !markers.independent
        && !markers.user_owned
        && let Some([session, machine, home]) =
            test_app_owner(&command.executable, &command.arguments)
        && state_dir_matches(Some(home.as_bytes()), state_dir.as_deref())
        && crate::machine::this_machine_id().as_deref() == Some(machine.as_str())
    {
        return Some(ProcessMarkers {
            session: Some(session),
            machine: Some(machine),
            same_state_dir: true,
            test_app: true,
            ..markers
        });
    }
    (!environment.is_empty()).then_some(markers)
}

#[cfg(target_os = "macos")]
fn test_app_owner(executable: &[u8], arguments: &[Vec<u8>]) -> Option<[String; 3]> {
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

/// the session these markers prove ownership for on `this_machine`: the same
/// rule as [`process_is_owned_by_session`] (compact ids need the machine
/// marker, legacy ids carry their own identity, another state directory or an
/// independent lifetime never owns).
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

/// A session's recorded PTY leader is still that process, so signalling the
/// recorded pid is safe.
///
/// Two independent proofs, because the kernel can refuse the first. XNU
/// withholds the environment of a code-signing-restricted target from every
/// unentitled caller: on macOS 15 an Apple platform binary such as `/bin/sleep`
/// reports zero environment entries, while macOS 26 still returns them. A
/// session whose PTY child is one of those could never prove ownership by
/// environment, so `stop` refused to signal a pid that genuinely was its own
/// and the worker leaked until idle-reap.
///
/// `proven_wrapper` is the surviving proof. `tm _session` forked this process
/// and recorded its own pid on the session, argv and the parent link stay
/// readable for restricted targets too, and a recycled pid cannot become the
/// child of the live wrapper that recorded it.
pub fn process_is_session_leader(pid: u32, session_id: &str, proven_wrapper: Option<u32>) -> bool {
    process_is_owned_by_session(pid, session_id)
        || proven_wrapper.is_some_and(|wrapper| {
            crate::session::pid_is_live(pid)
                && (pid == wrapper || crate::session::pid_parent(pid) == Some(wrapper))
        })
}

/// the session controller named by a record, proven through its process identity.
/// nothing may be signalled on behalf of an unproven controller.
pub fn proven_session_wrapper(record: &crate::session::SessionRecord) -> Option<u32> {
    record
        .wrapper_pid
        .or_else(|| legacy_wrapper_pid_from_session_id(&record.id))
        .filter(|wrapper_pid| {
            process_is_session_wrapper(*wrapper_pid)
                && process_matches_session_start(*wrapper_pid, record.started_at_ms)
        })
}

/// records written before `wrapper_pid` existed encoded it in the session id.
fn legacy_wrapper_pid_from_session_id(session_id: &str) -> Option<u32> {
    session_id.rsplit_once('-')?.1.parse().ok()
}

/// reads the process's own argv instead of asking `ps` to render it, because a
/// session's process tree is not always allowed to execute `ps`, and `stop`
/// runs inside exactly those trees.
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

/// a wrapper starts, then writes its session record, so the original wrapper's
/// kernel start time sits just before the session's. A recycled pid started
/// later (or far earlier) fails this.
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
    #[cfg(target_os = "linux")]
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    let environment: Vec<_> = linux_proc_entries(&bytes).collect();
    #[cfg(not(target_os = "linux"))]
    let Ok(environment) = process_environment(pid) else {
        return false;
    };
    environment_is_owned_by_session(&environment, session_id, machine_id)
        && state_dir_matches(
            environment_value(&environment, b"TM_HOME"),
            crate::paths::state_dir().ok().as_deref(),
        )
}

/// returns a process's argv as reported by the kernel.
///
/// macOS may withhold a foreign process's environment while still returning
/// argv, so process identity that must remain observable belongs in argv.
#[cfg(target_os = "macos")]
pub(crate) fn process_arguments(pid: u32) -> io::Result<Vec<Vec<u8>>> {
    Ok(process_command_line(pid)?.arguments)
}

#[cfg(target_os = "linux")]
pub(crate) fn process_arguments(pid: u32) -> io::Result<Vec<Vec<u8>>> {
    read_linux_proc_entries(pid, "cmdline")
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_arguments(_pid: u32) -> io::Result<Vec<Vec<u8>>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process argument lookup is unsupported",
    ))
}

/// compact ids are only unique together with their machine assignment. Legacy
/// ids remain globally self-identifying, so old live processes without the new
/// marker keep working during migration.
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

/// A process belongs to this Team Machine only when it resolves the same state
/// directory. Fixed ids such as `coordinator` carry no machine marker, so
/// without this an isolated daemon under a temp `TM_HOME` stopping its own
/// `coordinator` also signalled the real one. A process without `TM_HOME`
/// uses the login user's default, never its own `HOME`: agy sessions replace
/// `HOME` with an account home. A state directory that cannot be resolved
/// proves nothing, so it never matches: this gates signals.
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
    environment.iter().find_map(|entry| {
        let entry = entry.as_ref();
        let split = entry.iter().position(|byte| *byte == b'=')?;
        let (entry_key, value) = entry.split_at(split);
        let value = value.get(1..)?;
        (entry_key == key).then_some(value)
    })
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

// proc_info list types from <sys/proc_info.h>; libc does not export them.
#[cfg(target_os = "macos")]
const PROC_ALL_PIDS: u32 = 1;
#[cfg(target_os = "macos")]
const PROC_UID_ONLY: u32 = 4;

/// every pid, live or zombie, whose effective uid is ours: the credential a
/// process acts with, and the one the kernel checks before handing out its
/// arguments. the kernel filters the list itself, so a process acting as
/// another user (root's sshd, or a sudo our user started) never needs a
/// per-process read, which it would refuse.
#[cfg(target_os = "macos")]
pub(crate) fn same_user_pids() -> io::Result<Vec<u32>> {
    list_pids(PROC_UID_ONLY, unsafe { libc::geteuid() })
}

/// `proc_listpids` returns bytes. a full buffer may have been cut short, so it
/// grows until the kernel leaves room, which proves the list complete.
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

#[cfg(target_os = "macos")]
fn process_environment(pid: u32) -> io::Result<Vec<Vec<u8>>> {
    Ok(process_command_line(pid)?.environment)
}

#[cfg(target_os = "macos")]
struct CommandLine {
    executable: Vec<u8>,
    arguments: Vec<Vec<u8>>,
    environment: Vec<Vec<u8>>,
}

#[cfg(target_os = "macos")]
fn process_command_line(pid: u32) -> io::Result<CommandLine> {
    // XNU omits environment variables for code-signing-restricted targets
    // unless the caller has a private entitlement. Session ownership is only
    // established when the marker is actually present in the returned data.
    let raw_pid = pid;
    let pid = i32::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid exceeds pid_t"))?;
    // KERN_PROCARGS2 is a size-then-fetch pair, and the region it measures is
    // rewritten while the target execs. A fetch that lands in that window
    // returns EIO against a perfectly healthy process — reproduced under load,
    // roughly one run in three. Retry rather than report the process
    // unreadable, because callers treat "unreadable" as a real answer.
    // Back-to-back retries are useless here: they all land inside the same
    // exec window, which is microseconds wide but wider than four syscalls.
    // Backing off spans it.
    for attempt in 0..5 {
        match read_procargs2(pid) {
            Ok(buffer) => return parse_macos_procargs(&buffer),
            Err(error) if attempt < 4 && procargs2_retryable(raw_pid, &error) => {}
            Err(error) => return Err(error),
        }
        std::thread::sleep(std::time::Duration::from_millis(2 << attempt));
    }
    unreachable!("the final procargs2 attempt returns its error")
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
fn read_procargs2(pid: i32) -> io::Result<Vec<u8>> {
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
    // Slack for growth between the two calls, which is the race itself.
    size = size.saturating_add(4096);
    let mut buffer = vec![0u8; size];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(size);
    Ok(buffer)
}

#[cfg(target_os = "macos")]
fn parse_macos_procargs(buffer: &[u8]) -> io::Result<CommandLine> {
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
    let executable = buffer[executable_start..offset - 1].to_vec();
    skip_nuls(buffer, &mut offset);
    let mut arguments = Vec::new();
    for _ in 0..argc {
        let start = offset;
        skip_c_string(buffer, &mut offset)?;
        arguments.push(buffer[start..offset - 1].to_vec());
        // empty arguments still count toward argc.
    }

    let mut environment = Vec::new();
    while offset < buffer.len() {
        if buffer[offset] == 0 {
            offset += 1;
            continue;
        }
        let start = offset;
        skip_c_string(buffer, &mut offset)?;
        environment.push(buffer[start..offset - 1].to_vec());
        skip_nuls(buffer, &mut offset);
    }
    Ok(CommandLine {
        executable,
        arguments,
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

    // procfs reports a zero size; keep capacity across reads in a census.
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
fn process_environment(pid: u32) -> io::Result<Vec<Vec<u8>>> {
    read_linux_proc_entries(pid, "environ")
}

#[cfg(target_os = "linux")]
fn read_linux_proc_entries(pid: u32, file: &str) -> io::Result<Vec<Vec<u8>>> {
    let bytes = std::fs::read(format!("/proc/{pid}/{file}"))?;
    Ok(linux_proc_entries(&bytes).map(<[u8]>::to_vec).collect())
}

#[cfg(target_os = "linux")]
fn linux_proc_entries(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == 0)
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
}
