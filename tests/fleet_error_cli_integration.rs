use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

const TARGET: &str = "p999999";
static RUN_CLI_MUTEX: Mutex<()> = Mutex::new(());

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

#[derive(Clone)]
struct FixtureResponse {
    status: &'static str,
    path: Option<String>,
    body: String,
}

fn fleet_error(code: &str) -> FixtureResponse {
    FixtureResponse {
        status: "503 Service Unavailable",
        path: None,
        body: json!({
            "version": 1,
            "error": {
                "code": code,
                "message": format!("fixture {code}"),
                "data": {
                    "projection_complete": false,
                    "missing_machine_ids": ["mc-mini", "mc-pro"]
                }
            }
        })
        .to_string(),
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set fixture read timeout");
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut expected_len = None;
    loop {
        // a stray probe from another process may connect and then send nothing
        // or vanish. that is not this fixture's traffic, so time out into an
        // empty request line and let the caller ignore it rather than panicking
        // the fixture thread and taking the test down with it.
        let Ok(count) = stream.read(&mut chunk) else {
            break;
        };
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
        if expected_len.is_none()
            && let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
        {
            let headers = String::from_utf8_lossy(&bytes[..header_end]);
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            expected_len = Some(header_end + 4 + content_len);
        }
        if expected_len.is_some_and(|len| bytes.len() >= len) {
            break;
        }
    }
    String::from_utf8_lossy(&bytes)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A one-connection-per-response fixture daemon on an ephemeral port.
///
/// It answers only `/api/` requests, and it keeps listening until `shutdown` is
/// set, which the caller does after the CLI process exits.
///
/// Both rules exist because this binds a loopback port that other software on
/// the machine also probes. A dev server's browser client reconnecting over
/// localhost hit a fixture port mid-test and the recorded traffic was
/// `["", "GET /", "GET /@vite/client", "GET /api/sessions/p999999", "GET /status"]`.
/// The fixture used to answer whatever arrived and stop as soon as the scripted
/// responses ran out, so a stray probe consumed the one scripted response and
/// the CLI's real request found a closed port. The test then reported
/// `Connection refused` instead of the structured fleet code it asserts, which
/// is what made this suite flaky.
fn serve(
    responses: Vec<FixtureResponse>,
    shutdown: Arc<AtomicBool>,
) -> (u16, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture daemon");
    listener
        .set_nonblocking(true)
        .expect("make fixture daemon nonblocking");
    let port = listener.local_addr().expect("fixture daemon addr").port();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut requests: Vec<String> = Vec::new();
        let mut served = 0_usize;
        loop {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    // stop only once the CLI is gone, so a late retry still
                    // finds a listener rather than a closed port.
                    if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
                        return collapse_repeats(requests);
                    }
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => panic!("accept fixture request: {error}"),
            };
            stream
                .set_nonblocking(false)
                .expect("make fixture connection blocking");
            let request = read_request(&mut stream);
            // anything that is not a Team Machine API call belongs to another
            // process that happened to probe this port. answer it without
            // spending a scripted response or recording it as CLI traffic.
            if !request.contains("/api/") {
                let reply = if request.starts_with("GET /health ") {
                    format!(
                        "HTTP/1.1 200 OK\r\nx-team-machine-daemon: team-machine/0.1.0 pid={}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        std::process::id()
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = stream.write_all(reply.as_bytes());
                continue;
            }
            requests.push(request.clone());
            // past the scripted responses every extra connection is a retry of
            // the last logical call, so it gets that same answer.
            let response = responses
                .get(served)
                .or_else(|| responses.last())
                .expect("fixture needs at least one response");
            // path-bound responses model a usable summary context while a
            // separate owner SessionView admission refuses immediately.
            let refused = FixtureResponse {
                status: "503 Service Unavailable", path: None,
                body: json!({"version":1,"error":{"code":"route_unavailable","message":"owner busy SessionView at in-flight cap (fixture)"}}).to_string(),
            };
            let response = if response
                .path
                .as_deref()
                .is_some_and(|path| request.split_whitespace().nth(1) != Some(path))
            {
                &refused
            } else {
                served += 1;
                response
            };
            let reply = format!(
                "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.status,
                response.body.len(),
                response.body
            );
            stream
                .write_all(reply.as_bytes())
                .expect("write fixture response");
        }
    });
    (port, handle)
}

/// Collapse consecutive identical request lines. The CLI's HTTP client may
/// resend a request whose connection died before a response arrived; that is
/// one logical call, and the tests assert the logical sequence.
fn collapse_repeats(requests: Vec<String>) -> Vec<String> {
    let mut collapsed: Vec<String> = Vec::with_capacity(requests.len());
    for request in requests {
        if collapsed.last() == Some(&request) {
            continue;
        }
        collapsed.push(request);
    }
    collapsed
}

fn run_cli(
    args: &[&str],
    responses: Vec<FixtureResponse>,
    cloud_configured: bool,
    participant_projection: bool,
) -> (Output, Vec<String>) {
    let _guard = RUN_CLI_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = tempfile::tempdir().expect("temp home");
    let shutdown = Arc::new(AtomicBool::new(false));
    let (port, server) = serve(responses, Arc::clone(&shutdown));
    fs::create_dir_all(home.path().join("config/permissions")).expect("permission directory");
    fs::create_dir_all(home.path().join("config/principals")).expect("principal directory");
    fs::write(
        home.path().join("config/permissions/fleet-cli.yaml"),
        "schema: 1\ngrants:\n  - action: fleet.observe\n    scope: network\n  - action: session.content.read\n    scope: network\n  - action: session.summary.read\n    scope: network\n  - action: session.send\n    scope: network\n  - action: session.control\n    scope: network\n  - action: session.interrupt\n    scope: network\n  - action: session.stop\n    scope: network\n",
    )
    .expect("fleet CLI permission set");
    fs::write(
        home.path().join("config/principals/local.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:fleet-cli\n",
    )
    .expect("fleet CLI principal");
    fs::write(
        tm_machine::paths::daemon_runtime_path_at(&home.path(), "serve.info").unwrap(),
        serde_json::to_vec(&json!({
            "pid": std::process::id(),
            "addr": format!("127.0.0.1:{port}"),
            "token": null
        }))
        .expect("encode serve info"),
    )
    .expect("write serve info");
    if cloud_configured {
        fs::write(home.path().join("cloud-writer.json"), b"{}").expect("write cloud marker");
    }
    if participant_projection {
        fs::write(
            home.path().join("network.json"),
            serde_json::to_vec(&json!({
                "network_id": "net-fixture",
                "name": "fixture",
                "coordinator_url": "http://127.0.0.1:7777",
                "machine_token": "fixture-token",
                "joined_at_ms": 1,
                "trust_fingerprint": "fixture-fingerprint"
            }))
            .expect("encode participant network"),
        )
        .expect("write participant network");
    }
    let output = Command::new(tm_exe())
        .args(args)
        .current_dir(home.path())
        .env("TM_HOME", home.path())
        .env("HOME", home.path())
        .env("CODEX_HOME", home.path().join("codex"))
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .output()
        .expect("run tm");
    // the CLI has exited, so no further request can arrive.
    shutdown.store(true, Ordering::SeqCst);
    let requests = server.join().expect("join fixture daemon");
    (output, requests)
}

#[test]
fn participant_list_resolves_machine_through_the_fleet_projection() {
    let args = ["list", "--machine", "primary-128", "--json"];
    let response = FixtureResponse {
        status: "200 OK",
        path: None,
        body: json!({
            "fleet": { "complete": true },
            "truncated": false,
            "machines": [{
                "machine_id": "mc-pro",
                "label": "primary-128",
                "online": true,
                "role": "peer",
                "projection_state": "complete"
            }],
            "sessions": [],
            "projects": []
        })
        .to_string(),
    };

    let (output, requests) = run_cli(&args, vec![response], true, true);
    assert_eq!(
        output.status.code(),
        Some(0),
        "tm {args:?}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 1, "unexpected daemon traffic: {requests:?}");
    assert!(
        requests[0].starts_with("GET /api/fleet/snapshot?")
            && requests[0].contains("machine=primary-128"),
        "participant did not pass the machine reference to its fleet projection: {requests:?}"
    );
}

fn assert_exit(output: &Output, expected: i32, marker: &str, args: &[&str]) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "tm {args:?}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(marker),
        "tm {args:?} did not preserve `{marker}` in stderr:\n{stderr}"
    );
}

fn historical_summary_context() -> FixtureResponse {
    FixtureResponse {
        status: "200 OK",
        path: Some(format!("/api/sessions/{TARGET}/context?tail_lines=0&since_seq=0")),
        body: json!({
            "session": {"id": TARGET, "scope": "owner-history", "machine_id": "mc-summary-owner", "state": "exited"},
            "since_seq": 0, "next_seq": 9, "chunks": [{
                "seq": 1, "ts_ms": 100, "since_pty_offset": 0, "until_pty_offset": 0,
                "since_event_seq": 0, "until_event_seq": 9,
                "body": "retained historical summary", "headline": "Historical work"
            }], "live": false
        }).to_string(),
    }
}

#[test]
fn remote_summary_context_keeps_unavailable_errors_and_bounded_traffic() {
    for (code, exit) in [
        ("route_unavailable", 40),
        ("deadline_exceeded", 35),
        ("enqueued_unacknowledged", 10),
        ("unknown_target", 20),
    ] {
        let args = [
            "show",
            "summary",
            TARGET,
            "--machine",
            "mc-summary-owner",
            "--json",
        ];
        let (output, requests) = run_cli(&args, vec![fleet_error(code)], false, false);
        assert_exit(&output, exit, &format!("fixture {code}"), &args);
        assert!(output.stdout.is_empty());
        assert_eq!(
            requests,
            [format!(
                "GET /api/sessions/{TARGET}/context?tail_lines=0&since_seq=0 HTTP/1.1"
            )]
        );
    }
}

#[test]
fn remote_summary_context_refuses_wrong_or_missing_owner_identity() {
    for id in [TARGET, "ab-history-123"] {
        for (field, value) in [
            ("machine_id", json!("mc-other-owner")),
            ("machine_id", serde_json::Value::Null),
            ("id", json!("p888888")),
            ("id", serde_json::Value::Null),
        ] {
            let mut response = historical_summary_context();
            response.path = Some(format!(
                "/api/sessions/{id}/context?tail_lines=0&since_seq=0"
            ));
            let mut body: serde_json::Value = serde_json::from_str(&response.body).unwrap();
            body["session"]["id"] = json!(id);
            let expected_error = if field == "machine_id" {
                "session belongs to machine".to_string()
            } else if value.is_null() {
                "remote summary returned no session id".to_string()
            } else {
                format!("remote summary belongs to session p888888, not {id}")
            };
            body["session"][field] = value;
            response.body = body.to_string();
            let args = [
                "show",
                "summary",
                id,
                "--machine",
                "mc-summary-owner",
                "--json",
            ];
            let (output, requests) = run_cli(&args, vec![response], false, false);
            assert!(
                !output.status.success(),
                "{id} {field}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains(&expected_error));
            assert_eq!(
                requests,
                [format!(
                    "GET /api/sessions/{id}/context?tail_lines=0&since_seq=0 HTTP/1.1"
                )]
            );
        }
    }
}

#[test]
fn remote_summary_malformed_context_refuses_without_other_reads() {
    for body in ["not json", "{}"] {
        let mut response = historical_summary_context();
        response.body = body.to_string();
        let args = [
            "show",
            "summary",
            TARGET,
            "--machine",
            "mc-summary-owner",
            "--json",
        ];
        let (output, requests) = run_cli(&args, vec![response], false, false);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            requests,
            [format!(
                "GET /api/sessions/{TARGET}/context?tail_lines=0&since_seq=0 HTTP/1.1"
            )]
        );
    }
}

// the existing stop cascade reads cross-machine descendants before the target.
