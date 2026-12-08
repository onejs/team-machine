//! reaps detached, fire-and-forget children. `setsid()` helpers (daemon `tm _session` workers, coordinator, tunnel supervisor, artifact final-sync) stay children of the spawner, so in a process that never exits (`tm serve`) each exited child lingers as a zombie until someone calls `wait()`. unreaped zombies once exhausted the process table until `fork()` failed machine-wide.
//! hand every detached child to [`reap_detached`] right after spawn: one background thread waits on it.

use std::process::Child;
use std::thread::{self, JoinHandle};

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
        {
            let child = Command::new("true").spawn().expect("spawn `true`");
            let pid = child.id() as i32;
            let handle = reap_detached(child);
            handle.join().expect("reaper thread joined");

            let mut status = 0;
            let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            assert_eq!(rc, -1, "child should already be reaped, not still waitable");
            let errno = std::io::Error::last_os_error().raw_os_error();
            assert_eq!(errno, Some(libc::ECHILD), "expected ECHILD after reaping");
        }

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
