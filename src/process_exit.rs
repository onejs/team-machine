use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

#[cfg(target_os = "macos")]
pub(crate) fn subscribe(pid: u32) -> Result<Option<OwnedFd>> {
    // safety: new queue is immediately wrapped in its owning descriptor.
    let raw = unsafe { libc::kqueue() };
    if raw < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let queue = unsafe { OwnedFd::from_raw_fd(raw) };
    let change = libc::kevent {
        ident: pid as _,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // safety: kevent copies this process-exit registration and retains no pointer.
    if unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            &change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    } < 0
    {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(error.into());
    }
    Ok(Some(queue))
}

#[cfg(target_os = "linux")]
pub(crate) fn subscribe(pid: u32) -> Result<Option<OwnedFd>> {
    // safety: pidfd_open returns a new owned descriptor for this exact process.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
    if raw < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(error.into());
    }
    Ok(Some(unsafe { OwnedFd::from_raw_fd(raw) }))
}

pub(crate) fn wait(pid: u32, timeout_ms: Option<u64>) -> Result<i32> {
    if pid == 0 || pid > i32::MAX as u32 {
        bail!("--pid needs a positive process id");
    }
    if timeout_ms.is_some_and(|ms| ms == 0 || ms > 12 * 60 * 60 * 1000) {
        bail!("process exit timeout must be positive and no longer than 12h");
    }
    let Some(event) = subscribe(pid)? else {
        if crate::session::pid_is_live(pid) {
            return wait_while_live(pid, timeout_ms);
        }
        println!("process {pid} is already absent; read the original command receipt");
        return Ok(0);
    };
    println!("waiting for process {pid} exit");
    if wait_event(&event, timeout_ms.map(Duration::from_millis))? {
        println!("process {pid} exited; read the original command receipt for its status");
        Ok(0)
    } else {
        eprintln!("process {pid} is still running at the deadline");
        Ok(1)
    }
}

pub(crate) fn wait_event(event: &OwnedFd, timeout: Option<Duration>) -> Result<bool> {
    let mut fd = libc::pollfd {
        fd: event.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    loop {
        let timeout = deadline.map_or(-1, |end| {
            end.saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128) as i32
        });
        // safety: the event descriptor remains owned throughout this blocking wait.
        let result = unsafe { libc::poll(&mut fd, 1, timeout) };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        if result == 0 && deadline.is_some_and(|end| Instant::now() >= end) {
            return Ok(false);
        }
        if fd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
            bail!("process exit subscription failed");
        }
        if fd.revents & libc::POLLIN != 0 {
            return Ok(true);
        }
    }
}

pub(crate) fn wait_child_until(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Result<Option<std::process::ExitStatus>> {
    if let Some(status) = child.try_wait()? {
        return Ok(Some(status));
    }
    if let Some(event) = subscribe(child.id())? {
        wait_event(
            &event,
            Some(deadline.saturating_duration_since(Instant::now())),
        )?;
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        // macos can deliver note_exit before waitpid can reap the child.
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
}

fn wait_while_live(pid: u32, timeout_ms: Option<u64>) -> Result<i32> {
    println!("waiting for process {pid} exit");
    let deadline =
        timeout_ms.map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
    loop {
        if !crate::session::pid_is_live(pid) {
            println!("process {pid} exited; read the original command receipt for its status");
            return Ok(0);
        }
        if deadline.is_some_and(|end| std::time::Instant::now() >= end) {
            eprintln!("process {pid} is still running at the deadline");
            return Ok(1);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
