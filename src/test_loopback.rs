//! Loopback test fixtures that survive an ephemeral-port sweep.
//!
//! Any process on the machine can connect to a listening loopback port, and
//! something on this fleet and on the CI runner sweeps the ephemeral range: it
//! opens a connection, sends nothing, closes, then reconnects and asks for `/`.
//! A fixture that serves the FIRST connection it accepts serves that sweep
//! instead of its client, and the client then finds a listener that has already
//! answered somebody else and gone away. Skipping only the silent connection is
//! not enough either, because the sweep's second phase is a real request that a
//! fixture will happily mistake for its client's.
//!
//! So a fixture keeps accepting until a peer sends the request the test is
//! actually about. Nothing here bounds how long that takes: the test owns that,
//! through the channel timeout or `tokio::time::timeout` it already has.

use std::io::Read;
use std::net::{TcpListener, TcpStream};

use tokio_tungstenite::{
    WebSocketStream, accept_async,
    tungstenite::{Error as WebSocketError, error::ProtocolError},
};

/// Accept until a peer sends a complete HTTP request head whose request line
/// starts with `request_line`, and return that connection plus the bytes
/// already read from it.
///
/// Pass a `request_line` specific enough that the sweep's `GET /` cannot match
/// it, including the space that ends the path (`"GET /health "`), so a fixture
/// for `/health` is never handed a request for `/healthz`.
pub(crate) fn accept_http_request(
    listener: &TcpListener,
    request_line: &str,
) -> (TcpStream, Vec<u8>) {
    accept_http_request_matching(listener, &[request_line])
}

pub(crate) fn accept_http_request_matching(
    listener: &TcpListener,
    request_lines: &[&str],
) -> (TcpStream, Vec<u8>) {
    loop {
        let (mut stream, _) = listener
            .accept()
            .expect("accept loopback fixture connection");
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        let mut hung_up = false;
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => {
                    hung_up = true;
                    break;
                }
                Ok(read) => request.extend_from_slice(&chunk[..read]),
            }
        }
        if !hung_up
            && request_lines
                .iter()
                .any(|request_line| request.starts_with(request_line.as_bytes()))
        {
            return (stream, request);
        }
    }
}

/// Accept until a peer completes a WebSocket handshake, discarding the sweep's
/// silent connection and its plain `GET /`.
pub(crate) async fn accept_fixture_websocket(
    listener: &tokio::net::TcpListener,
) -> WebSocketStream<tokio::net::TcpStream> {
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        match accept_async(stream).await {
            Ok(websocket) => return websocket,
            Err(WebSocketError::Protocol(
                ProtocolError::HandshakeIncomplete
                | ProtocolError::MissingConnectionUpgradeHeader
                | ProtocolError::MissingUpgradeWebSocketHeader
                | ProtocolError::MissingSecWebSocketVersionHeader
                | ProtocolError::MissingSecWebSocketKey,
            )) => {}
            Err(error) => panic!("accept fixture websocket: {error}"),
        }
    }
}

/// Stand in for this machine's daemon with an empty live fleet, so a stop
/// guard that must read the fleet before it lets anything stop sees no remote
/// children. Writes serve.info under the test's isolated home; the serving
/// thread answers every fleet listing until the test process exits.
pub(crate) fn serve_empty_fleet() {
    use std::io::Write;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fleet fixture");
    std::fs::write(
        crate::paths::serve_info_path().expect("serve.info path"),
        serde_json::to_vec(&crate::serve::ServeInfo {
            pid: std::process::id(),
            addr: listener
                .local_addr()
                .expect("fleet fixture addr")
                .to_string(),
            token: None,
            isolated: false,
        })
        .expect("serve.info json"),
    )
    .expect("write serve.info");
    std::thread::spawn(move || {
        loop {
            let (mut stream, _) = accept_http_request(
                &listener,
                "GET /api/sessions?all=true&ended=false&kind=all ",
            );
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
            );
        }
    });
}

/// Stand in for this machine's daemon with a fleet of one idle, online
/// machine: launch rules read fleet state before they place anything.
pub(crate) fn serve_idle_fleet() {
    use std::io::Write;
    let machine = crate::machine::Machine::load_or_init().expect("fixture machine");
    let engine = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snapshot| snapshot.engine.as_ref().map(|engine| engine.value.clone()))
        .unwrap_or_default();
    let now = crate::events::now_ms();
    let state = serde_json::json!({
        "observed_at_ms": now,
        "machines": [{
            "machine_id": machine.id(),
            "label": machine.current_label(),
            "team_machine_version": null,
            "online": true,
            "last_seen_ms": now,
            "load": { "cores": 8, "load_1m": 0.5, "load_5m": 0.5, "load_15m": 0.5, "cpu_idle_percent": 95.0 },
            "role": "coordinator",
        }],
        "policies": {
            machine.id(): crate::fleet_state::FleetMachinePolicy::new(
                engine.machine_policy(machine.id(), &machine.current_label()),
                None,
            ),
        },
        "pools": [],
        "execution_targets": {},
    })
    .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fleet fixture");
    std::fs::write(
        crate::paths::serve_info_path().expect("serve.info path"),
        serde_json::to_vec(&crate::serve::ServeInfo {
            pid: std::process::id(),
            addr: listener
                .local_addr()
                .expect("fleet fixture addr")
                .to_string(),
            token: None,
            isolated: false,
        })
        .expect("serve.info json"),
    )
    .expect("write serve.info");
    std::thread::spawn(move || {
        loop {
            let (mut stream, _) = accept_http_request(&listener, "GET /api/machines?state=true ");
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{state}",
                state.len()
            );
        }
    });
}
