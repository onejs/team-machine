//! authenticated phase release; socket paths and inherited markers confer no authority.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::windows::{self, WindowEntry, WindowKind};

fn socket_path(grant: &WindowEntry) -> PathBuf {
    // keep sockaddr_un short even when TM_HOME is deeply nested. the holder's
    // kernel identity names this endpoint, not the state directory or a marker.
    PathBuf::from("/tmp").join(format!(
        "tm-window-release-{}-{}-{}.sock",
        unsafe { libc::geteuid() },
        grant.holder_pid,
        grant.holder_started_ms
    ))
}

pub(super) fn request() -> Result<i32> {
    let Some(grant) = windows::ancestor_grant(std::process::id())? else {
        eprintln!("[tm window] release requires a live heavy ancestor grant");
        return Ok(1);
    };
    if grant.kind != WindowKind::Heavy {
        bail!("release requires a heavy ancestor grant");
    }
    request_release(&grant, "released\n")?;
    Ok(0)
}

pub(super) fn handoff(grant: &WindowEntry) -> Result<()> {
    request_release(grant, "handed off\n")
}

fn request_release(grant: &WindowEntry, expected: &str) -> Result<()> {
    let socket = UnixStream::connect(socket_path(grant))
        .context("connect to the heavy window holder for phase release")?;
    socket.set_read_timeout(Some(Duration::from_secs(35)))?;
    let mut reply = String::new();
    socket.take(64).read_to_string(&mut reply)?;
    if reply != expected {
        bail!("the heavy window holder refused phase release");
    }
    Ok(())
}

pub(super) struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub(super) fn bind(grant: &WindowEntry) -> Result<Self> {
        let path = socket_path(grant);
        let socket = UnixListener::bind(&path).context("bind window phase release socket")?;
        let listener = Self { socket, path };
        listener.socket.set_nonblocking(true)?;
        Ok(listener)
    }

    pub(super) fn accept(&self, grant: &WindowEntry) -> Result<Option<(u32, UnixStream)>> {
        let (mut socket, _) = match self.socket.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error).context("accept window phase release"),
        };
        socket.set_write_timeout(Some(Duration::from_secs(1)))?;
        // authenticate the connected process, not a pid supplied by the caller.
        // the command keeps its socket open until acknowledgement, so its
        // kernel identity and parent chain remain available for this check.
        let peer = peer_pid(&socket).ok().filter(|&pid| {
            windows::ancestor_grant(pid)
                .ok()
                .flatten()
                .is_some_and(|ancestor| {
                    ancestor.id == grant.id
                        && ancestor.holder_pid == std::process::id()
                        && ancestor.holder_started_ms == grant.holder_started_ms
                })
        });
        let Some(pid) = peer else {
            let _ = socket.write_all(b"refused\n");
            return Ok(None);
        };
        Ok(Some((pid, socket)))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn peer_pid(socket: &UnixStream) -> Result<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
        // safety: getsockopt writes only the sized pid buffer.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                std::ptr::from_mut(&mut pid).cast(),
                &mut len,
            )
        };
        if result != 0 || len as usize != std::mem::size_of_val(&pid) || pid <= 1 {
            bail!("cannot verify the phase release peer pid");
        }
        Ok(pid as u32)
    }
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
        // safety: getsockopt writes only the sized credential buffer.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::from_mut(&mut cred).cast(),
                &mut len,
            )
        };
        if result != 0 || len as usize != std::mem::size_of_val(&cred) || cred.pid <= 1 {
            bail!("cannot verify the phase release peer pid");
        }
        Ok(cred.pid as u32)
    }
}
