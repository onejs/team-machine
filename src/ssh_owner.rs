use anyhow::Result;

pub(crate) fn startup() -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        // disposable state hooks share their candidate's lifetime; permanent
        // shell hooks must keep the stable installed path.
        let disposable = std::env::var_os("TM_HOME").is_some_and(|home| {
            crate::serve::require_disposable_state_home(
                std::path::Path::new(&home),
                "session shell startup",
            )
            .is_ok()
        });
        let executable = if disposable {
            std::env::current_exe()?
        } else {
            crate::paths::installed_binary()?
        };
        let executable = executable.to_string_lossy().replace('\'', "'\\''");
        Ok(format!(
            "if [ -n \"${{SSH_CONNECTION:-}}\" ] && [ -z \"${{TM_SSH_OWNER:-}}\" ]; then\n\
             TM_SSH_OWNER=$$; export TM_SSH_OWNER\n\
             case $- in\n\
             *i*) ;;\n\
             *) '{executable}' _ssh-owner \"$$\" \"$PPID\" || exit $? ;;\n\
             esac\n\
             fi"
        ))
    }
    #[cfg(not(target_os = "macos"))]
    Ok(String::new())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn run(_shell: u32, _transport: u32, _watch: bool) -> Result<i32> {
    anyhow::bail!("native ssh command ownership requires macOS");
}

#[cfg(target_os = "macos")]
pub(crate) fn run(shell: u32, transport: u32, watch: bool) -> Result<i32> {
    use anyhow::{Context, bail};
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};

    let info = crate::session::proc_bsdinfo(shell).context("ssh shell is not live")?;
    if shell <= 1 || transport <= 1 || info.pbi_ppid != transport {
        bail!("ssh shell does not belong to the supplied transport");
    }
    // safety: reads this process's effective uid and direct parent.
    if info.pbi_uid != unsafe { libc::geteuid() }
        || (!watch && shell != unsafe { libc::getppid() } as u32)
    {
        bail!("ssh ownership requires its calling shell");
    }
    if !watch {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "_ssh-owner",
                &shell.to_string(),
                &transport.to_string(),
                "--watch",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // safety: setsid is async-signal-safe. the owner must survive sshd's
        // teardown of the command session to reap its captured descendants.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().context("start ssh command owner")?;
        let mut readiness = String::new();
        BufReader::new(child.stdout.take().context("ssh owner readiness pipe")?)
            .read_line(&mut readiness)?;
        if readiness.trim() != "ready" {
            crate::session_resources::end_owned_group(&mut child);
            bail!("ssh command owner did not arm: {}", readiness.trim());
        }
        return Ok(0);
    }

    // safety: creates a queue owned by this process, wrapped immediately.
    let raw = unsafe { libc::kqueue() };
    if raw < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let queue = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut changes: Vec<libc::kevent> = [shell, transport]
        .into_iter()
        .map(|pid| libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT | libc::NOTE_EXITSTATUS,
            data: 0,
            udata: std::ptr::null_mut(),
        })
        .collect();
    // safety: registers two process exits; no pointer is retained by kevent.
    if unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            changes.as_mut_ptr(),
            changes.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    } < 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let anchored = Arc::new(Mutex::new(HashMap::new()));
    let root_start = crate::windows::process_started_ms(shell)
        .context("ssh shell exited before ownership armed")?;
    let mut descendants = crate::pty::arm_fork_watch(shell, Arc::clone(&anchored));
    println!("ready");
    std::io::stdout().flush()?;
    // readiness is the only output; do not retain the ssh output channel.
    let sink = std::fs::OpenOptions::new().write(true).open("/dev/null")?;
    unsafe { libc::dup2(sink.as_raw_fd(), libc::STDOUT_FILENO) };
    loop {
        let mut events = [changes[0]; 2];
        let count = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as i32,
                std::ptr::null(),
            )
        };
        if count < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        let finished = count >= 0
            && events[..count as usize].iter().any(|event| {
                event.ident == shell as libc::uintptr_t
                    && event.flags & libc::EV_ERROR == 0
                    && libc::WIFEXITED(event.data as i32)
            });
        descendants.stop();
        if !finished {
            // census attached children before signaling the root; the watch
            // additionally retains descendants that have already reparented.
            crate::pty::end_process_tree(shell, Some(root_start));
            let starts: Vec<_> = anchored
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .iter()
                .map(|(&pid, &start)| (pid, start))
                .collect();
            crate::pty::end_captured_processes(&starts);
        }
        if count < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        return Ok(0);
    }
}
