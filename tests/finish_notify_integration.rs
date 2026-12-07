//! Exactly-one finish notice per child lifecycle.
//!
//! A child's finish reaches its parent exactly once, live or queued, never
//! both. Regression coverage for the duplicate every manager saw: `tm finish`
//! wrote durable mail *and* injected live, so the parent woke for the live
//! notice and then got the durable copy as queued mail a few seconds later.
//! The daemon's finish backstop must also treat a session with an open
//! `tm wait` as live and never mark it finished.

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn isolated_tm_command(home: &Path) -> Command {
    let fixture_exe = home.join("bin/tm");
    if !fixture_exe.exists() {
        support::install_fixture_executables(&tm_exe(), home);
    }
    let mut command = Command::new(fixture_exe);
    support::clear_tm_environment(&mut command);
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"));
    for key in [
        "XDG_CONFIG_HOME",
        "CLAUDE_CONFIG_DIR",
        "GROK_HOME",
        "OPENCODE_CONFIG_DIR",
        "PI_CODING_AGENT_DIR",
    ] {
        command.env_remove(key);
    }
    command
}

struct Daemon {
    child: Child,
    home: PathBuf,
}

impl Daemon {
    fn spawn(home: &Path, extra_env: &[(&str, &str)]) -> Self {
        Self::spawn_with_finish_policy(home, 300_000, 3_600_000, extra_env)
    }

    fn spawn_with_finish_policy(
        home: &Path,
        grace_ms: u64,
        backstop_idle_ms: u64,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let config = home.join("config");
        fs::create_dir_all(config.join("principals")).unwrap();
        let grants = [
            "session.spawn",
            "session.send",
            "session.control",
            "session.stop",
            "task.read",
            "task.write",
            "fleet.observe",
        ]
        .map(|action| serde_json::json!({ "action": action, "scope": "network" }));
        let fleet = serde_json::json!({
            "providers": { "shell": { "command": ["sh"] } },
            "permissions": { "launcher": { "grants": grants }, "finish-dup": { "grants": grants } },
            "settings": { "session": {
                "finish_grace_ms": grace_ms,
                "finish_backstop_idle_ms": backstop_idle_ms,
                "finish_notify_retry_ms": 60000,
            }},
        });
        fs::write(
            config.join("fleet.ts"),
            format!("import {{ defineFleet }} from 'team-machine'\nexport default defineFleet({fleet})\n"),
        ).unwrap();
        fs::write(
            config.join("principals/local.yaml"),
            "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
        )
        .unwrap();
        let agents = config.join("agents");
        fs::create_dir_all(&agents).unwrap();
        for (name, auto_reap) in [("finish-reap", true), ("finish-persistent", false)] {
            fs::write(agents.join(format!("{name}.ts")), format!(
                "import {{ defineAgent }} from 'team-machine'\nexport default defineAgent({{ model: 'shell', permissions: 'finish-dup', reap: {auto_reap}, scope: 'machine', workspace: 'state' }})\n"
            )).unwrap();
        }
        support::install_fixture_contract(&tm_exe(), home);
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
            .env(
                "TM_TEST_MACHINE_LOAD_JSON",
                daemon_support::TEST_MACHINE_LOAD_JSON,
            )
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
            std::thread::sleep(Duration::from_millis(50));
        }
        daemon_support::install_daemon_client_authority(home);
        Self {
            child,
            home: home.to_path_buf(),
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // stop every disposable worker when an assertion unwinds, including
        // detached launches that have no Child handle in the test.
        if std::thread::panicking() {
            for entry in fs::read_dir(self.home.join("sessions"))
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = entry.path();
                if path.extension().and_then(|value| value.to_str()) == Some("json")
                    && let Ok(bytes) = fs::read(&path)
                    && let Ok(record) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    && record["kind"] == "worker"
                    && let Some(id) = record["id"].as_str()
                {
                    let _ = isolated_tm_command(&self.home)
                        .args(["stop", id])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

const PARENT_WORKER: &str = r#"#!/usr/bin/env bash
[ -z "$TOKEN_OUT" ] || printf '%s' "$TM_TOKEN" > "$TOKEN_OUT"
echo "worker ready"
while IFS= read -r line; do
  echo "RX:${line}"
done
"#;

const CHILD_WORKER: &str = r#"#!/bin/sh
printf '%s' "$TM_TOKEN" > "$TOKEN_OUT"
echo "child ready"
while IFS= read -r line; do :; done
"#;

/// Session id for the record carrying `slug`, or `None` until it appears.
fn session_id_for_slug(home: &Path, slug: &str) -> Option<String> {
    let dir = home.join("sessions");
    for entry in fs::read_dir(&dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let raw = fs::read_to_string(&path).ok()?;
        let json: serde_json::Value = serde_json::from_str(&raw).ok()?;
        if json.get("slug").and_then(|s| s.as_str()) == Some(slug)
            && json.get("kind").and_then(|k| k.as_str()) == Some("worker")
        {
            return path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string);
        }
    }
    None
}

fn spawn_agent(
    home: &Path,
    slug: &str,
    parent_id: Option<&str>,
    harness: &str,
    run_args: &[&str],
    extra_env: &[(&str, &str)],
) -> (Child, String) {
    spawn_agent_full(
        home,
        slug,
        parent_id,
        harness,
        run_args,
        extra_env,
        "global:finish-reap",
        home,
    )
}

/// `spawn_agent` with an explicit agent key and working directory, for the
/// opt-out and worktree cases. Logs and record lookup stay home-based.
#[allow(clippy::too_many_arguments)]
fn spawn_agent_full(
    home: &Path,
    slug: &str,
    parent_id: Option<&str>,
    harness: &str,
    run_args: &[&str],
    extra_env: &[(&str, &str)],
    agent: &str,
    cwd: &Path,
) -> (Child, String) {
    let mut command = isolated_tm_command(home);
    command.args([
        "_session",
        "--cwd",
        cwd.to_str().unwrap(),
        "--config-cwd",
        home.to_str().unwrap(),
        "--harness",
        harness,
        "--permissions",
        "global:finish-dup",
        "--no-summarizer",
        "--slug",
        slug,
    ]);
    if let Some(parent) = parent_id {
        command.args(["--parent-id", parent, "--profile", agent]);
    }
    command.arg("--").args(run_args);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            fs::File::create(home.join(format!("{slug}.stderr.log"))).expect("worker stderr log"),
        ));
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let child = command.spawn().expect("spawn wrapped agent");
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if let Some(id) = session_id_for_slug(home, slug) {
            return (child, id);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let log = fs::read_to_string(home.join(format!("{slug}.stderr.log"))).unwrap_or_default();
    panic!(
        "session with slug {slug} never appeared under {}; stderr:\n{log}",
        home.display()
    );
}

fn wait_for_send_ready(home: &Path, session_id: &str) {
    let record = home.join("sessions").join(format!("{session_id}.json"));
    let deadline = Instant::now() + Duration::from_secs(25);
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
            "parent {session_id} never became send-ready"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn wait_for_token(path: &Path) -> String {
    let started = Instant::now();
    loop {
        if let Ok(token) = fs::read_to_string(path)
            && !token.trim().is_empty()
        {
            return token.trim().to_string();
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "child token never appeared"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn session_record(home: &Path, session_id: &str) -> serde_json::Value {
    let output = isolated_tm_command(home)
        .args(["show", "record", session_id])
        .output()
        .expect("read session record");
    assert!(
        output.status.success(),
        "show record {session_id}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("parse session record")
}

/// Scope dir holding this session's pty log.
fn scope_dir_for(home: &Path, session_id: &str) -> PathBuf {
    let scopes = home.join("scopes");
    let started = Instant::now();
    loop {
        if let Ok(entries) = fs::read_dir(&scopes) {
            for scope in entries.flatten() {
                if scope
                    .path()
                    .join("logs")
                    .join(format!("{session_id}.pty.log"))
                    .exists()
                {
                    return scope.path();
                }
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "scope dir for {session_id} never appeared"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Submitted prompts the parent's worker actually consumed, counted by the
/// echo worker's `RX:` lines carrying `marker`. Kernel echo of the injected
/// bytes also lands in the log, so only `RX:` lines count as deliveries —
/// one per turn the parent spends on the notice.
fn rx_deliveries(home: &Path, parent_id: &str, marker: &str) -> usize {
    let log = scope_dir_for(home, parent_id)
        .join("logs")
        .join(format!("{parent_id}.pty.log"));
    let content = fs::read_to_string(&log).unwrap_or_default();
    content
        .lines()
        .filter(|line| line.contains("RX:") && line.contains(marker))
        .count()
}

/// Durable finish copies still waiting in the parent's mailbox. A consumed row
/// is delivered history (the `RX:` count already bills that turn); a pending
/// row is a second copy the idle nudge has yet to submit.
fn durable_copies(home: &Path, parent_id: &str) -> usize {
    let scopes = home.join("scopes");
    let mut count = 0;
    for scope in fs::read_dir(&scopes).into_iter().flatten().flatten() {
        let dir = scope.path().join("mailbox").join(parent_id);
        if let Ok(entries) = fs::read_dir(&dir) {
            count += entries
                .flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
                .count();
        }
    }
    count
}

/// Wait for the first delivery, then hold still long enough for the old bug's
/// second copy (live now, queued mail a few seconds later) to show up.
fn settle_deliveries(home: &Path, parent_id: &str, marker: &str) -> usize {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(25) {
        if rx_deliveries(home, parent_id, marker) >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(8));
    rx_deliveries(home, parent_id, marker)
}

fn fresh_home(prefix: &str) -> tempfile::TempDir {
    let tmp = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .expect("mk tmp");
    fs::create_dir_all(tmp.path().join("home")).unwrap();
    tmp
}

fn launch_tree(home: &Path, parent_slug: &str, child_slug: &str) -> (Child, String, Child, String) {
    let parent_script = home.join(format!("{parent_slug}.sh"));
    write_exec(&parent_script, PARENT_WORKER);
    let parent_token_path = home.join(format!("{parent_slug}.token"));
    let (parent_child, parent_id) = spawn_agent(
        home,
        parent_slug,
        None,
        "pi",
        &["bash", parent_script.to_str().unwrap()],
        &[(
            "TOKEN_OUT",
            parent_token_path.to_str().expect("parent token path"),
        )],
    );
    wait_for_send_ready(home, &parent_id);
    wait_for_token(&parent_token_path);

    let token_path = home.join(format!("{child_slug}.token"));
    let child_script = home.join(format!("{child_slug}.sh"));
    write_exec(&child_script, CHILD_WORKER);
    let (child_proc, child_id) = spawn_agent(
        home,
        child_slug,
        Some(&parent_id),
        "shell",
        &["sh", child_script.to_str().unwrap()],
        &[("TOKEN_OUT", token_path.to_str().expect("token path"))],
    );
    wait_for_token(&token_path);
    (parent_child, parent_id, child_proc, child_id)
}

fn child_token(home: &Path, child_slug: &str) -> String {
    fs::read_to_string(home.join(format!("{child_slug}.token")))
        .expect("child token")
        .trim()
        .to_string()
}

/// `launch_tree` with the child's agent key and working directory overridden.
fn launch_tree_with_agent(
    home: &Path,
    parent_slug: &str,
    child_slug: &str,
    child_agent: &str,
    child_cwd: &Path,
) -> (Child, String, Child, String) {
    let parent_script = home.join(format!("{parent_slug}.sh"));
    write_exec(&parent_script, PARENT_WORKER);
    let parent_token_path = home.join(format!("{parent_slug}.token"));
    let (parent_child, parent_id) = spawn_agent(
        home,
        parent_slug,
        None,
        "pi",
        &["bash", parent_script.to_str().unwrap()],
        &[(
            "TOKEN_OUT",
            parent_token_path.to_str().expect("parent token path"),
        )],
    );
    wait_for_send_ready(home, &parent_id);
    wait_for_token(&parent_token_path);

    let token_path = home.join(format!("{child_slug}.token"));
    let child_script = home.join(format!("{child_slug}.sh"));
    write_exec(&child_script, CHILD_WORKER);
    let (child_proc, child_id) = spawn_agent_full(
        home,
        child_slug,
        Some(&parent_id),
        "shell",
        &["sh", child_script.to_str().unwrap()],
        &[("TOKEN_OUT", token_path.to_str().expect("token path"))],
        child_agent,
        child_cwd,
    );
    wait_for_token(&token_path);
    (parent_child, parent_id, child_proc, child_id)
}

/// Wait until the session's control socket is gone: the wrapper exited.
fn wait_for_socket_gone(home: &Path, session_id: &str, timeout: Duration) {
    let socket = session_record(home, session_id)["socket_path"]
        .as_str()
        .expect("socket path")
        .to_string();
    let started = Instant::now();
    while Path::new(&socket).exists() {
        assert!(
            started.elapsed() < timeout,
            "socket for {session_id} still live past {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn session_exited(home: &Path, session_id: &str) -> bool {
    session_record(home, session_id)["state"] == serde_json::Value::String("exited".to_string())
}

#[test]
fn self_finish_checks_series_steps_and_mails_unowned_work_once() {
    let tmp = fresh_home("team-machine-finish-steps-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn(&home, &[]);
    let work = tmp.path().join("work");
    let initialized = Command::new("git")
        .args(["init", "-q"])
        .arg(&work)
        .output()
        .unwrap();
    assert!(initialized.status.success(), "{initialized:?}");
    let git_dir = work.join(".git");
    let cache = git_dir.join("team-machine/tasks");
    fs::create_dir_all(&cache).unwrap();
    fs::write(
        cache.join(".git-store.json"),
        serde_json::json!({ "git_dir": git_dir }).to_string(),
    )
    .unwrap();
    let (mut parent_proc, parent_id, mut child_proc, child_id) = launch_tree_with_agent(
        &home,
        "steps-parent",
        "steps-worker",
        "global:finish-reap",
        &work,
    );
    let token = child_token(&home, "steps-worker");
    let run_from = |cwd: &Path, args: &[&str]| {
        isolated_tm_command(&home)
            .current_dir(cwd)
            .args(args)
            .env("TM_SESSION", &child_id)
            .env("TM_TOKEN", &token)
            .output()
            .expect("run tm as the worker")
    };
    let run = |args: &[&str]| run_from(&work, args);
    let task = |args: &[&str]| {
        let output = run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    let create = |args: &[&str]| {
        let mut command = vec!["task", "create", "--json"];
        command.extend(args);
        let row: serde_json::Value = serde_json::from_slice(&task(&command)).unwrap();
        row["id"].as_str().unwrap().to_string()
    };

    let series = create(&["Series"]);
    task(&["task", "update", &series, "--claim"]);
    task(&["task", "update", &series, "--status", "done"]);
    let late = create(&["Run the added check", "--parent", &series]);
    let other = create(&[
        "Another worker's step",
        "--parent",
        &series,
        "--assignee",
        "steps-other-worker",
    ]);
    let blocked = create(&[
        "Waiting for another worker",
        "--parent",
        &series,
        "--blocked-by",
        &other,
    ]);
    let unrelated = create(&["Open task outside the series"]);
    let listing = task(&["task", "list", "--parent", &series, "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&listing).unwrap();
    assert!(rows.iter().any(|row| row["id"] == late));
    assert!(!rows.iter().any(|row| row["id"] == unrelated));

    let finish = ["finish", "--grace", "5m", "-m", "series complete"];
    assert!(!run(&finish).status.success());
    assert!(
        git_dir
            .join("team-machine/task-read-index-durable.sqlite")
            .exists()
    );
    let refused = run(&finish);
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(
        reason.contains(&format!("{late}  Run the added check")),
        "{reason}"
    );
    assert!(
        !reason.contains(&other) && !reason.contains(&blocked),
        "{reason}"
    );
    let record = session_record(&home, &child_id);
    assert!(record["finished_at_ms"].is_null());
    assert!(record["finish_notified_at_ms"].is_null());

    task(&["task", "update", &late, "--claim"]);
    task(&["task", "update", &late, "--status", "done"]);

    let assigned = create(&["Slot series", "--assignee", "steps-worker"]);
    let next = create(&["Continue the slot series", "--parent", &assigned]);
    for id in [&assigned, &next] {
        task(&["task", "update", id, "--claim"]);
        task(&["task", "update", id, "--release"]);
    }
    let refused = run(&finish);
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(reason.contains(&next), "{reason}");
    assert!(session_record(&home, &child_id)["finished_at_ms"].is_null());
    task(&["task", "update", &next, "--claim", "--status", "done"]);

    let released = create(&["Work released in another lane"]);
    task(&["task", "update", &released, "--claim"]);
    let global = home.join("tasks");
    fs::create_dir_all(&global).unwrap();
    let file = format!("{released}.md");
    let claimed = fs::read(cache.join(&file)).unwrap();
    fs::write(global.join(&file), &claimed).unwrap();
    let release = run_from(&home, &["task", "update", &released, "--release"]);
    assert!(release.status.success(), "{release:?}");
    assert_eq!(fs::read(cache.join(&file)).unwrap(), claimed);
    assert_ne!(fs::read(global.join(&file)).unwrap(), claimed);

    let parent = |args: &[&str]| {
        let output = isolated_tm_command(&home)
            .current_dir(&work)
            .args(args)
            .env("TM_SESSION", &parent_id)
            .env("TM_TOKEN", child_token(&home, "steps-parent"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        output.stdout
    };
    let lane = create(&["Paused lane", "--global"]);
    parent(&["task", "inbox", &lane]);
    parent(&["finish-notice", &child_id, "--off"]);
    parent(&["task", "slots", &lane, "--limit", "0", "--lead", &parent_id]);
    let slot = create(&[
        "Paused series",
        "--global",
        "--parent",
        &lane,
        "--assignee",
        &child_id,
    ]);
    let direct = create(&["Unfinished assignment", "--assignee", &child_id]);
    let co_owned = create(&[
        "Owned by the lead",
        "--assignee",
        &child_id,
        "--assignee",
        &parent_id,
    ]);

    let handoff = home.join("finish-handoff.md");
    fs::write(
        &handoff,
        "Run the acceptance check when the dependency lands.",
    )
    .unwrap();
    let finish = [
        "finish",
        "--grace",
        "5m",
        "--handoff",
        handoff.to_str().unwrap(),
    ];
    let finished = run(&finish);
    assert!(
        finished.status.success(),
        "{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert!(session_record(&home, &child_id)["finished_at_ms"].is_u64());
    task(&finish);

    let mail: serde_json::Value = serde_json::from_slice(&parent(&[
        "show",
        "mail",
        &parent_id,
        "--history",
        "--json",
    ]))
    .unwrap();
    let messages = mail[0]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "{mail}");
    let body = messages[0]["body"].as_str().unwrap();
    for expected in [&released, &slot, &direct, &assigned] {
        assert!(body.contains(expected), "{body}");
    }
    assert!(!body.contains(&co_owned), "{body}");
    assert!(
        body.contains("Run the acceptance check when the dependency lands."),
        "{body}"
    );
    for (id, expected) in [
        (&direct, vec![parent_id.as_str()]),
        (&co_owned, vec![parent_id.as_str()]),
        (&slot, vec![]),
    ] {
        let row: serde_json::Value =
            serde_json::from_slice(&task(&["task", "show", id, "--json"])).unwrap();
        let assignees: Vec<_> = row["assignees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(assignees, expected, "{row}");
    }

    let _ = child_proc.kill();
    let _ = child_proc.wait();
    let _ = parent_proc.kill();
    let _ = parent_proc.wait();
}

/// A child's own `tm finish` wakes its live parent exactly once: the notice is
/// delivered live or queued, never both.
#[test]
fn self_finish_notifies_live_parent_exactly_once() {
    let tmp = fresh_home("team-machine-finish-once-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn(&home, &[]);

    let marker = "finish-once-marker";
    let (mut parent_proc, parent_id, mut child_proc, child_id) =
        launch_tree(&home, "finish-once-parent", "finish-once-child");

    let arm = |args: &[&str]| -> serde_json::Value {
        let output = isolated_tm_command(&home)
            .args(args)
            .env("TM_SESSION", &child_id)
            .env("TM_TOKEN", child_token(&home, "finish-once-child"))
            .output()
            .expect("arm wait");
        assert!(
            output.status.success(),
            "arming {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("wait JSON")
    };
    let wait = arm(&[
        "wait",
        "--exec",
        "sleep 120",
        "--session",
        &child_id,
        "--json",
    ]);
    let own_wake = arm(&[
        "session", "wake", &child_id, "--in", "2m", "-m", "own wake", "--json",
    ]);
    let peer_armed = isolated_tm_command(&home)
        .args([
            "session",
            "wake",
            &child_id,
            "--in",
            "2m",
            "-m",
            "peer wake",
            "--json",
        ])
        .env("TM_SESSION", &parent_id)
        .env("TM_TOKEN", child_token(&home, "finish-once-parent"))
        .output()
        .expect("arm peer wake");
    assert!(
        peer_armed.status.success(),
        "arming peer wake failed: {}",
        String::from_utf8_lossy(&peer_armed.stderr)
    );
    let peer_armed: serde_json::Value =
        serde_json::from_slice(&peer_armed.stdout).expect("peer wake JSON");
    let other_wake = arm(&[
        "session",
        "wake",
        &parent_id,
        "--in",
        "2m",
        "-m",
        "other wake",
        "--json",
    ]);

    let finish = isolated_tm_command(&home)
        .args(["finish", &child_id, "-m", marker])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, "finish-once-child"))
        .output()
        .expect("tm finish");
    assert!(
        finish.status.success(),
        "tm finish failed: {}",
        String::from_utf8_lossy(&finish.stderr)
    );
    for job in [&wait, &own_wake, &peer_armed] {
        let id = job["id"].as_str().expect("wait id");
        let status = isolated_tm_command(&home)
            .args(["wait", id, "--json"])
            .output()
            .expect("read wait");
        let row: serde_json::Value = serde_json::from_slice(&status.stdout).expect("wait status");
        assert_eq!(row["state"], "cancelled", "targeted wait {id}: {row}");
        assert!(String::from_utf8_lossy(&finish.stdout).contains(id));
    }
    let other_id = other_wake["id"].as_str().expect("other wake id");
    let other_status = isolated_tm_command(&home)
        .args(["wait", other_id, "--json"])
        .output()
        .expect("read other wake");
    let other_row: serde_json::Value =
        serde_json::from_slice(&other_status.stdout).expect("other wake status");
    assert_eq!(other_row["state"], "running", "other target: {other_row}");
    let cancel = isolated_tm_command(&home)
        .args(["wait", "cancel", other_id])
        .output()
        .expect("cancel other wake");
    assert!(cancel.status.success());

    let deliveries = settle_deliveries(&home, &parent_id, marker);
    let durable = durable_copies(&home, &parent_id);
    let _ = child_proc.kill();
    let _ = child_proc.wait();
    let _ = parent_proc.kill();
    let _ = parent_proc.wait();

    assert_eq!(
        deliveries, 1,
        "parent spent {deliveries} turns on one finish (live + queued duplicate)"
    );
    assert_eq!(
        durable, 0,
        "parent holds {durable} durable copies of a notice it already got live"
    );
}

/// moving a worker transfers finish delivery while preserving launch attribution.
#[test]
fn moved_worker_notifies_current_parent_instead_of_spawner() {
    let tmp = fresh_home("team-machine-finish-moved-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn(&home, &[]);
    let marker = "finish-moved-marker";
    let (mut original_proc, original_id, mut child_proc, child_id) =
        launch_tree(&home, "finish-original-parent", "finish-moved-child");

    let script = home.join("finish-current-parent.sh");
    write_exec(&script, PARENT_WORKER);
    let token_path = home.join("finish-current-parent.token");
    let (mut current_proc, current_id) = spawn_agent(
        &home,
        "finish-current-parent",
        None,
        "pi",
        &["bash", script.to_str().unwrap()],
        &[("TOKEN_OUT", token_path.to_str().unwrap())],
    );
    wait_for_send_ready(&home, &current_id);
    wait_for_token(&token_path);

    // the internal fixture launch lacks the external launcher's attribution.
    let record_path = home.join("sessions").join(format!("{child_id}.json"));
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record_path).expect("child record")).unwrap();
    record["spawner_id"] = serde_json::json!(original_id);
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();

    let moved = isolated_tm_command(&home)
        .args(["session", "parent", &child_id, &current_id])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, "finish-moved-child"))
        .output()
        .expect("move worker to current parent");
    let moved_record = session_record(&home, &child_id);
    let finish = isolated_tm_command(&home)
        .args(["finish", &child_id, "-m", marker, "--grace", "2m"])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, "finish-moved-child"))
        .output()
        .expect("finish moved worker");
    let finish_output = String::from_utf8_lossy(&finish.stdout).into_owned();
    let recipient = if finish_output.contains(&format!("notified parent {current_id}")) {
        &current_id
    } else {
        &original_id
    };
    settle_deliveries(&home, recipient, marker);
    let current_deliveries = rx_deliveries(&home, &current_id, marker);
    let original_deliveries = rx_deliveries(&home, &original_id, marker);
    let current_durable = durable_copies(&home, &current_id);
    let original_durable = durable_copies(&home, &original_id);

    for id in [&child_id, &current_id, &original_id] {
        isolated_tm_command(&home)
            .args(["stop", id])
            .output()
            .unwrap();
    }
    for process in [&mut child_proc, &mut current_proc, &mut original_proc] {
        let _ = process.kill();
        let _ = process.wait();
    }

    assert!(
        moved.status.success(),
        "move failed: {}",
        String::from_utf8_lossy(&moved.stderr)
    );
    assert_eq!(moved_record["parent_id"], current_id);
    assert_eq!(moved_record["spawner_id"], original_id);
    assert!(
        finish.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finish.stderr)
    );
    assert_eq!(
        current_deliveries, 1,
        "current parent did not receive exactly once: {finish_output}"
    );
    assert_eq!(
        original_deliveries, 0,
        "historical spawner received the moved worker's result"
    );
    assert_eq!(
        current_durable, 0,
        "live current parent also holds durable mail"
    );
    assert_eq!(
        original_durable, 0,
        "historical spawner holds the moved worker's mail"
    );
}

/// Stopping an already-finished child adds no second finish notice.
#[test]
fn stop_of_finished_child_sends_no_second_notice() {
    let tmp = fresh_home("team-machine-finish-stop-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn(&home, &[]);

    let marker = "finish-stop-marker";
    let (mut parent_proc, parent_id, mut child_proc, child_id) =
        launch_tree(&home, "finish-stop-parent", "finish-stop-child");

    let finish = isolated_tm_command(&home)
        .args(["finish", &child_id, "-m", marker])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, "finish-stop-child"))
        .output()
        .expect("tm finish");
    assert!(
        finish.status.success(),
        "tm finish failed: {}",
        String::from_utf8_lossy(&finish.stderr)
    );
    assert_eq!(
        settle_deliveries(&home, &parent_id, marker),
        1,
        "precondition: one notice from finish"
    );

    let stop = isolated_tm_command(&home)
        .args(["stop", &child_id])
        .output()
        .expect("tm stop");
    assert!(
        stop.status.success(),
        "tm stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    std::thread::sleep(Duration::from_secs(6));
    let deliveries = rx_deliveries(&home, &parent_id, marker);
    let durable = durable_copies(&home, &parent_id);
    let _ = child_proc.kill();
    let _ = child_proc.wait();
    let _ = parent_proc.kill();
    let _ = parent_proc.wait();

    assert_eq!(
        deliveries, 1,
        "parent spent {deliveries} turns after stop of a finished child"
    );
    assert_eq!(
        durable, 0,
        "stop left {durable} durable finish copies behind"
    );
}

/// The backstop finishes an abandoned idle child with exactly one notice.
#[test]
fn backstop_finishes_idle_child_with_exactly_one_notice() {
    let tmp = fresh_home("team-machine-finish-backstop-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(&home, 4_000, 4_000, &[]);

    // the backstop's notice carries the child's slug (no result is recorded),
    // so that is the marker the parent's turns are counted by.
    let marker = "finish-backstop-child";
    let (mut parent_proc, parent_id, mut child_proc, child_id) =
        launch_tree(&home, "finish-backstop-parent", marker);

    let started = Instant::now();
    loop {
        let record = session_record(&home, &child_id);
        if record
            .get("finished_at_ms")
            .and_then(serde_json::Value::as_u64)
            .is_some()
        {
            assert!(
                record["finish_notified_at_ms"].is_null(),
                "notice escaped the provisional mark: {record}"
            );
            assert_eq!(
                rx_deliveries(&home, &parent_id, marker),
                0,
                "provisional mark woke the parent"
            );
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "backstop never marked the idle child finished"
        );
        std::thread::sleep(Duration::from_secs(2));
    }

    loop {
        let record = session_record(&home, &child_id);
        if record["finish_notified_at_ms"].is_number() {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "confirmed finish never notified its parent: {record}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let deliveries = settle_deliveries(&home, &parent_id, marker);
    // A later sweep must not add a second copy of the same notice.
    std::thread::sleep(Duration::from_secs(35));
    let again = rx_deliveries(&home, &parent_id, marker);
    let durable = durable_copies(&home, &parent_id);
    let _ = child_proc.kill();
    let _ = child_proc.wait();
    let _ = parent_proc.kill();
    let _ = parent_proc.wait();

    assert_eq!(
        deliveries, 1,
        "parent spent {deliveries} turns on one backstop finish"
    );
    assert_eq!(
        again, 1,
        "a later sweep delivered the backstop notice again ({again} turns)"
    );
    assert_eq!(durable, 0, "backstop left {durable} durable copies behind");
}

/// A prompt-idle worker can still be running a CPU-heavy child it started.
/// The ordinary backstop window must wait for that child to go quiet.
#[test]
fn backstop_spares_prompt_idle_worker_with_busy_child() {
    let tmp = fresh_home("team-machine-finish-busy-child-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(
        &home,
        300_000,
        4_000,
        &[("TM_PROCESS_HYGIENE_TICK_MS", "1000")],
    );
    let (mut parent, parent_id, mut quiet_child, quiet_id) =
        launch_tree(&home, "busy-child-parent", "quiet-child");
    let token_path = home.join("busy-child.token");
    let pid_path = home.join("busy-child.pid");
    let script = home.join("busy-child.sh");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\nprintf '%s' \"$TM_TOKEN\" > \"$TOKEN_OUT\"\nyes >/dev/null &\necho $! > '{}'\necho 'child ready'\nwhile :; do sleep 1; done\n",
            pid_path.display()
        ),
    );
    let (mut busy_child, busy_id) = spawn_agent(
        &home,
        "busy-child",
        Some(&parent_id),
        "shell",
        &["sh", script.to_str().unwrap()],
        &[("TOKEN_OUT", token_path.to_str().unwrap())],
    );
    wait_for_token(&token_path);
    let busy_pid: i32 = fs::read_to_string(&pid_path)
        .expect("busy child pid")
        .trim()
        .parse()
        .expect("numeric pid");

    let started = Instant::now();
    while session_record(&home, &quiet_id)
        .get("finished_at_ms")
        .and_then(serde_json::Value::as_u64)
        .is_none()
    {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "quiet control worker was never backstopped"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    // Allow one further sweep so the busy worker has crossed the same gate.
    std::thread::sleep(Duration::from_secs(35));
    let busy_record = session_record(&home, &busy_id);
    let quiet_record = session_record(&home, &quiet_id);
    let busy_cpu = Command::new("ps")
        .args(["-o", "pid=,ppid=,time=,%cpu=", "-p", &busy_pid.to_string()])
        .output()
        .expect("inspect busy child before cleanup");
    let busy_cpu = String::from_utf8_lossy(&busy_cpu.stdout);
    unsafe { libc::kill(busy_pid, libc::SIGKILL) };
    for child in [&mut busy_child, &mut quiet_child, &mut parent] {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(
        quiet_record["finished_at_ms"].is_number(),
        "quiet worker stayed open"
    );
    assert!(
        busy_record["finished_at_ms"].is_null(),
        "busy worker was backstopped while its yes child ran ({busy_cpu}): {busy_record}"
    );
}

/// a provisional mark stays private and cannot consume the worker's later
/// real result. the parent gets only that result, with no false withdrawal.
#[test]
fn real_finish_after_backstop_reaches_parent() {
    let tmp = fresh_home("team-machine-finish-after-backstop-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(&home, 300_000, 4_000, &[]);
    let slug = "finish-after-backstop-child";
    let (mut parent, parent_id, mut child, child_id) =
        launch_tree(&home, "finish-after-backstop-parent", slug);
    let started = Instant::now();
    let provisional_at = loop {
        if let Some(at) = session_record(&home, &child_id)["finished_at_ms"].as_u64() {
            let record = session_record(&home, &child_id);
            assert!(
                record["finish_notified_at_ms"].is_null(),
                "precondition: provisional notice already escaped"
            );
            assert_eq!(
                rx_deliveries(&home, &parent_id, slug),
                0,
                "provisional mark notified the parent"
            );
            break at;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "backstop never marked child"
        );
        std::thread::sleep(Duration::from_secs(1));
    };
    let result = "actual worker result after backstop";
    let finish = isolated_tm_command(&home)
        .args(["finish", &child_id, "-m", result])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, slug))
        .output()
        .expect("real tm finish");
    assert!(
        finish.status.success(),
        "real tm finish failed: {}",
        String::from_utf8_lossy(&finish.stderr)
    );
    let deliveries = settle_deliveries(&home, &parent_id, result);
    let correction = rx_deliveries(&home, &parent_id, "is still working");
    let pending = durable_copies(&home, &parent_id);
    let record = session_record(&home, &child_id);
    for process in [&mut child, &mut parent] {
        let _ = process.kill();
        let _ = process.wait();
    }
    assert_eq!(deliveries, 1, "parent did not receive the actual result");
    assert_eq!(
        correction, 0,
        "parent received a withdrawal for an unseen mark"
    );
    assert_eq!(pending, 0, "finish left an extra pending notice");
    assert!(
        record["finished_at_ms"]
            .as_u64()
            .is_some_and(|at| at > provisional_at)
    );
    assert!(!record["finish_backstop"].as_bool().unwrap_or(false));
}

/// the agent's reply, appended to the child's transcript the way a harness
/// log reader records one: an early finish needs the agent to have spoken last.
fn record_reply(home: &Path, session_id: &str) {
    use std::io::Write;
    let events_path = session_record(home, session_id)
        .get("events_path")
        .and_then(serde_json::Value::as_str)
        .expect("events path")
        .to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let turn_id = format!("{session_id}-reply-{now}");
    let row = serde_json::json!({
        "kind": "activity",
        "turn_id": turn_id,
        "ts_ms": now as u64,
        "source": "test",
        "confidence": "exact",
        "type": "assistant_message",
        "text": "ok",
    });
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&events_path)
        .expect("open events");
    let start = serde_json::json!({
        "kind": "turn_start", "ts_ms": now as u64, "turn_id": turn_id,
        "trigger": "user_prompt", "source": "test",
    });
    let end = serde_json::json!({
        "kind": "turn_end", "ts_ms": now as u64, "turn_id": turn_id,
        "status": "completed", "source": "test",
    });
    for event in [start, row, end] {
        writeln!(file, "{event}").expect("append completed reply turn");
    }
}

/// The backstop never marks a session with an open `tm wait` finished.
#[test]
fn backstop_spares_session_with_open_wait() {
    let tmp = fresh_home("team-machine-finish-wait-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(&home, 300_000, 4_000, &[]);

    let (mut parent_proc, _parent_id, mut child_proc, child_id) =
        launch_tree(&home, "finish-wait-parent", "finish-wait-child");

    let wait = isolated_tm_command(&home)
        .args(["wait", "--exec", "sleep 90"])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, "finish-wait-child"))
        .output()
        .expect("tm wait --exec");
    assert!(
        wait.status.success(),
        "tm wait --exec failed: {}",
        String::from_utf8_lossy(&wait.stderr)
    );

    // Past the idle window and several sweep ticks: the session is waiting,
    // not abandoned, so it must stay unmarked.
    std::thread::sleep(Duration::from_secs(45));
    let record = session_record(&home, &child_id);
    let finished = record
        .get("finished_at_ms")
        .and_then(serde_json::Value::as_u64);
    let _ = child_proc.kill();
    let _ = child_proc.wait();
    let _ = parent_proc.kill();
    let _ = parent_proc.wait();

    assert!(
        finished.is_none(),
        "backstop marked a session with an open tm wait finished"
    );
}

/// REVIEW PROBE (s46830): a descendant that burned CPU and then went quiet must
/// not pin the session forever. While it burns, the backstop waits; after a
/// full quiet window it marks the idle worker.
#[test]
fn descendant_work_that_goes_quiet_is_backstopped() {
    let tmp = fresh_home("team-machine-finish-after-burn-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(
        &home,
        300_000,
        4_000,
        &[("TM_PROCESS_HYGIENE_TICK_MS", "1000")],
    );
    let parent_script = home.join("after-burn-parent.sh");
    write_exec(&parent_script, PARENT_WORKER);
    let (mut parent, parent_id) = spawn_agent(
        &home,
        "after-burn-parent",
        None,
        "pi",
        &["bash", parent_script.to_str().unwrap()],
        &[],
    );
    wait_for_send_ready(&home, &parent_id);
    let token_path = home.join("after-burn.token");
    let pid_path = home.join("after-burn.pid");
    let script = home.join("after-burn.sh");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\nprintf '%s' \"$TM_TOKEN\" > \"$TOKEN_OUT\"\nyes >/dev/null &\necho $! > '{}'\necho 'burning'\nsleep 8\nkill $(cat '{}')\necho 'quiet'\nwhile :; do sleep 1; done\n",
            pid_path.display(),
            pid_path.display()
        ),
    );
    let (mut child, child_id) = spawn_agent(
        &home,
        "after-burn-child",
        Some(&parent_id),
        "shell",
        &["sh", script.to_str().unwrap()],
        &[("TOKEN_OUT", token_path.to_str().unwrap())],
    );
    wait_for_token(&token_path);
    let burn_pid: i32 = fs::read_to_string(&pid_path)
        .expect("burn pid")
        .trim()
        .parse()
        .expect("numeric pid");

    // Mid-burn (past the 4s backstop window, before the kill at 8s): the busy
    // descendant must keep the worker open.
    std::thread::sleep(Duration::from_secs(5));
    let mid = session_record(&home, &child_id);
    let burn_cpu = Command::new("ps")
        .args(["-o", "pid=,time=,%cpu=", "-p", &burn_pid.to_string()])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default();
    let mid_finished = mid
        .get("finished_at_ms")
        .and_then(serde_json::Value::as_u64);
    // Once the burn ends, a full quiet window plus a sweep must finish it.
    let started = Instant::now();
    while session_record(&home, &child_id)
        .get("finished_at_ms")
        .and_then(serde_json::Value::as_u64)
        .is_none()
        && started.elapsed() < Duration::from_secs(60)
    {
        std::thread::sleep(Duration::from_secs(1));
    }
    let end = session_record(&home, &child_id);
    let end_finished = end
        .get("finished_at_ms")
        .and_then(serde_json::Value::as_u64);
    for process in [&mut child, &mut parent] {
        let _ = process.kill();
        let _ = process.wait();
    }
    assert!(
        mid_finished.is_none(),
        "worker marked finished while its yes child burned ({burn_cpu})"
    );
    assert!(
        end_finished.is_some(),
        "worker with a quiet descendant tree was never backstopped after the burn: {end}"
    );
}

/// REVIEW PROBE (s46830): a waiter armed with `tm wait --reply` on a child the
/// backstop marks must wake and return promptly (the watcher treats a finish
/// mark as terminal) instead of hanging to its deadline.
#[test]
fn wait_reply_wakes_on_backstop_finish() {
    let tmp = fresh_home("team-machine-finish-reply-wait-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(
        &home,
        300_000,
        4_000,
        &[("TM_PROCESS_HYGIENE_TICK_MS", "1000")],
    );
    let parent_token_path = home.join("reply-wait-parent.token");
    let parent_script = home.join("reply-wait-parent.sh");
    write_exec(&parent_script, PARENT_WORKER);
    let (mut parent, parent_id) = spawn_agent(
        &home,
        "reply-wait-parent",
        None,
        "pi",
        &["bash", parent_script.to_str().unwrap()],
        &[("TOKEN_OUT", parent_token_path.to_str().unwrap())],
    );
    let parent_token = wait_for_token(&parent_token_path);
    wait_for_send_ready(&home, &parent_id);
    let token_path = home.join("reply-wait-child.token");
    let child_script = home.join("reply-wait-child.sh");
    write_exec(&child_script, CHILD_WORKER);
    let (mut child, child_id) = spawn_agent(
        &home,
        "reply-wait-child",
        Some(&parent_id),
        "shell",
        &["sh", child_script.to_str().unwrap()],
        &[("TOKEN_OUT", token_path.to_str().unwrap())],
    );
    wait_for_token(&token_path);
    record_reply(&home, &child_id);
    let turns = isolated_tm_command(&home)
        .args(["show", "turns", &child_id, "--last", "1", "--json"])
        .output()
        .expect("read completed child turn");
    assert!(
        turns.status.success(),
        "{}",
        String::from_utf8_lossy(&turns.stderr)
    );
    let turns: serde_json::Value =
        serde_json::from_slice(&turns.stdout).expect("child turn projection");
    assert!(
        turns
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["ended_ms"].is_number()),
        "precondition: child reply turn is closed: {turns}"
    );

    // `tm wait --reply` arms a detached reply watcher and returns; the waiter
    // is woken by the job, not by polling it.
    let armed = isolated_tm_command(&home)
        .args(["wait", "--reply", &child_id, "--timeout", "90s"])
        .env("TM_SESSION", &parent_id)
        .env("TM_TOKEN", &parent_token)
        .output()
        .expect("tm wait --reply");
    assert!(
        armed.status.success(),
        "tm wait --reply failed: {}",
        String::from_utf8_lossy(&armed.stderr)
    );
    let armed_out = String::from_utf8_lossy(&armed.stdout).into_owned();
    let job_id = armed_out
        .split_whitespace()
        .find(|word| word.starts_with("w-"))
        .map(|word| word.trim_end_matches('.').to_string())
        .unwrap_or_else(|| panic!("no wait job id in: {armed_out}"));

    // The backstop marks the idle child; the watcher treats a finish mark as
    // terminal and exits. The job must leave `running` well before its 90s
    // deadline rather than hang on the child's silence.
    let started = Instant::now();
    let mut state = String::from("running");
    while started.elapsed() < Duration::from_secs(75) {
        let out = isolated_tm_command(&home)
            .args(["wait", &job_id, "--json"])
            .env("TM_SESSION", &parent_id)
            .env("TM_TOKEN", &parent_token)
            .output()
            .expect("tm wait --json");
        let json: serde_json::Value =
            serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null);
        state = json
            .get("state")
            .and_then(|value| value.as_str())
            .unwrap_or("running")
            .to_string();
        if state != "running" {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let full = isolated_tm_command(&home)
        .args(["wait", &job_id, "--full"])
        .env("TM_SESSION", &parent_id)
        .env("TM_TOKEN", &parent_token)
        .output()
        .expect("tm wait --full");
    let log = String::from_utf8_lossy(&full.stdout).into_owned();
    for process in [&mut child, &mut parent] {
        let _ = process.kill();
        let _ = process.wait();
    }
    assert_eq!(
        state, "finished",
        "reply watcher never woke for the backstop mark (job {job_id}, {started:?})"
    );
    assert!(
        log.contains("finished") || log.contains("ended"),
        "watcher output did not name the terminal state: {log}"
    );
}

/// A headless worker that finishes itself ends now instead of lingering
/// through the grace: one parent notice, then its socket is gone.
/// The daemon's grace is long on purpose — without the exit rule the socket
/// would still be live at the assertion deadline, which is the fail-before.
#[test]
fn self_finish_ends_headless_worker_immediately() {
    let tmp = fresh_home("team-machine-finish-exit-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(&home, 300_000, 3_600_000, &[]);

    let marker = "finish-exit-marker";
    let (mut parent_proc, parent_id, mut child_proc, child_id) =
        launch_tree(&home, "finish-exit-parent", "finish-exit-child");

    // an answered earlier app message must not veto an explicit self-finish.
    let record = session_record(&home, &child_id);
    let events = PathBuf::from(record["events_path"].as_str().expect("events path"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let human = serde_json::json!({
        "kind": "send", "ts_ms": now - 28 * 60 * 1000,
        "text": "anything left?", "enter": true,
        "message_id": "local:m1:1:1",
        "actor": {"kind": "principal", "actor_kind": "service",
                  "id": "daemon-client@mc-a", "machine_id": "mc-a"}
    });
    {
        use std::io::Write;
        let mut log = fs::OpenOptions::new().append(true).open(&events).unwrap();
        writeln!(log, "{human}").unwrap();
    }
    let sends = fs::read_to_string(&events).unwrap();
    assert!(
        sends
            .lines()
            .any(|line| serde_json::from_str::<serde_json::Value>(line)
                .is_ok_and(|row| row == human)),
        "the app-send precondition must land"
    );

    let finish = isolated_tm_command(&home)
        .args(["finish", "-m", marker])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, "finish-exit-child"))
        .output()
        .expect("tm finish");
    assert!(
        finish.status.success(),
        "{}",
        String::from_utf8_lossy(&finish.stderr)
    );
    let stdout = String::from_utf8_lossy(&finish.stdout);
    assert!(
        stdout.contains("ended") && stdout.contains("resumable"),
        "self-finish did not take the exit rule: {stdout}"
    );
    assert_eq!(
        session_record(&home, &child_id)["finish_grace_ms"],
        serde_json::Value::Number(0.into()),
        "eligible self-finish must record a zero grace"
    );
    assert_eq!(
        settle_deliveries(&home, &parent_id, marker),
        1,
        "parent notice count changed under the exit rule"
    );
    wait_for_socket_gone(&home, &child_id, Duration::from_secs(90));
    assert!(
        session_exited(&home, &child_id),
        "socket gone but the record never read exited"
    );
    let end = fs::read_to_string(&events)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|row| row["kind"] == "session_end")
        .expect("session end receipt");
    let exit_code = end["exit_code"].as_i64().expect("observed process exit");
    assert_eq!(session_record(&home, &child_id)["exit_code"], exit_code);
    let turns = isolated_tm_command(&home)
        .args(["show", "turns", &child_id])
        .output()
        .expect("show turns");
    assert!(turns.status.success(), "{turns:?}");
    let text = String::from_utf8_lossy(&turns.stdout);
    assert!(
        text.contains(&format!("stopped by session:{child_id}")),
        "{text}"
    );
    assert!(text.contains("self finish without grace"), "{text}");
    assert!(
        text.contains(&format!("process exit code {exit_code}")),
        "{text}"
    );
    assert!(text.contains(marker), "{text}");
    let _ = child_proc.kill();
    let _ = child_proc.wait();
    let _ = parent_proc.kill();
    let _ = parent_proc.wait();
}

/// Sweep close preserves dirty worktree state first: the WIP lands under
/// `refs/recovery/<id>` in the session's repo. Eligible self-finish ends the
/// leader immediately and never reaches that path, so this fixture keeps an
/// explicit short grace so the live record is still present when the sweep
/// calls finish_close_session. The daemon default is long on purpose: without
/// the explicit grace the socket would still be live at the wait deadline.
#[test]
fn self_finish_close_preserves_worktree_wip() {
    let tmp = fresh_home("team-machine-finish-wip-it-");
    let home = tmp.path().join("home");
    let _daemon = Daemon::spawn_with_finish_policy(&home, 300_000, 3_600_000, &[]);

    let work = home.join("work");
    fs::create_dir_all(&work).expect("work dir");
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.name", "fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&work)
            .args(args)
            .output()
            .expect("git fixture");
        assert!(output.status.success(), "{output:?}");
    }
    fs::write(work.join("notes.txt"), "committed\n").expect("seed file");
    for args in [
        vec!["add", "notes.txt"],
        vec!["-c", "commit.gpgsign=false", "commit", "-qm", "seed"],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&work)
            .args(args)
            .output()
            .expect("git fixture");
        assert!(output.status.success(), "{output:?}");
    }
    fs::write(work.join("notes.txt"), "committed\ndirty edit\n").expect("dirty file");

    let parent_script = home.join("finish-wip-parent.sh");
    write_exec(&parent_script, PARENT_WORKER);
    let parent_token_path = home.join("finish-wip-parent.token");
    let (mut parent_proc, parent_id) = spawn_agent(
        &home,
        "finish-wip-parent",
        None,
        "pi",
        &["bash", parent_script.to_str().unwrap()],
        &[(
            "TOKEN_OUT",
            parent_token_path.to_str().expect("parent token path"),
        )],
    );
    wait_for_send_ready(&home, &parent_id);
    wait_for_token(&parent_token_path);
    let child_script = home.join("finish-wip-child.sh");
    write_exec(&child_script, CHILD_WORKER);
    let child_token_path = home.join("finish-wip-child.token");
    let (mut child_proc, child_id) = spawn_agent_full(
        &home,
        "finish-wip-child",
        Some(&parent_id),
        "shell",
        &["sh", child_script.to_str().unwrap()],
        &[("TOKEN_OUT", child_token_path.to_str().expect("token path"))],
        "global:finish-reap",
        &work,
    );
    wait_for_token(&child_token_path);

    let finish = isolated_tm_command(&home)
        .args(["finish", "-m", "wip-marker", "--grace", "2s"])
        .env("TM_SESSION", &child_id)
        .env("TM_TOKEN", child_token(&home, "finish-wip-child"))
        .output()
        .expect("tm finish");
    assert!(
        finish.status.success(),
        "{}",
        String::from_utf8_lossy(&finish.stderr)
    );
    let stdout = String::from_utf8_lossy(&finish.stdout);
    assert!(
        stdout.contains("closes in"),
        "WIP fixture must keep the leader live for the sweep close: {stdout}"
    );
    let recovery = format!("refs/recovery/{child_id}:notes.txt");
    let started = Instant::now();
    let show = loop {
        let show = std::process::Command::new("git")
            .arg("-C")
            .arg(&work)
            .args(["show", &recovery])
            .output()
            .expect("read recovery snapshot");
        if show.status.success() {
            break show;
        }
        assert!(
            started.elapsed() < Duration::from_secs(90),
            "no recovery snapshot for {child_id}: {}",
            String::from_utf8_lossy(&show.stderr)
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(
        String::from_utf8_lossy(&show.stdout).contains("dirty edit"),
        "recovery snapshot missed the dirty edit"
    );
    let _ = child_proc.kill();
    let _ = child_proc.wait();
    let _ = parent_proc.kill();
    let _ = parent_proc.wait();
}
