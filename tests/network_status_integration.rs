use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;

const SYNTHETIC_SECRET: &str = "synthetic-network-status-secret";

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn network_status(home: &Path, json: bool) -> Output {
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
        "TM_ROLE",
        "TM_CAPABILITIES",
        "TM_LAUNCH_ACCOUNT_JSON",
    ] {
        command.env_remove(key);
    }
    command.args(["machine", "network", "status"]);
    if json {
        command.arg("--json");
    }
    command.output().expect("run network status")
}

fn reject_status_requests(listener: TcpListener) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        loop {
            let (mut stream, _) = listener.accept().expect("accept daemon request");
            let mut request = String::new();
            BufReader::new(&stream)
                .read_line(&mut request)
                .expect("read daemon request");
            if request.is_empty() {
                continue;
            }
            if request == "fixture-close\n" {
                break;
            }
            if !request.starts_with("GET /api/machines ") {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nx-team-machine-daemon: team-machine/fixture pid={}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    std::process::id()
                )
                .expect("write daemon health");
                continue;
            }
            let body = r#"{"error":"invalid actor bearer"}"#;
            write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write auth failure");
        }
    })
}

fn close_status_fixture(addr: SocketAddr, receiver: thread::JoinHandle<()>) {
    TcpStream::connect(addr)
        .unwrap()
        .write_all(b"fixture-close\n")
        .unwrap();
    receiver.join().expect("status fixture receiver");
}

#[test]
fn network_status_never_exposes_machine_token() {
    let home = tempfile::tempdir().expect("temporary Team Machine home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("fixture coordinator listener");
    let addr = listener.local_addr().unwrap();
    let receiver = reject_status_requests(listener);
    fs::write(
        home.path().join("network.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "network_id": "net-status-test",
            "name": "status-test",
            "coordinator_url": format!("http://{addr}"),
            "machine_token": SYNTHETIC_SECRET,
            "joined_at_ms": 1,
            "trust_fingerprint": "synthetic-trust-fingerprint"
        }))
        .expect("serialize network fixture"),
    )
    .expect("write network fixture");

    let outputs = [
        ("human", network_status(home.path(), false)),
        ("json", network_status(home.path(), true)),
    ];
    for (mode, output) in &outputs {
        assert!(output.status.success(), "network status {mode} failed");
        assert!(
            !output
                .stdout
                .windows(SYNTHETIC_SECRET.len())
                .any(|window| window == SYNTHETIC_SECRET.as_bytes()),
            "network status {mode} exposed machine_token"
        );
        assert!(
            !output
                .stderr
                .windows(SYNTHETIC_SECRET.len())
                .any(|window| window == SYNTHETIC_SECRET.as_bytes()),
            "network status {mode} logged machine_token"
        );
    }

    let json: serde_json::Value =
        serde_json::from_slice(&outputs[1].1.stdout).expect("parse JSON status output");
    assert!(
        json.pointer("/network/machine_token").is_none(),
        "the public network status contract must not contain machine_token"
    );
    close_status_fixture(addr, receiver);
}

#[test]
fn network_status_does_not_report_peers_offline_when_authentication_fails() {
    let home = tempfile::tempdir().expect("temporary Team Machine home");
    fs::create_dir_all(home.path().join("peers")).expect("peer fixture directory");
    fs::write(
        home.path().join("peers/mc-peer.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "machine_id": "mc-peer",
            "label": "peer",
            "session_prefix": "z",
            "pubkey": "fixture-public-key",
            "token_hash": "fixture-token-hash",
            "token_issued_at_ms": 1,
            "paired_at_ms": 1
        }))
        .expect("serialize peer fixture"),
    )
    .expect("write peer fixture");

    let listener = TcpListener::bind("127.0.0.1:0").expect("auth failure listener");
    let address = listener.local_addr().expect("listener address");
    fs::write(
        tm_machine::paths::daemon_runtime_path_at(&home.path(), "serve.info").unwrap(),
        serde_json::to_vec_pretty(&serde_json::json!({
            "pid": std::process::id(),
            "addr": address.to_string(),
            "token": null
        }))
        .expect("serialize serve info"),
    )
    .expect("write serve info");
    let receiver = reject_status_requests(listener);

    // the coordinator can reach its daemon, but the daemon refuses the caller.
    // that failed ask says nothing about the peer, so both output contracts
    // preserve unknown instead of manufacturing an offline fleet.
    let human = network_status(home.path(), false);
    assert!(human.status.success(), "human network status failed");
    let human = String::from_utf8(human.stdout).expect("human status utf8");
    assert!(
        human.contains("online=unknown"),
        "missing unknown state: {human}"
    );
    assert!(
        !human.contains("online=false"),
        "failed daemon ask became a false offline claim: {human}"
    );

    let json = network_status(home.path(), true);
    assert!(json.status.success(), "JSON network status failed");
    let json: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("parse JSON status output");
    assert!(
        json["machines"].is_null(),
        "unknown fleet became a machine list"
    );
    assert!(
        json["machines_error"]
            .as_str()
            .is_some_and(|error| error.contains("invalid actor bearer")),
        "unknown fleet omitted the daemon error: {json}"
    );
    close_status_fixture(address, receiver);
}
