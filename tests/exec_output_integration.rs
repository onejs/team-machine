//! command waits preserve exact bytes and use owner completion rather than presentation rows.

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

fn command_home() -> tempfile::TempDir {
    // command wrappers bind unix sockets; nested build tmpdirs can exceed SUN_LEN.
    let home = tempfile::Builder::new()
        .prefix("xo-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = home
        .path()
        .canonicalize()
        .unwrap()
        .join("sessions/m001.sock");
    assert!(
        socket.as_os_str().len() < 104,
        "fixture socket path: {socket:?}"
    );
    home
}

fn startup_diagnostics(home: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(home.join("scopes/home/logs")) else {
        return "no fixture startup logs".into();
    };
    let mut logs = String::new();
    for entry in entries.flatten() {
        if !entry.file_name().as_encoded_bytes().ends_with(b".run.log") {
            continue;
        }
        let mut bytes = Vec::new();
        if let Ok(file) = std::fs::File::open(entry.path()) {
            file.take(8192).read_to_end(&mut bytes).unwrap();
        }
        logs.push_str(&format!(
            "\n{}: {}",
            entry.path().display(),
            String::from_utf8_lossy(&bytes)
        ));
    }
    logs
}

fn isolated_command(home: &Path) -> Command {
    let mut command = Command::new(home.join("bin/tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            command.env_remove(key);
        }
    }
    command
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("CODEX_HOME", home.join("empty-codex"))
        .current_dir(home)
        .stdin(Stdio::null());
    command
}

struct IsolatedDaemon {
    child: std::process::Child,
    home: std::path::PathBuf,
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        let _ = isolated_command(&self.home)
            .args(["stop", "--all"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_isolated_daemon(home: &Path) -> IsolatedDaemon {
    let child = isolated_command(home)
        .args([
            "daemon",
            "serve",
            "--isolated",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .env(
            "TM_TEST_MACHINE_LOAD_JSON",
            daemon_support::TEST_MACHINE_LOAD_JSON,
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut daemon = IsolatedDaemon {
        child,
        home: home.to_path_buf(),
    };
    let start = std::time::Instant::now();
    while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
        .unwrap()
        .exists()
    {
        assert!(
            daemon.child.try_wait().unwrap().is_none(),
            "isolated daemon exited during startup"
        );
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "isolated daemon failed to publish readiness"
        );
        thread::sleep(Duration::from_millis(50));
    }
    daemon_support::install_daemon_client_authority(home);
    daemon
}

fn local_machine_id(home: &Path) -> String {
    let raw = std::fs::read_to_string(home.join("machine.json")).expect("machine identity");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("parse machine identity");
    value["id"].as_str().expect("machine id").to_string()
}

#[test]
fn exec_output_is_byte_exact_over_30mb_with_binary_and_secrets() {
    // t-mv8o8s6w-21ut0: `tm exec` lost bytes on a 34MB cat (text-lens
    // carriage-return/escape loss, secret redaction, and pty ONLCR
    // duplication under load). a deterministic 32MB payload covering every
    // mechanism must round-trip with an identical sha256.
    let home = command_home();
    support::install_fixture_executables(env!("CARGO_BIN_EXE_tm").as_ref(), home.path());
    support::install_local_operator_authority(home.path(), "worker");
    let _daemon = start_isolated_daemon(home.path());
    let machine = local_machine_id(home.path());
    let payload = home.path().join("payload.bin");
    let generate = isolated_command(home.path())
        .args([
            "run", "--wait", "--machine",
            &machine, "--permissions", "global:worker", "--wait-timeout",
            "120s",
            "--",
            "python3",
            "-c",
            &format!(
                "import random,hashlib; rng=random.Random(20261014); \
                 p=bytearray(rng.randbytes(32000000)); \
                 p[1000000:1000000+14000]=b'line1\\r\\nline2\\r\\n'*1000; \
                 p[5000000:5000000+13000]=b'\\x1b[31mred\\x1b[0m\\n'*1000; \
                 p[9000000:9000000+23500]=(b'token=ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\\n')*500; \
                 p[13000000:13000000+4000]=b'\\x00\\xff\\x80\\xfe'*1000; \
                 p=bytes(p); open(r'{}','wb').write(p); \
                 print(len(p),hashlib.sha256(p).hexdigest())",
                payload.display()
            ),
        ])
        .output()
        .unwrap();
    assert_eq!(
        generate.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&generate.stderr)
    );
    let generated = String::from_utf8_lossy(&generate.stdout);
    let mut parts = generated.split_whitespace();
    let expected_len: usize = parts.next().expect("generator prints len").parse().unwrap();
    let expected_sha = parts.next().expect("generator prints sha256").to_string();
    assert_eq!(expected_len, 32_000_000);

    let result = isolated_command(home.path())
        .args([
            "run",
            "--wait",
            "--machine",
            &machine,
            "--permissions",
            "global:worker",
            "--wait-timeout",
            "300s",
            "--",
            "cat",
            payload.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&result.stderr),
        startup_diagnostics(home.path())
    );
    assert_eq!(result.stdout.len(), expected_len, "byte count mismatch");
    use sha2::{Digest, Sha256};
    assert_eq!(
        format!("{:x}", Sha256::digest(&result.stdout)),
        expected_sha,
        "exec stdout sha256 mismatch"
    );
}

#[test]
fn local_short_command_preserves_success_and_failure_receipts() {
    // the defect's falsifier: a marker on stdout proves nothing, so the wait
    // must return the process's own 0 and its deliberate 1, and the archived
    // receipt must carry the same code.
    let home = command_home();
    support::install_fixture_executables(env!("CARGO_BIN_EXE_tm").as_ref(), home.path());
    support::install_local_operator_authority(home.path(), "worker");
    let _daemon = start_isolated_daemon(home.path());
    for (slug, script, code, expected) in [
        (
            "short-success-probe",
            "printf 'MARKER-OK'; exit 0",
            0,
            "MARKER-OK",
        ),
        (
            "short-failure-probe",
            "printf 'MARKER-FAIL'; exit 1",
            1,
            "MARKER-FAIL",
        ),
    ] {
        let result = isolated_command(home.path())
            .args([
                "run",
                "--here",
                "--in-place",
                "--slug",
                slug,
                "--no-summarizer",
                "--permissions",
                "global:worker",
                "--quiet",
                "--wait",
                "--wait-timeout",
                "10s",
                "--",
                "/bin/sh",
                "-c",
                script,
            ])
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(code),
            "slug={slug} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, expected.as_bytes());
        let mut record_dirs = vec![home.path().join("sessions")];
        record_dirs.extend(
            std::fs::read_dir(home.path().join("scopes"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|scope| scope.path().join("sessions")),
        );
        let archived = record_dirs
            .iter()
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flatten()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
            .find(|record| record["title"] == slug)
            .unwrap_or_else(|| panic!("slug={slug} archived no record"));
        assert_eq!(archived["state"], "exited", "slug={slug}");
        assert_eq!(archived["exit_code"], code, "slug={slug}");
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Ended,
    Unavailable,
    Live,
    StopFailure,
    Truncated,
    WrongMachine,
    MissingRaw,
    Interrupted,
    BodyUnavailable,
    Malformed,
    Revoked,
    LiveRestarting,
    ExitCodePublished,
    SessionNotFoundThenVisible,
    RouteDropped,
    RouteDroppedNoPeer,
}

struct RemoteProcess {
    child: std::process::Child,
    output: tempfile::NamedTempFile,
}

impl RemoteProcess {
    fn start() -> Self {
        use std::os::unix::process::CommandExt;
        let output = tempfile::NamedTempFile::new().unwrap();
        let child = Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 600 & worker=$!; trap 'kill \"$worker\" 2>/dev/null; wait \"$worker\"' EXIT; trap 'exit 143' TERM; printf before; read release; printf after; exit 7",
            ])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(output.reopen().unwrap())
            .spawn()
            .unwrap();
        let process = Self { child, output };
        let deadline = Instant::now() + Duration::from_secs(5);
        while process.output.as_file().metadata().unwrap().len() != 6 {
            assert!(
                Instant::now() < deadline,
                "remote command never wrote before"
            );
            thread::sleep(Duration::from_millis(5));
        }
        process
    }

    fn stop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGTERM) };
            self.child.wait().unwrap();
        }
    }
}

impl Drop for RemoteProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Owner {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stopping: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
    remote_pid: Arc<AtomicU32>,
}

fn client_disconnected(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
    )
}

impl Owner {
    fn start(mode: Mode, text: String) -> Self {
        let mut listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let done = stopping.clone();
        let remote_pid = Arc::new(AtomicU32::new(0));
        let pid = remote_pid.clone();
        let thread = thread::spawn(move || {
            let mut interrupted = false;
            let mut live_restart_reads = 0u32;
            let mut exit_code_published_reads = 0;
            let mut missing_session_reads = 0;
            let mut remote_process: Option<RemoteProcess> = None;
            let mut route_reads = 0;
            'requests: while !done.load(Ordering::Acquire) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                // macos inherits the listener's O_NONBLOCK on accepted sockets.
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                let header_end = loop {
                    let count = match socket.read(&mut buffer) {
                        Ok(count) => count,
                        Err(error) if client_disconnected(&error) => continue 'requests,
                        Err(error) => panic!("owner request failed: {error}"),
                    };
                    // serve.info reachability probes may close without an HTTP request.
                    if count == 0 {
                        break None;
                    }
                    request.extend_from_slice(&buffer[..count]);
                    if let Some(offset) = request.windows(4).position(|b| b == b"\r\n\r\n") {
                        break Some(offset + 4);
                    }
                };
                let Some(header_end) = header_end else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let first = headers.lines().next().unwrap().to_string();
                let body_length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                while request.len() < header_end + body_length {
                    let count = match socket.read(&mut buffer) {
                        Ok(0) => continue 'requests,
                        Ok(count) => count,
                        Err(error) if client_disconnected(&error) => continue 'requests,
                        Err(error) => panic!("owner request body failed: {error}"),
                    };
                    request.extend_from_slice(&buffer[..count]);
                }
                recorded.lock().unwrap().push(first.clone());
                let path = first.split_whitespace().nth(1).unwrap();
                let (status, response) = if path == "/api/machines" {
                    (
                        200,
                        json!([{"machine_id": "mc-fixture", "label": "fixture-owner", "online": true, "role": "peer"}]),
                    )
                } else if path == "/health" {
                    (200, json!({"ok": true}))
                } else if path == "/api/machines/mc-fixture/spawn" {
                    if matches!(mode, Mode::RouteDropped | Mode::RouteDroppedNoPeer) {
                        let process = RemoteProcess::start();
                        pid.store(process.child.id(), Ordering::Release);
                        remote_process = Some(process);
                    }
                    (200, json!({"session_id": "p901030"}))
                } else if path == "/api/sessions/p901030/stop"
                    || path == "/api/sessions/p901030/stop?preserve_children=true"
                {
                    // the close form drops an exited one-shot from live
                    // listings; the owner answers it like a stop.
                    if matches!(mode, Mode::StopFailure) {
                        (502, json!({"error": "fixture: stop unavailable"}))
                    } else {
                        if let Some(process) = remote_process.as_mut() {
                            process.stop();
                        }
                        (204, Value::Null)
                    }
                } else if path.starts_with("/api/sessions/p901030/transcript?") {
                    if matches!(mode, Mode::RouteDropped | Mode::RouteDroppedNoPeer) {
                        route_reads += 1;
                        let process = remote_process.as_mut().unwrap();
                        if route_reads == 2 {
                            assert!(
                                process.child.try_wait().unwrap().is_none(),
                                "command must still run while its route is down"
                            );
                            if matches!(mode, Mode::RouteDroppedNoPeer) {
                                (
                                    503,
                                    json!({"error": "remote Transcript read failed: no connected peer owns session `p901030`"}),
                                )
                            } else {
                                (
                                    502,
                                    json!({"version": 1, "error": {"code": "route_unavailable", "message": "cloud session is unavailable from the synchronized fleet"}}),
                                )
                            }
                        } else {
                            if route_reads > 2 {
                                process
                                    .child
                                    .stdin
                                    .take()
                                    .unwrap()
                                    .write_all(b"resume\n")
                                    .unwrap();
                                assert_eq!(process.child.wait().unwrap().code(), Some(7));
                            }
                            let bytes = std::fs::read(process.output.path()).unwrap();
                            let since = if route_reads == 1 { 0 } else { 6 };
                            let live = route_reads == 1;
                            (
                                200,
                                json!({"since": since, "next": bytes.len(), "lines": [], "live": live, "raw": {
                                    "machine_id": "mc-fixture", "state": if live {"running"} else {"exited"},
                                    "live": live, "exit_code": if live {Value::Null} else {json!(7)},
                                    "next": bytes.len(), "head": bytes.len(), "retained_start_offset": 0,
                                    "history_truncated": false, "bytes_b64": BASE64.encode(&bytes[since..]),
                                    "text": String::from_utf8_lossy(&bytes[since..]),
                                    "stderr": {"next": 0, "head": 0, "retained_start_offset": 0, "history_truncated": false, "text": "", "bytes_b64": ""},
                                }}),
                            )
                        }
                    } else if matches!(mode, Mode::SessionNotFoundThenVisible) {
                        missing_session_reads += 1;
                        if missing_session_reads == 1 {
                            (
                                404,
                                json!({"version": 1, "error": {"code": "unknown_target", "message": "session not found: p901030", "data": {"projection_complete": true, "missing_machine_ids": []}}}),
                            )
                        } else {
                            let since = reqwest::Url::parse(&format!("http://127.0.0.1{path}"))
                                .unwrap()
                                .query_pairs()
                                .find(|(key, _)| key == "since")
                                .unwrap()
                                .1
                                .parse::<usize>()
                                .unwrap();
                            let raw = json!({
                                "machine_id": "mc-fixture",
                                "state": "exited",
                                "live": false,
                                "exit_code": 7,
                                "exit_reason": null,
                                "next": text.len(),
                                "head": text.len(),
                                "retained_start_offset": 0,
                                "history_truncated": false,
                                "text": &text[since.min(text.len())..],
                            });
                            (
                                200,
                                json!({"since": since, "next": text.len(), "lines": [], "live": false, "raw": raw}),
                            )
                        }
                    } else if matches!(mode, Mode::Revoked) && interrupted {
                        (403, json!({"error": "fixture: content authority revoked"}))
                    } else if matches!(mode, Mode::Unavailable) {
                        (502, json!({"error": "fixture: owner archive unavailable"}))
                    } else {
                        let since = reqwest::Url::parse(&format!("http://127.0.0.1{path}"))
                            .unwrap()
                            .query_pairs()
                            .find(|(key, _)| key == "since")
                            .unwrap()
                            .1
                            .parse::<usize>()
                            .unwrap();
                        let start = since.min(text.len());
                        // small pages split ANSI controls, and exit precedes the final page.
                        let mut end = (start + 17).min(text.len());
                        while !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        // a live owner that rides out a daemon restart: the first
                        // pages stay live (the watched condition is still
                        // false), and only later reads record the verdict.
                        let published_code_pending = if matches!(mode, Mode::ExitCodePublished) {
                            exit_code_published_reads += 1;
                            exit_code_published_reads == 1
                        } else {
                            false
                        };
                        let live = if published_code_pending {
                            true
                        } else if matches!(mode, Mode::LiveRestarting) {
                            live_restart_reads += 1;
                            live_restart_reads <= 3
                        } else {
                            matches!(mode, Mode::Live | Mode::StopFailure)
                        };
                        let raw = json!({
                            "machine_id": if matches!(mode, Mode::WrongMachine) {"mc-other"} else {"mc-fixture"},
                            "state": if live {"running"} else {"exited"},
                            "live": live, "exit_code": if published_code_pending {json!(0)} else if live {Value::Null} else {json!(7)},
                            "exit_reason": null, "next": end, "head": text.len(),
                            "retained_start_offset": 0, "history_truncated": matches!(mode, Mode::Truncated),
                            "text": &text[start..end],
                        });
                        (
                            200,
                            json!({"since": since, "next": end, "lines": [], "live": live, "raw": if matches!(mode, Mode::MissingRaw) {Value::Null} else {raw}}),
                        )
                    }
                } else {
                    // any session-view or archive fallback is an unexpected request.
                    (404, json!({"error": "fixture: unexpected request"}))
                };
                let payload = if status == 204 {
                    Vec::new()
                } else if matches!(mode, Mode::Malformed) && path.contains("/transcript?") {
                    b"{malformed}".to_vec()
                } else {
                    serde_json::to_vec(&response).unwrap()
                };
                let signature = if path == "/health" {
                    format!(
                        "x-team-machine-daemon: team-machine/{} pid={}\r\n",
                        env!("CARGO_PKG_VERSION"),
                        std::process::id()
                    )
                } else {
                    String::new()
                };
                let delivered = write!(socket, "HTTP/1.1 {status} response\r\n{signature}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len()).and_then(|()| {
                    if path.contains("/transcript?since=17&")
                        && (matches!(mode, Mode::BodyUnavailable)
                            || (!interrupted && matches!(mode, Mode::Interrupted | Mode::Revoked)))
                    {
                        interrupted = true;
                        socket.write_all(&payload[..payload.len() / 2])
                    } else {
                        socket.write_all(&payload)
                    }
                });
                if let Err(error) = delivered {
                    // the client's command deadline may close an in-flight read;
                    // the owner still accepts its subsequent stop request.
                    assert!(
                        client_disconnected(&error),
                        "owner response failed: {error}"
                    );
                    continue;
                }
                if matches!(mode, Mode::LiveRestarting)
                    && !interrupted
                    && path.contains("/transcript?since=0&")
                {
                    // a deploy restarts the owner daemon: its port refuses
                    // connections for a moment, then serves the same session.
                    interrupted = true;
                    drop(socket);
                    listener = {
                        drop(listener);
                        thread::sleep(Duration::from_millis(400));
                        let restarted = TcpListener::bind(("127.0.0.1", port)).unwrap();
                        restarted.set_nonblocking(true).unwrap();
                        restarted
                    };
                }
            }
        });
        Self {
            port,
            requests,
            stopping,
            thread: Some(thread),
            remote_pid,
        }
    }

    fn run(&self, home: &Path) -> std::process::Output {
        self.run_with_timeout(home, "1s")
    }

    fn run_with_timeout(&self, home: &Path, wait_timeout: &str) -> std::process::Output {
        self.command(home, wait_timeout).output().unwrap()
    }

    fn command(&self, home: &Path, wait_timeout: &str) -> Command {
        self.command_for_machine(home, wait_timeout, "mc-fixture")
    }

    fn command_for_machine(&self, home: &Path, wait_timeout: &str, machine: &str) -> Command {
        self.machine_command(home, wait_timeout, machine, false)
    }

    fn machine_command(
        &self,
        home: &Path,
        wait_timeout: &str,
        machine: &str,
        exec: bool,
    ) -> Command {
        std::fs::write(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap(), serde_json::to_vec(&json!({"pid": std::process::id(), "addr": format!("127.0.0.1:{}", self.port), "token": null})).unwrap()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("TM_") {
                command.env_remove(key);
            }
        }
        command
            .env("TM_HOME", home)
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("CODEX_HOME", home.join("empty-codex"))
            .current_dir(home)
            .stdin(Stdio::null());
        if exec {
            command
                .args([
                    "run",
                    "--wait",
                    "--machine",
                    machine,
                    "--wait-timeout",
                    wait_timeout,
                    "--cwd",
                ])
                .arg(home);
        } else {
            command
                .args(["run", "--machine", machine, "--cwd"])
                .arg(home)
                .args([
                    "--in-place",
                    "--slug",
                    "command-output-probe",
                    "--wait",
                    "--wait-timeout",
                    wait_timeout,
                    "--quiet",
                ]);
        }
        command.args(["--", "/bin/sh", "-c", "exit 7"]);
        command
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let result = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            assert!(result.is_ok(), "owner HTTP fixture panicked");
        }
    }
}

/// a drained remote exit closes its one-shot owner session exactly once with
/// `POST .../stop?preserve_children=true`: the record drops from live
/// listings while anything the command spawned keeps running. a plain
/// `POST .../stop` would cascade into those descendants, so a successful
/// wait must never send one.
fn assert_remote_close_once(requests: &[String]) {
    assert_eq!(
        requests
            .iter()
            .filter(
                |r| r.as_str() == "POST /api/sessions/p901030/stop?preserve_children=true HTTP/1.1"
            )
            .count(),
        1,
        "a drained exit closes its one-shot session exactly once: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|r| r.as_str() == "POST /api/sessions/p901030/stop HTTP/1.1"),
        "a drained exit must not cascade-stop descendants: {requests:?}"
    );
}

#[test]
fn remote_command_wait_drains_exited_pages_without_losing_text() {
    let home = command_home();
    let text = format!(
        "123456789012345\x1b[31mπ\x1b[0m\r\n{}final without newline",
        "same\r\n \r\nsame\r\n   \r\n".repeat(30)
    );
    let expected = format!(
        "123456789012345π\n{}final without newline",
        "same\n \nsame\n   \n".repeat(30)
    );
    let owner = Owner::start(Mode::Ended, text);
    let result = owner.run(home.path());
    assert_eq!(
        result.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, expected.as_bytes());
    let requests = owner.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .any(|r| r.contains("since=17&stderr_since=0&raw=true"))
    );
    assert_remote_close_once(&requests);
    assert!(
        !requests
            .iter()
            .any(|r| r == "GET /api/sessions/p901030 HTTP/1.1")
    );
}

#[test]
fn remote_command_lookup_failure_is_unconfirmed_and_never_stops_target() {
    let home = command_home();
    let owner = Owner::start(Mode::Unavailable, String::new());
    let result = owner.run(home.path());
    assert_eq!(result.status.code(), Some(1));
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("completion is unconfirmed") && error.contains("owner archive unavailable"),
        "{error}"
    );
    let requests = owner.requests.lock().unwrap();
    assert!(requests.iter().any(|r| {
        r.starts_with("GET /api/sessions/p901030/transcript?since=0&stderr_since=0&raw=true ")
    }));
    assert!(requests.iter().any(|r| r.starts_with("GET /health ")));
    assert!(!requests.iter().any(|r| r.contains("/stop")));
}

#[test]
fn remote_command_interrupted_body_reads_the_same_cursor_without_reexecuting() {
    let home = command_home();
    let owner = Owner::start(
        Mode::Interrupted,
        "123456789012345\x1b[31mπ\x1b[0m\r\nfinal".into(),
    );
    let result = owner.run(home.path());
    assert_eq!(
        result.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, "123456789012345π\nfinal".as_bytes());
    let requests = owner.requests.lock().unwrap();
    assert_eq!(requests.iter().filter(|r| r.contains("/spawn ")).count(), 1);
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.contains("since=17&stderr_since=0&raw=true"))
            .count(),
        2
    );
    assert_remote_close_once(&requests);
}

#[test]
fn remote_live_owner_restart_never_reports_success_before_its_verdict() {
    // the owner stays live
    // with the watched condition false while the daemon restarts, then
    // records exit 7. returning 0 while live was the defect; the only
    // success allowed is the owner's own verdict, drained to the final byte.
    let home = command_home();
    let owner = Owner::start(Mode::LiveRestarting, "12345678901234567final".into());
    let result = owner.run_with_timeout(home.path(), "20s");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(7), "{stderr}");
    assert_eq!(result.stdout, b"12345678901234567final");
    assert!(stderr.contains("daemon unreachable"), "{stderr}");
    let requests = owner.requests.lock().unwrap();
    assert_eq!(requests.iter().filter(|r| r.contains("/spawn ")).count(), 1);
    assert!(
        requests
            .iter()
            .any(|r| r.contains("since=17&stderr_since=0&raw=true"))
    );
    assert_remote_close_once(&requests);
}

#[test]
fn remote_exec_wait_retries_until_the_owner_has_settled() {
    for (mode, case) in [
        (Mode::ExitCodePublished, "exit code without a settled owner"),
        (
            Mode::SessionNotFoundThenVisible,
            "temporarily missing owner",
        ),
    ] {
        let home = command_home();
        let owner = Owner::start(mode, "complete output".into());
        let result = owner.run_with_timeout(home.path(), "10s");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(7), "{case}: {stderr}");
        assert_eq!(result.stdout, b"complete output", "{case}");
        let requests = owner.requests.lock().unwrap();
        assert_eq!(
            requests.iter().filter(|r| r.contains("/spawn ")).count(),
            1,
            "{case}"
        );
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.contains("/transcript?"))
                .count(),
            2,
            "{case}"
        );
        assert_remote_close_once(&requests);
    }
}

#[test]
fn remote_command_reattaches_after_a_route_drop_without_orphaning_or_relaunching() {
    for mode in [Mode::RouteDropped, Mode::RouteDroppedNoPeer] {
        let home = command_home();
        let owner = Owner::start(mode, String::new());
        let result = owner
            .machine_command(home.path(), "10s", "mc-fixture", true)
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(7),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, b"beforeafter");
        let pid = owner.remote_pid.load(Ordering::Acquire);
        assert!(pid > 0);
        assert_eq!(
            unsafe { libc::kill(pid as i32, 0) },
            -1,
            "remote command must have exited"
        );
        assert_eq!(
            unsafe { libc::kill(-(pid as i32), 0) },
            -1,
            "remote descendants must have exited"
        );
        let requests = owner.requests.lock().unwrap();
        assert_eq!(requests.iter().filter(|r| r.contains("/spawn ")).count(), 1);
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.contains("since=6&stderr_since=0&raw=true"))
                .count(),
            2
        );
        assert_remote_close_once(&requests);
    }
}

#[test]
fn remote_command_sustained_body_failure_is_bounded_and_reports_the_unread_exit() {
    let home = command_home();
    let owner = Owner::start(Mode::BodyUnavailable, "12345678901234567final".into());
    let started = std::time::Instant::now();
    let result = owner.run(home.path());
    assert_eq!(result.status.code(), Some(1));
    // the first page already carried the exit; the unread rest is reported as
    // missing output, not as an unknown or failed command.
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("exited with code 7"), "{stderr}");
    assert!(stderr.contains("output was not read"), "{stderr}");
    // bounded means never parked in one 35s transcript attempt; a loaded host
    // can spend seconds starting the 1s-deadline process itself.
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(result.stdout, b"12345678901234567");
    let requests = owner.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .filter(|r| r.contains("since=17&stderr_since=0&raw=true"))
            .count()
            > 1
    );
    assert!(!requests.iter().any(|r| r.contains("/stop ")));
}

#[test]
fn remote_command_malformed_body_and_revoked_authority_fail_without_retry() {
    for (mode, reason, count) in [
        (Mode::Malformed, "parse daemon response", 1),
        (Mode::Revoked, "content authority revoked", 3),
    ] {
        let home = command_home();
        let owner = Owner::start(mode, "12345678901234567final".into());
        let result = owner.run(home.path());
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains(reason));
        let requests = owner.requests.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.contains("/transcript?"))
                .count(),
            count
        );
        assert!(!requests.iter().any(|r| r.contains("/stop")));
    }
}

#[test]
fn remote_live_command_deadline_stops_once_and_retains_failure() {
    for (mode, code, reason) in [
        (Mode::Live, 124, ""),
        (Mode::StopFailure, 1, "fixture: stop unavailable"),
    ] {
        let home = command_home();
        let owner = Owner::start(mode, "running\r\n".into());
        let result = owner.run(home.path());
        assert_eq!(
            result.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, b"running\n");
        assert!(String::from_utf8_lossy(&result.stderr).contains(reason));
        assert_eq!(
            owner
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.starts_with("POST /api/sessions/p901030/stop "))
                .count(),
            1
        );
    }
}

#[test]
fn a_signalled_remote_wait_stops_the_command_it_started() {
    let home = command_home();
    let owner = Owner::start(Mode::Live, "running\r\n".into());
    let mut child = owner
        .command(home.path(), "60s")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let reading = Instant::now() + Duration::from_secs(20);
    while !owner
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.contains("/transcript?"))
    {
        assert!(
            Instant::now() < reading,
            "the wait never read the command output"
        );
        thread::sleep(Duration::from_millis(20));
    }
    // tm wait --cancel ends a watcher with SIGTERM.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let status = child.wait().unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(status.code(), Some(143), "{stderr}");
    assert!(stderr.contains("its caller was signalled"), "{stderr}");
    assert_eq!(
        owner
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with("POST /api/sessions/p901030/stop "))
            .count(),
        1
    );
}

#[test]
fn remote_incomplete_or_wrong_owner_output_cannot_claim_success() {
    for (mode, reason) in [
        (Mode::Truncated, "output was truncated"),
        (Mode::WrongMachine, "session belongs to machine"),
        (Mode::MissingRaw, "did not return raw command output"),
    ] {
        let home = command_home();
        let owner = Owner::start(mode, "unsafe\n".into());
        let result = owner.run(home.path());
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains(reason), "{error}");
        assert!(
            !owner
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.contains("/stop"))
        );
    }
}

#[test]
fn command_deadline_ends_the_commands_whole_process_group() {
    // the leak: a deploy script's canary drops TM_SESSION, so the env sweep
    // never owns it, and it outlived the exec deadline with ppid 1. this
    // grandchild does the same and also ignores the pty hangup, so only an
    // end of the command's process group can reach it.
    let home = command_home();
    support::install_fixture_executables(env!("CARGO_BIN_EXE_tm").as_ref(), home.path());
    support::install_local_operator_authority(home.path(), "worker");
    let _daemon = start_isolated_daemon(home.path());
    let pid_file = home.path().join("grandchild.pid");
    let result = isolated_command(home.path())
        .args([
            "run",
            "--here",
            "--in-place",
            "--slug",
            "deadline-group-probe",
            "--no-summarizer",
            "--permissions",
            "global:worker",
            "--quiet",
            "--wait",
            "--wait-timeout",
            "3s",
            "--",
            "/bin/sh",
            "-c",
            "env -u TM_SESSION /bin/sh -c 'trap \"\" HUP; exec sleep 600' & \
             printf '%s' $! > \"$TM_HOME/grandchild.pid\"; wait",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(124), "{stderr}");
    assert!(stderr.contains("3s deadline"), "{stderr}");
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .parse::<i32>()
        .unwrap();
    // the stop returns once the session is down; the grandchild must already
    // be gone, never left for a later sweep.
    let probe = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output()
        .unwrap();
    let status = String::from_utf8_lossy(&probe.stdout);
    let alive = !status.trim().is_empty() && !status.trim().starts_with('Z');
    if alive {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
    assert!(
        !alive,
        "grandchild {pid} outlived the command deadline: {status}"
    );
}
