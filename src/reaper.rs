//! one mechanism for reaping detached, fire-and-forget child processes.
//!
//! several long-lived helpers are spawned with `setsid()` so they survive the
//! caller's terminal/session teardown: daemon-launched `tm _session` workers,
//! the always-on coordinator, the cloudflare tunnel supervisor, and artifact
//! final-sync. `setsid()` gives the
//! child a fresh session but does not move it — the spawner stays its
//! parent. so when such a child exits, the kernel keeps it as a `<defunct>`
//! zombie until someone calls `wait()` on it. inside a process that never
//! exits (`tm serve`) those zombies accumulate indefinitely; on the
//! owner's Mac mini weeks of them exhausted the process table until `fork()`
//! returned EAGAIN machine-wide (no new terminals, ssh dead) and only killing
//! the daemon recovered it.
//!
//! hand every detached child to [`reap_detached`] immediately after spawn. it
//! parks one background thread on `wait()` so the kernel releases the zombie
//! the instant the child exits — whether that's milliseconds later (final-sync)
//! or days later (a supervisor). this is the single reaping path for
//! fire-and-forget children.

use std::process::Child;
use std::thread::{self, JoinHandle};

/// reap a detached child in the background. returns the join handle for the few
/// callers that want to observe teardown; most spawn-and-forget and drop it.
pub fn reap_detached(child: Child) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    })
}

/// exec leaves the children attached to the daemon but discards their waiters.
pub(crate) fn reap_inherited_children() -> anyhow::Result<()> {
    let daemon_pid = std::process::id();
    for child in crate::process_hygiene::scan_ps()?
        .into_iter()
        .filter(|child| child.ppid == daemon_pid)
    {
        let pid = child.pid as libc::pid_t;
        // confirm custody before the daemon starts creating new children.
        if unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != 0 {
            continue;
        }
        thread::spawn(move || {
            loop {
                let result = unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
                if result >= 0
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    break;
                }
            }
        });
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn detached_reaping_collects_exited_children() {
        // spawn a short-lived child through the reaper and prove no zombie is left
        // behind: after the child exits, waiting on its pid must fail with ECHILD
        // (the reaper already reaped it) rather than report a zombie we could still
        // collect ourselves.
        {
            let child = Command::new("true").spawn().expect("spawn `true`");
            let pid = child.id() as i32;
            let handle = reap_detached(child);
            handle.join().expect("reaper thread joined");

            // the reaper owns the only wait rights; a second waitpid must see the
            // pid already gone (ECHILD), i.e. no lingering zombie in our table.
            let mut status = 0;
            let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            assert_eq!(rc, -1, "child should already be reaped, not still waitable");
            let errno = std::io::Error::last_os_error().raw_os_error();
            assert_eq!(errno, Some(libc::ECHILD), "expected ECHILD after reaping");
        }

        // a detached child stays live until released, then the background waiter
        // collects it within the budget and leaves no waitable zombie.
        (|| {
            use std::io::{BufRead, BufReader, Write};
            use std::os::unix::process::CommandExt;
            use std::process::Stdio;
            use std::sync::mpsc;

            let mut cmd = Command::new("sh");
            cmd.args(["-c", "printf 'ready\\n'; read release"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = cmd.spawn().expect("spawn detached child");
            let pid = child.id() as i32;
            let mut input = child.stdin.take().expect("child stdin");
            let mut output = BufReader::new(child.stdout.take().expect("child stdout"));
            let mut ready = String::new();
            output.read_line(&mut ready).expect("child ready signal");
            assert_eq!(ready, "ready\n");
            assert_eq!(unsafe { libc::getsid(pid) }, pid, "child is detached");
            assert!(child.try_wait().expect("child status").is_none());

            let handle = reap_detached(child);
            assert!(!handle.is_finished(), "waiter must retain the live child");
            let (finished, completion) = mpsc::channel();
            thread::spawn(move || {
                let result = handle.join();
                let _ = finished.send(result);
            });
            input.write_all(b"release\n").expect("release child");
            completion
                .recv_timeout(Duration::from_secs(3))
                .expect("detached child collected within budget")
                .expect("reaper thread joined");

            // exit may briefly precede wait; completion is the collection boundary.
            let mut status = 0;
            let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            assert_eq!(rc, -1, "detached child should already be reaped");
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD),
                "expected ECHILD after detached child collection"
            );
        })();
    }
}
