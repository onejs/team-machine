use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tempfile::TempDir;

/// the child keeps its eventual harness pid but cannot execute the payload
/// until the wrapper has published both its actor record and control socket.
pub(crate) struct ChildStartup {
    path: PathBuf,
    directory: Option<TempDir>,
    ready: Option<SyncSender<TempDir>>,
}

impl ChildStartup {
    pub(crate) fn new() -> Result<Self> {
        // macos's per-user temp path can exceed sockaddr_un's path limit.
        let directory = tempfile::Builder::new()
            .prefix("tm-child-")
            .tempdir_in("/tmp")
            .context("create child startup directory")?;
        let path = directory.path().join("ready.sock");
        let listener = UnixListener::bind(&path).context("bind child startup socket")?;
        let (ready, released) = sync_channel::<TempDir>(1);
        std::thread::Builder::new()
            .name("child-startup".into())
            .spawn(move || {
                let Ok(_directory) = released.recv() else {
                    return;
                };
                if let Ok((mut child, _)) = listener.accept()
                    && child.write_all(&[1]).is_ok()
                {
                    let mut connected = [0];
                    let _ = child.read_exact(&mut connected);
                }
            })
            .context("start child startup gate")?;
        Ok(Self {
            path,
            directory: Some(directory),
            ready: Some(ready),
        })
    }

    pub(crate) fn capture_output(&self) -> Result<OutputCapture> {
        let directory = self.path.parent().context("missing startup directory")?;
        let listeners = [
            UnixListener::bind(directory.join("stdout.sock"))?,
            UnixListener::bind(directory.join("stderr.sock"))?,
        ];
        Ok(OutputCapture { listeners })
    }

    pub(crate) fn output_directory(&self) -> &Path {
        self.path.parent().expect("startup directory")
    }

    pub(crate) fn wrap(&self, command: Vec<OsString>) -> Result<Vec<OsString>> {
        let mut argv = vec![
            crate::paths::running_binary()?.into_os_string(),
            "_session-child".into(),
            "--ready-socket".into(),
            self.path.as_os_str().into(),
            "--".into(),
        ];
        argv.extend(command);
        Ok(argv)
    }

    pub(crate) fn release(mut self) -> Result<Self> {
        self.ready
            .take()
            .context("child startup gate already released")?
            .send(self.directory.take().context("missing startup directory")?)
            .map_err(|_| anyhow::anyhow!("child startup gate closed before readiness"))?;
        Ok(self)
    }
}

impl Drop for ChildStartup {
    fn drop(&mut self) {
        self.ready.take();
        // if the helper failed to connect, unblock the released listener when
        // the wrapper exits. the private directory is then dropped by it.
        if self.directory.is_none() {
            let _ = UnixStream::connect(&self.path);
        }
    }
}

pub(crate) fn run(socket: &Path, command: &[OsString]) -> Result<i32> {
    let (executable, _) = command.split_first().context("missing child command")?;
    let mut parent = UnixStream::connect(socket).context("connect child startup gate")?;
    wait_for_readiness(&mut parent, Duration::from_secs(90))?;
    let session = std::env::var("TM_SESSION").context("missing child actor session")?;
    let token = std::env::var("TM_TOKEN").context("missing child actor bearer")?;
    crate::authorization::verified_session_actor(&session, &token, crate::events::now_ms())?;
    if let Some(directory) = std::env::var_os(OUTPUT_DIRECTORY_ENV) {
        for (name, fd) in [("stdout.sock", 1), ("stderr.sock", 2)] {
            let stream = UnixStream::connect(Path::new(&directory).join(name))?;
            if unsafe { libc::dup2(stream.as_raw_fd(), fd) } < 0 {
                return Err(std::io::Error::last_os_error()).context("redirect command stream");
            }
        }
        unsafe {
            std::env::remove_var(OUTPUT_DIRECTORY_ENV);
            std::env::remove_var(SPLIT_OUTPUT_ENV);
        }
    }
    parent.write_all(&[1])?;
    drop(parent);
    // live authority is checked after publication, even when startup selected
    // the agent identity. an old wrapper under tm must still disclaim.
    if !crate::tcc::session_may_use_computer(&session, &token) {
        if !crate::tcc::responsible_is_agent() {
            return Err(crate::tcc::exec_disclaimed(command));
        }
        return Err(std::process::Command::new(executable)
            .args(&command[1..])
            .exec())
        .with_context(|| format!("execute child command {}", executable.to_string_lossy()));
    }
    let computer_command = crate::computer::inject_mcp(command)?;
    Err(std::process::Command::new(&computer_command[0])
        .args(&computer_command[1..])
        .exec())
    .with_context(|| format!("execute child command {}", executable.to_string_lossy()))
}

fn wait_for_readiness(parent: &mut UnixStream, silence: Duration) -> Result<()> {
    // publication can stall while the wrapper remains alive. a silent gate
    // must refuse startup rather than leave an unexecuted harness forever.
    let deadline = Instant::now() + silence;
    let mut readiness = libc::pollfd {
        fd: parent.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = remaining.as_millis().min(i32::MAX as u128) as i32;
        // a blocking wait handles closed unix peers too, which macos can
        // reject when setting SO_RCVTIMEO after the peer has disconnected.
        let result = unsafe { libc::poll(&mut readiness, 1, timeout) };
        if result > 0 {
            break;
        }
        if result == 0 {
            bail!("child startup gate made no readiness progress for {silence:?}");
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error).context("wait for child startup readiness");
        }
    }
    let mut ready = [0];
    parent
        .read_exact(&mut ready)
        .context("wrapper exited before child readiness")?;
    if ready != [1] {
        bail!("invalid child readiness response");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn startup_gate_executes_after_binary_replacement() {
        const CHILD: &str = "TM_TEST_REPLACED_STARTUP_BINARY";
        if std::env::var_os(CHILD).is_some() {
            let current = std::env::current_exe().unwrap();
            let replacement = current.with_extension("replacement");
            std::fs::copy(&current, &replacement).unwrap();
            std::fs::rename(&replacement, &current).unwrap();
            let gate = ChildStartup::new().unwrap();
            let command = gate.wrap(vec!["true".into()]).unwrap();
            assert!(
                std::process::Command::new(&command[0])
                    .arg("--list")
                    .stdout(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("startup-test");
        std::fs::copy(std::env::current_exe().unwrap(), &binary).unwrap();
        let status = std::process::Command::new(binary)
            .args([
                "--exact",
                "child_startup::tests::startup_gate_executes_after_binary_replacement",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn readiness_requires_release_and_rejects_closed_or_invalid_gate() {
        let (mut child, mut wrapper) = UnixStream::pair().unwrap();
        wrapper.write_all(&[1]).unwrap();
        wait_for_readiness(&mut child, Duration::from_secs(1)).unwrap();

        let (mut child, wrapper) = UnixStream::pair().unwrap();
        drop(wrapper);
        let error = wait_for_readiness(&mut child, Duration::from_secs(1)).unwrap_err();
        assert!(error.to_string().contains("wrapper exited"));

        let (mut child, mut wrapper) = UnixStream::pair().unwrap();
        wrapper.write_all(&[2]).unwrap();
        let error = wait_for_readiness(&mut child, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.to_string(), "invalid child readiness response");
    }
}

pub(crate) const SPLIT_OUTPUT_ENV: &str = "TM_EXEC_SPLIT_OUTPUT";
pub(crate) const OUTPUT_DIRECTORY_ENV: &str = "TM_EXEC_OUTPUT_DIRECTORY";

pub(crate) struct OutputCapture {
    listeners: [UnixListener; 2],
}

pub(crate) struct OutputReader {
    pty: Box<dyn Read + Send>,
    pty_fd: RawFd,
    capture: Option<OutputCapture>,
    streams: [Option<UnixStream>; 2],
    ended: [bool; 2],
    next_stream: usize,
}

impl OutputReader {
    pub(crate) fn new(
        pty: Box<dyn Read + Send>,
        pty_fd: RawFd,
        capture: Option<OutputCapture>,
    ) -> Self {
        Self {
            pty,
            pty_fd,
            capture,
            streams: [None, None],
            ended: [false; 2],
            next_stream: 0,
        }
    }

    pub(crate) fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<(usize, Option<usize>)> {
        let Some(capture) = &self.capture else {
            return self.pty.read(buffer).map(|count| (count, None));
        };
        loop {
            let mut fds = [libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            }; 3];
            for (index, fd) in fds.iter_mut().take(2).enumerate() {
                if !self.ended[index] {
                    fd.fd = self.streams[index]
                        .as_ref()
                        .map_or(capture.listeners[index].as_raw_fd(), AsRawFd::as_raw_fd);
                }
            }
            fds[2].fd = self.pty_fd;
            if fds.iter().all(|fd| fd.fd < 0) {
                return Ok((0, None));
            }
            if unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) } < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            for turn in 0..2 {
                let index = (self.next_stream + turn) % 2;
                if fds[index].revents == 0 {
                    continue;
                }
                if self.streams[index].is_none() {
                    self.streams[index] = Some(capture.listeners[index].accept()?.0);
                    continue;
                }
                let count = self.streams[index].as_mut().unwrap().read(buffer)?;
                if count > 0 {
                    self.next_stream = 1 - index;
                    return Ok((count, Some(index)));
                }
                self.ended[index] = true;
                self.streams[index] = None;
            }
            if fds[2].revents != 0 {
                match self.pty.read(buffer) {
                    Ok(0) => self.pty_fd = -1,
                    Ok(count) => return Ok((count, None)),
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => self.pty_fd = -1,
                    Err(error) => return Err(error),
                }
                for index in 0..2 {
                    if self.streams[index].is_none() {
                        self.ended[index] = true;
                    }
                }
            }
        }
    }
}
