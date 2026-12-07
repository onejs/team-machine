use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct RestartOwner {
    pid: u32,
    started_ms: u64,
    restarting: bool,
    drained: bool,
    token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    carry_accepted: bool,
}

const LISTEN_FDS: &str = "TM_DAEMON_LISTEN_FDS";
const ACCEPTED_FDS: &str = "TM_DAEMON_ACCEPTED_FDS";

pub(crate) struct ExecRequest {
    token: String,
    executable: PathBuf,
    carry_accepted: bool,
}

pub(crate) fn requested_exec() -> Option<ExecRequest> {
    let owner = owner()?;
    if !owner.restarting {
        return None;
    }
    Some(ExecRequest {
        token: owner.token,
        executable: owner.executable?,
        carry_accepted: owner.carry_accepted,
    })
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ExecOutcome {
    pub(crate) token: String,
    pub(crate) error: Option<String>,
}

impl ExecOutcome {
    pub(crate) fn publish(&self) -> Result<()> {
        let path = crate::paths::state_dir()?.join("daemon-restart.outcome");
        crate::paths::atomic_write_private(&path, &serde_json::to_vec(self)?)
    }
}

pub(crate) struct InheritedListeners {
    pub(crate) token: String,
    pub(crate) sockets: Vec<TcpListener>,
    pub(crate) accepted: Vec<ParkedConnection>,
}

pub(crate) struct ParkedConnection {
    pub(crate) stream: TcpStream,
    pub(crate) prefix: Bytes,
}

impl InheritedListeners {
    pub(crate) fn take(addr: SocketAddr) -> Result<Option<Self>> {
        let Some(value) = std::env::var_os(LISTEN_FDS) else {
            return Ok(None);
        };
        // safety: the CLI takes the handoff before starting any worker threads.
        unsafe { std::env::remove_var(LISTEN_FDS) };
        let value = value.to_str().context("invalid daemon listener handoff")?;
        let mut fields = value.split(':');
        let pid: u32 = fields.next().context("missing handoff pid")?.parse()?;
        let token = fields.next().context("missing handoff token")?;
        anyhow::ensure!(
            pid == std::process::id(),
            "daemon listener handoff pid mismatch"
        );
        anyhow::ensure!(
            token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid daemon listener handoff token"
        );
        let expected_count =
            1 + usize::from(cfg!(target_os = "macos") && addr.ip().is_unspecified());
        let mut sockets: Vec<TcpListener> = Vec::with_capacity(expected_count);
        for field in fields {
            let fd: RawFd = field.parse()?;
            anyhow::ensure!(
                fd > libc::STDERR_FILENO
                    && sockets.len() < expected_count
                    && sockets.iter().all(|socket| socket.as_raw_fd() != fd),
                "invalid daemon listener descriptor"
            );
            let mut socket_type: libc::c_int = 0;
            let mut len = std::mem::size_of_val(&socket_type) as libc::socklen_t;
            let result = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_TYPE,
                    (&mut socket_type as *mut libc::c_int).cast(),
                    &mut len,
                )
            };
            anyhow::ensure!(
                result == 0 && socket_type == libc::SOCK_STREAM,
                "descriptor {fd} is not a stream socket"
            );
            set_cloexec(fd, true)?;
            // safety: exec passed ownership of this distinct, open listener.
            let socket = unsafe { TcpListener::from_raw_fd(fd) };
            let bound = socket.local_addr()?;
            let expected = if let Some(primary) = sockets.first() {
                crate::serve::loopback_reachable_addr(primary.local_addr()?)
            } else {
                SocketAddr::new(
                    addr.ip(),
                    if addr.port() == 0 {
                        bound.port()
                    } else {
                        addr.port()
                    },
                )
            };
            anyhow::ensure!(
                bound == expected,
                "inherited listener {bound} does not match {expected}"
            );
            socket.set_nonblocking(true)?;
            sockets.push(socket);
        }
        anyhow::ensure!(
            sockets.len() == expected_count,
            "incomplete daemon listener handoff"
        );
        let mut accepted = Vec::new();
        if let Some(value) = std::env::var_os(ACCEPTED_FDS) {
            // safety: the CLI still has no worker threads.
            unsafe { std::env::remove_var(ACCEPTED_FDS) };
            let fd: RawFd = value
                .to_str()
                .context("invalid accepted socket handoff")?
                .parse()?;
            let bounds = sockets
                .iter()
                .map(TcpListener::local_addr)
                .collect::<std::io::Result<Vec<_>>>()?;
            let mut seen: std::collections::HashSet<_> =
                sockets.iter().map(AsRawFd::as_raw_fd).collect();
            anyhow::ensure!(
                fd > libc::STDERR_FILENO && seen.insert(fd),
                "invalid accepted socket manifest"
            );
            set_cloexec(fd, true)?;
            // safety: exec passed ownership of this distinct manifest descriptor.
            let manifest = unsafe { File::from_raw_fd(fd) };
            let records: Vec<(RawFd, Vec<u8>)> =
                serde_json::from_reader(std::io::BufReader::new(manifest))
                    .context("read accepted socket manifest")?;
            for (fd, prefix) in records {
                anyhow::ensure!(
                    fd > libc::STDERR_FILENO && seen.insert(fd),
                    "invalid accepted socket descriptor"
                );
                set_cloexec(fd, true)?;
                // safety: exec passed ownership of this distinct, open socket.
                let stream = unsafe { TcpStream::from_raw_fd(fd) };
                let local = stream.local_addr()?;
                anyhow::ensure!(
                    bounds.iter().any(|bound| {
                        *bound == local
                            || bound.ip().is_unspecified() && bound.port() == local.port()
                    }),
                    "inherited socket belongs to another listener"
                );
                stream.set_nonblocking(true)?;
                accepted.push(ParkedConnection {
                    stream,
                    prefix: prefix.into(),
                });
            }
        }
        Ok(Some(Self {
            token: token.to_owned(),
            sockets,
            accepted,
        }))
    }
}

fn set_cloexec(fd: RawFd, enabled: bool) -> std::io::Result<()> {
    let flags = if enabled { libc::FD_CLOEXEC } else { 0 };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

impl ExecRequest {
    pub(crate) fn carries_accepted(&self) -> bool {
        self.carry_accepted
    }

    pub(crate) fn failed(self, error: String) -> ExecOutcome {
        ExecOutcome {
            token: self.token,
            error: Some(error),
        }
    }

    pub(crate) fn replace(
        self,
        addr: SocketAddr,
        isolated: bool,
        sockets: &[TcpListener],
        accepted: &[ParkedConnection],
    ) -> ExecOutcome {
        if !owner().is_some_and(|owner| owner.restarting && owner.token == self.token) {
            return self.failed("restart requester exited before handoff".to_owned());
        }
        let accepted = if self.carry_accepted { accepted } else { &[] };
        let mut handoff = format!("{}:{}", std::process::id(), self.token);
        for fd in sockets.iter().map(AsRawFd::as_raw_fd) {
            let _ = write!(&mut handoff, ":{fd}");
        }
        let mut command = std::process::Command::new(&self.executable);
        command.args([
            "daemon",
            "serve",
            "--bind",
            &addr.ip().to_string(),
            "--port",
            &addr.port().to_string(),
        ]);
        if isolated {
            command.arg("--isolated");
        }
        command.env(LISTEN_FDS, handoff);
        command.env_remove(ACCEPTED_FDS);
        let manifest = if accepted.is_empty() {
            None
        } else {
            match accepted_manifest(accepted) {
                Ok(file) => {
                    command.env(ACCEPTED_FDS, file.as_raw_fd().to_string());
                    Some(file)
                }
                Err(error) => {
                    return self.failed(format!("write accepted socket manifest: {error}"));
                }
            }
        };
        let fds: Vec<_> = sockets
            .iter()
            .map(AsRawFd::as_raw_fd)
            .chain(
                accepted
                    .iter()
                    .map(|connection| connection.stream.as_raw_fd()),
            )
            .chain(manifest.iter().map(AsRawFd::as_raw_fd))
            .collect();
        let inherit = fds.clone();
        // safety: the hook only calls fcntl on the retained descriptors.
        unsafe {
            command.pre_exec(move || {
                for &fd in &inherit {
                    set_cloexec(fd, false)?;
                }
                Ok(())
            });
        }
        let error = command.exec();
        for fd in fds {
            if let Err(error) = set_cloexec(fd, true) {
                tracing::error!("restore close-on-exec for socket {fd}: {error}");
            }
        }
        let error = format!("execute {}: {error}", self.executable.display());
        self.failed(error)
    }
}

fn accepted_manifest(accepted: &[ParkedConnection]) -> Result<File> {
    // buffered HTTP headers may contain credentials, so only the descriptor goes in the environment.
    let mut manifest = tempfile::tempfile()?;
    let records: Vec<_> = accepted
        .iter()
        .map(|conn| (conn.stream.as_raw_fd(), &conn.prefix[..]))
        .collect();
    serde_json::to_writer(&mut manifest, &records)?;
    manifest.rewind()?;
    Ok(manifest)
}

const LAUNCH_DRAIN_GRACE: Duration = Duration::from_secs(5);
pub(crate) const SHUTDOWN_GRACE_SECS: u32 = 60;
pub(crate) const ADMISSION_DEFERRED_EXIT: i32 = 75;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DrainOutcome {
    Ready,
    AdmissionBusy,
}

pub(crate) struct RestartGuard {
    _lock: File,
    token: String,
    stop: Arc<AtomicBool>,
    listener: Option<std::thread::JoinHandle<()>>,
}

pub(crate) fn launches_closed() -> bool {
    owner().is_some_and(|owner| owner.restarting)
}

pub(crate) fn requester_pid() -> Option<u32> {
    owner().map(|owner| owner.pid)
}

fn owner() -> Option<RestartOwner> {
    let Ok(path) = crate::paths::state_dir().map(|dir| dir.join("daemon-restart.json")) else {
        return None;
    };
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RestartOwner>(&bytes).ok())
        .filter(|owner| crate::windows::holder_alive(owner.pid, owner.started_ms))
}

impl RestartGuard {
    pub(crate) fn acquire() -> Result<Self> {
        let dir = crate::paths::state_dir()?;
        let pid = std::process::id();
        if crate::windows::ancestor_window(pid)? == Some(crate::windows::WindowKind::Quiet) {
            bail!("daemon restart cannot run inside a quiet window");
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("daemon-restart.lock"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
                bail!("another daemon restart is already in progress; no restart requested");
            }
            return Err(error).context("lock daemon restart");
        }
        let socket_path = dir.join("daemon-restart.sock");
        if socket_path.exists() {
            fs::remove_file(&socket_path)?;
        }
        let socket = UnixListener::bind(&socket_path)?;
        let token = crate::federation::random_hex(16);
        let owner = RestartOwner {
            pid,
            started_ms: crate::windows::process_started_ms(pid)
                .context("read daemon restart owner start time")?,
            restarting: false,
            drained: false,
            token: token.clone(),
            executable: None,
            carry_accepted: false,
        };
        crate::windows::with_gate(|_| write_owner(&owner))??;
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let proof = token.clone();
        let listener = std::thread::spawn(move || {
            for stream in socket.incoming() {
                if done.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(mut stream) = stream {
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = stream.write_all(proof.as_bytes());
                }
            }
        });
        Ok(Self {
            _lock: lock,
            token,
            stop,
            listener: Some(listener),
        })
    }

    pub(crate) fn drain(&self) -> Result<DrainOutcome> {
        self.drain_with_timeout(LAUNCH_DRAIN_GRACE)
    }

    pub(crate) fn drain_with_timeout(&self, wait: Duration) -> Result<DrainOutcome> {
        let deadline = Instant::now() + wait;
        while !close_admission(false)? {
            if Instant::now() >= deadline {
                return Ok(DrainOutcome::AdmissionBusy);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let client = crate::commands::federated::DaemonClient::load_without_waiting()?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                eprintln!("daemon restart: proceeding after the launch drain grace");
                return Ok(DrainOutcome::Ready);
            }
            let inventory = client
                .get_json_with_timeout::<crate::spawn_inventory::SpawnInventoryResponse>(
                    "/api/spawn/inventory",
                    remaining,
                )?;
            if inventory.spawns.is_empty() && !crate::commands::respawn::executors_in_flight()? {
                return Ok(DrainOutcome::Ready);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(100)));
        }
    }

    pub(crate) fn advertised(&self) -> bool {
        crate::paths::state_dir()
            .ok()
            .and_then(|dir| fs::read_to_string(dir.join("daemon-restart.advertised")).ok())
            .is_some_and(|token| token == self.token)
    }

    pub(crate) fn request_exec(&self, executable: &Path, carry_accepted: bool) -> Result<()> {
        crate::windows::with_gate(|_| -> Result<()> {
            let mut owner = owner()
                .filter(|owner| owner.token == self.token && owner.restarting)
                .context("daemon restart no longer owns admission")?;
            owner.executable = Some(executable.to_owned());
            owner.carry_accepted = carry_accepted;
            write_owner(&owner)
        })?
    }

    pub(crate) fn exec_outcome(&self) -> Option<ExecOutcome> {
        let path = crate::paths::state_dir()
            .ok()?
            .join("daemon-restart.outcome");
        serde_json::from_slice::<ExecOutcome>(&fs::read(path).ok()?)
            .ok()
            .filter(|outcome| outcome.token == self.token)
    }

    pub(crate) fn wait_for_drain(&self, pid: i32, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline
            && crate::session::pid_is_live(pid as u32)
            && !owner().is_some_and(|owner| owner.drained)
        {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for RestartGuard {
    fn drop(&mut self) {
        if let Ok(dir) = crate::paths::state_dir() {
            let _ = fs::remove_file(dir.join("daemon-restart.json"));
            self.stop.store(true, Ordering::Relaxed);
            let _ = UnixStream::connect(dir.join("daemon-restart.sock"));
            if let Some(listener) = self.listener.take() {
                let _ = listener.join();
            }
            let _ = fs::remove_file(dir.join("daemon-restart.sock"));
            let _ = fs::remove_file(dir.join("daemon-restart.advertised"));
            let _ = fs::remove_file(dir.join("daemon-restart.outcome"));
        }
    }
}

pub(crate) fn close_admission(drained: bool) -> Result<bool> {
    let Some(mut owner) = owner() else {
        return Ok(true);
    };
    crate::windows::try_restart(owner.restarting, || {
        owner.restarting = true;
        owner.drained = drained;
        write_owner(&owner)
    })
}

fn write_owner(owner: &RestartOwner) -> Result<()> {
    let path = crate::paths::state_dir()?.join("daemon-restart.json");
    let next = path.with_extension("next");
    fs::write(&next, serde_json::to_vec(owner)?)?;
    fs::rename(next, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_returns_admission_busy_when_admission_lock_is_held_between_select_and_drain() {
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
        let restart_guard = RestartGuard::acquire().expect("acquire restart guard");

        let admission_lock =
            crate::session_id::FileLock::acquire(&home.join("windows/admission.lock"))
                .expect("hold admission lock");

        let outcome = restart_guard
            .drain_with_timeout(Duration::from_millis(20))
            .expect("drain returns typed outcome instead of error");
        assert_eq!(outcome, DrainOutcome::AdmissionBusy);

        drop(admission_lock);
        assert!(
            close_admission(false).expect("close admission after lock release"),
            "close_admission succeeds once admission lock clears"
        );
    }
}
