#![cfg(unix)]

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::Duration;

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("isolated TM_HOME"),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
        command
            .env_clear()
            .envs(std::env::vars().filter(|(key, _)| {
                !["TM_", "CLAUDE", "CODEX"]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
            }));
        command
            .env("HOME", self.dir.path())
            .env("TM_HOME", self.dir.path())
            .env("TM_PROCESS_HYGIENE", "0")
            .current_dir(self.dir.path());
        command
    }

    fn arm(&self, session: &str, watcher: &str) -> Output {
        self.command()
            .args(["wait", "--exec", watcher, "--timeout", "10m", "--json"])
            .args(["--session", session])
            .output()
            .expect("run tm wait")
    }

    fn arm_job(&self, session: &str, watcher: &str) -> String {
        let output = self.arm(session, watcher);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("wait json");
        value["id"].as_str().expect("job id").to_string()
    }

    fn lock_path(&self, job: &str) -> PathBuf {
        self.dir.path().join("waits").join(format!("{job}.lock"))
    }
}

/// holds a record's flock the way a slow publisher would.
fn hold(path: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .expect("open record lock");
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}

/// a registration that does not finish is the bug, so a bounded wait on the
/// real process is the failure detector, not a tolerance.
fn finishes(home: &Home, session: &str, watcher: &str) -> Output {
    let (sender, receiver) = mpsc::channel();
    let child = home
        .command()
        .args(["wait", "--exec", watcher, "--timeout", "10m", "--json"])
        .args(["--session", session])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn tm wait");
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    match receiver.recv_timeout(Duration::from_secs(30)) {
        Ok(output) => output.expect("tm wait output"),
        Err(_) => {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            panic!("tm wait registration blocked behind an unrelated record lock");
        }
    }
}

#[test]
fn registration_ignores_unrelated_record_locks_and_keeps_same_watcher_refusal() {
    let home = Home::new();
    let own = home.arm_job("p-own", "sleep 600");
    let unrelated = home.arm_job("p-other", "sleep 601");

    let held = hold(&home.lock_path(&unrelated));

    // a different session and watcher registers while the unrelated record is locked.
    let fresh = finishes(&home, "p-new", "sleep 602");
    assert!(
        fresh.status.success(),
        "{}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    let fresh_id = serde_json::from_slice::<serde_json::Value>(&fresh.stdout).expect("json")["id"]
        .as_str()
        .expect("job id")
        .to_string();

    // the same session's same watcher is still refused, with the unrelated lock held.
    let duplicate = finishes(&home, "p-own", "sleep   600");
    assert!(!duplicate.status.success());
    let refusal = String::from_utf8_lossy(&duplicate.stderr);
    assert!(
        refusal.contains(&format!("job {own} already watches")),
        "{refusal}"
    );

    drop(held);
    for job in [own, unrelated, fresh_id] {
        let cancelled = home
            .command()
            .args(["wait", "cancel", &job])
            .output()
            .expect("cancel wait");
        assert!(
            cancelled.status.success(),
            "{}",
            String::from_utf8_lossy(&cancelled.stderr)
        );
    }
}
