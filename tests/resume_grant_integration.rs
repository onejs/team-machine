//! An exited session can direct a wake caller to resume.

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

/// Fake `codex`: logs its argv plus the session env to `$ARGV_LOG`, then
/// sleeps so the session stays live until stopped. Both the relay backend
/// (`app-server`) and the TUI land here; the test tells them apart by argv.
fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn install_permissions(home: &Path) {
    fs::create_dir_all(home.join("config/permissions")).expect("permission directory");
    fs::write(
        home.join("config/permissions/resumable.yaml"),
        "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n  - action: session.send\n    scope: network\n  - action: session.control\n    scope: network\n  - action: session.stop\n    scope: network\n",
    )
    .expect("worker permission set");
    fs::write(
        home.join("config/permissions/launcher.yaml"),
        "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n  - action: session.send\n    scope: network\n  - action: session.control\n    scope: network\n  - action: session.stop\n    scope: network\n  - action: fleet.observe\n    scope: network\n  - action: session.content.read\n    scope: network\n  - action: session.summary.read\n    scope: network\n",
    )
    .expect("launcher permission set");
    fs::create_dir_all(home.join("config/principals")).expect("principal directory");
    fs::write(
        home.join("config/principals/local.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
    )
    .expect("local CLI principal");
    support::tree_fixture::convert(&home.join("config"));
}

fn isolated_tm_command(home: &Path) -> Command {
    let mut command = Command::new(tm_exe());
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"));
    for key in [
        "TM_SESSION",
        "TM_TOKEN",
        "TM_AGENT",
        "TM_PERMISSIONS",
        "TM_RUNNER",
        "TM_RUNNER_MODE",
        "TM_RUNNER_OPTIONS",
        "TM_RUNNER_SCHEMA",
        "TM_RUNNER_EXECUTION",
        "TM_LAUNCH_RECEIPT",
        "TM_LAUNCH_ACCOUNT_JSON",
    ] {
        command.env_remove(key);
    }
    command
}

struct Daemon {
    child: Child,
}

impl Daemon {
    fn spawn(home: &Path, path: &str, extra_env: &[(&str, &str)]) -> Self {
        let mut command = isolated_tm_command(home);
        command
            .args([
                "daemon",
                "serve",
                "--isolated",
                "--bind",
                "127.0.0.1",
                "--port",
                "0",
            ])
            .env("PATH", path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let child = command.spawn().expect("start isolated daemon");
        let started = Instant::now();
        while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
            .unwrap()
            .exists()
        {
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "isolated daemon never became ready"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon_support::install_daemon_client_authority(home);
        Self { child }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn wake_on_exited_session_points_at_resume() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    let repo = sandbox.path().join("proj");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(home.join("codex-empty")).unwrap();
    install_permissions(&home);
    let path = std::env::var("PATH").unwrap_or_default();
    let _daemon = Daemon::spawn(&home, &path, &[]);

    // a shell worker that exits at once.
    let script = repo.join("bye.sh");
    write_exec(&script, "#!/bin/sh\nexit 0\n");
    let output = isolated_tm_command(&home)
        .args([
            "_session",
            "--cwd",
            repo.to_str().unwrap(),
            "--config-cwd",
            repo.to_str().unwrap(),
            "--harness",
            "shell",
            "--permissions",
            "global:resumable",
            "sh",
            script.to_str().unwrap(),
        ])
        .current_dir(&repo)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .expect("run shell worker");
    assert!(output.status.success());

    let id = {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let scopes = home.join("scopes");
            let mut found = None;
            if let Ok(entries) = fs::read_dir(&scopes) {
                for scope in entries.flatten() {
                    if let Ok(sessions) = fs::read_dir(scope.path().join("sessions")) {
                        for entry in sessions.flatten() {
                            let path = entry.path();
                            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                                continue;
                            }
                            let record: Value =
                                serde_json::from_slice(&fs::read(&path).ok().unwrap_or_default())
                                    .unwrap_or(Value::Null);
                            if record.get("kind").and_then(|k| k.as_str()) == Some("worker") {
                                found = record["id"].as_str().map(str::to_string);
                            }
                        }
                    }
                }
            }
            if let Some(id) = found {
                break id;
            }
            assert!(Instant::now() < deadline, "exited worker never archived");
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let wake = isolated_tm_command(&home)
        .args(["session", "wake", &id, "-m", "are you there"])
        .current_dir(&repo)
        .output()
        .expect("wake exited worker");
    let line = String::from_utf8_lossy(&wake.stdout).trim().to_string();
    assert_eq!(
        line.lines().count(),
        1,
        "wake on an exited session answers in one line: {line:?}"
    );
    assert!(
        line.contains("exited") && line.contains(&format!("tm session resume {id}")),
        "wake names the exit and the resume command: {line:?}"
    );
}
