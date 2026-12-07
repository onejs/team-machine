//! End-to-end tests for `tm serve`: REST + WebSocket.
//!
//! Each test spawns the Team Machine binary as a subprocess, a worker session,
//! and (where relevant) connects a WS client. TM_HOME is sandboxed
//! per test so we don't pollute the user's ~/.team-machine.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

use futures::{SinkExt, StreamExt};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::Value;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

/// The bearer every fixture daemon is started with; a loopback daemon always
/// requires one, so REST and websocket clients present it like the CLI does.
const FIXTURE_BEARER: &str = "fixture-daemon-bearer";

fn authed_curl() -> Command {
    let mut command = Command::new("curl");
    command.args(["-H", &format!("Authorization: Bearer {FIXTURE_BEARER}")]);
    command
}

fn authed(url: String) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let mut request = url.into_client_request().expect("websocket request");
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {FIXTURE_BEARER}")
            .parse()
            .expect("bearer header"),
    );
    request
}

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn tm_command(home: &Path) -> Command {
    tm_command_using(home, &home.join("bin/tm"))
}

fn tm_command_using(home: &Path, executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home);
    for key in ["TM_SESSION", "TM_TOKEN", "TM_ROLE", "TM_CAPABILITIES"] {
        command.env_remove(key);
    }
    command
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn configure_projects(home: &Path, paths: &[&Path]) {
    // project roots moved out of config.json into the engine file; the loader
    // refuses a config.json that still carries the migrated field.
    let mut engine = String::from("schema: 1\nprojects:\n  roots:\n");
    for path in paths {
        engine.push_str(&format!("    - {}\n", path.display()));
    }
    fs::write(home.join("engine.yaml"), engine).expect("write project config");
}

/// Point the machine's daemon-client service principal at `permission_set`.
///
/// Every tokenless loopback caller authenticates as this principal, so this is
/// what decides whether reaching the daemon is enough to use it.
fn set_daemon_client_permissions(home: &Path, permission_set: &str) {
    let machine: Value =
        serde_json::from_slice(&fs::read(home.join("machine.json")).expect("machine identity"))
            .expect("parse machine identity");
    let machine_id = machine["id"].as_str().expect("machine id");
    fs::write(
        home.join("config/principals/daemon-client.yaml"),
        format!(
            "schema: 1\nkind: service\nsubject: daemon-client@{machine_id}\npermissions: {permission_set}\n"
        ),
    )
    .expect("daemon client principal");
}

/// Reaching the daemon over loopback must not by itself authorize a product
/// route. The daemon accepts a tokenless local caller and resolves it to a
/// configured principal; if that principal holds no grants, every product route
/// has to refuse it, and granting the one action the route names is what turns
/// it into a 200.
#[test]
fn loopback_access_alone_does_not_authorize_a_product_route() {
    let (_tmp, home) = sandbox("route-authz");
    fs::write(
        home.join("config/permissions/unprivileged.yaml"),
        "schema: 1\ngrants: []\n",
    )
    .expect("empty permission set");
    let daemon = Daemon::spawn(&home);

    set_daemon_client_permissions(&home, "global:unprivileged");
    assert_eq!(
        curl_status(&daemon.url("/api/sessions")),
        403,
        "a principal with no grants must not read the session list"
    );
    // the negative control: the transport did not change, only the grant, so a
    // 200 here is the grant doing the work rather than loopback access.
    assert_eq!(
        curl_status(&daemon.url("/health")),
        200,
        "health is public and stays reachable throughout"
    );

    fs::write(
        home.join("config/permissions/unprivileged.yaml"),
        "schema: 1\ngrants:\n  - action: fleet.observe\n    scope: network\n",
    )
    .expect("granted permission set");
    let started = Instant::now();
    loop {
        if curl_status(&daemon.url("/api/sessions")) == 200 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "granting the action the route names did not authorize it"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// A held claim expires, while the live session bearer can mint a fresh claim
/// after the configured lifetime and a daemon restart.
///
/// The daemon mints a claim when it verifies a caller and refreshes it on each
/// later operation, so the lifetime bounds a claim a live connection is already
/// holding. Configuring a short one is what makes that reachable in a test;
/// before `authorization.session_actor_ttl_ms` existed, the only lifetime was a
/// compiled 24h constant and nothing exercised expiry at all.
#[tokio::test]
async fn session_bearer_reauthenticates_after_held_claim_expiry_and_daemon_restart() {
    let (tmp, home) = sandbox("actor-ttl");
    fs::write(
        home.join("engine.yaml"),
        "schema: 1\nauthorization:\n  session_actor_ttl_ms: 3000\n",
    )
    .expect("write engine config");
    set_session_permissions(
        &home,
        "  - action: fleet.observe\n    scope: network\n  - action: session.content.read\n    scope: self\n  - action: session.control\n    scope: self\n",
    );
    let script = tmp.path().join("ttl-worker.sh");
    write_exec(
        &script,
        "#!/bin/sh\nprintf '%s' \"$TM_TOKEN\" > \"$TM_HOME/ttl-actor-token\"\nprintf 'TTL-READY\\n'\nwhile :; do sleep 1; done\n",
    );
    let mut worker = Worker::spawn_with_harness(&home, "shell", &script);
    let actor_id = worker.wait_for_session();
    let started = Instant::now();
    let actor_token = loop {
        if let Ok(token) = fs::read_to_string(home.join("ttl-actor-token"))
            && !token.is_empty()
        {
            break token;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "ttl worker did not publish its actor token"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let daemon = Daemon::spawn(&home);

    let mut request = authed(daemon.ws_url());
    request.headers_mut().insert(
        "x-team-machine-actor-id",
        actor_id.parse().expect("actor id"),
    );
    request.headers_mut().insert(
        "x-team-machine-actor-token",
        actor_token.parse().expect("actor token"),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("websocket connect within the claim lifetime");

    let attach = serde_json::json!({
        "op": "term.attach",
        "session": actor_id,
        "viewport": { "cols": 80, "rows": 24 },
        "authoritative": true,
    })
    .to_string();
    ws.send(Message::Text(attach.clone().into()))
        .await
        .expect("send attach inside the lifetime");
    let inside = next_ws_verdict(&mut ws).await;
    assert_eq!(
        inside.as_str(),
        "ok",
        "a fresh claim must authorize its own session, got {inside}"
    );

    // outlive the configured lifetime, then reuse the SAME connection. The
    // input sequence makes this response unique: an earlier queued term.ready
    // frame cannot make the expiry control pass.
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    let expired_input_seq = 41;
    let expired_input = serde_json::json!({
        "op": "term.input",
        "session": actor_id,
        "stream_id": "expired-held-claim",
        "input_seq": expired_input_seq,
        "bytes_b64": "YQ==",
    })
    .to_string();
    ws.send(Message::Text(expired_input.into()))
        .await
        .expect("send input past the lifetime");
    let outside = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let frame: Value = serde_json::from_str(&text).expect("ws frame json");
                    if frame.get("level").and_then(Value::as_str) == Some("error") {
                        break format!("error: {frame}");
                    }
                    if frame.get("type").and_then(Value::as_str) == Some("term.input.ack")
                        && frame.get("input_seq").and_then(Value::as_u64) == Some(expired_input_seq)
                    {
                        break "ok".to_string();
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                    break "closed".to_string();
                }
                Some(Ok(_)) => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| "timeout".to_string());
    assert!(
        outside.starts_with("error") || outside == "closed",
        "a claim past its configured lifetime must stop authorizing, got {outside}"
    );

    // restarting the daemon discards every in-memory actor. the CLI still
    // authenticates because it presents the live session bearer on its new
    // request, and the receiver mints a fresh claim from the durable binding.
    drop(daemon);
    fs::remove_file(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap())
        .expect("remove stopped daemon endpoint");
    let daemon = Daemon::spawn(&home);
    let status = tm_command(&home)
        .args(["machine", "network", "status", "--json"])
        .env("TM_SESSION", &actor_id)
        .env("TM_TOKEN", &actor_token)
        .output()
        .expect("run authenticated fleet status after claim expiry and daemon restart");
    assert!(
        status.status.success(),
        "live bearer did not mint a fresh claim after restart: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let reported: Value = serde_json::from_slice(&status.stdout).expect("network status json");
    assert!(
        reported["machines"]
            .as_array()
            .is_some_and(|machines| machines.iter().any(|machine| machine["online"] == true)),
        "the freshly authenticated coordinator did not see the online fleet: {reported}"
    );

    // the same credential also establishes a new websocket. what expired was
    // the unrenewed claim, not the bearer, and the bearer remains the
    // revocation boundary.
    let mut reconnect = authed(daemon.ws_url());
    reconnect.headers_mut().insert(
        "x-team-machine-actor-id",
        actor_id.parse().expect("actor id"),
    );
    reconnect.headers_mut().insert(
        "x-team-machine-actor-token",
        actor_token.parse().expect("actor token"),
    );
    let (mut fresh, _) = tokio_tungstenite::connect_async(reconnect)
        .await
        .expect("the same bearer still mints a fresh claim");
    fresh
        .send(Message::Text(
            serde_json::json!({
                "op": "term.attach",
                "session": actor_id,
                "viewport": { "cols": 80, "rows": 24 },
                "authoritative": true,
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("send attach on the fresh claim");
    assert_eq!(
        next_ws_verdict(&mut fresh).await.as_str(),
        "ok",
        "a fresh claim from the same bearer must authorize again"
    );
}

/// A graceful (deploy-like) daemon restart must not end a live session: the
/// wrapper is a detached process, and the new daemon's repair pass must keep
/// a record whose leader still proves itself.
#[tokio::test]
async fn daemon_restart_keeps_live_session_records() {
    let (tmp, home) = sandbox("restart-keep");
    let script = tmp.path().join("keep-worker.sh");
    write_exec(
        &script,
        "#!/bin/sh\nprintf 'READY\\n'\nwhile :; do sleep 1; done\n",
    );
    let mut worker = Worker::spawn_with_harness(&home, "shell", &script);
    let session_id = worker.wait_for_session();
    let live_path = home.join("sessions").join(format!("{session_id}.json"));
    let daemon = Daemon::spawn(&home);
    assert!(
        live_path.exists(),
        "the live record must exist before the restart"
    );

    daemon.shutdown_graceful();
    assert!(
        home.join("shutdown-live.json").exists(),
        "a graceful shutdown must leave the live set for the next boot"
    );
    // a graceful shutdown already drops its pidfile; a kill would leave a
    // stale one behind, so clear either way before the reboot.
    let _ =
        fs::remove_file(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap());
    let _daemon = Daemon::spawn(&home);

    assert!(
        live_path.exists(),
        "the restart must not move a live session out of the live set"
    );
    let found = session_record_path(&home, &session_id).expect("record resolvable");
    assert_eq!(
        found, live_path,
        "the session must resolve live, not from the archive"
    );
    assert!(
        worker.child.try_wait().expect("poll worker").is_none(),
        "the wrapper must survive the daemon restart"
    );
}

/// If the wrapper is killed during the outage, it cannot finalize its own
/// record. The new daemon's repair pass must still name the restart death.
#[tokio::test]
async fn daemon_repair_names_wrapper_killed_while_it_was_down() {
    let (tmp, home) = sandbox("restart-killed-wrapper");
    fs::write(
        home.join("config/engine.yaml"),
        "schema: 1\nsession:\n  restart_death_window_ms: 60000\n",
    )
    .unwrap();
    let script = tmp.path().join("killed-wrapper-worker.sh");
    write_exec(
        &script,
        "#!/bin/sh\nprintf 'READY\\n'\nwhile :; do sleep 1; done\n",
    );
    let mut worker = Worker::spawn_with_harness(&home, "shell", &script);
    let session_id = worker.wait_for_session();
    let live_path = home.join("sessions").join(format!("{session_id}.json"));
    let record: Value =
        serde_json::from_slice(&fs::read(&live_path).expect("live record")).expect("record json");
    let agent_pid = record["pid"].as_u64().expect("agent pid") as i32;
    let daemon = Daemon::spawn(&home);
    daemon.shutdown_graceful();
    let _ =
        fs::remove_file(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap());

    worker.child.kill().expect("kill wrapper during outage");
    worker.child.wait().expect("reap killed wrapper");
    unsafe {
        libc::kill(agent_pid, libc::SIGKILL);
    }
    assert!(
        live_path.exists(),
        "killed wrapper left a live record to repair"
    );

    let _daemon = Daemon::spawn(&home);
    let archived_path = {
        let started = Instant::now();
        loop {
            match session_record_path(&home, &session_id) {
                Some(path) if path != live_path => break path,
                _ => {}
            }
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "new daemon never archived the killed wrapper"
            );
            thread::sleep(Duration::from_millis(100));
        }
    };
    let archived: Value =
        serde_json::from_slice(&fs::read(archived_path).expect("archive")).expect("archive json");
    let reason = archived["exit_reason"]
        .as_str()
        .expect("repair archived with a restart reason");
    assert!(
        reason.contains("died while the daemon was down"),
        "repair must name the restart, got: {reason}"
    );
}

/// Read frames until one settles the last operation, returning "ok" or "error".
async fn next_ws_verdict(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> String {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Some(Ok(Message::Text(text))) = ws.next().await else {
                return "closed".to_string();
            };
            let frame: Value = serde_json::from_str(&text).expect("ws frame json");
            if frame.get("level").and_then(Value::as_str) == Some("error") {
                return format!("error: {frame}");
            }
            if frame.get("type").and_then(Value::as_str) == Some("term.ready") {
                return "ok".to_string();
            }
        }
    })
    .await
    .unwrap_or_else(|_| "timeout".to_string())
}

/// Replace the permission set this sandbox's sessions run under.
///
/// A session holds no grants by default, so a test whose worker must read or
/// drive anything states exactly what it needs.
fn set_session_permissions(home: &Path, grants: &str) {
    fs::write(
        home.join("config/permissions/serve.yaml"),
        format!("schema: 1\ngrants:\n{grants}"),
    )
    .expect("session permission set");
}

fn sandbox(prefix: &str) -> (tempfile::TempDir, PathBuf) {
    // keep fixture sockets below sun_path's limit, including on macOS.
    let tmp = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .expect("serve fixture directory");
    let home = tmp.path().join("h");
    fs::create_dir_all(&home).unwrap();
    // these tests drive the REST and websocket surface as the machine's local
    // operator, so the CLI principal holds every action. session-scope
    // enforcement is exercised through actor bearers, whose grants come from
    // the session's own (empty) permission set.
    support::install_fixture_executables(&tm_exe(), &home);
    support::install_fixture_contract(&tm_exe(), &home);
    support::install_local_operator_authority(&home, "serve");
    (tmp, home)
}

/// Spawn `tm serve` and wait for `/health` to answer.
struct Daemon {
    child: Child,
    port: u16,
}

impl Daemon {
    fn spawn(home: &Path) -> Self {
        Self::spawn_with_token(home, None)
    }

    fn spawn_with_token(home: &Path, token: Option<&str>) -> Self {
        Self::spawn_with_token_and_path(home, token, None)
    }

    fn spawn_with_token_and_path(home: &Path, token: Option<&str>, path: Option<&str>) -> Self {
        Self::spawn_with_load(home, token, path, daemon_support::TEST_MACHINE_LOAD_JSON)
    }

    fn spawn_with_load(home: &Path, token: Option<&str>, path: Option<&str>, load: &str) -> Self {
        let mut command = tm_command(home);
        command.args([
            "daemon",
            "serve",
            "--isolated",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
        ]);
        command.args(["--token", token.unwrap_or(FIXTURE_BEARER)]);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let child = command
            .env("TM_TEST_MACHINE_LOAD_JSON", load)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(home.join("fixture-daemon.log")).unwrap())
            .spawn()
            .expect("spawn tm serve");
        let started = Instant::now();
        let port = loop {
            if let Ok(bytes) =
                fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap())
                && let Ok(info) = serde_json::from_slice::<Value>(&bytes)
                && let Some(addr) = info.get("addr").and_then(Value::as_str)
                && let Ok(addr) = addr.parse::<std::net::SocketAddr>()
            {
                break addr.port();
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "daemon did not write serve.info: {}",
                fs::read_to_string(home.join("fixture-daemon.log")).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(50));
        };
        let me = Daemon { child, port };
        me.wait_ready();
        daemon_support::install_daemon_client_authority(home);
        me
    }

    fn wait_ready(&self) {
        let url = format!("http://127.0.0.1:{}/health", self.port);
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            if let Ok(out) = Command::new("curl")
                .args(["-fsS", "-m", "1", &url])
                .output()
                && out.status.success()
                && out.stdout.starts_with(b"ok")
            {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "daemon did not answer /health within 10s on port {}",
            self.port
        );
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn ws_url(&self) -> String {
        format!("ws://127.0.0.1:{}/ws", self.port)
    }

    fn ws_attach_url(&self) -> String {
        format!("ws://127.0.0.1:{}/ws/attach", self.port)
    }

    fn tunnel_url(&self) -> String {
        format!("ws://127.0.0.1:{}/server-tunnel", self.port)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// Deploy-like stop: SIGTERM and wait for the graceful shutdown to
    /// finish, so shutdown hooks (live-set snapshot) run. `drop` kills,
    /// which models a crash instead.
    fn shutdown_graceful(mut self) {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let started = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => {}
            }
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "daemon did not exit within 15s after SIGTERM"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }
}

struct Worker {
    child: Child,
    home: PathBuf,
}

impl Worker {
    fn spawn(home: &Path, script: &Path) -> Self {
        Self::spawn_with_harness(home, "claude", script)
    }

    fn spawn_with_harness(home: &Path, harness: &str, script: &Path) -> Self {
        let child = tm_command(home)
            .args([
                "_session",
                "--harness",
                harness,
                "--permissions",
                "global:serve",
                "bash",
                script.to_str().unwrap(),
            ])
            // slash commands are gated on the runner's declared control
            // surface, which `tm run` states at launch. these
            // inline workers stand in for control-surface agents, so they
            // declare it the same way.
            .env("TM_RUNNER_MODE", "control")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tm run");
        Worker {
            child,
            home: home.to_path_buf(),
        }
    }

    /// Spawn a worker whose cwd is `dir` so the daemon discovers `dir`'s git
    /// repo as a project (project inventory derives from live session cwds).
    fn spawn_in_dir(home: &Path, dir: &Path, script: &Path) -> Self {
        Self::spawn_in_dir_with_harness(home, dir, "claude", script)
    }

    fn spawn_in_dir_with_harness(home: &Path, dir: &Path, harness: &str, script: &Path) -> Self {
        let child = tm_command(home)
            .args([
                "_session",
                "--harness",
                harness,
                "--permissions",
                "global:serve",
                "bash",
                script.to_str().unwrap(),
            ])
            .current_dir(dir)
            // slash commands are gated on the runner's declared control
            // surface, which `tm run` states at launch. these
            // inline workers stand in for control-surface agents, so they
            // declare it the same way.
            .env("TM_RUNNER_MODE", "control")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tm run in dir");
        Worker {
            child,
            home: home.to_path_buf(),
        }
    }

    fn wait_for_session(&mut self) -> String {
        let started = Instant::now();
        let live_dir = self.home.join("sessions");
        while started.elapsed() < Duration::from_secs(10) {
            if let Ok(entries) = fs::read_dir(&live_dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("json")
                        && let Some(name) = p.file_stem().and_then(|s| s.to_str())
                    {
                        return name.to_string();
                    }
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        // Dump stderr for diagnostics before panicking.
        let mut buf = String::new();
        if let Some(mut e) = self.child.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut buf);
        }
        panic!(
            "worker session record never appeared under {}. Team Machine stderr:\n{buf}",
            live_dir.display()
        );
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Locate a session's record JSON, checking the live directory first and then
/// the per-scope archive used after the session exits.
fn session_record_path(home: &Path, session_id: &str) -> Option<PathBuf> {
    let live = home.join("sessions").join(format!("{session_id}.json"));
    if live.exists() {
        return Some(live);
    }

    let scopes = home.join("scopes");
    let entries = fs::read_dir(&scopes).ok()?;
    for entry in entries.flatten() {
        let candidate = entry
            .path()
            .join("sessions")
            .join(format!("{session_id}.json"));
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// Every live and archived session record JSON path under `home`.
fn all_session_records(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let live = home.join("sessions");
    if let Ok(entries) = fs::read_dir(&live) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                out.push(p);
            }
        }
    }

    let scopes = home.join("scopes");
    if let Ok(scopes) = fs::read_dir(&scopes) {
        for scope in scopes.flatten() {
            let sessions_dir = scope.path().join("sessions");
            if let Ok(entries) = fs::read_dir(&sessions_dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("json") {
                        out.push(p);
                    }
                }
            }
        }
    }
    out
}

/// Read a session's `pty_log_path` straight off its record JSON.
fn pty_log_path(home: &Path, session_id: &str) -> PathBuf {
    let record = session_record_path(home, session_id).expect("session record");
    let json: Value = serde_json::from_slice(&fs::read(&record).expect("read session record"))
        .expect("parse session record");
    PathBuf::from(
        json.get("pty_log_path")
            .and_then(|v| v.as_str())
            .expect("record has pty_log_path"),
    )
}

fn curl_json(url: &str) -> Value {
    let out = authed_curl().args(["-fsS", url]).output().expect("curl");
    assert!(
        out.status.success(),
        "curl {url}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse JSON")
}

#[test]
fn launch_lookup_uses_terminal_receipts_without_reading_unrelated_history() {
    let (_tmp, home) = sandbox("launch-receipt");
    let daemon = Daemon::spawn(&home);
    let receipts = home.join("launch-attempts");
    fs::create_dir_all(&receipts).unwrap();
    fs::write(receipts.join("lt-fenced.json"), br#"{"state":"abandoned"}"#).unwrap();
    // unrelated unreadable history cannot invalidate a durable fence.
    let archive = home.join("scopes/history/sessions");
    fs::create_dir_all(&archive).unwrap();
    fs::write(archive.join("p-unrelated.json"), b"{").unwrap();
    let status = tm_command(&home)
        .args(["show", "launch-token", "lt-fenced"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["status"], "absent");
    assert_eq!(status["receipt"], "abandoned");
    let lookup = curl_json(&daemon.url("/api/fleet/launch-lookup?launch_token=lt-fenced"));
    assert_eq!(lookup["settled_absent"], true);

    fs::write(
        receipts.join("lt-preparing.json"),
        br#"{"state":"pending"}"#,
    )
    .unwrap();
    let status = tm_command(&home)
        .args(["show", "launch-token", "lt-preparing"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["status"], "pending");
    let lookup = curl_json(&daemon.url("/api/fleet/launch-lookup?launch_token=lt-preparing"));
    assert_eq!(lookup["pending"], true);

    // a wrapper may publish after its executor dies but before receipt repair.
    let live = home.join("sessions/p-preparing.json");
    let socket = home.join("p-preparing.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    fs::write(
        &live,
        serde_json::to_vec(&serde_json::json!({
            "id": "p-preparing", "pid": std::process::id(), "command": ["/bin/sh"],
            "cwd": home, "scope": "history", "harness": "other",
            "started_at_ms": 1, "state": "running",
            "socket_path": socket, "pty_log_path": "", "events_path": "",
            "summary_path": "", "launch_token": "lt-preparing"
        }))
        .unwrap(),
    )
    .unwrap();
    let lookup = curl_json(&daemon.url("/api/fleet/launch-lookup?launch_token=lt-preparing"));
    assert_eq!(lookup["session_id"], "p-preparing");

    fs::write(
        receipts.join("lt-started.json"),
        br#"{"state":"started","session_id":"p-receipt"}"#,
    )
    .unwrap();
    fs::write(
        archive.join("p-receipt.json"),
        serde_json::to_vec(&serde_json::json!({
            "id": "p-receipt", "pid": 1, "command": ["/bin/sh"],
            "cwd": home, "scope": "history", "harness": "other",
            "started_at_ms": 1, "state": "exited", "exited_at_ms": 2,
            "socket_path": "", "pty_log_path": "", "events_path": "",
            "summary_path": "", "launch_token": "lt-started"
        }))
        .unwrap(),
    )
    .unwrap();
    let lookup = curl_json(&daemon.url("/api/fleet/launch-lookup?launch_token=lt-started"));
    assert_eq!(lookup["session_id"], "p-receipt");
    // absent records retain the receipt's identity, never a false absence.
    fs::remove_file(archive.join("p-receipt.json")).unwrap();
    let lookup = curl_json(&daemon.url("/api/fleet/launch-lookup?launch_token=lt-started"));
    assert_eq!(lookup["session_id"], "p-receipt");
    assert_ne!(lookup["settled_absent"], true);
    // an unreceipted token still needs a complete absence proof.
    assert_eq!(
        curl_status(&daemon.url("/api/fleet/launch-lookup?launch_token=lt-unknown")),
        500
    );
}

#[test]
fn launch_lookup_keeps_a_refusal_proof_and_repairs_old_failures() {
    let (_tmp, home) = sandbox("launch-refusal");
    let daemon = Daemon::spawn(&home);
    let machine: Value =
        serde_json::from_slice(&fs::read(home.join("machine.json")).unwrap()).unwrap();
    let route = daemon.url(&format!(
        "/api/machines/{}/launch-lookup",
        machine["id"].as_str().unwrap()
    ));
    let post = |url: &str, body: Value| {
        let output = authed_curl()
            .args([
                "-sS",
                "--max-time",
                "10",
                "-H",
                "Content-Type: application/json",
                "-d",
                &body.to_string(),
                url,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    // this refusal settles the real handler's attempt before any wrapper exists.
    let refused = post(
        &daemon.url("/api/spawn"),
        serde_json::json!({
            "cwd": home, "command": ["/bin/sh", "-c", "exit 0"],
            "parent_id": "p-parent-missing", "launch_token": "lt-refused",
        }),
    );
    assert!(refused.get("error").is_some(), "{refused}");
    let archive = home.join("scopes/history/sessions");
    fs::create_dir_all(&archive).unwrap();
    let corrupt = archive.join("p-unrelated.json");
    fs::write(&corrupt, b"{").unwrap();
    let lookup = post(&route, serde_json::json!({"launch_token": "lt-refused"}));
    assert_eq!(lookup["found"], false, "{lookup}");
    assert!(
        lookup["failed"]
            .as_str()
            .is_some_and(|error| !error.is_empty())
    );
    let status = tm_command(&home)
        .args(["show", "launch-token", "lt-refused"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["status"], "absent");
    let execution = &status["execution"];
    assert_eq!(execution["state"], "finished", "{status}");
    assert_eq!(execution["released"], true, "{status}");
    assert!(execution["session_id"].is_null(), "{status}");
    assert_eq!(execution["error"], lookup["failed"], "{status}");

    // an older failure has no absence proof; corrupt history still blocks it.
    let old = home.join("launch-attempts/lt-old-failure.json");
    fs::write(&old, br#"{"state":"failed","error":"preparation refused"}"#).unwrap();
    let lookup = post(
        &route,
        serde_json::json!({"launch_token": "lt-old-failure", "settle": true}),
    );
    assert!(lookup.get("error").is_some(), "{lookup}");
    fs::remove_file(&corrupt).unwrap();
    let lookup = post(
        &route,
        serde_json::json!({"launch_token": "lt-old-failure", "settle": true}),
    );
    assert_eq!(lookup["failed"], "preparation refused", "{lookup}");
    fs::write(&corrupt, b"{").unwrap();
    let lookup = post(
        &route,
        serde_json::json!({"launch_token": "lt-old-failure"}),
    );
    assert_eq!(lookup["failed"], "preparation refused", "{lookup}");

    // a failed receipt without a proof must still recover an archived session.
    fs::write(
        home.join("launch-attempts/lt-recorded-failure.json"),
        br#"{"state":"failed","error":"startup ended"}"#,
    )
    .unwrap();
    fs::write(
        archive.join("p-recorded.json"),
        serde_json::to_vec(&serde_json::json!({
            "id": "p-recorded", "pid": 1, "command": ["/bin/sh"],
            "cwd": home, "scope": "history", "harness": "other",
            "started_at_ms": 1, "state": "exited", "exited_at_ms": 2,
            "socket_path": "", "pty_log_path": "", "events_path": "",
            "summary_path": "", "launch_token": "lt-recorded-failure"
        }))
        .unwrap(),
    )
    .unwrap();
    let lookup = post(
        &route,
        serde_json::json!({"launch_token": "lt-recorded-failure", "settle": true}),
    );
    assert_eq!(lookup["session_id"], "p-recorded", "{lookup}");
}

fn curl_status(url: &str) -> u16 {
    let out = authed_curl()
        .args(["-sS", "-o", "/dev/null", "-w", "%{http_code}", url])
        .output()
        .expect("curl status");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

/// GET a URL and return the raw body as text (for HTML proxy assertions).
fn curl_text(url: &str) -> String {
    let out = authed_curl()
        .args(["-fsS", url])
        .output()
        .expect("curl text");
    assert!(
        out.status.success(),
        "curl {url}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Run a `tm` subcommand against the sandboxed home, asserting success.
fn tm_cli(home: &Path, args: &[&str]) {
    let out = tm_command(home).args(args).output().expect("run tm cli");
    assert!(
        out.status.success(),
        "tm {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn project_with_git_root<'a>(projects: &'a Value, git_root: &Path) -> Option<&'a Value> {
    projects.as_array()?.iter().find(|project| {
        project
            .get("git_root")
            .and_then(Value::as_str)
            .and_then(|root| fs::canonicalize(root).ok())
            .as_deref()
            == Some(git_root)
    })
}

fn post_json(url: &str) -> Value {
    let out = authed_curl()
        .args(["-fsS", "-X", "POST", url])
        .output()
        .expect("curl");
    assert!(
        out.status.success(),
        "curl POST {url}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse JSON")
}

fn post_json_body(url: &str, body: &Value) -> Value {
    let out = authed_curl()
        .args([
            "-fsS",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &body.to_string(),
            url,
        ])
        .output()
        .expect("curl");
    assert!(
        out.status.success(),
        "curl POST {url}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse JSON")
}

fn post_json_body_status(url: &str, body: &Value) -> u16 {
    let out = authed_curl()
        .args([
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &body.to_string(),
            url,
        ])
        .output()
        .expect("curl");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

/// POST `url` and return only the HTTP status code — for routes like
/// `/stop` that reply 204 with no JSON body.
fn post_status(url: &str) -> u16 {
    let out = authed_curl()
        .args([
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-X",
            "POST",
            url,
        ])
        .output()
        .expect("curl");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

#[test]
fn zero_health_covers_the_embedded_router_that_serves_a_real_session() {
    let (tmp, home) = sandbox("zhealth");
    let daemon = Daemon::spawn(&home);
    let script = tmp.path().join("worker.sh");
    write_exec(&script, "#!/bin/sh\nwhile :; do sleep 1; done\n");
    let mut worker = Worker::spawn(&home, &script);
    let worker_id = worker.wait_for_session();

    let pull_url = daemon.url("/zero/pull");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let response = post_json_body(
            &pull_url,
            &serde_json::json!({
                "clientID": "health-integration-client",
                "clientGroupID": "health-integration-group",
                "cookie": null,
                "queries": {
                    "version": 1,
                    "patch": [{
                        "op": "put",
                        "hash": "health-integration-sessions-v1",
                        "ast": { "table": "session" },
                    }],
                },
            }),
        );
        let visible = response["rowsPatch"].as_array().is_some_and(|patch| {
            patch.iter().any(|entry| {
                entry["op"] == "put"
                    && entry["tableName"] == "session"
                    && entry["value"]["id"] == worker_id
            })
        });
        if visible {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "embedded public pull never exposed session {worker_id}: {response}"
        );
        thread::sleep(Duration::from_millis(100));
    }

    let health = curl_json(&daemon.url("/api/zero/health"));
    assert_eq!(health["ok"], true, "{health}");
    assert_eq!(
        health["schema"]["publication"]["compatible"], true,
        "{health}"
    );
}

#[test]
fn worker_actor_list_send_and_control_scope_is_enforced_end_to_end() {
    let (tmp, home) = sandbox("actor-scope");
    // this actor gets the shape a worker actually has: observe and message the
    // fleet, but read and drive only itself. that split is the whole point of
    // the test, and it used to come from a role's built-in capabilities.
    set_session_permissions(
        &home,
        "  - action: fleet.observe\n    scope: network\n  - action: session.send\n    scope: network\n  - action: session.content.read\n    scope: self\n  - action: session.control\n    scope: self\n",
    );
    let script = tmp.path().join("actor-worker.sh");
    write_exec(
        &script,
        "#!/bin/sh\nmkdir -p \"$TM_HOME/actor-tokens\"\nprintf '%s' \"$TM_TOKEN\" > \"$TM_HOME/actor-tokens/$TM_SESSION\"\nwhile :; do sleep 1; done\n",
    );
    let _first = Worker::spawn(&home, &script);
    let _second = Worker::spawn(&home, &script);

    let token_dir = home.join("actor-tokens");
    let started = Instant::now();
    let mut actors = Vec::new();
    while started.elapsed() < Duration::from_secs(10) {
        actors = fs::read_dir(&token_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let id = entry.file_name().into_string().ok()?;
                let token = fs::read_to_string(entry.path()).ok()?;
                (!token.is_empty()).then_some((id, token))
            })
            .collect();
        if actors.len() == 2 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(actors.len(), 2, "workers did not publish actor tokens");
    actors.sort_by(|left, right| left.0.cmp(&right.0));
    let (actor_id, actor_token) = &actors[0];
    let sibling_id = &actors[1].0;
    let daemon = Daemon::spawn(&home);

    let request_as = |claimed_actor_id: Option<&str>,
                      method: &str,
                      url: &str,
                      body: Option<&Value>|
     -> (u16, Vec<u8>) {
        let mut command = authed_curl();
        command.args([
            "-sS",
            "-w",
            "\n%{http_code}",
            "-X",
            method,
            "-H",
            &format!("x-team-machine-actor-token: {actor_token}"),
        ]);
        if let Some(claimed_actor_id) = claimed_actor_id {
            command.args([
                "-H",
                &format!("x-team-machine-actor-id: {claimed_actor_id}"),
            ]);
        }
        if let Some(body) = body {
            command.args([
                "-H",
                "Content-Type: application/json",
                "-d",
                &body.to_string(),
            ]);
        }
        let output = command.arg(url).output().expect("actor curl");
        assert!(
            output.status.success(),
            "actor curl {method} {url}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let split = output
            .stdout
            .iter()
            .rposition(|byte| *byte == b'\n')
            .expect("curl status separator");
        let status = std::str::from_utf8(&output.stdout[split + 1..])
            .expect("status utf8")
            .trim()
            .parse()
            .expect("status code");
        (status, output.stdout[..split].to_vec())
    };
    let request = |method: &str, url: &str, body: Option<&Value>| {
        request_as(Some(actor_id.as_str()), method, url, body)
    };

    assert_eq!(
        request_as(None, "GET", &daemon.url("/api/sessions"), None).0,
        401,
        "an actor bearer without its verified lookup id must fail closed"
    );
    assert_eq!(
        request_as(
            Some(sibling_id.as_str()),
            "GET",
            &daemon.url("/api/sessions"),
            None,
        )
        .0,
        401,
        "a client-supplied sibling id cannot rebind the actor bearer"
    );

    let (status, body) = request("GET", &daemon.url("/api/sessions?all=true"), None);
    assert_eq!(status, 200);
    let sessions: Value = serde_json::from_slice(&body).expect("session list");
    let own = sessions
        .as_array()
        .expect("session array")
        .iter()
        .find(|session| session.get("id").and_then(Value::as_str) == Some(actor_id.as_str()))
        .expect("own session");
    let sibling = sessions
        .as_array()
        .expect("session array")
        .iter()
        .find(|session| session.get("id").and_then(Value::as_str) == Some(sibling_id.as_str()))
        .expect("sibling session");
    assert!(!own["command"].as_array().expect("own command").is_empty());
    assert!(
        sibling["command"]
            .as_array()
            .expect("sibling command")
            .is_empty()
    );
    assert_eq!(sibling["cwd"], "");
    // the bearer hash is the only durable credential a record carries, and it
    // must never leave the daemon. assert it is present on disk first, or this
    // only proves the field was renamed.
    let own_record: Value = serde_json::from_slice(
        &fs::read(session_record_path(&home, actor_id).expect("actor record")).expect("read"),
    )
    .expect("parse actor record");
    assert!(own_record["authorization_token_hash"].is_string());
    assert!(own.get("authorization_token_hash").is_none());

    let (status, _) = request(
        "GET",
        &daemon.url(&format!("/api/sessions/{actor_id}/transcript")),
        None,
    );
    assert_eq!(status, 200);
    let (status, _) = request(
        "GET",
        &daemon.url(&format!("/api/sessions/{sibling_id}/transcript")),
        None,
    );
    assert_eq!(status, 403);
    let (status, _) = request(
        "GET",
        &daemon.url(&format!("/api/sessions/{actor_id}/terminal")),
        None,
    );
    assert_eq!(status, 200);
    let (status, _) = request(
        "GET",
        &daemon.url(&format!("/api/sessions/{sibling_id}/terminal")),
        None,
    );
    assert_eq!(status, 403);

    let input = serde_json::json!({"bytes_b64": "GQ=="});
    let (status, _) = request(
        "POST",
        &daemon.url(&format!("/api/sessions/{actor_id}/input")),
        Some(&input),
    );
    assert_eq!(status, 200);
    let (status, _) = request(
        "POST",
        &daemon.url(&format!("/api/sessions/{sibling_id}/input")),
        Some(&input),
    );
    assert_eq!(status, 403);

    let send = serde_json::json!({"text": "allowed", "enter": true});
    let (status, _) = request(
        "POST",
        &daemon.url(&format!("/api/sessions/{sibling_id}/send")),
        Some(&send),
    );
    assert_eq!(
        status, 200,
        "workers may coordinate with siblings through send.any"
    );
    drop(daemon);
    drop(_second);
    drop(_first);
}

#[tokio::test]
async fn terminal_attach_reauth_preserves_scope_and_first_post_expiry_input() {
    let (tmp, home) = sandbox("ws-actor-expiry");
    fs::write(
        home.join("engine.yaml"),
        "schema: 1\nauthorization:\n  session_actor_ttl_ms: 4000\n",
    )
    .expect("write engine config");
    // self-scoped grants, so the sibling attachment below is refused on scope
    // rather than on the worker holding no authority at all.
    set_session_permissions(
        &home,
        "  - action: fleet.observe\n    scope: network\n  - action: session.content.read\n    scope: self\n  - action: session.control\n    scope: self\n  - action: session.send\n    scope: network\n",
    );
    let token_path = home.join("actor-token");
    let script = tmp.path().join("actor-worker.sh");
    write_exec(
        &script,
        "#!/bin/sh\nprintf '%s' \"$TM_TOKEN\" > \"$TM_HOME/actor-token\"\nprintf 'ACTOR-READY\\n'\nwhile IFS= read -r line; do printf 'ACTOR-INPUT:%s\\n' \"$line\"; done\n",
    );
    let mut worker = Worker::spawn_with_harness(&home, "shell", &script);
    let actor_id = worker.wait_for_session();
    let started = Instant::now();
    let actor_token = loop {
        if let Ok(token) = fs::read_to_string(&token_path)
            && !token.is_empty()
        {
            break token;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "worker did not publish its actor token"
        );
        thread::sleep(Duration::from_millis(25));
    };

    let sibling_script = tmp.path().join("sibling-worker.sh");
    write_exec(&sibling_script, "#!/bin/sh\nwhile :; do sleep 1; done\n");
    let _sibling = Worker::spawn_with_harness(&home, "shell", &sibling_script);
    let started = Instant::now();
    let sibling_id = loop {
        let sibling = all_session_records(&home).into_iter().find_map(|path| {
            let record: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
            let id = record.get("id")?.as_str()?;
            (id != actor_id).then(|| id.to_string())
        });
        if let Some(id) = sibling {
            break id;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "sibling worker did not register"
        );
        thread::sleep(Duration::from_millis(25));
    };

    // a claim is minted per verification, so its lifetime is configuration
    // rather than a field on the record, and it starts when a connection
    // authenticates. Four seconds runs both the attach-only reconnect deadline
    // and the claim expiry inside the test.
    let daemon = Daemon::spawn(&home);
    let request = |url: String| {
        let mut request = authed(url);
        request.headers_mut().insert(
            "x-team-machine-actor-id",
            actor_id.parse().expect("actor id header"),
        );
        request.headers_mut().insert(
            "x-team-machine-actor-token",
            actor_token.parse().expect("actor token header"),
        );
        request
    };
    let expires_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_millis() as u64
        + 4_000;
    let (ordinary_ws, _) = tokio_tungstenite::connect_async(request(daemon.ws_url()))
        .await
        .expect("ordinary websocket connect before actor expiry");
    let (mut ws, _) = tokio_tungstenite::connect_async(request(daemon.ws_attach_url()))
        .await
        .expect("terminal websocket connect");

    // the attach-only verifier refreshes time, never grants. This worker can
    // still control only its own session.
    ws.send(Message::Text(
        serde_json::json!({
            "op": "term.attach",
            "session": sibling_id,
            "viewport": { "cols": 80, "rows": 24 },
            "authoritative": true,
        })
        .to_string()
        .into(),
    ))
    .await
    .expect("send unauthorized sibling attachment");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let frame = ws
                .next()
                .await
                .expect("websocket closed during scope control")
                .expect("read scope control frame");
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(&text).expect("scope frame json");
                if value.get("level").and_then(Value::as_str) == Some("error") {
                    assert!(
                        value.to_string().contains("action_or_scope_missing"),
                        "terminal verifier widened the actor scope: {value}"
                    );
                    break;
                }
            }
        }
    })
    .await
    .expect("sibling terminal attachment was not rejected");

    ws.send(Message::Text(
        serde_json::json!({
            "op": "term.attach",
            "session": actor_id,
            "viewport": { "cols": 80, "rows": 24 },
            "authoritative": true,
        })
        .to_string()
        .into(),
    ))
    .await
    .expect("send terminal attachment");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = ws
                .next()
                .await
                .expect("websocket closed before terminal attached")
                .expect("read terminal attachment frame");
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(&text).expect("terminal frame json");
                if value.get("type").and_then(Value::as_str) == Some("term.ready") {
                    break;
                }
            }
        }
    })
    .await
    .expect("terminal attachment was not authorized before actor expiry");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            }
        }
    })
    .await
    .expect("attach-only websocket did not cycle before actor expiry");

    let now_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_millis() as u64
    };
    while now_ms() <= expires_at_ms {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // whether an ordinary connection should outlive the claim it authenticated
    // with, or be dropped so the client re-authenticates the way the attach
    // socket deliberately does through `reauthenticate_at_ms`, is unsettled.
    // This test therefore asserts nothing about the held connection and only
    // proves a reconnect re-authenticates.
    drop(ordinary_ws);

    // a reconnect mints a fresh claim, so expiry bounds a claim already held
    // rather than the session's ability to authenticate again. What an expired
    // held claim stops authorizing is
    // `a_held_actor_claim_stops_working_at_the_configured_lifetime`.
    let (reconnected, _) = tokio_tungstenite::connect_async(request(daemon.ws_url()))
        .await
        .expect("ordinary websocket could not mint a fresh claim after expiry");
    drop(reconnected);

    let (mut ws, _) = tokio_tungstenite::connect_async(request(daemon.ws_attach_url()))
        .await
        .expect("attach websocket did not refresh the live expired actor");
    ws.send(Message::Text(
        serde_json::json!({
            "op": "term.attach",
            "session": actor_id,
            "viewport": { "cols": 80, "rows": 24 },
            "authoritative": true,
        })
        .to_string()
        .into(),
    ))
    .await
    .expect("send post-expiry terminal attachment");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let frame = ws
                .next()
                .await
                .expect("post-expiry attach websocket closed")
                .expect("read post-expiry attach frame");
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(&text).expect("terminal frame json");
                if value.get("type").and_then(Value::as_str) == Some("term.ready") {
                    break;
                }
            }
        }
    })
    .await
    .expect("post-expiry terminal attachment was not authorized");

    ws.send(Message::Text(
        serde_json::json!({
            "op": "term.input",
            "session": actor_id,
            "stream_id": "expiry-test",
            "input_seq": 1,
            "bytes_b64": "cG9zdC1leHBpcnkN",
        })
        .to_string()
        .into(),
    ))
    .await
    .expect("send first post-expiry terminal input");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = ws
                .next()
                .await
                .expect("websocket closed at actor expiry")
                .expect("read post-expiry terminal frame");
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(&text).expect("post-expiry frame json");
                assert_ne!(
                    value.get("level").and_then(Value::as_str),
                    Some("error"),
                    "post-expiry terminal input was rejected: {value}"
                );
                if value.get("type").and_then(Value::as_str) == Some("term.input.ack")
                    && value.get("input_seq").and_then(Value::as_u64) == Some(1)
                {
                    break;
                }
            }
        }
    })
    .await
    .expect("first post-expiry terminal input was not acknowledged");

    let pty_log = pty_log_path(&home, &actor_id);
    let started = Instant::now();
    loop {
        if fs::read_to_string(&pty_log).is_ok_and(|text| text.contains("ACTOR-INPUT:post-expiry")) {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "acknowledged post-expiry input did not reach the PTY"
        );
        thread::sleep(Duration::from_millis(25));
    }

    drop(ws);
    worker.child.kill().expect("kill actor worker");
    worker.child.wait().expect("reap actor worker");
    let record_path = session_record_path(&home, &actor_id).expect("dead actor record");
    let record: Value =
        serde_json::from_slice(&fs::read(record_path).expect("read dead actor record"))
            .expect("parse dead actor record");
    let socket_path = PathBuf::from(
        record
            .get("socket_path")
            .and_then(Value::as_str)
            .expect("dead actor socket path"),
    );
    let started = Instant::now();
    while std::os::unix::net::UnixStream::connect(&socket_path).is_ok() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "dead actor control socket remained reachable"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let revoked_error = tokio_tungstenite::connect_async(request(daemon.ws_attach_url()))
        .await
        .expect_err("terminal reconnect accepted a dead actor session");
    assert!(
        matches!(
            revoked_error,
            tokio_tungstenite::tungstenite::Error::Http(ref response)
                if response.status()
                    == tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED
        ),
        "dead actor reconnect returned the wrong result: {revoked_error}"
    );
}

fn pty_local_flags(master: &dyn portable_pty::MasterPty) -> libc::tcflag_t {
    let fd = master.as_raw_fd().expect("PTY master fd");
    let mut attrs = unsafe { std::mem::zeroed::<libc::termios>() };
    assert_eq!(
        unsafe { libc::tcgetattr(fd, &mut attrs) },
        0,
        "read PTY terminal attributes"
    );
    attrs.c_lflag
}

fn attach_signal_cleanup_case(home: &Path, session_id: &str, actor_token: &str, signal: i32) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open attach PTY");
    let cooked_before = pty_local_flags(&*pair.master);
    let output = Arc::new(Mutex::new(Vec::new()));
    let output_reader = Arc::clone(&output);
    let mut reader = pair.master.try_clone_reader().expect("clone PTY reader");
    let reader_thread = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(count) => output_reader
                    .lock()
                    .expect("attach output lock")
                    .extend_from_slice(&buf[..count]),
            }
        }
    });

    let mut command = CommandBuilder::new(tm_exe());
    command.args(["attach", session_id]);
    command.cwd(home);
    command.env("TM_HOME", home);
    command.env("HOME", home);
    command.env("TM_SESSION", session_id);
    command.env("TM_TOKEN", actor_token);
    let mut child = pair.slave.spawn_command(command).expect("spawn tm attach");
    drop(pair.slave);

    let started = Instant::now();
    loop {
        if output
            .lock()
            .expect("attach output lock")
            .windows(b"SIGNAL-WORKER-READY".len())
            .any(|window| window == b"SIGNAL-WORKER-READY")
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "attach did not authenticate through the local daemon path: {}",
            String::from_utf8_lossy(&output.lock().expect("attach output lock"))
        );
        thread::sleep(Duration::from_millis(25));
    }

    let pid = child.process_id().expect("attach process id");
    assert_eq!(
        unsafe { libc::kill(pid as i32, signal) },
        0,
        "deliver signal to attach"
    );
    let started = Instant::now();
    loop {
        if child.try_wait().expect("poll attach exit").is_some() {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "attach did not exit after signal {signal}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let cooked_after = pty_local_flags(&*pair.master);
    let cooked_mask = libc::ECHO | libc::ICANON;
    assert_eq!(
        cooked_after & cooked_mask,
        cooked_before & cooked_mask,
        "attach did not restore canonical echo after signal {signal}"
    );
    drop(pair.master);
    reader_thread.join().expect("join attach output reader");
    let output = output.lock().expect("attach output lock");
    for reset in [
        b"\x1b[>4;0m".as_slice(),
        b"\x1b[?2004l".as_slice(),
        b"\x1b[?1000l".as_slice(),
        b"\x1b[?1004l".as_slice(),
        b"\x1b[?2031l".as_slice(),
        b"\x1b[?1049l".as_slice(),
    ] {
        assert!(
            output.windows(reset.len()).any(|window| window == reset),
            "attach omitted reset {reset:?} after signal {signal}"
        );
    }
}

#[test]
fn attach_sigterm_and_sighup_restore_terminal_modes() {
    let (tmp, home) = sandbox("attach-signals");
    // `tm attach` runs as the session's own actor: it reads the terminal and
    // drives input, both against the session itself.
    set_session_permissions(
        &home,
        "  - action: session.content.read\n    scope: self\n  - action: session.control\n    scope: self\n",
    );
    let script = tmp.path().join("signal-worker.sh");
    write_exec(
        &script,
        "#!/bin/sh\nprintf '%s' \"$TM_TOKEN\" > \"$TM_HOME/signal-actor-token\"\nprintf 'SIGNAL-WORKER-READY\\n'\nwhile IFS= read -r line; do :; done\n",
    );
    let mut worker = Worker::spawn_with_harness(&home, "shell", &script);
    let session_id = worker.wait_for_session();
    let started = Instant::now();
    let actor_token = loop {
        if let Ok(token) = fs::read_to_string(home.join("signal-actor-token"))
            && !token.is_empty()
        {
            break token;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "signal worker did not publish its actor token"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let daemon = Daemon::spawn(&home);

    attach_signal_cleanup_case(&home, &session_id, &actor_token, libc::SIGTERM);
    attach_signal_cleanup_case(&home, &session_id, &actor_token, libc::SIGHUP);

    drop(daemon);
    drop(worker);
}

fn spawn_fixture_http_server() -> u16 {
    // discovery only probes fixed ports below 20000 (never ephemeral ones), so
    // the fixture must listen in that range.
    let start = 10_000 + (std::process::id() % 9_000) as u16;
    let listener = (0..9_000u16)
        .find_map(|offset| {
            let port = 10_000 + (start - 10_000 + offset) % 9_000;
            TcpListener::bind(("127.0.0.1", port)).ok()
        })
        .expect("bind fixture server below 20000");
    let port = listener.local_addr().expect("local addr").port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let (status, body) = if request.starts_with("GET /hello") {
                ("200 OK", "team-machine tunnel ok")
            } else {
                ("200 OK", "<html><body>fixture dev server</body></html>")
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

/// A session's `events_path` straight off its record JSON.
fn events_path(home: &Path, session_id: &str) -> PathBuf {
    let record = session_record_path(home, session_id).expect("session record");
    let json: Value = serde_json::from_slice(&fs::read(&record).expect("read session record"))
        .expect("parse session record");
    PathBuf::from(
        json.get("events_path")
            .and_then(|v| v.as_str())
            .expect("record has events_path"),
    )
}

fn wait_for_event_cursor(events_path: &Path, min_seq: usize) -> usize {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        let seq = fs::read_to_string(events_path)
            .map(|body| body.lines().filter(|line| !line.trim().is_empty()).count())
            .unwrap_or(0);
        if seq >= min_seq {
            return seq;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "event log {} did not reach cursor {min_seq}",
        events_path.display()
    );
}

fn set_pending_question_options(home: &Path, session_id: &str) {
    let record_path = session_record_path(home, session_id).expect("session record");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).expect("read record"))
        .expect("parse record");
    let obj = record.as_object_mut().expect("record object");
    obj.insert("state".into(), Value::String("idle".into()));
    obj.insert("awaiting_answer".into(), Value::Bool(true));
    obj.insert(
        "pending_question".into(),
        serde_json::json!({
            "prompt": "Which route do you want?",
            "options": [
                {"label": "alpha", "description": "first route"},
                {"label": "beta route", "description": "second route"}
            ]
        }),
    );
    fs::write(&record_path, serde_json::to_vec_pretty(&record).unwrap()).expect("write record");
}

fn git(repo: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git")
        .status
        .success();
    assert!(ok, "git {args:?} failed in {}", repo.display());
}

/// Init a git repo at `repo` with one committed tracked file, then modify it
/// so `git status` reports exactly one tracked modification (no untracked).
fn init_dirty_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q"]);
    git(repo, &["config", "user.email", "t@t.test"]);
    git(repo, &["config", "user.name", "T"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "seed"]);
    // dirty the tracked file — a tracked modification, not an untracked add,
    // so the assertion holds even under `--untracked-files=no`.
    fs::write(repo.join("README.md"), "changed\n").unwrap();
}

/// M1: `/api/sessions/{id}/turns` groups activity rows by their W1a
/// `turn_id`, and `/changes` surfaces the per-tool file mutations. We drive
/// it by appending synthetic W1a rows to a live session's event log, then
/// reading them back over HTTP — the same path a real claude/codex session
/// produces.
#[test]
fn rest_serves_turns_and_changes() {
    use std::io::Write as _;

    let (_tmp, home) = sandbox("rest-turns");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "working"
sleep 30
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut worker = Worker::spawn(&home, &worker_script);
    let worker_id = worker.wait_for_session();

    // Append a complete synthetic turn: start → tool call → file change →
    // end. Append-only, line-delimited — safe alongside the worker's own
    // writes.
    let log = events_path(&home, &worker_id);
    let rows = [
        format!(
            r#"{{"kind":"turn_start","ts_ms":1,"turn_id":"turn-{worker_id}-1","trigger":"user_prompt","source":"claude_hook"}}"#
        ),
        format!(
            r#"{{"kind":"activity","ts_ms":2,"turn_id":"turn-{worker_id}-1","source":"claude_hook","confidence":"exact","type":"tool_call","tool":"Bash","args_preview":"ls","status":"running"}}"#
        ),
        format!(
            r#"{{"kind":"activity","ts_ms":3,"turn_id":"turn-{worker_id}-1","source":"claude_tool","confidence":"exact","type":"file_change","path":"src/lib.rs","change":"modified","additions":4,"deletions":1,"tool_call_id":"call-1","session_id":"{worker_id}","diff":"diff --git a/src/lib.rs b/src/lib.rs\n@@\n-old\n+new\n"}}"#
        ),
        format!(
            r#"{{"kind":"turn_end","ts_ms":4,"turn_id":"turn-{worker_id}-1","status":"completed","source":"claude_hook"}}"#
        ),
    ];
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .expect("open events log");
        for row in &rows {
            writeln!(f, "{row}").expect("append row");
        }
    }

    // /turns groups the rows under turn-<id>-1.
    let turns = curl_json(&daemon.url(&format!("/api/sessions/{worker_id}/turns")));
    let arr = turns.as_array().expect("turns is an array");
    let turn = arr
        .iter()
        .find(|t| t.get("turn_id").and_then(|v| v.as_str()) == Some(&format!("turn-{worker_id}-1")))
        .unwrap_or_else(|| panic!("turn-{worker_id}-1 not in /turns: {turns}"));
    assert_eq!(
        turn.get("trigger").and_then(|v| v.as_str()),
        Some("user_prompt")
    );
    assert_eq!(
        turn.get("status").and_then(|v| v.as_str()),
        Some("completed")
    );
    let acts = turn
        .get("activities")
        .and_then(|v| v.as_array())
        .expect("turn has activities");
    assert_eq!(acts.len(), 2, "expected tool_call + file_change: {turn}");

    // /changes surfaces the file mutation with its turn linkage.
    let changes = curl_json(&daemon.url(&format!("/api/sessions/{worker_id}/changes")));
    let carr = changes.as_array().expect("changes is an array");
    let change = carr
        .iter()
        .find(|c| c.get("path").and_then(|v| v.as_str()) == Some("src/lib.rs"))
        .unwrap_or_else(|| panic!("src/lib.rs not in /changes: {changes}"));
    assert_eq!(change.get("op").and_then(|v| v.as_str()), Some("modified"));
    assert_eq!(change.get("additions").and_then(|v| v.as_u64()), Some(4));
    assert_eq!(
        change.get("turn_id").and_then(|v| v.as_str()),
        Some(format!("turn-{worker_id}-1").as_str())
    );

    // /diff normalizes those same evidence rows into the canonical
    // ChangeSet shape consumed by the app's diff rail.
    let diff = curl_json(&daemon.url(&format!("/api/sessions/{worker_id}/diff")));
    assert_eq!(diff.get("scope").and_then(|v| v.as_str()), Some("session"));
    let files = diff
        .get("files")
        .and_then(|v| v.as_array())
        .expect("diff files");
    let file = files
        .iter()
        .find(|f| f.get("path").and_then(|v| v.as_str()) == Some("src/lib.rs"))
        .unwrap_or_else(|| panic!("src/lib.rs not in /diff: {diff}"));
    assert_eq!(
        file.get("status").and_then(|v| v.as_str()),
        Some("modified")
    );
    assert_eq!(file.get("additions").and_then(|v| v.as_u64()), Some(4));
    assert_eq!(file.get("deletions").and_then(|v| v.as_u64()), Some(1));
    assert_eq!(
        file.get("tool_call_id").and_then(|v| v.as_str()),
        Some("call-1")
    );
    assert_eq!(
        file.get("confidence").and_then(|v| v.as_str()),
        Some("exact")
    );
    assert!(
        file.get("source_activity_ids")
            .and_then(|v| v.as_array())
            .is_some_and(|ids| !ids.is_empty()),
        "expected source_activity_ids in {file}"
    );
}

/// Regression: a session can finish while the daemon is unavailable. The
/// daemon's first reconcile must fold that archived event log into the local
/// durable sync projection; there is no live fanout transition left to trigger
/// a final history pass.
#[test]
fn sync_reconcile_projects_session_that_exited_during_daemon_downtime() {
    let (tmp, home) = sandbox("cloud-exited");
    let repo = tmp.path().join("repo");
    init_dirty_repo(&repo);
    configure_projects(&home, &[&repo]);

    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
sleep 2
"#,
    );
    let mut worker = Worker::spawn_in_dir(&home, &repo, &worker_script);
    let worker_id = worker.wait_for_session();
    let log = events_path(&home, &worker_id);
    let turn_id = format!("turn-{worker_id}-final");
    let rows = [
        serde_json::json!({
            "kind": "turn_start",
            "ts_ms": 1,
            "turn_id": turn_id,
            "trigger": "user_prompt",
            "source": "claude_hook",
        }),
        serde_json::json!({
            "kind": "activity",
            "ts_ms": 2,
            "turn_id": turn_id,
            "source": "claude_hook",
            "confidence": "exact",
            "type": "user_message",
            "text": "finish while offline",
            "session_id": worker_id,
            "message_id": "offline-user-message",
        }),
        serde_json::json!({
            "kind": "activity",
            "ts_ms": 3,
            "turn_id": turn_id,
            "source": "claude_transcript",
            "confidence": "exact",
            "type": "assistant_message",
            "text": "offline final answer",
            "model": "test-model",
        }),
        serde_json::json!({
            "kind": "turn_end",
            "ts_ms": 4,
            "turn_id": turn_id,
            "status": "completed",
            "source": "claude_hook",
        }),
    ];
    {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
    }
    worker
        .child
        .wait()
        .expect("worker exits while daemon is down");
    let archived: Value = serde_json::from_slice(
        &fs::read(session_record_path(&home, &worker_id).expect("archived session record"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        archived.get("state").and_then(Value::as_str),
        Some("exited")
    );

    let _daemon = Daemon::spawn(&home);
    let store_path = tm_machine::paths::versioned_home_path(&home, "state", "sync")
        .unwrap()
        .join("zero.sqlite");
    let started = Instant::now();
    loop {
        let projected = rusqlite::Connection::open_with_flags(
            &store_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|connection| {
            connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM \"message\" \
                 WHERE \"session_id\" = ?1 AND \"body\" = ?2)",
                rusqlite::params![&worker_id, "offline final answer"],
                |row| row.get::<_, bool>(0),
            )
        })
        .unwrap_or(false);
        if projected {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "daemon did not reconcile archived session {worker_id} into the local sync projection"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn rest_command_reaches_worker_and_logs_command_source() {
    let (_tmp, home) = sandbox("rest-command");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "command worker ready"
IFS= read -r line
echo "COMMAND_RECEIVED:$line"
sleep 30
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut worker = Worker::spawn_with_harness(&home, "shell", &worker_script);
    let worker_id = worker.wait_for_session();
    let command_url = daemon.url(&format!("/api/sessions/{worker_id}/command"));

    for bad_text in ["status", "/", "/   ", "/ status"] {
        let status = post_json_body_status(
            &command_url,
            &serde_json::json!({"text":bad_text,"enter":true}),
        );
        assert_eq!(
            status, 400,
            "invalid slash command {bad_text:?} should be rejected"
        );
    }

    let response = post_json_body(
        &command_url,
        &serde_json::json!({"text":"/status","enter":true}),
    );
    assert_eq!(response.get("ok").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        response.get("session_id").and_then(|v| v.as_str()),
        Some(worker_id.as_str())
    );
    assert_eq!(
        response.get("kind").and_then(|v| v.as_str()),
        Some("command")
    );
    assert_eq!(
        response.get("text").and_then(|v| v.as_str()),
        Some("/status")
    );
    assert_eq!(response.get("enter").and_then(|v| v.as_bool()), Some(true));

    let pty_log = pty_log_path(&home, &worker_id);
    let started = Instant::now();
    loop {
        if let Ok(text) = fs::read_to_string(&pty_log)
            && text.contains("COMMAND_RECEIVED:/status")
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "command never reached worker PTY log {}",
            pty_log.display()
        );
        thread::sleep(Duration::from_millis(100));
    }

    let events = fs::read_to_string(events_path(&home, &worker_id)).expect("read events");
    assert!(
        events.contains(r#""kind":"command""#),
        "missing command audit event:\n{events}"
    );
    assert!(
        events.contains("team_machine_command"),
        "missing semantic team_machine_command row:\n{events}"
    );
}

/// The public CLI parser, session-less origin attribution, live delivery,
/// and final PTY bytes are one contract. A helper-only test missed this path
/// before: the renderer was correct in isolation while the live CLI leaked
/// `--message` into the body and could omit or mislabel its source.
#[test]
fn cli_message_flag_preserves_sessionless_origin_in_delivery() {
    let (_tmp, home) = sandbox("cli-send-header");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "> send worker ready"
IFS= read -r line
echo "SEND_RECEIVED:$line"
sleep 30
"#,
    );

    let _daemon = Daemon::spawn(&home);
    let mut worker = Worker::spawn_with_harness(&home, "claude", &worker_script);
    let worker_id = worker.wait_for_session();
    wait_for_send_ready(&home, &worker_id);

    let output = tm_command(&home)
        .args([
            "send",
            &worker_id,
            "--message",
            "FINAL-HEADER-BODY",
            "--unverified",
        ])
        .env_remove("TM_SESSION")
        .stdin(Stdio::null())
        .output()
        .expect("run session-less tm send");
    assert!(
        output.status.success(),
        "send failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let machine: Value =
        serde_json::from_slice(&fs::read(home.join("machine.json")).expect("read machine.json"))
            .expect("parse machine.json");
    let label = machine["label"].as_str().expect("machine label");
    let expected_source = format!(
        "SEND_RECEIVED:[team-machine] message from cli@{label}, an unverified shell with no session: not the human's word, and it cannot receive a reply: FINAL-HEADER-BODY"
    );
    let pty_log = pty_log_path(&home, &worker_id);
    let started = Instant::now();
    let delivered = loop {
        let text = fs::read_to_string(&pty_log).unwrap_or_default();
        if text.contains(&expected_source) {
            break text;
        }
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "sessionless delivery never reached PTY; expected {expected_source:?}, got {text:?}"
        );
        thread::sleep(Duration::from_millis(100));
    };

    assert!(!delivered.contains("--message"));
    assert!(!delivered.contains("message from agent cli@"));
}

#[test]
fn rest_chunks_resume_by_event_seq() {
    let (_tmp, home) = sandbox("rest-chunks");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "chunk-cursor"
sleep 30
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut worker = Worker::spawn(&home, &worker_script);
    let worker_id = worker.wait_for_session();
    let events_log = events_path(&home, &worker_id);
    wait_for_event_cursor(&events_log, 1);
    let pty_log = pty_log_path(&home, &worker_id);
    let summaries_dir = pty_log
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("summaries");
    fs::create_dir_all(&summaries_dir).unwrap();
    let summaries_path = summaries_dir.join(format!("{worker_id}.summaries.jsonl"));
    fs::write(
        &summaries_path,
        r#"{"seq":1,"ts_ms":1,"since_pty_offset":0,"until_pty_offset":0,"headline":"legacy"}"#,
    )
    .unwrap();

    let legacy = curl_json(&daemon.url(&format!("/api/sessions/{worker_id}/chunks?since_seq=0")));
    let legacy_next = legacy
        .get("next_seq")
        .and_then(|v| v.as_u64())
        .expect("legacy next_seq");
    assert!(
        legacy_next > 0,
        "legacy chunks should advance to the raw event cursor: {legacy}"
    );

    fs::write(
        &summaries_path,
        [
            r#"{"seq":1,"ts_ms":1,"since_pty_offset":0,"until_pty_offset":0,"since_event_seq":1,"until_event_seq":2,"headline":"first"}"#,
            r#"{"seq":2,"ts_ms":2,"since_pty_offset":0,"until_pty_offset":0,"since_event_seq":3,"until_event_seq":5,"headline":"second"}"#,
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    let chunks = curl_json(&daemon.url(&format!("/api/sessions/{worker_id}/chunks?since_seq=2")));
    assert_eq!(chunks.get("next_seq").and_then(|v| v.as_u64()), Some(5));
    let arr = chunks
        .get("chunks")
        .and_then(|v| v.as_array())
        .expect("chunks array");
    assert_eq!(
        arr.len(),
        1,
        "expected only the chunk after event seq 2: {chunks}"
    );
    assert_eq!(
        arr[0].get("headline").and_then(|v| v.as_str()),
        Some("second")
    );

    let initial_context = curl_json(&daemon.url(&format!(
        "/api/sessions/{worker_id}/context?consumer=native-ui"
    )));
    assert_eq!(
        initial_context.get("since_seq").and_then(|v| v.as_u64()),
        Some(0),
        "new consumer should start at cursor 0: {initial_context}"
    );
    assert_eq!(
        initial_context.get("next_seq").and_then(|v| v.as_u64()),
        Some(5),
        "initial consumer context should advance over all chunks: {initial_context}"
    );
    assert_eq!(
        initial_context.get("advanced").and_then(|v| v.as_bool()),
        Some(false),
        "context should not advance the cursor unless requested: {initial_context}"
    );
    assert_eq!(
        initial_context.get("consumer").and_then(|v| v.as_str()),
        Some("native-ui"),
        "context should echo the consumer: {initial_context}"
    );
    assert_eq!(
        initial_context
            .get("chunks")
            .and_then(|v| v.as_array())
            .map(Vec::len),
        Some(2),
        "initial consumer context should return both chunks: {initial_context}"
    );

    let advanced_context = curl_json(&daemon.url(&format!(
        "/api/sessions/{worker_id}/context?consumer=native-ui&advance=true"
    )));
    assert_eq!(
        advanced_context.get("since_seq").and_then(|v| v.as_u64()),
        Some(0),
        "first advancing read should still start from cursor 0: {advanced_context}"
    );
    assert_eq!(
        advanced_context.get("next_seq").and_then(|v| v.as_u64()),
        Some(5),
        "advancing read should store the covered cursor: {advanced_context}"
    );
    assert_eq!(
        advanced_context.get("advanced").and_then(|v| v.as_bool()),
        Some(true),
        "context should report cursor advancement: {advanced_context}"
    );

    let resumed_context = curl_json(&daemon.url(&format!(
        "/api/sessions/{worker_id}/context?consumer=native-ui"
    )));
    assert_eq!(
        resumed_context.get("since_seq").and_then(|v| v.as_u64()),
        Some(5),
        "consumer should resume from the advanced cursor: {resumed_context}"
    );
    assert_eq!(
        resumed_context.get("next_seq").and_then(|v| v.as_u64()),
        Some(5),
        "resumed consumer context should keep the cursor when no chunks are new: {resumed_context}"
    );
    assert!(
        resumed_context
            .get("chunks")
            .and_then(|v| v.as_array())
            .expect("resumed context chunks array")
            .is_empty(),
        "resumed consumer context should not replay old chunks: {resumed_context}"
    );
    assert_eq!(
        curl_status(&daemon.url(&format!("/api/sessions/{worker_id}/context?advance=true"))),
        400,
        "advancing context should require a consumer"
    );
    assert_eq!(
        curl_status(&daemon.url(&format!(
            "/api/sessions/{worker_id}/context?consumer=native-ui&since_seq=5"
        ))),
        400,
        "context should reject ambiguous consumer plus since_seq cursors"
    );

    let context = curl_json(&daemon.url(&format!("/api/sessions/{worker_id}/context?since_seq=5")));
    assert_eq!(context.get("since_seq").and_then(|v| v.as_u64()), Some(5));
    assert_eq!(context.get("next_seq").and_then(|v| v.as_u64()), Some(5));
    assert!(
        context
            .get("chunks")
            .and_then(|v| v.as_array())
            .expect("context chunks array")
            .is_empty(),
        "context should not replay chunks already covered by event seq 5: {context}"
    );
}

#[tokio::test]
async fn server_tunnel_proxies_discovered_http_server() {
    use base64::Engine as _;

    let (_tmp, home) = sandbox("server-tunnel");
    let fixture_port = spawn_fixture_http_server();
    let daemon = Daemon::spawn(&home);

    let servers = post_json(&daemon.url("/api/local-servers/scan"));
    let server = servers
        .as_array()
        .expect("servers array")
        .iter()
        .find(|server| server.get("port").and_then(|v| v.as_u64()) == Some(fixture_port as u64))
        .unwrap_or_else(|| panic!("fixture port {fixture_port} not discovered: {servers}"));
    let server_id = server
        .get("server_id")
        .and_then(|v| v.as_str())
        .expect("server_id")
        .to_string();
    let machine_id = server
        .get("machine_id")
        .and_then(|v| v.as_str())
        .expect("machine_id")
        .to_string();

    let (mut ws, _) = tokio_tungstenite::connect_async(authed(daemon.tunnel_url()))
        .await
        .expect("tunnel ws connect");
    let open = serde_json::json!({
        "op": "open",
        "stream_id": "st-http",
        "machine_id": machine_id,
        "server_id": server_id,
        "request": {
            "method": "GET",
            "path": "/hello",
            "headers": {
                "host": format!("localhost:{fixture_port}"),
                "accept": "text/html"
            }
        }
    });
    ws.send(Message::Text(open.to_string().into()))
        .await
        .expect("send tunnel open");

    let mut status = None;
    let mut body = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline {
        let recv = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        let Ok(Some(Ok(Message::Text(text)))) = recv else {
            continue;
        };
        let frame: Value = serde_json::from_str(&text).expect("parse tunnel frame");
        match frame.get("op").and_then(|v| v.as_str()) {
            Some("server.headers") => {
                status = frame.get("status").and_then(|v| v.as_u64());
            }
            Some("server.data") => {
                let bytes_b64 = frame
                    .get("bytes_b64")
                    .and_then(|v| v.as_str())
                    .expect("bytes_b64");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(bytes_b64)
                    .expect("decode tunnel data");
                body.extend(bytes);
            }
            Some("server.end") => break,
            Some("server.error") => panic!("tunnel error frame: {frame}"),
            _ => {}
        }
    }

    assert_eq!(status, Some(200));
    assert_eq!(
        String::from_utf8(body).expect("body utf8"),
        "team-machine tunnel ok"
    );
}

/// End-to-end for the opt-in **sites** feature (`src/sites.rs`): a live session
/// exposes a localhost dev server, the daemon surfaces it on `/api/sites`, and
/// the reverse-proxy serves the page with root-absolute URLs mapped through the
/// proxy plus its sub-paths. This is the exact path the phone WebView loads on a
/// real device, so a regression here would silently turn the in-app Site into a
/// blank box again.
#[tokio::test]
async fn sites_expose_surfaces_in_api_and_reverse_proxies_the_dev_server() {
    let (_tmp, home) = sandbox("sites-proxy");
    let fixture_port = spawn_fixture_http_server();
    let daemon = Daemon::spawn(&home);

    // a live session owns the site (read_live gates on session liveness).
    let script = _tmp.path().join("worker.sh");
    write_exec(&script, "#!/bin/bash\nsleep 30\n");
    let mut worker = Worker::spawn_with_harness(&home, "shell", &script);
    let session_id = worker.wait_for_session();

    // opt the dev server in as a browsable site for that session.
    tm_cli(
        &home,
        &["share", &fixture_port.to_string(), "--session", &session_id],
    );

    // the reconcile loop (~3s) folds the registry file into the /api/sites cache.
    let deadline = Instant::now() + Duration::from_secs(8);
    let site_id = loop {
        let sites = curl_json(&daemon.url("/api/sites"));
        if let Some(site) = sites.as_array().and_then(|a| {
            a.iter()
                .find(|s| s.get("port").and_then(|v| v.as_u64()) == Some(fixture_port as u64))
        }) {
            assert_eq!(
                site.get("session_id").and_then(|v| v.as_str()),
                Some(session_id.as_str()),
                "site bound to its owning session"
            );
            break site
                .get("site_id")
                .and_then(|v| v.as_str())
                .expect("site_id")
                .to_string();
        }
        assert!(
            Instant::now() < deadline,
            "exposed site never surfaced in /api/sites"
        );
        thread::sleep(Duration::from_millis(150));
    };

    // the daemon reverse-proxies the site root and maps root-absolute imports
    // through the proxy origin without changing relative URL depth.
    let proxy_base = format!("/api/sites/{site_id}/proxy");
    let root = curl_text(&daemon.url(&format!("{proxy_base}/")));
    assert!(
        root.contains("fixture dev server"),
        "proxy served the dev server HTML: {root}"
    );
    assert!(
        root.contains("type=\"importmap\"")
            && root.contains(&format!("\"/\":\"{proxy_base}/\""))
            && root.contains(&format!("var B=\"{proxy_base}\"")),
        "proxy did not map static and runtime root URLs: {root}"
    );

    // sub-paths proxy through too (the fixture's /hello route). Assert the
    // upstream body made it through rather than byte-equality because HTML is
    // rewritten on every path.
    assert!(
        curl_text(&daemon.url(&format!("{proxy_base}/hello"))).contains("team-machine tunnel ok"),
        "sub-path proxied through to the dev server"
    );

    // ending the owning session drops the site from /api/sites.
    drop(worker);
    let gone_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let sites = curl_json(&daemon.url("/api/sites"));
        let still = sites
            .as_array()
            .map(|a| {
                a.iter()
                    .any(|s| s.get("site_id").and_then(|v| v.as_str()) == Some(site_id.as_str()))
            })
            .unwrap_or(false);
        if !still {
            break;
        }
        assert!(
            Instant::now() < gone_deadline,
            "site never disappeared after the owning session ended"
        );
        thread::sleep(Duration::from_millis(150));
    }
    assert_eq!(
        curl_status(&daemon.url(&format!("{proxy_base}/"))),
        404,
        "proxy to a dead session's site 404s"
    );
}

#[tokio::test]
async fn ws_subscribe_streams_events_and_transcript() {
    let (_tmp, home) = sandbox("ws-stream");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
for i in 1 2 3 4; do echo "tick $i"; sleep 0.4; done
sleep 30
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut _worker = Worker::spawn(&home, &worker_script);
    let worker_id = _worker.wait_for_session();
    // Give the manager loop a moment to spawn the fanout.
    tokio::time::sleep(Duration::from_millis(800)).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(authed(daemon.ws_url()))
        .await
        .expect("ws connect");

    let subscribe = serde_json::json!({
        "op": "subscribe",
        "session": worker_id,
        "with_transcript": true,
    });
    ws.send(Message::Text(subscribe.to_string().into()))
        .await
        .unwrap();

    let mut got_transcript = false;
    let mut got_event = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);

    while tokio::time::Instant::now() < deadline {
        let recv = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        let Ok(Some(Ok(msg))) = recv else { break };
        let text = match msg {
            Message::Text(t) => t.to_string(),
            _ => continue,
        };
        let obj: Value = serde_json::from_str(&text).expect("parse ws frame");
        match obj.get("type").and_then(|v| v.as_str()) {
            Some("transcript_chunk") => got_transcript = true,
            Some("event") => got_event = true,
            _ => {}
        }
        if got_transcript && got_event {
            break;
        }
    }

    assert!(
        got_transcript,
        "did not receive any transcript_chunk for {worker_id}"
    );
    assert!(got_event, "did not receive any event frame for {worker_id}");
}

#[tokio::test]
async fn ws_activity_question_carries_turn_and_provenance() {
    use std::io::Write as _;

    let (_tmp, home) = sandbox("ws-question");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "ready for synthetic question"
sleep 30
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut _worker = Worker::spawn(&home, &worker_script);
    let worker_id = _worker.wait_for_session();
    tokio::time::sleep(Duration::from_millis(800)).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(authed(daemon.ws_url()))
        .await
        .expect("ws connect");

    let subscribe = serde_json::json!({
        "op": "subscribe",
        "session": worker_id,
    });
    ws.send(Message::Text(subscribe.to_string().into()))
        .await
        .unwrap();

    let turn_id = format!("turn-{worker_id}-9");
    let log = events_path(&home, &worker_id);
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .expect("open events log");
        writeln!(
            f,
            r#"{{"kind":"activity","ts_ms":2,"turn_id":"{turn_id}","source":"claude_transcript","confidence":"high","type":"question","prompt":"Choose a branch","options":["main","feature"]}}"#
        )
        .expect("append question");
        f.flush().expect("flush events log");
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut question = None;
    while tokio::time::Instant::now() < deadline {
        let recv = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        let Ok(Some(Ok(Message::Text(text)))) = recv else {
            continue;
        };
        let obj: Value = serde_json::from_str(&text).expect("parse ws frame");
        if obj.get("type").and_then(|v| v.as_str()) == Some("activity.question")
            && obj.get("prompt").and_then(|v| v.as_str()) == Some("Choose a branch")
        {
            question = Some(obj);
            break;
        }
    }

    let question = question
        .unwrap_or_else(|| panic!("did not receive typed activity.question for {worker_id}"));
    assert_eq!(
        question.get("turn_id").and_then(|v| v.as_str()),
        Some(turn_id.as_str()),
        "typed question should carry turn_id: {question}"
    );
    assert_eq!(
        question.get("source").and_then(|v| v.as_str()),
        Some("claude_transcript"),
        "typed question should carry source: {question}"
    );
    assert_eq!(
        question.get("confidence").and_then(|v| v.as_str()),
        Some("high"),
        "typed question should carry confidence: {question}"
    );
    let options = question
        .get("options")
        .and_then(|v| v.as_array())
        .expect("question options array");
    assert_eq!(options.len(), 2, "expected two options: {question}");
    assert!(
        question
            .get("machine_id")
            .and_then(|v| v.as_str())
            .is_some_and(|id| id.starts_with("mc-")),
        "typed question should carry machine_id: {question}"
    );
}

#[tokio::test]
async fn ws_session_state_carries_pending_question_options_and_controls() {
    use std::io::Write as _;

    let (_tmp, home) = sandbox("ws-state");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "ready for state frame"
sleep 30
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut _worker = Worker::spawn_with_harness(&home, "shell", &worker_script);
    let worker_id = _worker.wait_for_session();
    tokio::time::sleep(Duration::from_millis(800)).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(authed(daemon.ws_url()))
        .await
        .expect("ws connect");

    let subscribe = serde_json::json!({
        "op": "subscribe",
        "session": worker_id,
    });
    ws.send(Message::Text(subscribe.to_string().into()))
        .await
        .unwrap();

    let log = events_path(&home, &worker_id);
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .expect("open events log");
        writeln!(
            f,
            r#"{{"kind":"activity","ts_ms":4241,"source":"codex_native","confidence":"high","type":"question","prompt":"Which route do you want?","options":[{{"label":"alpha","description":"first route"}},{{"label":"beta route","description":"second route"}}]}}"#
        )
        .expect("append question");
        writeln!(
            f,
            r#"{{"kind":"state","ts_ms":4242,"state":"idle","awaiting_answer":true,"question":"Which route do you want?"}}"#
        )
        .expect("append state");
        f.flush().expect("flush events log");
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut state = None;
    while tokio::time::Instant::now() < deadline {
        let recv = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        let Ok(Some(Ok(Message::Text(text)))) = recv else {
            continue;
        };
        let obj: Value = serde_json::from_str(&text).expect("parse ws frame");
        if obj.get("type").and_then(|v| v.as_str()) == Some("session.state")
            && obj.get("ts_ms").and_then(|v| v.as_u64()) == Some(4242)
        {
            state = Some(obj);
            break;
        }
    }

    let state = state.unwrap_or_else(|| panic!("did not receive session.state for {worker_id}"));
    assert_eq!(
        state.get("session_id").and_then(|v| v.as_str()),
        Some(worker_id.as_str()),
        "state frame should identify the session: {state}"
    );
    assert_eq!(
        state.get("state").and_then(|v| v.as_str()),
        Some("idle"),
        "state frame should carry the state enum: {state}"
    );
    assert_eq!(
        state.get("awaiting_answer").and_then(|v| v.as_bool()),
        Some(true),
        "state frame should carry awaiting_answer: {state}"
    );
    let pending = state
        .get("pending_question")
        .and_then(|v| v.as_object())
        .expect("pending question object");
    assert_eq!(
        pending.get("prompt").and_then(|v| v.as_str()),
        Some("Which route do you want?"),
        "state frame should carry the pending prompt: {state}"
    );
    let options = pending
        .get("options")
        .and_then(|v| v.as_array())
        .expect("pending options array");
    assert_eq!(options.len(), 2, "expected two pending options: {state}");
    assert_eq!(
        options[1].get("label").and_then(|v| v.as_str()),
        Some("beta route"),
        "state frame should preserve option labels: {state}"
    );
    let controls = state
        .get("controls")
        .and_then(|v| v.as_object())
        .expect("controls object");
    assert_eq!(
        controls.get("answer").and_then(|v| v.as_bool()),
        Some(true),
        "state frame should enable answer control: {state}"
    );
    assert_eq!(
        controls.get("answer_options").and_then(|v| v.as_bool()),
        Some(true),
        "state frame should enable answer option selectors: {state}"
    );
}

fn wait_for_send_ready(home: &Path, session_id: &str) {
    let record_path = home.join("sessions").join(format!("{session_id}.json"));
    let mut last_len = 0;
    let mut last_progress = Instant::now();
    let silence_limit = Duration::from_secs(10);
    loop {
        if let Ok(raw) = fs::read_to_string(&record_path)
            && let Ok(json) = serde_json::from_str::<Value>(&raw)
        {
            let input_ready = json
                .get("input_ready_at_ms")
                .and_then(Value::as_u64)
                .is_some();
            let is_idle = json.get("state").and_then(Value::as_str) == Some("idle");
            if input_ready || is_idle {
                if let Some(sock) = json.get("socket_path").and_then(Value::as_str) {
                    if std::os::unix::net::UnixStream::connect(sock).is_ok() {
                        return;
                    }
                }
            }
            if let Some(events_path) = json.get("events_path").and_then(Value::as_str) {
                if let Ok(events) = fs::read_to_string(events_path) {
                    let has_idle = events.lines().any(|line| {
                        serde_json::from_str::<Value>(line).is_ok_and(|e| {
                            e.get("kind").and_then(Value::as_str) == Some("state")
                                && e.get("state").and_then(Value::as_str) == Some("idle")
                        })
                    });
                    if has_idle {
                        if let Some(sock) = json.get("socket_path").and_then(Value::as_str) {
                            if std::os::unix::net::UnixStream::connect(sock).is_ok() {
                                return;
                            }
                        }
                    }
                }
            }
            if json
                .get("pty_log_path")
                .and_then(Value::as_str)
                .is_some_and(|p| fs::metadata(p).map_or(0, |m| m.len()) > last_len)
            {
                last_len = json
                    .get("pty_log_path")
                    .and_then(Value::as_str)
                    .and_then(|p| fs::metadata(p).ok())
                    .map_or(0, |m| m.len());
                last_progress = Instant::now();
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "session {session_id} went silent without becoming send-ready"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

/// `tm session input type` (raw text, no Enter) followed by `tm session input key
/// enter` (a real Enter key) drives a session's PTY directly over its control
/// socket — no daemon involved — and the worker's `read` sees the line.
#[test]
fn input_type_then_key_enter_reach_worker() {
    let (_tmp, home) = sandbox("input");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "ready"
IFS= read -r line
echo "input-echo:$line"
sleep 30
"#,
    );

    let mut worker = Worker::spawn_with_harness(&home, "shell", &worker_script);
    let worker_id = worker.wait_for_session();
    wait_for_send_ready(&home, &worker_id);

    // raw text, no submit
    let status = tm_command(&home)
        .args(["session", "input", "type", &worker_id, "payload-from-input"])
        .stdin(Stdio::null())
        .status()
        .expect("run `input type`");
    assert!(status.success(), "`input type` exited non-zero");

    // a real Enter key submits the line to `read`
    let status = tm_command(&home)
        .args(["session", "input", "key", &worker_id, "enter"])
        .stdin(Stdio::null())
        .status()
        .expect("run `input key enter`");
    assert!(status.success(), "`input key enter` exited non-zero");

    let pty_log = pty_log_path(&home, &worker_id);
    let mut last_len = 0;
    let mut last_progress = Instant::now();
    let silence_limit = Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(&pty_log) {
            if text.len() > last_len {
                last_len = text.len();
                last_progress = Instant::now();
            }
            if text.contains("input-echo:payload-from-input") {
                break;
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "expected input-echo:payload-from-input in {}",
            pty_log.display()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test]
async fn ws_answer_option_label_reaches_worker_and_logs_answer_source() {
    let (_tmp, home) = sandbox("ws-answer");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "> ready for ws answer"
IFS= read -r line
echo "WS_ANSWER:$line"
sleep 30
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut worker = Worker::spawn_with_harness(&home, "claude", &worker_script);
    let worker_id = worker.wait_for_session();
    wait_for_send_ready(&home, &worker_id);
    set_pending_question_options(&home, &worker_id);

    let (mut ws, _) = tokio_tungstenite::connect_async(authed(daemon.ws_url()))
        .await
        .expect("ws connect");
    let answer = serde_json::json!({
        "op": "answer",
        "session": worker_id,
        "option_label": "beta route",
        "enter": true,
    });
    ws.send(Message::Text(answer.to_string().into()))
        .await
        .unwrap();
    let mut ack = None;
    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < drain_deadline {
        match tokio::time::timeout(Duration::from_millis(300), ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let value: Value = serde_json::from_str(&text).expect("ws json");
                if value.get("type").and_then(|v| v.as_str()) == Some("control.ack") {
                    ack = Some(value);
                    break;
                }
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(err))) => panic!("ws read failed: {err}"),
            Ok(None) => break,
            Err(_) => {}
        }
    }
    let ack = ack.unwrap_or_else(|| panic!("missing control.ack for ws answer"));
    assert_eq!(
        ack.get("session_id").and_then(|v| v.as_str()),
        Some(worker_id.as_str()),
        "ack should identify the session: {ack}"
    );
    assert_eq!(
        ack.get("kind").and_then(|v| v.as_str()),
        Some("answer"),
        "ack should identify the control kind: {ack}"
    );
    assert_eq!(
        ack.get("text").and_then(|v| v.as_str()),
        Some("beta route"),
        "ack should carry the resolved option label: {ack}"
    );
    assert_eq!(
        ack.get("enter").and_then(|v| v.as_bool()),
        Some(true),
        "ack should echo enter: {ack}"
    );
    let _ = ws.close(None).await;

    let pty_log = pty_log_path(&home, &worker_id);
    let mut last_len = 0;
    let mut last_progress = Instant::now();
    let silence_limit = Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(&pty_log) {
            if text.len() > last_len {
                last_len = text.len();
                last_progress = Instant::now();
            }
            if text.contains("WS_ANSWER:beta route") {
                break;
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "ws answer never reached worker PTY log {}",
            pty_log.display()
        );
        thread::sleep(Duration::from_millis(50));
    }

    let events = fs::read_to_string(events_path(&home, &worker_id)).expect("read events");
    assert!(
        events.contains(r#""kind":"answer""#) && events.contains("team_machine_answer"),
        "missing ws answer provenance in events:\n{events}"
    );
}

#[test]
fn security_rest_token_auth_requires_the_configured_bearer_even_on_loopback() {
    let (_tmp, home) = sandbox("auth");
    // another local user can reach loopback but cannot read the private bearer.
    let daemon = Daemon::spawn_with_token(&home, Some("s3cret"));
    let url_root = daemon.url("");

    // the daemon manager must authenticate its protected version probe too.
    let status = tm_command(&home)
        .args(["daemon", "status"])
        .output()
        .expect("isolated daemon status");
    let status_text = String::from_utf8_lossy(&status.stdout);
    assert!(status.status.success(), "{status_text}");
    assert!(status_text.contains("build:  "), "{status_text}");
    assert!(!status_text.contains("unavailable"), "{status_text}");

    // loopback does not bypass a configured bearer.
    let unauth = Command::new("curl")
        .args([
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            &format!("{url_root}/api/sessions"),
        ])
        .output()
        .expect("curl unauth");
    assert_eq!(
        String::from_utf8_lossy(&unauth.stdout).trim(),
        "401",
        "expected loopback request without the configured bearer to be refused"
    );

    // Authenticated request must succeed.
    let auth = Command::new("curl")
        .args([
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-H",
            "Authorization: Bearer s3cret",
            &format!("{url_root}/api/sessions"),
        ])
        .output()
        .expect("curl auth");
    assert_eq!(
        String::from_utf8_lossy(&auth.stdout).trim(),
        "200",
        "expected 200 with valid bearer token"
    );

    // Wrong token must be rejected with 401.
    let wrong = Command::new("curl")
        .args([
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-H",
            "Authorization: Bearer wrong",
            &format!("{url_root}/api/sessions"),
        ])
        .output()
        .expect("curl wrong");
    assert_eq!(
        String::from_utf8_lossy(&wrong.stdout).trim(),
        "401",
        "expected 401 with wrong bearer token"
    );
}

/// Encode bytes as standard base64 — small helper so the test can build
/// `term.input` payloads without pulling in a crate.
fn b64(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i + 2 < bytes.len() {
        let n = (bytes[i] as u32) << 16 | (bytes[i + 1] as u32) << 8 | bytes[i + 2] as u32;
        out.push(A[(n >> 18 & 63) as usize] as char);
        out.push(A[(n >> 12 & 63) as usize] as char);
        out.push(A[(n >> 6 & 63) as usize] as char);
        out.push(A[(n & 63) as usize] as char);
        i += 3;
    }
    match bytes.len() - i {
        1 => {
            let n = (bytes[i] as u32) << 16;
            out.push(A[(n >> 18 & 63) as usize] as char);
            out.push(A[(n >> 12 & 63) as usize] as char);
            out.push_str("==");
        }
        2 => {
            let n = (bytes[i] as u32) << 16 | (bytes[i + 1] as u32) << 8;
            out.push(A[(n >> 18 & 63) as usize] as char);
            out.push(A[(n >> 12 & 63) as usize] as char);
            out.push(A[(n >> 6 & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// decode standard base64 used to verify a `term.state` carries the
/// expected on-screen text.
fn unb64(input: &str) -> Vec<u8> {
    fn v(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &c in input.as_bytes() {
        let Some(d) = v(c) else { continue };
        buf = buf << 6 | d as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}

/// R1 terminal lens, end-to-end over WS:
///   - `term.attach` → one authoritative `term.state` frame arrives with a
///     non-empty, decodable `screen_b64` carrying the worker's on-screen banner.
///   - `term.input` → the bytes reach the worker's PTY (its `read` loop
///     echoes them back into the PTY log).
///   - `term.resize` → a `term.resize` frame echoes back to the client.
#[tokio::test]
async fn ws_terminal_lens_attach_input_resize() {
    let (_tmp, home) = sandbox("ws-term");
    let worker_script = home.join("worker.sh");
    // Print a distinctive banner, then read lines forever — each line read
    // is echoed straight back so injected `term.input` is observable in
    // the PTY log.
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "TERMLENS-BANNER-READY"
while IFS= read -r line; do
  echo "echo:$line"
done
sleep 5
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut worker = Worker::spawn(&home, &worker_script);
    let worker_id = worker.wait_for_session();
    // let the worker print its banner before the wrapper state handshake.
    tokio::time::sleep(Duration::from_millis(1200)).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(authed(daemon.ws_url()))
        .await
        .expect("ws connect");

    // term.attach with a viewport.
    let attach = serde_json::json!({
        "op": "term.attach",
        "session": worker_id,
        "viewport": { "cols": 100, "rows": 30 },
    });
    ws.send(Message::Text(attach.to_string().into()))
        .await
        .unwrap();

    // expect the wrapper's authoritative state to contain the banner.
    let mut snapshot_ok = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline {
        let recv = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        let Ok(Some(Ok(Message::Text(t)))) = recv else {
            continue;
        };
        let obj: Value = serde_json::from_str(&t).expect("parse ws frame");
        if obj.get("type").and_then(|v| v.as_str()) == Some("term.state") {
            let screen_b64 = obj
                .get("screen_b64")
                .and_then(|v| v.as_str())
                .expect("term.state carries screen_b64");
            assert!(!screen_b64.is_empty(), "term.state screen_b64 is empty");
            let screen = String::from_utf8_lossy(&unb64(screen_b64)).to_string();
            assert!(
                screen.contains("TERMLENS-BANNER-READY"),
                "term.state should carry the worker banner; got:\n{screen}"
            );
            // Dimensions reflect the negotiated size (sole client drives it).
            assert_eq!(obj.get("cols").and_then(|v| v.as_u64()), Some(100));
            assert_eq!(obj.get("rows").and_then(|v| v.as_u64()), Some(30));
            snapshot_ok = true;
            break;
        }
    }
    assert!(
        snapshot_ok,
        "never received authoritative term.state for {worker_id}"
    );

    // term.input — raw bytes (with a trailing newline) into the PTY.
    let input = serde_json::json!({
        "op": "term.input",
        "session": worker_id,
        "stream_id": "term:serve-integration",
        "input_seq": 1,
        "bytes_b64": b64(b"TERMLENS-INJECTED\n"),
    });
    ws.send(Message::Text(input.to_string().into()))
        .await
        .unwrap();

    // term.resize — a smaller viewport. The sole/active client drives the
    // size, so this should echo a term.resize frame back to the client.
    let resize = serde_json::json!({
        "op": "term.resize",
        "session": worker_id,
        "viewport": { "cols": 70, "rows": 20 },
    });
    ws.send(Message::Text(resize.to_string().into()))
        .await
        .unwrap();

    // An attach-time term.resize (the 100x30 negotiation) may still be in
    // flight; keep reading until the post-resize frame settles at <=70.
    let mut got_resize = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        let recv = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        let Ok(Some(Ok(Message::Text(t)))) = recv else {
            continue;
        };
        let obj: Value = serde_json::from_str(&t).expect("parse ws frame");
        if obj.get("type").and_then(|v| v.as_str()) == Some("term.resize") {
            let cols = obj.get("cols").and_then(|v| v.as_u64()).unwrap_or(0);
            let rows = obj.get("rows").and_then(|v| v.as_u64()).unwrap_or(0);
            assert!(cols > 0 && rows > 0, "term.resize carries zero dims");
            // The 70x20 renegotiation — min(viewport, local).
            if cols <= 70 && rows <= 20 {
                got_resize = true;
                break;
            }
        }
    }
    assert!(
        got_resize,
        "never received the post-resize term.resize echo for {worker_id}"
    );

    let _ = ws.close(None).await;

    // The injected input should have reached the worker's PTY — its read
    // loop echoes `echo:TERMLENS-INJECTED` back into the PTY log.
    let pty_log = pty_log_path(&home, &worker_id);
    let started = Instant::now();
    let mut found = false;
    while started.elapsed() < Duration::from_secs(6) {
        if let Ok(text) = fs::read_to_string(&pty_log)
            && text.contains("echo:TERMLENS-INJECTED")
        {
            found = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        found,
        "term.input never reached the worker PTY; expected `echo:TERMLENS-INJECTED` in {}",
        pty_log.display()
    );
}

/// R4 — `GET /api/sessions/<id>/source` resolves a tapped summary
/// segment back to its source: rendered transcript lines for a chunk
/// range, and `activity.*` events for a seq range.
#[test]
fn rest_source_expands_transcript_and_activity() {
    use std::io::Write;
    let (_tmp, home) = sandbox("rest-source");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "SRCEXPAND-ALPHA line one"
echo "SRCEXPAND-BRAVO line two"
sleep 30
"#,
    );

    let mut worker = Worker::spawn(&home, &worker_script);
    let worker_id = worker.wait_for_session();

    // Wait for the worker's echoed output to reach the pty log.
    let pty_log = pty_log_path(&home, &worker_id);
    let started = Instant::now();
    loop {
        if let Ok(s) = fs::read_to_string(&pty_log)
            && s.contains("SRCEXPAND-BRAVO")
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "worker output never reached {}",
            pty_log.display()
        );
        thread::sleep(Duration::from_millis(100));
    }
    let pty_size = fs::metadata(&pty_log).unwrap().len();

    // Seed a summary chunk spanning the whole transcript. /source
    // re-renders pty.log[since..until] to resolve the requested range.
    let summaries_dir = pty_log
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("summaries");
    fs::create_dir_all(&summaries_dir).unwrap();
    fs::write(
        summaries_dir.join(format!("{worker_id}.summaries.jsonl")),
        format!(
            "{{\"seq\":1,\"ts_ms\":1,\"since_pty_offset\":0,\"until_pty_offset\":{pty_size},\"headline\":\"seed\"}}\n"
        ),
    )
    .unwrap();

    // Append an activity event row to the worker's events.jsonl.
    let record: Value = serde_json::from_slice(
        &fs::read(session_record_path(&home, &worker_id).expect("session record")).unwrap(),
    )
    .unwrap();
    let events_path = PathBuf::from(
        record
            .get("events_path")
            .and_then(|v| v.as_str())
            .expect("record has events_path"),
    );
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&events_path)
            .unwrap();
        writeln!(
            f,
            "{{\"kind\":\"activity\",\"ts_ms\":1,\"type\":\"tool_call\",\"tool\":\"Bash\",\"args_preview\":\"echo ok\",\"status\":\"done\"}}"
        )
        .unwrap();
    }

    let daemon = Daemon::spawn(&home);

    // transcript expansion: a line range resolves to rendered lines.
    let src = curl_json(&daemon.url(&format!(
        "/api/sessions/{worker_id}/source?kind=transcript&chunk=1&from=1&to=80"
    )));
    assert_eq!(src.get("kind").and_then(|v| v.as_str()), Some("transcript"));
    let joined = src
        .get("lines")
        .and_then(|v| v.as_array())
        .expect("lines array")
        .iter()
        .filter_map(|l| l.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("SRCEXPAND-ALPHA"),
        "transcript source missing seeded marker; got:\n{joined}"
    );

    // activity expansion: a seq range resolves to activity events.
    let act = curl_json(&daemon.url(&format!(
        "/api/sessions/{worker_id}/source?kind=activity&from_seq=1&to_seq=999"
    )));
    assert_eq!(act.get("kind").and_then(|v| v.as_str()), Some("activity"));
    assert!(
        act.get("events")
            .and_then(|v| v.as_array())
            .expect("events array")
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("activity.tool_call")),
        "activity source missing the seeded tool_call"
    );

    drop(worker);
}

/// `POST /api/sessions/{id}/stop` records a daemon-api-origin stop receipt —
/// the GUI and remote-CLI stop path — and the session view carries it, so
/// `tm show record --machine` reads the same words as a local `show record`.
#[test]
fn rest_stop_records_api_origin_receipt() {
    let (_tmp, home) = sandbox("rest-stop-receipt");
    let worker_script = home.join("worker.sh");
    write_exec(
        &worker_script,
        r#"#!/usr/bin/env bash
echo "running until stopped"
sleep 120
"#,
    );

    let daemon = Daemon::spawn(&home);
    let mut worker = Worker::spawn(&home, &worker_script);
    let worker_id = worker.wait_for_session();

    let code = post_status(&daemon.url(&format!("/api/sessions/{worker_id}/stop")));
    assert_eq!(code, 204, "expected 204 from /stop, got {code}");

    let started = Instant::now();
    let exited = loop {
        match worker.child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) => {}
            Err(_) => break false,
        }
        if started.elapsed() > Duration::from_secs(8) {
            break false;
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert!(exited, "session run process did not exit after /stop");

    // finalize archives the live record to scopes/<scope>/sessions/, so look
    // in both places for the events path.
    let record: Value = {
        let live = home.join("sessions").join(format!("{worker_id}.json"));
        if let Ok(body) = fs::read(&live) {
            serde_json::from_slice(&body).expect("parse worker record")
        } else {
            let mut found = None;
            if let Ok(scopes) = fs::read_dir(home.join("scopes")) {
                for scope in scopes.flatten() {
                    let archived = scope
                        .path()
                        .join("sessions")
                        .join(format!("{worker_id}.json"));
                    if let Ok(body) = fs::read(&archived) {
                        found = Some(serde_json::from_slice(&body).expect("parse archived record"));
                        break;
                    }
                }
            }
            found.expect("worker record neither live nor archived")
        }
    };
    let events_path = record["events_path"].as_str().expect("events path");
    let started = Instant::now();
    let stop = loop {
        let found = fs::read_to_string(events_path)
            .expect("read events log")
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["kind"] == "action" && event["action"] == "stop")
            .map(|event| event.to_string());
        if let Some(stop) = found {
            break stop;
        }
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "api stop receipt never appeared"
        );
        thread::sleep(Duration::from_millis(100));
    };
    let stop: Value = serde_json::from_str(&stop).expect("parse stop receipt");
    assert_eq!(stop["actor"]["kind"], "principal");
    assert_eq!(stop["cause"]["reason"], "daemon api stop");

    let started = Instant::now();
    loop {
        let view = curl_json(&daemon.url(&format!("/api/sessions/{worker_id}")));
        if view["termination"]["cause"]["reason"] == "daemon api stop" {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "session view never carried the stop receipt: {view}"
        );
        thread::sleep(Duration::from_millis(100));
    }

    drop(worker);
}

#[tokio::test]
async fn daemon_exits_promptly_on_sigterm_with_active_websocket_connections() {
    let (_tmp, home) = sandbox("sigterm-ws");
    let mut daemon = Daemon::spawn(&home);

    let (_ws, _) = tokio_tungstenite::connect_async(authed(daemon.ws_url()))
        .await
        .expect("ws connect");

    let pid = daemon.child.id();
    let started = Instant::now();
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }

    let mut exited = false;
    while started.elapsed() < Duration::from_secs(5) {
        match daemon.child.try_wait() {
            Ok(Some(status)) => {
                assert!(
                    status.success(),
                    "daemon exited with failure status {status}"
                );
                exited = true;
                break;
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(err) => panic!("daemon try_wait error: {err}"),
        }
    }
    assert!(
        exited,
        "daemon pid {pid} did not exit within 5s after SIGTERM while WebSocket was active"
    );
}

#[test]
fn interactive_launch_warns_at_agent_floor_and_refuses_below_hard_floor() {
    for free_gib in [21_u64, 1] {
        let (_tmp, home) = sandbox("role-floors");
        fs::write(
            home.join("engine.yaml"),
            "schema: 1\nmachines:\n  defaults:\n    minimum_free_disk_gib: 25\n    admission_by_role:\n      human: {mode: warn, minimum_free_disk_gib: 2}\n      serve: {mode: deny}\n      default: {mode: allow}\n",
        )
        .unwrap();
        set_session_permissions(&home, "  - action: session.spawn\n    scope: network\n");
        let script = home.join("bin/admission-fixture");
        write_exec(
            &script,
            "#!/bin/sh\nprintf '%s' \"$TM_TOKEN\" > \"$TM_HOME/admission-token\"\nexec sleep 30\n",
        );
        fs::create_dir_all(home.join("runners")).unwrap();
        fs::write(
            home.join("runners/admission.yaml"),
            format!(
                "schema: 1\nadapter: shell\ncommand: [{}]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Admission\n",
                script.display()
            ),
        )
        .unwrap();
        let mut load: Value = serde_json::from_str(daemon_support::TEST_MACHINE_LOAD_JSON).unwrap();
        load["disk_free_bytes"] = Value::from(free_gib * 1024_u64.pow(3));
        let daemon = Daemon::spawn_with_load(&home, None, None, &load.to_string());
        let url = daemon.url("/api/spawn");
        let body =
            serde_json::json!({"cwd": home, "runner": "admission", "permissions": "global:serve"});
        let post = |mut curl: Command| {
            let output = curl
                .args([
                    "-sS",
                    "-w",
                    "\n%{http_code}",
                    "-H",
                    "Content-Type: application/json",
                    "-d",
                    &body.to_string(),
                    &url,
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8(output.stdout).unwrap();
            let (body, status) = text.rsplit_once('\n').unwrap();
            (status.parse::<u16>().unwrap(), body.to_owned())
        };
        let (status, response) = post(authed_curl());
        if free_gib == 1 {
            assert_eq!(status, 400, "{response}");
            assert!(
                response.contains("free disk 1 GiB is under the 2 GiB floor"),
                "{response}"
            );
            continue;
        }
        assert_eq!(status, 200, "{response}");
        let machines = curl_json(&daemon.url("/api/machines"));
        let machine_id = &machines[0]["machine_id"];
        let placement = post_json_body(
            &daemon.url("/api/placement"),
            &serde_json::json!({"cwd": home, "source_machine_id": machine_id}),
        );
        assert_eq!(&placement["chosen_machine_id"], machine_id);
        assert_eq!(
            placement["candidates"][0]["reason"],
            "free disk 21 GiB is under the 25 GiB floor"
        );
        let started: Value = serde_json::from_str(&response).unwrap();
        let id = started["session_id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let token = loop {
            if let Ok(token) = fs::read_to_string(home.join("admission-token"))
                && !token.is_empty()
            {
                break token;
            }
            assert!(
                Instant::now() < deadline,
                "started session did not write its token"
            );
            thread::sleep(Duration::from_millis(10));
        };
        let mut agent = authed_curl();
        agent.args([
            "-H",
            &format!("x-team-machine-actor-id: {id}"),
            "-H",
            &format!("x-team-machine-actor-token: {token}"),
        ]);
        let (status, response) = post(agent);
        let _ = post_status(&daemon.url(&format!("/api/sessions/{id}/stop")));
        assert_eq!(status, 400, "{response}");
        assert!(
            response.contains("free disk 21 GiB is under the 25 GiB floor"),
            "{response}"
        );
    }
}

#[test]
fn mobile_worktree_spawn_smart_routes_and_applies_agent_only_restrictions() {
    let (tmp, home) = sandbox("mobile-paused");
    let repo = tmp.path().join("repo");
    init_dirty_repo(&repo);
    let repo_canon = fs::canonicalize(&repo).expect("canonicalize repo");
    let personal = home.join("claude-personal");
    let work = home.join("claude-work");
    for account in [&personal, &work] {
        fs::create_dir_all(account).unwrap();
        fs::write(account.join("CLAUDE.md"), "# fixture global contract\n").unwrap();
    }
    fs::write(
        home.join("engine.yaml"),
        format!(
            "schema: 1\nprojects:\n  roots:\n    - {}\nrunner_groups:\n  lg: ['model:claude']\n  fable: ['model:claude-fable-5-2']\naccounts:\n  default_strategy: fixed\n  providers:\n    claude:\n      default_account: personal\n      accounts:\n        personal:\n          home: {}\n        work:\n          home: {}\n",
            repo.display(),
            personal.display(),
            work.display(),
        ),
    )
    .expect("write engine config");
    fs::create_dir_all(home.join("config")).unwrap();
    fs::write(
        home.join("config/hooks.yaml"),
        "runner:\n  group_exclusions:\n    - name: fable-groups\n      model_regex: fable\n      reason: fable runners are excluded from group launches\n",
    )
    .expect("write group policy");
    fs::create_dir_all(home.join("runners")).unwrap();
    let claude = home.join("bin/claude");
    write_exec(&claude, "#!/bin/sh\nexec sleep 30\n");
    fs::write(
        home.join("runners/claude.yaml"),
        format!(
            "schema: 1\nadapter: claude\ncommand: [{}]\nmode: terminal\ncapture_provider_raw: false\naccount_provider: claude\noptions:\n  model:\n    type: enum\n    label: Model\n    values: [{{value: claude-opus-5-5, label: Opus}}, {{value: claude-fable-5-2, label: Fable}}]\ndefaults:\n  model: claude-opus-5-5\npresentation:\n  label: Claude\n",
            claude.display(),
        ),
    )
    .expect("write runner config");
    fs::create_dir_all(home.join("accounts")).unwrap();
    fs::write(
        home.join("accounts/state.json"),
        r#"{"statuses":{"claude:personal":{"provider":"claude","account":"personal","status":"paused","source":"manual"},"claude:work":{"provider":"claude","account":"work","status":"active","source":"manual"}}}"#,
    )
    .expect("write account state");

    set_session_permissions(&home, "  - action: session.spawn\n    scope: network\n");
    fs::write(
        home.join("config/permissions/worker.yaml"),
        "schema: 1\ngrants: []\n",
    )
    .expect("write worker permission set");
    let worker_script = tmp.path().join("actor-worker.sh");
    write_exec(
        &worker_script,
        "#!/bin/sh\nmkdir -p \"$TM_HOME/actor-tokens\"\nprintf '%s' \"$TM_TOKEN\" > \"$TM_HOME/actor-tokens/$TM_SESSION\"\nwhile :; do sleep 1; done\n",
    );
    let daemon = Daemon::spawn(&home);
    let _worker = Worker::spawn(&home, &worker_script);
    let token_dir = home.join("actor-tokens");
    let started = Instant::now();
    let (agent_id, agent_token) = loop {
        if let Some(found) = fs::read_dir(&token_dir)
            .into_iter()
            .flatten()
            .flatten()
            .find_map(|entry| {
                let id = entry.file_name().into_string().ok()?;
                let token = fs::read_to_string(entry.path()).ok()?;
                (!token.is_empty()).then_some((id, token))
            })
        {
            break found;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "worker did not publish actor token"
        );
        thread::sleep(Duration::from_millis(50));
    };

    let started = Instant::now();
    let project = loop {
        let projects = curl_json(&daemon.url("/api/projects"));
        if let Some(project) = project_with_git_root(&projects, &repo_canon) {
            break project.clone();
        }
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "repo not discovered as project: {projects}"
        );
        thread::sleep(Duration::from_millis(100));
    };
    let project_id = project
        .get("project_id")
        .and_then(|v| v.as_str())
        .expect("project_id");
    let worktrees = curl_json(&daemon.url(&format!("/api/projects/{project_id}/worktrees")));
    let primary = worktrees
        .as_array()
        .expect("worktrees array")
        .iter()
        .find(|w| w.get("kind").and_then(|v| v.as_str()) == Some("primary"))
        .unwrap_or_else(|| panic!("no primary worktree in {worktrees}"));
    let worktree_id = primary["worktree_id"].as_str().expect("worktree_id");
    let spawn_url = daemon.url(&format!("/api/worktrees/{worktree_id}/spawn"));
    let launch = |mut curl: Command, body: &Value| {
        let output = curl
            .args([
                "-sS",
                "-w",
                "\n%{http_code}",
                "-X",
                "POST",
                "-H",
                "Content-Type: application/json",
                "-d",
                &body.to_string(),
                &spawn_url,
            ])
            .output()
            .expect("curl worktree spawn");
        assert!(output.status.success(), "curl failed");
        let raw = String::from_utf8(output.stdout).expect("UTF-8 response");
        let (response, status) = raw.trim_end().rsplit_once('\n').expect("http status");
        (status.parse::<u16>().unwrap(), response.to_string())
    };
    let fresh = serde_json::json!({
        "who": ["group:lg"],
        "account_strategy": "round_robin",
        "execution_target": "local",
        "permissions": "global:worker",
    });
    let mut grouped_fable = fresh.clone();
    grouped_fable["who"] = serde_json::json!(["group:fable"]);
    let seeded_fable = serde_json::json!({
        "who": ["model:claude"],
        "options": { "model": "claude-fable-5-2" },
        "account_strategy": "round_robin",
        "execution_target": "local",
        "permissions": "global:worker",
    });
    let pinned = serde_json::json!({
        "who": ["model:claude"],
        "options": { "model": "claude-fable-5-2" },
        "account": "personal",
        "execution_target": "local",
        "permissions": "global:worker",
    });

    for (body, model, account, status, strategy) in [
        (&fresh, "claude-opus-5-5", "work", "active", "round_robin"),
        (
            &grouped_fable,
            "claude-fable-5-2",
            "work",
            "active",
            "round_robin",
        ),
        (
            &seeded_fable,
            "claude-fable-5-2",
            "work",
            "active",
            "round_robin",
        ),
        (&pinned, "claude-fable-5-2", "personal", "paused", "fixed"),
    ] {
        let mut curl = authed_curl();
        curl.args(["-H", "x-team-machine-client: team-machine-gui"]);
        let (mobile_status, mobile_body) = launch(curl, body);
        assert_eq!(
            mobile_status, 200,
            "mobile launch must succeed for {body}: {mobile_body}"
        );
        let spawned: Value = serde_json::from_str(&mobile_body).expect("parse spawn json");
        let session_id = spawned["session_id"].as_str().expect("session_id");
        let record: Value = serde_json::from_slice(
            &fs::read(session_record_path(&home, session_id).expect("session record path"))
                .expect("session record"),
        )
        .expect("parse session record");
        assert_eq!(record["runner_options"]["model"], model);
        assert_eq!(record["launch_account"]["name"], account);
        assert_eq!(record["launch_account"]["status_at_start"], status);
        assert_eq!(record["launch_account"]["strategy"], strategy);
        let _ = authed_curl()
            .args([
                "-sS",
                "-X",
                "POST",
                &daemon.url(&format!("/api/sessions/{session_id}/stop")),
            ])
            .output();
    }

    for (body, reason) in [
        (
            &grouped_fable,
            "fable runners are excluded from group launches",
        ),
        (&pinned, "paused"),
    ] {
        let mut curl = authed_curl();
        curl.args([
            "-H",
            &format!("x-team-machine-actor-id: {agent_id}"),
            "-H",
            &format!("x-team-machine-actor-token: {agent_token}"),
        ]);
        let (agent_status, agent_body) = launch(curl, body);
        assert_eq!(
            agent_status, 400,
            "agent launch must stay refused for {body}: {agent_body}"
        );
        assert!(
            agent_body.contains(reason),
            "expected {reason}, got: {agent_body}"
        );
    }
}
