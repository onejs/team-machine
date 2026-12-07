//! End-to-end coverage for the two ways a durable message reaches an agent's
//! PTY through the real binary:
//!
//! 1. The **idle auto-nudge**. A durable message sitting in an agent's store
//!    (a held send to an attached/offline target, a `handoff`, or a policy
//!    message) is never injected by the writer itself. A non-polling harness
//!    (codex) would otherwise never see it. When the agent goes idle, its own
//!    state ticker inlines the message behind the `[team-machine] mail #` envelope.
//!    This needs no daemon — the ticker reads the store off the filesystem.
//!
//! 2. The unified **`tm send`**. Sending to a live, unattended agent
//!    routes through the daemon's one safe-send decision point and injects the
//!    prompt inline, prefixed `[team-machine] message from agent <sender>:` so the
//!    recipient's transcript can't mistake it for a human turn. These tests
//!    stand up a real `tm serve` (the only place attachment state lives,
//!    so `send` requires it) and assert both the recipient PTY bytes and the
//!    sender's structured delivery line.

mod support;

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

/// A `tm` invocation that lives entirely inside `home`.
///
/// The working directory matters as much as `TM_HOME`: a local CLI
/// principal resolves its permissions from the effective configuration at the
/// caller's cwd, so a command left in the repository worktree authorizes
/// against this repository's project agents while reading an empty isolated
/// home. That mismatch makes a test's outcome depend on the developer's
/// checkout, so both are set here rather than at each call site.
fn isolated_tm_command(home: &Path) -> Command {
    let fixture_exe = home.join("bin/tm");
    if !fixture_exe.exists() {
        support::install_fixture_executables(&tm_exe(), home);
        support::install_fixture_contract(&tm_exe(), home);
        support::install_local_operator_authority(home, "mail-nudge");
        // fixture human sends verify a PIN without opening a Touch ID dialog.
        let pin = team_machine::human_auth::PinRecord {
            version: 1,
            kdf: "argon2id".into(),
            salt: "KioqKioqKioqKioqKioqKg==".into(),
            hash: team_machine::human_auth::hash_pin("9876", &[42_u8; 16]).unwrap(),
            memory_kib: 65536,
            iterations: 3,
            parallelism: 1,
            updated_at_ms: 1000,
        };
        fs::write(home.join("pin.json"), serde_json::to_vec(&pin).unwrap()).unwrap();
        let machine: serde_json::Value =
            serde_json::from_slice(&fs::read(home.join("machine.json")).unwrap()).unwrap();
        fs::create_dir_all(home.join("config/principals")).unwrap();
        fs::write(
            home.join("config/principals/daemon-client.yaml"),
            format!(
                "schema: 1\nkind: service\nsubject: daemon-client@{}\npermissions: global:launcher\n",
                machine["id"].as_str().unwrap()
            ),
        )
        .unwrap();
    }
    let mut command = Command::new(&fixture_exe);
    // A test run from inside a Team Machine session inherits that session's
    // launch metadata, and `tm _session` refuses to start when the inherited
    // receipt names a different machine than the isolated home it is booting
    // ("launch receipt belongs to machine ... but this session is owned by
    // ..."). Every worker spawn in this file then times out waiting for a
    // socket that was never going to appear, so the whole file was unrunnable
    // for exactly the agents who maintain it. Scrub the launch metadata along
    // with the session identity.
    for key in [
        "TM_SESSION",
        "TM_TOKEN",
        "TM_AGENT",
        "TM_LAUNCH_ACCOUNT_JSON",
        "TM_LAUNCH_RECEIPT",
        "TM_MACHINE_ID",
        "TM_PERMISSIONS",
        "TM_CONFIG_CONTEXT",
        "TM_CONFIG_REVISION",
        "TM_RUNNER",
        "TM_RUNNER_MODE",
        "TM_RUNNER_OPTIONS",
        "TM_RUNNER_SCHEMA",
        "TM_RUNNER_EXECUTION",
    ] {
        command.env_remove(key);
    }
    if let Some(bin_dir) = fixture_exe.parent() {
        let current_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin_dir.to_path_buf()];
        paths.extend(std::env::split_paths(&current_path));
        if let Ok(new_path) = std::env::join_paths(paths) {
            command.env("PATH", new_path);
        }
    }
    command.env("TM_RUNNER", "test-mock");
    command
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("PI_CODING_AGENT_DIR", home.join(".pi/agent"))
        .env("TM_PIN", "9876")
        .current_dir(home);
    command
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Distinct loopback port per daemon so the file's tests can run in parallel.
fn unique_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    48100 + NEXT.fetch_add(1, Ordering::SeqCst)
}

/// A running `tm serve` bound to a temp `TM_HOME`. The CLI `send`
/// subprocess finds it via the `serve.info` the daemon writes under that home.
struct Daemon {
    child: Child,
    port: u16,
}

impl Daemon {
    fn spawn(home: &Path, port: u16) -> Self {
        let child = isolated_tm_command(home)
            .args([
                "daemon",
                "serve",
                "--isolated",
                "--bind",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn tm serve");
        let me = Daemon { child, port };
        me.wait_ready();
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
        panic!("daemon on port {} never answered /health", self.port);
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn send_claude_hook(home: &Path, session_id: &str, event: &str, prompt: Option<&str>) {
    let payload = serde_json::json!({
        "hook_event_name": event,
        "session_id": "fake-claude-session",
        "prompt": prompt
    });
    let mut child = isolated_tm_command(home)
        .args(["_harness-hook", session_id])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn Claude hook shim");
    writeln!(
        child.stdin.as_mut().expect("Claude hook stdin"),
        "{payload}"
    )
    .expect("write Claude hook payload");
    drop(child.stdin.take());
    assert!(child.wait().expect("wait for Claude hook shim").success());
}

/// Find the live worker session id by scanning the global session records.
fn worker_session_ids(sessions_dir: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(entries) = fs::read_dir(sessions_dir) else {
        return ids;
    };
    for f in entries.flatten() {
        let p = f.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let content = fs::read_to_string(&p).unwrap_or_default();
        let is_worker =
            content.contains("\"kind\":\"worker\"") || content.contains("\"kind\": \"worker\"");
        if is_worker && let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            ids.insert(stem.to_string());
        }
    }
    ids
}

/// The scope directory the worker registered under (the one holding its pty
/// log), or `None` until it appears.
fn worker_scope_dir(scopes_dir: &Path, session_id: &str) -> Option<PathBuf> {
    for scope in fs::read_dir(scopes_dir).ok()?.flatten() {
        let log = scope
            .path()
            .join("logs")
            .join(format!("{session_id}.pty.log"));
        if log.exists() {
            return Some(scope.path());
        }
    }
    None
}

fn worker_pty_log(scopes_dir: &Path, session_id: &str) -> Option<PathBuf> {
    worker_scope_dir(scopes_dir, session_id)
        .map(|scope| scope.join("logs").join(format!("{session_id}.pty.log")))
        .filter(|log| log.exists())
}

/// Drop a durable message straight into the recipient's mailbox store, the way
/// a held send / `handoff` / policy message lands there. Mirrors
/// `mailbox::deliver`'s on-disk format (`<scope>/mailbox/<to>/000001.json`) so
/// the idle nudge surfaces it without us going through a writer. Bodies must be
/// JSON-safe (no `"`/`\`) — the test bodies are.
fn deliver_to_store(scope_dir: &Path, to: &str, from: &str, body: &str) {
    let dir = scope_dir.join("mailbox").join(to);
    fs::create_dir_all(&dir).expect("create mailbox dir");
    let ts_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let json = format!(
        "{{\"seq\":1,\"from\":\"{from}\",\"to\":\"{to}\",\"ts_ms\":{ts_ms},\"body\":\"{body}\"}}"
    );
    fs::write(dir.join("000001.json"), json).expect("write mailbox message");
}

/// Block until the daemon would inject a send into this worker rather than
/// hold it as durable mail. `is_send_ready` turns on with the durable
/// `input_ready_at_ms` marker the wrapper writes once the harness reaches its
/// first prompt.
fn wait_for_send_ready(home: &Path, session_id: &str) {
    let record = home.join("sessions").join(format!("{session_id}.json"));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(raw) = fs::read_to_string(&record)
            && let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw)
            && json
                .get("input_ready_at_ms")
                .and_then(serde_json::Value::as_u64)
                .is_some()
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "worker {session_id} never became send-ready; record={:?}",
            fs::read_to_string(&record)
        );
        thread::sleep(Duration::from_millis(100));
    }
}

// a coalescing probe needs an existing turn; a worker's first kick is immediate.
/// First index of `needle` in `haystack`, or `None`.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn count_subslice(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

/// spawn a headless harness worker that announces once then blocks on
/// stdin — quiet enough that the state machine marks it idle. Returns the child
/// plus the discovered session id (waiting for the control socket when asked).
fn spawn_worker(
    home: &Path,
    args: &[(&str, &str)],
    run_args: &[&str],
    need_socket: bool,
) -> (Child, String) {
    let mut cmd = isolated_tm_command(home);
    fs::write(
        home.join("config/permissions/mail-nudge.yaml"),
        "schema: 1\ngrants:\n  - action: session.send\n    scope: network\n  - action: session.send.urgent\n    scope: network\n",
    )
    .expect("sender permission set");
    let sessions_dir = home.join("sessions");
    let existing_sessions = worker_session_ids(&sessions_dir);
    cmd.arg("_session")
        .args([
            "--cwd",
            home.to_str().unwrap(),
            "--config-cwd",
            home.to_str().unwrap(),
            "--permissions",
            "global:mail-nudge",
        ])
        .args(run_args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (k, v) in args {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn tm run");

    let started = Instant::now();
    let mut found = None;
    while started.elapsed() < Duration::from_secs(15) {
        for id in worker_session_ids(&sessions_dir)
            .difference(&existing_sessions)
            .cloned()
        {
            if !need_socket || sessions_dir.join(format!("{id}.sock")).exists() {
                found = Some(id);
                break;
            }
        }
        if found.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    match found {
        Some(id) => (child, id),
        None => {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut e, &mut err);
            }
            let _ = child.kill();
            let _ = child.wait();
            panic!("worker session/socket never came up under {sessions_dir:?}\nstderr:\n{err}");
        }
    }
}

static SENDER_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn spawn_sender(home: &Path) -> (Child, String, String) {
    let seq = SENDER_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let token_path = home.join(format!("sender-token-{seq}"));
    let sender_script = home.join(format!("sender-{seq}.sh"));
    write_exec(
        &sender_script,
        "#!/bin/sh\nprintf '%s' \"$TM_TOKEN\" > \"$TOKEN_OUT\"\nwhile :; do sleep 1; done\n",
    );
    let (child, session_id) = spawn_worker(
        home,
        &[("TOKEN_OUT", token_path.to_str().expect("token path"))],
        &[
            "--harness",
            "shell",
            "sh",
            sender_script.to_str().expect("sender script path"),
        ],
        false,
    );
    let started = Instant::now();
    let token = loop {
        if let Ok(token) = fs::read_to_string(&token_path)
            && !token.is_empty()
        {
            break token;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "sender token never appeared"
        );
        thread::sleep(Duration::from_millis(50));
    };
    (child, session_id, token)
}

const ECHO_WORKER: &str = r#"#!/usr/bin/env bash
echo "> worker ready"
while IFS= read -r line; do
  echo "RX:${line}"
done
"#;

#[test]
fn idle_agent_with_unread_mail_gets_a_read_mail_nudge() {
    // keep the root short: macOS' default $TMPDIR lives under /var/folders/...
    // and can push sessions/<id>.sock over sockaddr_un's ~104-byte limit.
    let tmp = tempfile::Builder::new()
        .prefix("team-machine-nudge-it-")
        .tempdir_in("/tmp")
        .expect("mk tmp");
    let team_machine_home = tmp.path().join("home");
    fs::create_dir_all(&team_machine_home).unwrap();

    let worker_script = tmp.path().join("worker.sh");
    write_exec(&worker_script, ECHO_WORKER);

    // `--harness codex` exercises the bracketed-paste submission path the real
    // non-polling harness uses. Headless (stdin null) so raw mode is off and
    // the nudge is eligible. Summarizer disabled to isolate the worker PTY.
    let (mut child, session_id) = spawn_worker(
        &team_machine_home,
        &[],
        &[
            "--harness",
            "codex",
            "bash",
            worker_script.to_str().unwrap(),
        ],
        false,
    );

    let scopes_dir = team_machine_home.join("scopes");

    // The worker's scope dir appears once it writes its pty log. Drop a durable
    // message into its store — the worker never polls, so the only way it
    // surfaces is the idle nudge.
    let mut scope_dir = None;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(15) {
        if let Some(dir) = worker_scope_dir(&scopes_dir, &session_id) {
            scope_dir = Some(dir);
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    let scope_dir = scope_dir.expect("worker scope dir never appeared");
    deliver_to_store(
        &scope_dir,
        &session_id,
        "ab-coordinator",
        "coordination test from the integration suite",
    );

    // Poll the worker's PTY log for the injected nudge. A single unread message
    // is delivered inline, so the body itself — not just a "go read your mail"
    // pointer — must surface behind the `[team-machine] mail #` prefix.
    let mut nudged = false;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(25) {
        if let Some(log) = worker_pty_log(&scopes_dir, &session_id) {
            let content = fs::read_to_string(&log).unwrap_or_default();
            if content.contains("[team-machine] mail #")
                && content.contains("coordination test from the integration suite")
            {
                nudged = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(500));
    }

    let _ = child.kill();
    let _ = child.wait();
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }

    assert!(
        nudged,
        "idle headless agent never received a mail-read nudge.\nstderr:\n{err}"
    );
}

/// A spawned harness binds its control socket before its composer can accept
/// input. An immediate send must therefore enter the durable mailbox and be
/// submitted by the idle nudge after startup, never written into the booting
/// TUI and reported as delivered.
#[test]
fn immediate_send_is_queued_until_the_spawned_worker_is_ready() {
    let tmp = tempfile::Builder::new()
        .prefix("team-machine-send-startup-")
        .tempdir_in("/tmp")
        .expect("mk tmp");
    let team_machine_home = tmp.path().join("home");
    fs::create_dir_all(&team_machine_home).unwrap();

    let _daemon = Daemon::spawn(&team_machine_home, unique_port());

    // Model the Codex startup window: input is consumed and discarded while
    // regular boot output keeps the state machine running. Once startup ends,
    // capture every byte so the test can prove the queued body arrived later.
    let probe_out = tmp.path().join("received.bin");
    let worker_script = tmp.path().join("startup_probe.py");
    fs::write(
        &worker_script,
        r#"import os, select, sys, time, tty
fd = sys.stdin.fileno()
tty.setraw(fd)
deadline = time.monotonic() + 2.0
while time.monotonic() < deadline:
    while select.select([fd], [], [], 0)[0]:
        os.read(fd, 4096)
    os.write(sys.stdout.fileno(), b"booting\r\n")
    time.sleep(0.1)
os.write(sys.stdout.fileno(), b"> ready\r\n")
with open(os.environ["PROBE_OUT"], "wb") as out:
    while True:
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        out.write(chunk)
        out.flush()
"#,
    )
    .expect("write startup probe");

    let (mut child, session_id) = spawn_worker(
        &team_machine_home,
        &[("PROBE_OUT", probe_out.to_str().unwrap())],
        &[
            "--harness",
            "codex",
            "python3",
            worker_script.to_str().unwrap(),
        ],
        true,
    );
    let (mut sender, sender_id, sender_token) = spawn_sender(&team_machine_home);

    let send = isolated_tm_command(&team_machine_home)
        .args([
            "send",
            &session_id,
            "startup delivery must survive until ready",
        ])
        .env("TM_SESSION", &sender_id)
        .env("TM_TOKEN", &sender_token)
        .output()
        .expect("tm send");
    let send_stdout = String::from_utf8_lossy(&send.stderr);
    assert!(send.status.success(), "send failed: {send_stdout}");
    let send_stdout_lower = send_stdout.to_ascii_lowercase();
    assert!(
        send_stdout_lower.contains("[team-machine] queued")
            && send_stdout_lower.contains("still starting"),
        "startup send claimed live delivery instead of durable queueing: {send_stdout}"
    );

    let scope_dir =
        worker_scope_dir(&team_machine_home.join("scopes"), &session_id).expect("worker scope dir");
    let pending = scope_dir
        .join("mailbox")
        .join(&session_id)
        .join("000001.json");
    let consumed = scope_dir
        .join("mailbox")
        .join(&session_id)
        .join("consumed")
        .join("000001.json");
    assert!(
        pending.exists(),
        "send reported queued before its durable mailbox write existed"
    );
    assert!(
        !consumed.exists(),
        "startup mail was consumed before the ready worker received it"
    );

    let mut surfaced = false;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(15) {
        let bytes = fs::read(&probe_out).unwrap_or_default();
        if find_subslice(&bytes, b"startup delivery must survive until ready").is_some() {
            surfaced = true;
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }

    assert!(
        surfaced,
        "durably queued startup send never reached the ready worker"
    );
    assert!(
        pending.exists() && !consumed.exists(),
        "a bare PTY write without an authoritative agent turn must keep the queued mail durable"
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = sender.kill();
    let _ = sender.wait();
}

/// claude queues PTY input submitted while another turn is active and may not
/// expose the authoritative transcript row until a later hook rereads the
/// transcript. The durable row must stay pending during that gap without
/// injecting the same body again, then move to consumed when the delayed
/// acknowledgement arrives.
#[test]
fn delayed_claude_ack_consumes_mail_without_reinjecting_it() {
    let tmp = tempfile::Builder::new()
        .prefix("team-machine-delayed-mail-ack-")
        .tempdir_in("/tmp")
        .expect("mk tmp");
    let team_machine_home = tmp.path().join("home");
    fs::create_dir_all(&team_machine_home).unwrap();
    let _daemon = Daemon::spawn(&team_machine_home, unique_port());

    let probe_out = tmp.path().join("received.bin");
    let worker_script = tmp.path().join("delayed_ack_probe.py");
    fs::write(
        &worker_script,
        r#"import os, sys, tty
fd = sys.stdin.fileno()
tty.setraw(fd)
os.write(sys.stdout.fileno(), b"delayed ack probe ready\r\n")
with open(os.environ["PROBE_OUT"], "wb") as out:
    while True:
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        out.write(chunk)
        out.flush()
"#,
    )
    .expect("write delayed acknowledgement probe");
    let worker_exe = tmp.path().join("claude");
    write_exec(
        &worker_exe,
        &format!(
            "#!/bin/sh\nexec python3 {}\n",
            worker_script.to_string_lossy()
        ),
    );

    let (mut child, session_id) = spawn_worker(
        &team_machine_home,
        &[("PROBE_OUT", probe_out.to_str().unwrap())],
        &["--harness", "claude", worker_exe.to_str().unwrap()],
        true,
    );

    // open one native turn, then put mail in the durable store while that turn
    // is running. stop followed immediately by a new prompt creates the
    // zero-width idle edge from the production reproduction: the ticker sees
    // the idle epoch advance after the next turn is already running.
    thread::sleep(Duration::from_secs(3));
    send_claude_hook(
        &team_machine_home,
        &session_id,
        "UserPromptSubmit",
        Some("existing busy turn"),
    );

    let scopes_dir = team_machine_home.join("scopes");
    let scope_dir = worker_scope_dir(&scopes_dir, &session_id).expect("worker scope dir");
    let body = "DELAYED-CLAUDE-ACK-MUST-NOT-REPEAT";
    deliver_to_store(&scope_dir, &session_id, "ab-coordinator", body);
    send_claude_hook(&team_machine_home, &session_id, "Stop", None);
    send_claude_hook(
        &team_machine_home,
        &session_id,
        "UserPromptSubmit",
        Some("next turn already running"),
    );

    let first_delivery_deadline = Instant::now() + Duration::from_secs(10);
    while find_subslice(&fs::read(&probe_out).unwrap_or_default(), body.as_bytes()).is_none() {
        assert!(
            Instant::now() < first_delivery_deadline,
            "stored message never reached the Claude worker"
        );
        thread::sleep(Duration::from_millis(100));
    }

    // confirmation waits twice for 2.5 seconds. keep the native
    // acknowledgement delayed beyond both windows to exercise the asynchronous
    // acknowledgement state.
    thread::sleep(Duration::from_secs(7));
    let delivered = fs::read(&probe_out).unwrap_or_default();
    let events_path = scope_dir
        .join("logs")
        .join(format!("{session_id}.events.jsonl"));
    assert_eq!(
        count_subslice(&delivered, body.as_bytes()),
        1,
        "the same pending mailbox row was injected again before Claude exposed its acknowledgement\n{}",
        fs::read_to_string(&events_path).unwrap_or_default()
    );

    let prompt = if let Some(paste_start) = find_subslice(&delivered, b"\x1b[200~") {
        let prompt_start = paste_start + b"\x1b[200~".len();
        let paste_end = find_subslice(&delivered[prompt_start..], b"\x1b[201~")
            .map(|offset| prompt_start + offset)
            .expect("paste close");
        String::from_utf8(delivered[prompt_start..paste_end].to_vec())
            .expect("mail prompt is utf-8")
    } else {
        let raw = delivered.strip_suffix(b"\r\r").unwrap_or(&delivered);
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        String::from_utf8(raw.to_vec()).expect("mail prompt is utf-8")
    };

    let event = serde_json::json!({
        "kind": "activity",
        "ts_ms": SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64,
        "turn_id": "turn-delayed-ack",
        "source": "claude_transcript",
        "confidence": "exact",
        "type": "user_message",
        "text": prompt,
        "session_id": "fake-claude-session",
        "message_id": "delayed-queued-command"
    });
    let mut events = fs::OpenOptions::new()
        .append(true)
        .open(&events_path)
        .expect("open worker events");
    writeln!(events, "{event}").expect("append delayed native acknowledgement");

    let pending = scope_dir
        .join("mailbox")
        .join(&session_id)
        .join("000001.json");
    let consumed = scope_dir
        .join("mailbox")
        .join(&session_id)
        .join("consumed")
        .join("000001.json");
    let consume_deadline = Instant::now() + Duration::from_secs(5);
    while pending.exists() || !consumed.exists() {
        assert!(
            Instant::now() < consume_deadline,
            "delayed Claude acknowledgement did not consume the stored message"
        );
        thread::sleep(Duration::from_millis(100));
    }

    thread::sleep(Duration::from_secs(4));
    assert_eq!(
        count_subslice(&fs::read(&probe_out).unwrap_or_default(), body.as_bytes()),
        1,
        "consumed mail was injected again"
    );

    let _ = child.kill();
    let _ = child.wait();
}

/// A worker that records every submitted line verbatim, so a delivery can be
/// counted without reading it back out of the cooked-mode PTY echo.
const RECORDING_WORKER: &str = r#"#!/usr/bin/env bash
echo "worker ready"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$RX_OUT"
done
"#;

/// The escape hatch on the duplicate suppression above.
///
/// An urgent send is asking for an interrupt, not for the words. Its first copy
/// can sit unread in a composer for the rest of a long turn, so matching text
/// must not swallow the escalation — that would drop the only part of it that
/// mattered. It is also the one way a sender can deliberately put the same
/// words in twice.
#[test]
fn an_urgent_resend_is_never_suppressed_as_a_duplicate() {
    let tmp = tempfile::Builder::new()
        .prefix("team-machine-send-urgent-dupe-")
        .tempdir_in("/tmp")
        .expect("mk tmp");
    let team_machine_home = tmp.path().join("home");
    fs::create_dir_all(&team_machine_home).unwrap();

    let _daemon = Daemon::spawn(&team_machine_home, unique_port());

    let rx_out = tmp.path().join("received.txt");
    let worker_script = tmp.path().join("worker.sh");
    write_exec(&worker_script, RECORDING_WORKER);

    let (mut child, session_id) = spawn_worker(
        &team_machine_home,
        &[("RX_OUT", rx_out.to_str().unwrap())],
        &["--harness", "pi", "bash", worker_script.to_str().unwrap()],
        true,
    );
    let (mut sender, sender_id, sender_token) = spawn_sender(&team_machine_home);

    const BODY: &str = "URGENT-PROBE: stop what you are doing";

    // `--urgent` goes before the positional text: `text` is an appending
    // positional with `allow_hyphen_values`, so a trailing `--urgent` is parsed
    // as more message body instead of the flag.
    let send = |urgent: bool| {
        let mut command = isolated_tm_command(&team_machine_home);
        command.arg("send");
        if urgent {
            command.arg("--urgent");
        }
        command
            .args([&session_id, &BODY.to_string()])
            .env("TM_SESSION", &sender_id)
            .env("TM_TOKEN", &sender_token)
            .output()
            .expect("tm send")
    };

    wait_for_send_ready(&team_machine_home, &session_id);
    let first = send(false);
    assert!(
        first.status.success(),
        "first send failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    let landed = Instant::now() + Duration::from_secs(15);
    while count_subslice(&fs::read(&rx_out).unwrap_or_default(), BODY.as_bytes()) == 0 {
        assert!(
            Instant::now() < landed,
            "the first send never reached the worker's input"
        );
        thread::sleep(Duration::from_millis(100));
    }

    let escalation = send(true);
    let escalation_stdout = String::from_utf8_lossy(&escalation.stderr).to_string();

    let both = Instant::now() + Duration::from_secs(15);
    let mut copies = 0;
    while copies < 2 {
        copies = count_subslice(&fs::read(&rx_out).unwrap_or_default(), BODY.as_bytes());
        if copies >= 2 {
            break;
        }
        if Instant::now() >= both {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let received = fs::read(&rx_out).unwrap_or_default();

    let _ = child.kill();
    let _ = child.wait();
    let _ = sender.kill();
    let _ = sender.wait();

    assert!(
        escalation.status.success(),
        "urgent resend failed: stdout={escalation_stdout} stderr={}",
        String::from_utf8_lossy(&escalation.stderr)
    );
    assert!(
        !escalation_stdout.contains("not sent again to"),
        "an urgent send must never be suppressed as a duplicate; stdout={escalation_stdout}"
    );
    assert_eq!(
        copies,
        2,
        "the urgent escalation never reached the recipient: {copies} copies in\n{}",
        String::from_utf8_lossy(&received)
    );
}

/// one client identity must reach the harness once, however many routes carry
/// it. these tests overlap the two real routes (a direct control-socket send,
/// the way the daemon injects, and the wrapper's idle mail nudge draining the
/// durable row the same identity was held under) in both orders, with
/// synthetic text.
struct DuplicateDeliveryRig {
    _tmp: tempfile::TempDir,
    _daemon: Daemon,
    home: PathBuf,
    child: Child,
    session_id: String,
    probe_out: PathBuf,
    scope_dir: PathBuf,
    events_path: PathBuf,
}

impl DuplicateDeliveryRig {
    fn start() -> Self {
        let tmp = tempfile::Builder::new()
            .prefix("team-machine-duplicate-delivery-")
            .tempdir_in("/tmp")
            .expect("mk tmp");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let daemon = Daemon::spawn(&home, unique_port());
        let probe_out = tmp.path().join("received.bin");
        let worker_script = tmp.path().join("duplicate_delivery_probe.py");
        fs::write(
            &worker_script,
            r#"import os, sys, tty
fd = sys.stdin.fileno()
tty.setraw(fd)
os.write(sys.stdout.fileno(), b"duplicate delivery probe ready\r\n")
with open(os.environ["PROBE_OUT"], "wb") as out:
    while True:
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        out.write(chunk)
        out.flush()
"#,
        )
        .expect("write probe");
        let worker_exe = tmp.path().join("claude");
        write_exec(
            &worker_exe,
            &format!(
                "#!/bin/sh\nexec python3 {}\n",
                worker_script.to_string_lossy()
            ),
        );
        let (child, session_id) = spawn_worker(
            &home,
            &[("PROBE_OUT", probe_out.to_str().unwrap())],
            &["--harness", "claude", worker_exe.to_str().unwrap()],
            true,
        );
        thread::sleep(Duration::from_secs(3));
        let scope_dir = worker_scope_dir(&home.join("scopes"), &session_id).expect("scope dir");
        let events_path = scope_dir
            .join("logs")
            .join(format!("{session_id}.events.jsonl"));
        DuplicateDeliveryRig {
            _tmp: tmp,
            _daemon: daemon,
            home,
            child,
            session_id,
            probe_out,
            scope_dir,
            events_path,
        }
    }

    fn hook(&self, event: &str, prompt: Option<&str>) {
        send_claude_hook(&self.home, &self.session_id, event, prompt);
    }

    /// hold a send under its client identity, the way the daemon does when the
    /// target is not ready to take it.
    fn hold(&self, seq: u64, body: &str, client_message_id: &str) {
        let dir = self.scope_dir.join("mailbox").join(&self.session_id);
        fs::create_dir_all(&dir).expect("create mailbox dir");
        let ts_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let message = serde_json::json!({
            "seq": seq,
            "from": "ab-coordinator",
            "to": self.session_id,
            "ts_ms": ts_ms,
            "body": body,
            "client_message_id": client_message_id,
        });
        fs::write(
            dir.join(format!("{seq:06}.json")),
            serde_json::to_vec(&message).unwrap(),
        )
        .expect("write held message");
    }

    /// a direct send over the wrapper's control socket, exactly the request
    /// the daemon's injector writes. returns the wrapper's one-line reply.
    fn direct_send(&self, text: &str, client_message_id: &str) -> String {
        use std::os::unix::net::UnixStream;
        let mut stream = UnixStream::connect(
            self.home
                .join("sessions")
                .join(format!("{}.sock", self.session_id)),
        )
        .expect("connect control socket");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let request = serde_json::json!({
            "kind": "send",
            "text": text,
            "enter": true,
            "client_message_id": client_message_id,
        });
        writeln!(stream, "{request}").expect("write control request");
        let mut reply = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(stream), &mut reply)
            .expect("read control reply");
        reply.trim().to_string()
    }

    fn received(&self) -> Vec<u8> {
        fs::read(&self.probe_out).unwrap_or_default()
    }

    fn wait_for_marker(&self, marker: &str, count: usize, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while count_subslice(&self.received(), marker.as_bytes()) < count {
            assert!(
                Instant::now() < deadline,
                "{what}: {marker} never reached the harness {count} time(s)\n{}",
                fs::read_to_string(&self.events_path).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn assert_stays(&self, marker: &str, count: usize, settle: Duration, what: &str) {
        thread::sleep(settle);
        assert_eq!(
            count_subslice(&self.received(), marker.as_bytes()),
            count,
            "{what}\n{}",
            fs::read_to_string(&self.events_path).unwrap_or_default()
        );
    }

    fn pending_exists(&self, seq: u64) -> bool {
        self.scope_dir
            .join("mailbox")
            .join(&self.session_id)
            .join(format!("{seq:06}.json"))
            .exists()
    }
}

impl Drop for DuplicateDeliveryRig {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// order two: the nudge has written the held row and is waiting for the
/// harness to acknowledge it, so no receipt exists yet. a direct send of the
/// same identity in that window must not write the message again.
#[test]
fn a_direct_send_of_an_identity_the_nudge_awaits_an_acknowledgement_for_is_not_written_again() {
    let rig = DuplicateDeliveryRig::start();
    let marker = "DUPLICATE-DELIVERY-NUDGE-FIRST";
    let id = "local:cli:duplicate-nudge-first:1";
    rig.hook("UserPromptSubmit", Some("existing busy turn"));
    rig.hold(1, marker, id);
    // a zero-width idle edge puts the nudge's write behind a running turn, so
    // its acknowledgement stays outstanding (the production shape).
    rig.hook("Stop", None);
    rig.hook("UserPromptSubmit", Some("next turn already running"));
    rig.wait_for_marker(marker, 1, "mail nudge");

    let reply = rig.direct_send(marker, id);
    assert!(
        reply.starts_with("control_busy:"),
        "an in-flight duplicate must be refused while the first send awaits acknowledgement: {reply}"
    );
    rig.assert_stays(
        marker,
        1,
        Duration::from_secs(3),
        "a direct send wrote an identity the nudge already had in flight",
    );

    // the harness acknowledges the nudge's prompt: the row is consumed and
    // the identity is delivered for good.
    let delivered = rig.received();
    let raw = String::from_utf8_lossy(&delivered).to_string();
    let prompt = raw
        .split(['\u{1b}', '\r'])
        .find(|part| part.contains(marker))
        .map(|part| part.trim_start_matches("[200~").to_string())
        .expect("nudge prompt");
    let event = serde_json::json!({
        "kind": "activity",
        "ts_ms": SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64,
        "turn_id": "turn-duplicate-ack",
        "source": "claude_transcript",
        "confidence": "exact",
        "type": "user_message",
        "text": prompt,
        "session_id": "fake-claude-session",
        "message_id": "duplicate-nudge-first-native"
    });
    let mut events = fs::OpenOptions::new()
        .append(true)
        .open(&rig.events_path)
        .expect("open worker events");
    writeln!(events, "{event}").expect("append native acknowledgement");
    let deadline = Instant::now() + Duration::from_secs(8);
    while rig.pending_exists(1) {
        assert!(
            Instant::now() < deadline,
            "the acknowledged row was never consumed"
        );
        thread::sleep(Duration::from_millis(100));
    }
    let reply = rig.direct_send(marker, id);
    assert_eq!(reply, "ok", "an acknowledged identity is delivered");
    rig.assert_stays(
        marker,
        1,
        Duration::from_secs(2),
        "a resend of an acknowledged identity was written again",
    );
}
