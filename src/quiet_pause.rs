//! while a quiet window is held or waiting, the configured user-owned
//! processes (`windows.quiet_pause_processes`) are stopped, then continued once
//! no quiet request remains. SIP keeps Apple's analysis daemons from being
//! unloaded, so the window defers their queue instead: stopping loses no
//! checkpoint and a stopped process is never relaunched. the journal holds each
//! stopped pid with its start time, so a continue only ever reaches a process
//! this module stopped. everything runs under the admission gate.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::windows::{WindowState, process_started_ms};

const JOURNAL: &str = "quiet-paused.json";

#[derive(Serialize, Deserialize)]
struct Stopped {
    pid: u32,
    started_ms: u64,
}

pub(crate) fn journal_exists(dir: &Path) -> bool {
    dir.join(JOURNAL).exists()
}

/// bring the stopped set in line with `state`.
/// `was_quiet` is the pruned state before the gate call, so a journal left by
/// a holder that died is continued before the next window stops its own set.
pub(crate) fn reconcile(dir: &Path, was_quiet: bool, state: &WindowState) {
    let quiet = state.has_quiet();
    let names = if quiet {
        crate::config_engine::runtime_global_engine()
            .map(|engine| engine.windows.quiet_pause_processes.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    reconcile_configured(dir, was_quiet, quiet, &names);
}

fn reconcile_configured(dir: &Path, was_quiet: bool, quiet: bool, names: &[String]) {
    let journal = dir.join(JOURNAL);
    let mut stopped: Vec<Stopped> = std::fs::read_to_string(&journal)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    if journal.exists() && !(was_quiet && quiet) {
        for entry in stopped.drain(..) {
            if process_started_ms(entry.pid) == Some(entry.started_ms) {
                // safety: signalling a pid whose start time was just verified.
                unsafe { libc::kill(entry.pid as i32, libc::SIGCONT) };
            }
        }
        let _ = std::fs::remove_file(&journal);
    }
    if quiet {
        let previous_len = stopped.len();
        stop_configured(names, &mut stopped);
        if (stopped.len() != previous_len || !journal.exists())
            && let Ok(text) = serde_json::to_string(&stopped)
        {
            let temporary = dir.join("quiet-paused.tmp");
            if std::fs::write(&temporary, text).is_ok() {
                let _ = std::fs::rename(temporary, &journal);
            }
        }
    }
}

fn stop_configured(names: &[String], stopped: &mut Vec<Stopped>) {
    if names.is_empty() {
        return;
    }
    for pid in running(names) {
        let Some(started_ms) = process_started_ms(pid) else {
            continue;
        };
        let owned = stopped
            .iter()
            .any(|entry| entry.pid == pid && entry.started_ms == started_ms);
        // safety: signalling a user-owned pid just read from the process table.
        if unsafe { libc::kill(pid as i32, libc::SIGSTOP) } == 0 && !owned {
            stopped.push(Stopped { pid, started_ms });
        }
    }
}

/// this user's processes with one of `names`, not yet stopped.
// perf: every gate call reads this while a quiet window is held or waiting. launching `ps` for it
// took 60 to 160 ms of the gate each time and far longer on a starved host; this takes under 1 ms.
#[cfg(target_os = "macos")]
fn running(names: &[String]) -> Vec<u32> {
    crate::process_env::same_user_pids()
        .unwrap_or_default()
        .into_iter()
        .filter(|&pid| {
            crate::session::read_proc_bsdinfo_once(pid)
                .ok()
                .flatten()
                .is_some_and(|info| {
                    info.pbi_status != libc::SSTOP
                        && !crate::session::bsdinfo_is_defunct(&info)
                        && names.contains(&crate::session_resources::bsd_comm_name(&info))
                })
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn running(names: &[String]) -> Vec<u32> {
    // safety: getuid has no preconditions.
    let own_uid = unsafe { libc::getuid() };
    crate::process_hygiene::scan_ps()
        .unwrap_or_default()
        .into_iter()
        .filter(|row| row.uid == own_uid && !row.zombie && !row.stopped)
        .filter(|row| {
            names
                .iter()
                .any(|name| row.comm.rsplit('/').next() == Some(name))
        })
        .map(|row| row.pid)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;
    use std::process::{Child, Command, Stdio};

    struct Process(Child);

    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn stopped(pid: u32) -> bool {
        crate::process_hygiene::scan_ps()
            .unwrap()
            .iter()
            .any(|row| row.pid == pid && row.stopped)
    }

    fn wait_for_stop(pid: u32) {
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(pid as i32, &mut status, libc::WUNTRACED) },
            pid as i32
        );
        assert!(libc::WIFSTOPPED(status));
    }

    #[test]
    fn discovers_later_processes_and_resumes_only_owned_identities() {
        const CHILD: &str = "TM_QUIET_PAUSE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let _ = std::io::stdin().read(&mut [0]);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join(format!("qp-{:x}", std::process::id()));
        // a copy: the kernel names a process after the file a symlink resolves to.
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let thread = std::thread::current();
        let test_name = thread.name().unwrap();
        let spawn = || {
            Process(
                Command::new(&executable)
                    .args(["--exact", test_name])
                    .env(CHILD, "1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        };
        let names = vec![
            executable
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string(),
        ];
        let first = spawn();
        reconcile_configured(dir.path(), false, true, &names);
        let journal = dir.path().join(JOURNAL);
        let entries: Vec<Stopped> =
            serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
        assert!(entries.iter().any(|entry| entry.pid == first.0.id()));
        wait_for_stop(first.0.id());

        let later = spawn();
        let unrelated = spawn();
        assert_eq!(
            unsafe { libc::kill(unrelated.0.id() as i32, libc::SIGSTOP) },
            0
        );
        wait_for_stop(unrelated.0.id());
        reconcile_configured(dir.path(), true, true, &names);
        let mut entries: Vec<Stopped> =
            serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|entry| entry.pid == first.0.id()));
        assert!(entries.iter().any(|entry| entry.pid == later.0.id()));
        wait_for_stop(later.0.id());
        entries.push(Stopped {
            pid: unrelated.0.id(),
            started_ms: process_started_ms(unrelated.0.id()).unwrap() + 1,
        });
        std::fs::write(&journal, serde_json::to_vec(&entries).unwrap()).unwrap();
        reconcile_configured(dir.path(), true, false, &names);
        assert!(!stopped(first.0.id()));
        assert!(!stopped(later.0.id()));
        assert!(stopped(unrelated.0.id()));
        assert!(!journal.exists());
    }
}
