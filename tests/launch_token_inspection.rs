//! inspect lost launch receipts without spawning or changing persisted records.
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn inspect(home: &Path, token: &str) -> (Output, Value) {
    inspect_with(home, token, false)
}

fn inspect_with(home: &Path, token: &str, repair: bool) -> (Output, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            command.env_remove(key);
        }
    }
    let mut args = vec!["show", "launch-token", token];
    if repair {
        args.push("--repair");
    }
    let output = command
        .env("HOME", home)
        .env("TM_HOME", home)
        .current_dir(home.parent().unwrap())
        .stdin(Stdio::null())
        .args(args)
        .output()
        .unwrap();
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("expected structured result: {output:?}"));
    (output, value)
}

fn write_pending_receipt(home: &Path, token: &str, stale: bool) -> std::path::PathBuf {
    let dir = home.join("launch-attempts");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{token}.json"));
    fs::write(&path, br#"{"state":"pending"}"#).unwrap();
    if stale {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    path
}

fn write_record(home: &Path, archived: bool) -> (std::path::PathBuf, Vec<u8>) {
    let directory = if archived {
        home.join("scopes/fixture/sessions")
    } else {
        home.join("sessions")
    };
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("ab-token-fixture.json");
    let bytes = serde_json::to_vec(&json!({
        "id": "ab-token-fixture", "pid": 0, "command": ["sh"],
        "cwd": "/tmp/fixture", "scope": "fixture", "harness": "other",
        "started_at_ms": 1, "state": "exited", "exit_code": 7,
        "exited_at_ms": 2, "launch_token": "lt-fixture",
        "authorization_token_hash": "private-fixture-must-not-leak",
        "socket_path": "/tmp/fixture.sock", "pty_log_path": "/tmp/fixture.pty",
        "events_path": "/tmp/fixture.events", "summary_path": "/tmp/fixture.md"
    }))
    .unwrap();
    fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

#[test]
fn owning_machine_lookup_reports_live_archive_absent_and_unknown() {
    for archived in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (path, bytes) = write_record(home.path(), archived);
        let (output, value) = inspect(home.path(), "lt-fixture");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(value["status"], "found");
        assert_eq!(value["session_id"], "ab-token-fixture");
        assert_eq!(value["state"], "exited");
        assert_eq!(value["exit_code"], 7);
        assert_eq!(value["started_at_ms"], 1);
        assert_eq!(value["exited_at_ms"], 2);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-fixture"));

        let (output, value) = inspect(home.path(), "lt-missing");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(value, json!({"status": "absent"}));

        let corrupt = path.parent().unwrap().join("ab-corrupt.json");
        fs::write(&corrupt, b"").unwrap();
        let (output, value) = inspect(home.path(), "lt-missing");
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(value["status"], "unknown");
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("unreadable session record")
        );

        // a known match remains conclusive even beside an unreadable record.
        let (output, value) = inspect(home.path(), "lt-fixture");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(value["status"], "found");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(&corrupt).unwrap(), b"");
        assert!(!home.path().join("machine.json").exists());
        assert!(
            !tm_machine::paths::daemon_runtime_path_at(&home.path(), "serve.info")
                .unwrap()
                .exists()
        );
    }
}

#[test]
fn repair_ages_a_stale_orphan_but_leaves_a_fresh_pending_alone() {
    let home = tempfile::tempdir().unwrap();
    // a daemon restart orphaned this pending: no session will ever carry it.
    let stale = write_pending_receipt(home.path(), "lt-stale-orphan", true);
    let mut owner = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let owner_pid = owner.id();
    assert!(owner.wait().unwrap().success());
    assert_eq!(
        unsafe { libc::kill(owner_pid as libc::pid_t, 0) },
        -1,
        "fixture owner must be gone"
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    fs::write(
        &stale,
        json!({ "state": "pending", "owner": { "pid": owner_pid, "started": 0 } }).to_string(),
    )
    .unwrap();
    let (output, value) = inspect_with(home.path(), "lt-stale-orphan", true);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(value["status"], "absent");
    assert_eq!(value["receipt"], "failed");
    assert!(
        fs::read_to_string(&stale).unwrap().contains("failed"),
        "the file carries the canonical outcome"
    );

    // a launch that may still be running stays unsettled.
    let fresh = write_pending_receipt(home.path(), "lt-fresh", false);
    let (output, value) = inspect_with(home.path(), "lt-fresh", true);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(value["status"], "pending");
    assert_eq!(value["receipt"], "pending");
    assert_eq!(value["resolve"], "tm show lt-fresh");
    assert_eq!(fs::read(&fresh).unwrap(), br#"{"state":"pending"}"#);

    // inspecting a token that never arrived mints no receipt.
    let (output, value) = inspect_with(home.path(), "lt-never-seen", true);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(value["status"], "absent");
    assert_eq!(value["receipt"], "none");
    assert!(
        !home
            .path()
            .join("launch-attempts/lt-never-seen.json")
            .exists()
    );
}

fn show_token(home: &Path, token: &str) -> (Output, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            command.env_remove(key);
        }
    }
    let output = command
        .env("HOME", home)
        .env("TM_HOME", home)
        .current_dir(home.parent().unwrap())
        .stdin(Stdio::null())
        .args(["show", token])
        .output()
        .unwrap();
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("expected structured result: {output:?}"));
    (output, value)
}

#[test]
fn show_token_resolves_a_callers_receipt_to_the_targets_real_record() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let home = tempfile::tempdir().unwrap();
    let (record_path, _) = write_record(home.path(), false);
    let record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    fs::remove_file(record_path).unwrap();
    let dir = home.path().join("launch-receipts");
    fs::create_dir_all(&dir).unwrap();
    let receipt = dir.join("lt-fixture.json");
    let bytes = br#"{"status":"pending","pending":true,"launch_token":"lt-fixture","machine":"stowe-64","worktree":"peach-qa","resolve":"tm show lt-fixture"}"#;
    fs::write(&receipt, bytes).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(tm_machine::paths::daemon_runtime_path_at(&home.path(), "serve.info").unwrap(), json!({
        "pid": std::process::id(), "addr": listener.local_addr().unwrap().to_string(), "token": "fixture"
    }).to_string()).unwrap();
    let server = std::thread::spawn(move || {
        use std::os::fd::AsRawFd;
        // a stray connect-and-close (an ephemeral-port collision on a shared
        // box, not the lookup: `tm show` opens exactly one connection and
        // sends its POST on it) must not fail the suite. skip a bounded
        // number of empty arrivals; the first connection carrying bytes is
        // the lookup and keeps every strict assertion below.
        let mut request = Vec::new();
        let mut skipped_empty = 0;
        let mut stream = loop {
            let mut descriptor = libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            assert_eq!(
                unsafe { libc::poll(&mut descriptor, 1, 10_000) },
                1,
                "lookup did not reach daemon"
            );
            let (mut candidate, peer) = listener.accept().unwrap();
            candidate
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut buffer = [0; 4096];
            let n = candidate.read(&mut buffer).unwrap();
            if n == 0 {
                skipped_empty += 1;
                eprintln!(
                    "launch-lookup mock: skipped empty connection #{skipped_empty} from {peer}"
                );
                assert!(
                    skipped_empty <= 2,
                    "too many empty arrivals before the lookup"
                );
                continue;
            }
            request.extend_from_slice(&buffer[..n]);
            break candidate;
        };
        let mut buffer = [0; 4096];
        while !request.windows(4).any(|part| part == b"\r\n\r\n") {
            let n = stream.read(&mut buffer).unwrap();
            assert!(
                n > 0,
                "lookup closed mid-request after {skipped_empty} empty arrivals"
            );
            request.extend_from_slice(&buffer[..n]);
        }
        let headers = String::from_utf8_lossy(&request);
        assert!(
            headers.starts_with("POST /api/machines/stowe-64/launch-lookup "),
            "{headers}"
        );
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture")
        );
        let body = json!({ "session_id": "ab-token-fixture", "record": record }).to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    });
    let (output, value) = show_token(home.path(), "lt-fixture");
    server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(value["id"], "ab-token-fixture");
    assert_eq!(value["state"], "exited");
    assert_eq!(value["exit_code"], 7);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-fixture"));
    let saved: Value = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
    assert_eq!(saved["session_id"], "ab-token-fixture");
    assert_eq!(saved["status"], "started");
    assert!(!home.path().join("launch-attempts/lt-fixture.json").exists());
    assert!(!home.path().join("machine.json").exists());
}

/// Serve `answers` in order to launch-lookup POSTs, collecting each request
/// body. Every response closes its connection, so one request arrives per
/// connection; a stray connect-and-close is skipped like the single-shot mock
/// above. The server ends after the last answer: any further lookup fails to
/// connect instead of hanging the suite.
fn lookup_mock(
    listener: std::net::TcpListener,
    answers: Vec<Value>,
    seen: std::sync::mpsc::Sender<Value>,
) -> std::thread::JoinHandle<()> {
    lookup_response_mock(
        listener,
        answers.into_iter().map(|answer| (200, answer)).collect(),
        seen,
    )
}

fn lookup_response_mock(
    listener: std::net::TcpListener,
    answers: Vec<(u16, Value)>,
    seen: std::sync::mpsc::Sender<Value>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        let mut skipped_empty = 0;
        for (status, answer) in answers {
            let mut stream = loop {
                let mut descriptor = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert_eq!(
                    unsafe { libc::poll(&mut descriptor, 1, 10_000) },
                    1,
                    "lookup did not reach daemon"
                );
                let (mut candidate, peer) = listener.accept().unwrap();
                candidate
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut first = [0; 4096];
                let n = candidate.read(&mut first).unwrap();
                if n == 0 {
                    skipped_empty += 1;
                    eprintln!(
                        "launch-lookup mock: skipped empty connection #{skipped_empty} from {peer}"
                    );
                    assert!(skipped_empty <= 2, "too many empty arrivals");
                    continue;
                }
                // the first bytes already arrived; continue the request from them.
                let mut request = first[..n].to_vec();
                let mut buffer = [0; 4096];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let n = candidate.read(&mut buffer).unwrap();
                    assert!(n > 0, "lookup closed mid-request");
                    request.extend_from_slice(&buffer[..n]);
                }
                let split = request
                    .windows(4)
                    .position(|part| part == b"\r\n\r\n")
                    .unwrap()
                    + 4;
                let headers = String::from_utf8_lossy(&request[..split]).to_string();
                assert!(
                    headers.starts_with("POST /api/machines/stowe-64/launch-lookup "),
                    "{headers}"
                );
                assert!(
                    headers
                        .to_ascii_lowercase()
                        .contains("authorization: bearer fixture")
                );
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut body = request[split..].to_vec();
                while body.len() < length {
                    let n = candidate.read(&mut buffer).unwrap();
                    assert!(n > 0, "lookup closed mid-body");
                    body.extend_from_slice(&buffer[..n]);
                }
                seen.send(serde_json::from_slice(&body).unwrap()).unwrap();
                break candidate;
            };
            let body = answer.to_string();
            write!(stream, "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    })
}

fn write_caller_receipt(
    home: &Path,
    token: &str,
    written_at_ms: Option<u64>,
) -> std::path::PathBuf {
    let dir = home.join("launch-receipts");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{token}.json"));
    let mut receipt = json!({
        "status": "pending",
        "pending": true,
        "launch_token": token,
        "machine": "stowe-64",
        "worktree": "peach-qa",
        "resolve": format!("tm show {token}"),
    });
    if let Some(written) = written_at_ms {
        receipt["written_at_ms"] = json!(written);
    }
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    path
}

fn point_home_at_mock_daemon(home: &Path) -> std::net::TcpListener {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap(), json!({
        "pid": std::process::id(), "addr": listener.local_addr().unwrap().to_string(), "token": "fixture"
    }).to_string()).unwrap();
    listener
}

#[test]
fn show_token_settles_a_window_closed_absence_and_rewrites_the_origin_receipt() {
    let home = tempfile::tempdir().unwrap();
    // the stuck shape: a legacy receipt with no stamp, saved long ago.
    let receipt = write_caller_receipt(home.path(), "lt-stuck", None);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&receipt)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let listener = point_home_at_mock_daemon(home.path());
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let server = lookup_mock(
        listener,
        vec![
            json!({ "found": false }),
            json!({ "found": false, "settled_absent": true }),
        ],
        seen_tx,
    );
    // a plain read, no --repair: read-only first, then the same settling
    // round trip repair makes once the window has closed.
    let (output, value) = inspect_with(home.path(), "lt-stuck", false);
    server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(value["status"], "absent");
    assert_eq!(value["receipt"], "abandoned");
    let first = seen_rx.recv().unwrap();
    assert_eq!(first["launch_token"], "lt-stuck");
    assert_eq!(first["settle"], false);
    let second = seen_rx.recv().unwrap();
    assert_eq!(second["launch_token"], "lt-stuck");
    assert_eq!(second["settle"], true);
    assert!(seen_rx.try_recv().is_err(), "exactly two lookups");
    let settled: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(settled["pending"], false);
    assert_eq!(settled["status"], "abandoned");
    assert_eq!(settled["launch_token"], "lt-stuck");
    assert_eq!(settled["machine"], "stowe-64");
    assert!(!home.path().join("launch-attempts/lt-stuck.json").exists());

    // the rewrite settles later reads locally: the mock is gone, yet the
    // same plain read still reports the terminal outcome.
    let (output, value) = inspect_with(home.path(), "lt-stuck", false);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(value["status"], "absent");
    assert_eq!(value["receipt"], "abandoned");
}

#[test]
fn query_failure_preserves_errors_and_receipts_in_both_show_forms() {
    for (status, settling) in [(502, false), (403, false), (403, true)] {
        for as_record in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let receipt = write_caller_receipt(home.path(), "lt-query-error", Some(1));
            let before = fs::read(&receipt).unwrap();
            let listener = point_home_at_mock_daemon(home.path());
            let (seen_tx, seen_rx) = std::sync::mpsc::channel();
            let mut answers = Vec::new();
            if settling {
                answers.push((200, json!({"found": false})));
            }
            answers.push((status, json!({"error": "fixture owner query refused"})));
            let server = lookup_response_mock(listener, answers, seen_tx);
            let (output, value) = if as_record {
                show_token(home.path(), "lt-query-error")
            } else {
                inspect(home.path(), "lt-query-error")
            };
            server.join().unwrap();
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert_eq!(value["status"], "unknown");
            let error = value["error"].as_str().unwrap();
            assert!(error.contains(&status.to_string()), "{error}");
            assert!(error.contains("fixture owner query refused"), "{error}");
            assert_eq!(fs::read(&receipt).unwrap(), before);
            let requests: Vec<_> = seen_rx.try_iter().collect();
            assert_eq!(requests.len(), if settling { 2 } else { 1 });
            for (index, request) in requests.iter().enumerate() {
                assert_eq!(request["launch_token"], "lt-query-error");
                assert_eq!(request["settle"], index == 1);
            }
            assert!(
                !home
                    .path()
                    .join("launch-attempts/lt-query-error.json")
                    .exists()
            );
        }
    }
}

#[test]
fn authenticated_pending_and_failed_answers_keep_their_outcomes() {
    for (answer, expected) in [
        (json!({"pending": true}), "pending"),
        (
            json!({"found": false, "failed": "fixture preparation failed"}),
            "absent",
        ),
    ] {
        for as_record in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let receipt = write_caller_receipt(home.path(), "lt-owner-answer", Some(1));
            let before = fs::read(&receipt).unwrap();
            let listener = point_home_at_mock_daemon(home.path());
            let (seen_tx, seen_rx) = std::sync::mpsc::channel();
            let server = lookup_mock(listener, vec![answer.clone()], seen_tx);
            let (output, value) = if as_record {
                show_token(home.path(), "lt-owner-answer")
            } else {
                inspect(home.path(), "lt-owner-answer")
            };
            server.join().unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(value["status"], expected);
            if expected == "absent" {
                assert_eq!(value["receipt"], "failed");
                assert_eq!(value["error"], "fixture preparation failed");
                let saved: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
                assert_eq!(saved["status"], "failed");
                assert_eq!(saved["error"], "fixture preparation failed");
            } else {
                assert_eq!(fs::read(&receipt).unwrap(), before);
            }
            let requests: Vec<_> = seen_rx.try_iter().collect();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0]["settle"], false);
        }
    }
}
