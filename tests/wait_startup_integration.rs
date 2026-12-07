#![cfg(unix)]

mod support;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
struct Home(tempfile::TempDir, PathBuf);

impl Home {
    fn new() -> Self {
        // shared Cargo output can change while the supervisor starts. keep
        // this fixture's binary stable, and remove it with its isolated home.
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("tm");
        support::copy_fixture_executable(Path::new(env!("CARGO_BIN_EXE_tm")), &binary);
        Self(dir, binary)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.1);
        command
            .env_clear()
            .envs(std::env::vars().filter(|(key, _)| {
                !["TM_", "CLAUDE", "CODEX"]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
            }));
        command
            .env("HOME", self.0.path())
            .env("TM_HOME", self.0.path())
            .env("TM_PROCESS_HYGIENE", "0")
            .current_dir(self.0.path());
        command
    }

    fn seed(&self, id: &str, command: &str, cwd: PathBuf) -> PathBuf {
        let dir = self.0.path().join("waits");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.json"));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "id": id, "command": command, "cwd": cwd, "label": null,
                "session": null, "started_at_ms": now, "timeout_ms": 600_000,
                "state": "running", "wake_pending": false
            }))
            .unwrap(),
        )
        .unwrap();
        path
    }
}

#[test]
fn real_supervisor_acknowledges_before_watcher_completion_and_preserves_its_exit() {
    let home = Home::new();
    let id = "w-actual-completion";
    let row = home.seed(id, "read release; exit 37", home.0.path().to_path_buf());
    // the watcher has null stdin, so use a fifo for an explicit release event.
    let fifo = home.0.path().join("release");
    let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
    let mut initial: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&row).unwrap()).unwrap();
    initial["command"] = "read release < release; exit 37".into();
    std::fs::write(&row, serde_json::to_vec(&initial).unwrap()).unwrap();
    let mut supervisor = home
        .command()
        .args(["wait", "--supervise", id])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut acknowledgement = [0];
    use std::os::fd::AsRawFd;
    let mut ready = libc::pollfd {
        fd: supervisor.stdout.as_ref().unwrap().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let signalled = unsafe { libc::poll(&mut ready, 1, 30_000) };
    if signalled != 1 {
        let cancel = home
            .command()
            .args(["wait", "cancel", id])
            .output()
            .unwrap();
        supervisor.kill().ok();
        supervisor.wait().unwrap();
        panic!(
            "no supervisor acknowledgement: record={} cancel={}",
            std::fs::read_to_string(&row).unwrap(),
            String::from_utf8_lossy(&cancel.stderr)
        );
    }
    supervisor
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut acknowledgement)
        .unwrap();
    assert_eq!(acknowledgement, [1]);
    let published: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&row).unwrap()).unwrap();
    assert_eq!(published["supervisor_pid"], supervisor.id());
    assert!(published["pid"].as_u64().is_some());
    assert!(supervisor.try_wait().unwrap().is_none());
    std::fs::OpenOptions::new()
        .write(true)
        .open(fifo)
        .unwrap()
        .write_all(b"release\n")
        .unwrap();
    assert!(supervisor.wait().unwrap().success());
    let result: serde_json::Value = serde_json::from_slice(&std::fs::read(row).unwrap()).unwrap();
    assert_eq!(result["state"], "finished");
    assert_eq!(result["exit_code"], 37);
}

#[test]
fn real_supervisor_startup_failure_and_owner_cancellation_never_acknowledge_running() {
    let home = Home::new();
    let failure = "w-actual-failure";
    let path = home.seed(
        failure,
        "touch should-not-run",
        home.0.path().join("missing-cwd"),
    );
    let output = home
        .command()
        .args(["wait", "--supervise", failure])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let failed: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(failed["state"], "failed");
    assert!(
        std::fs::read_to_string(home.0.path().join("waits").join(format!("{failure}.log")))
            .unwrap()
            .contains("could not start command")
    );

    let cancelled = "w-actual-cancel";
    let path = home.seed(
        cancelled,
        "touch should-not-run",
        home.0.path().to_path_buf(),
    );
    assert!(
        home.command()
            .args(["wait", "cancel", cancelled])
            .output()
            .unwrap()
            .status
            .success()
    );
    let output = home
        .command()
        .args(["wait", "--supervise", cancelled])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    let row: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["exit_code"], 130);
    assert!(!home.0.path().join("should-not-run").exists());
}
