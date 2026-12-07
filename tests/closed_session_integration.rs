//! Real PTY lifecycle coverage for closing the terminal that launched an
//! interactive Team Machine session. Dropping the outer PTY master is the same
//! kernel event chain as closing a terminal tab: wrapper stdin gets EOF/EIO
//! and/or SIGHUP while the wrapped agent remains on Team Machine's inner PTY.

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::Value;

struct ChildGuard(Option<Box<dyn portable_pty::Child + Send + Sync>>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let Some(child) = self.0.as_mut() else {
            return;
        };
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
}

struct DaemonGuard(Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn wait_for_record(home: &Path) -> (String, Value) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(entries) = fs::read_dir(home.join("sessions")) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|v| v.to_str()) != Some("json") {
                    continue;
                }
                let value: Value =
                    serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
                if value
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("worker")
                    == "worker"
                {
                    return (value["id"].as_str().unwrap().to_string(), value);
                }
            }
        }
        assert!(Instant::now() < deadline, "worker record never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_event(path: &Path, kind: &str, timeout: Duration) {
    let needle = format!("\"kind\":\"{kind}\"");
    let deadline = Instant::now() + timeout;
    loop {
        if fs::read_to_string(path).is_ok_and(|text| text.contains(&needle)) {
            return;
        }
        assert!(Instant::now() < deadline, "event `{kind}` never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn history(home: &Path, cwd: &Path) -> Value {
    let output = Command::new(tm_exe())
        .args(["list", "--history", "--json"])
        .current_dir(cwd)
        .env("TM_HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"))
        .output()
        .expect("history");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("history json")
}

fn entry_state(history: &Value, id: &str) -> String {
    history["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["session_id"] == id)
        .and_then(|entry| entry["state"].as_str())
        .unwrap_or("missing")
        .to_string()
}

#[test]
fn terminal_window_close_remains_attachable_until_grace_expires() {
    let tmp = tempfile::tempdir_in("/tmp").expect("terminal fixture directory");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();
    support::install_local_operator_authority(&home, "closed-session");
    support::install_fixture_contract(&tm_exe(), &home);
    fs::create_dir_all(home.join("config/runners")).unwrap();
    fs::write(
        home.join("config/runners/pi-close.yaml"),
        "schema: 1\nadapter: pi\ncommand: [pi]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Pi\n",
    )
    .unwrap();
    write_exec(
        &bin.join("pi"),
        "#!/bin/sh\nif [ \"$1\" = --session ]; then\n  echo 'fake pi resumed'\n  sleep 3\n  exit 0\nfi\necho 'fake pi ready'\nwhile :; do sleep 60; done\n",
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let daemon = Command::new(tm_exe())
        .args([
            "daemon",
            "serve",
            "--isolated",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .current_dir(&repo)
        .env("TM_HOME", &home)
        .env("HOME", &home)
        .env("CODEX_HOME", home.join("codex-empty"))
        .env("PATH", &path)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start isolated daemon");
    let _daemon = DaemonGuard(daemon);
    let daemon_deadline = Instant::now() + Duration::from_secs(10);
    while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
        .unwrap()
        .exists()
    {
        assert!(
            Instant::now() < daemon_deadline,
            "isolated daemon never became ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    daemon_support::install_daemon_client_authority(&home);
    fs::write(
        home.join("config/config.yaml"),
        r#"{"session":{"terminal_close_grace":"2s"}}"#,
    )
    .unwrap();
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open outer terminal PTY");
    let mut command = CommandBuilder::new(tm_exe());
    command.args([
        "_session",
        "--cwd",
        repo.to_str().unwrap(),
        "--config-cwd",
        repo.to_str().unwrap(),
        "--harness",
        "pi",
        "--permissions",
        "global:closed-session",
        "pi",
    ]);
    command.cwd(&repo);
    command.env("TM_HOME", &home);
    command.env("HOME", &home);
    command.env("TM_RUNNER", "pi-close");
    command.env("TM_RUNNER_MODE", "terminal");
    command.env("TM_RUNNER_OPTIONS", "{}");
    command.env(
        "TM_RUNNER_SCHEMA",
        r#"{"presentation":{"label":"Pi","description":null,"icon":null,"create_session":false},"options":{}}"#,
    );
    command.env("PATH", &path);
    command.env_remove("TM_SESSION");
    command.env_remove("TM_TOKEN");
    command.env_remove("TM_AGENT");
    command.env_remove("TM_LAUNCH_ACCOUNT_JSON");
    let mut wrapper = ChildGuard(Some(
        pair.slave
            .spawn_command(command)
            .expect("spawn interactive team-machine"),
    ));
    drop(pair.slave);

    let (id, record) = wait_for_record(&home);
    let events_path = PathBuf::from(record["events_path"].as_str().unwrap());
    let socket_path = PathBuf::from(record["socket_path"].as_str().unwrap());

    let ready_deadline = Instant::now() + Duration::from_secs(2);
    while UnixStream::connect(&socket_path).is_err() {
        assert!(
            Instant::now() < ready_deadline,
            "control socket never became ready"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Control binding happens just before the input proxy and signal handlers;
    // let that final startup slice complete before dropping the outer PTY.
    std::thread::sleep(Duration::from_millis(100));

    // publish a native id so resume last can find the detached session.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let row = format!(
        "{{\"kind\":\"activity\",\"ts_ms\":{now},\"source\":\"test\",\"confidence\":\"exact\",\"type\":\"user_message\",\"text\":\"close fixture\",\"session_id\":\"pi-close-native\",\"message_id\":null}}\n"
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&events_path)
        .unwrap()
        .write_all(row.as_bytes())
        .unwrap();

    // This is the real terminal-close event: all outer terminal master fds go
    // away while the Team Machine wrapper + inner agent PTY continue running.
    drop(pair.master);
    wait_for_event(&events_path, "terminal_detached", Duration::from_secs(2));

    assert_eq!(entry_state(&history(&home, &repo), &id), "detached");
    assert!(
        wrapper.0.as_mut().unwrap().try_wait().unwrap().is_none(),
        "wrapper died during grace"
    );
    let during_grace = Command::new(tm_exe())
        .args(["session", "resume", "last"])
        .current_dir(&repo)
        .env("TM_HOME", &home)
        .env("CODEX_HOME", home.join("codex-empty"))
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .output()
        .expect("resume last during grace");
    assert!(during_grace.status.success());
    let during_grace = String::from_utf8_lossy(&during_grace.stdout);
    assert!(
        during_grace.contains(&format!("is live; run `tm attach {id}`")),
        "{during_grace}"
    );
    let mut socket = UnixStream::connect(&socket_path).expect("detached control socket accepts");
    socket
        .write_all(b"{\"kind\":\"term_input\",\"bytes_b64\":\"\"}\n")
        .unwrap();
    let mut reply = String::new();
    BufReader::new(socket).read_line(&mut reply).unwrap();
    assert_eq!(reply.trim(), "ok", "detached session remains attachable");

    let deadline = Instant::now() + Duration::from_secs(7);
    while wrapper.0.as_mut().unwrap().try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "wrapper did not close after grace"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(entry_state(&history(&home, &repo), &id), "closed");
    assert!(
        !socket_path.exists(),
        "expired session must not leave a phantom socket"
    );
}
