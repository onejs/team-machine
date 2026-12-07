//! Ordinary `tm stop` must not silently abandon a lead's live work
//! (t-mvf65550-fnq0): an agent stopping a session that owns open tasks or
//! live children is refused unless it names a live `--successor` to inherit
//! them or passes `--orphan-ok`. A person stopping deliberately is never
//! refused.
//!
//! Everything here runs against an isolated home with its own daemon, using
//! real sessions: agent-actor stops run nested (`tm run --wait -- tm stop …`)
//! so they carry genuine agent credentials, and person-actor stops run from
//! the test shell.

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn sandbox(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = PathBuf::from(format!(
        "/tmp/ab-stop-guard-{tag}-{}-{nanos:x}",
        std::process::id()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

/// Permission sets every session in the fixture launches under, plus the
/// local CLI principal that lets the test shell drive spawn and stop.
fn install_permissions(home: &Path) {
    fs::create_dir_all(home.join("config/permissions")).expect("permission directory");
    fs::create_dir_all(home.join("config/principals")).expect("principal directory");
    fs::write(
        home.join("config/permissions/launcher.yaml"),
        "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n  - action: session.control\n    scope: network\n  - action: session.send\n    scope: network\n  - action: session.stop\n    scope: network\n  - action: fleet.observe\n    scope: network\n  - action: task.read\n    scope: network\n  - action: task.write\n    scope: network\n",
    )
    .expect("launcher permission set");
    fs::write(
        home.join("config/principals/local.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
    )
    .expect("local CLI principal");
}

fn isolated_tm_command(home: &Path) -> Command {
    let fixture_exe = home.join("bin/tm");
    if !fixture_exe.exists() {
        support::install_fixture_executables(&tm_exe(), home);
    }
    let mut command = Command::new(fixture_exe);
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"));
    // the test's own launch context must not leak into the fixture (this only
    // bites when the suite itself runs inside a wrapped session).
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
        "TM_SESSION_WORKFLOW",
        "TM_COMPACT_AT_OVERRIDE",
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

struct Daemon(Child);

impl Daemon {
    fn spawn(home: &Path) -> Self {
        let diagnostic_path = home.join("test-daemon.log");
        let diagnostic = fs::File::create(&diagnostic_path).expect("daemon diagnostic file");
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
            .stdout(
                diagnostic
                    .try_clone()
                    .expect("clone daemon diagnostic file"),
            )
            .stderr(diagnostic);
        let mut daemon = Self(command.spawn().expect("start isolated daemon"));
        let mut last_progress = Instant::now();
        let mut last_step = None;
        while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
            .unwrap()
            .exists()
        {
            assert!(
                daemon
                    .0
                    .try_wait()
                    .expect("inspect isolated daemon")
                    .is_none(),
                "isolated daemon exited before readiness: {}",
                fs::read_to_string(&diagnostic_path).unwrap_or_default()
            );
            if let Ok(bytes) = fs::read(
                tm_machine::paths::daemon_runtime_path_at(&home, "startup.progress").unwrap(),
            ) && let Ok(progress) = serde_json::from_slice::<Value>(&bytes)
                && let Some(step) = progress["step"].as_u64()
                && last_step.is_none_or(|previous| step > previous)
            {
                last_step = Some(step);
                last_progress = Instant::now();
            }
            if last_progress.elapsed() >= Duration::from_secs(10) {
                panic!(
                    "isolated daemon stopped making readiness progress: {}",
                    fs::read_to_string(&diagnostic_path).unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon_support::install_daemon_client_authority(home);
        daemon
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_tm(home: &Path, args: &[&str]) -> Output {
    isolated_tm_command(home)
        .args(args)
        .output()
        .expect("run fixture tm")
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Spawn a long-lived inline worker; returns its session id.
fn spawn_worker(home: &Path, parent: Option<&str>) -> String {
    let mut args = vec![
        "run",
        "--quiet",
        "--no-summarizer",
        "--permissions",
        "global:launcher",
        "--inline-mode",
        "terminal",
        "--inline-capture-provider-raw",
        "false",
        "--cwd",
    ];
    let cwd = home.to_string_lossy().to_string();
    args.push(&cwd);
    let mut owned;
    if let Some(parent) = parent {
        owned = vec!["--parent-id", parent];
        args.append(&mut owned);
    }
    args.extend(["--", "/bin/sleep", "180"]);
    let output = agent_command(home, &args);
    assert!(
        output.status.success(),
        "spawn worker (parent {parent:?}): {}",
        combined(&output)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .expect("spawned worker id")
        .trim()
        .to_string()
}

/// Run `tm stop …` as an agent session: the nested `tm run --wait` carries
/// genuine agent credentials, the shape that orphaned the leads.
fn agent_stop(home: &Path, args: &[&str]) -> Output {
    let mut stop = vec!["stop"];
    stop.extend_from_slice(args);
    agent_command(home, &stop)
}

fn agent_command(home: &Path, args: &[&str]) -> Output {
    let tm = home.join("bin/tm").to_string_lossy().to_string();
    let cwd = home.to_string_lossy().to_string();
    let mut full = vec![
        "run",
        "--wait",
        "--wait-timeout",
        "90s",
        "--quiet",
        "--no-summarizer",
        "--permissions",
        "global:launcher",
        "--inline-mode",
        "terminal",
        "--inline-capture-provider-raw",
        "false",
        "--cwd",
        cwd.as_str(),
        "--",
        tm.as_str(),
    ];
    full.extend(args.iter().copied());
    run_tm(home, &full)
}

fn create_global_task(home: &Path, title: &str) -> String {
    let output = run_tm(home, &["task", "create", "--global", title, "--json"]);
    assert!(
        output.status.success(),
        "create task: {}",
        combined(&output)
    );
    let value: Value = serde_json::from_slice(&output.stdout).expect("task json");
    value["id"].as_str().expect("task id").to_string()
}

fn claim_task_for(home: &Path, task: &str, session: &str) {
    let output = run_tm(
        home,
        &["task", "update", task, "--claim", "--session", session],
    );
    assert!(
        output.status.success(),
        "claim {task} for {session}: {}",
        combined(&output)
    );
}

fn task_holder(home: &Path, task: &str) -> Option<String> {
    let output = run_tm(home, &["task", "show", task, "--json"]);
    assert!(
        output.status.success(),
        "show {task}: {}",
        combined(&output)
    );
    let value: Value = serde_json::from_slice(&output.stdout).expect("task json");
    value["claimed_by"].as_str().map(str::to_string)
}

fn list_rows(home: &Path) -> Vec<Value> {
    let output = run_tm(home, &["list", "--json"]);
    assert!(output.status.success(), "list: {}", combined(&output));
    serde_json::from_slice(&output.stdout).expect("list json")
}

fn assert_live(home: &Path, id: &str) {
    let rows = list_rows(home);
    assert!(
        rows.iter()
            .any(|row| row["id"].as_str() == Some(id) && row["live"].as_bool().unwrap_or(false)),
        "{id} must still be live: {}",
        serde_json::to_string(&rows).unwrap_or_default()
    );
}

fn session_parent(home: &Path, id: &str) -> Option<String> {
    list_rows(home)
        .into_iter()
        .find(|row| row["id"].as_str() == Some(id))
        .and_then(|row| row["parent_id"].as_str().map(str::to_string))
}

/// A stopped session converges to answering a person stop with "already
/// stopped". The wrapper can still be mid-teardown when the first check
/// lands (its cleanup owns the session identity briefly), so await the
/// converged answer with a deadline instead of asserting one probe.
fn assert_stopped(home: &Path, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let output = run_tm(home, &["stop", id]);
        let text = combined(&output);
        assert!(
            output.status.success(),
            "stop probe of {id} must succeed: {text}"
        );
        if text.contains("already stopped") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{id} never converged to stopped (last probe: {text})"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// An agent stopping a lead that owns open tasks and live children is
/// refused; the refusal changes nothing. A worker with neither stops fine
/// (negative control), and a person stopping the same lead proceeds.
#[test]
fn agent_stop_refuses_orphaning_lead_but_allows_clean_and_person_stops() {
    let home = sandbox("refuse");
    install_permissions(&home);
    let _daemon = Daemon::spawn(&home);

    let parent = spawn_worker(&home, None);
    let child = spawn_worker(&home, Some(&parent));
    let clean = spawn_worker(&home, None);
    let owned = create_global_task(&home, "lead work");
    claim_task_for(&home, &owned, &parent);
    let child_owned = create_global_task(&home, "child work");
    claim_task_for(&home, &child_owned, &child);

    // the incident shape: an agent stops a lead with open tasks and a live
    // child. refused, naming the work, both escape hatches, and the gapless
    // way to move a lead.
    let refused = agent_stop(&home, &[&parent]);
    let text = combined(&refused);
    assert!(
        !refused.status.success(),
        "agent stop of a task-owning parent must refuse: {text}"
    );
    for token in [
        "refusing to stop",
        parent.as_str(),
        owned.as_str(),
        child_owned.as_str(),
        child.as_str(),
        "--successor",
        "--orphan-ok",
    ] {
        assert!(text.contains(token), "refusal must name {token}: {text}");
    }
    // refusal changes nothing: holders keep their claims, everyone lives.
    assert_eq!(task_holder(&home, &owned).as_deref(), Some(parent.as_str()));
    assert_eq!(
        task_holder(&home, &child_owned).as_deref(),
        Some(child.as_str())
    );
    assert_live(&home, &parent);
    assert_live(&home, &child);

    // negative control: the same agent stops a worker with no tasks and no
    // children exactly as before.
    let output = agent_stop(&home, &[&clean]);
    assert!(
        output.status.success(),
        "agent stop of a clean worker must proceed: {}",
        combined(&output)
    );
    assert_stopped(&home, &clean);

    // a person stopping the same lead deliberately is never refused.
    let output = run_tm(&home, &["stop", &parent]);
    assert!(
        output.status.success(),
        "person stop must proceed: {}",
        combined(&output)
    );
    assert_stopped(&home, &parent);
    assert_stopped(&home, &child);
}

/// `--successor` moves the stopped session's open claims and live children
/// to a live session before stopping; the moved children keep their own
/// claims. `--orphan-ok` stops anyway.
#[test]
fn agent_stop_successor_moves_tasks_and_children() {
    let home = sandbox("successor");
    install_permissions(&home);
    let _daemon = Daemon::spawn(&home);

    let parent = spawn_worker(&home, None);
    let child = spawn_worker(&home, Some(&parent));
    let successor = spawn_worker(&home, None);
    let loner = spawn_worker(&home, None);
    let heir = spawn_worker(&home, None);
    let owned = create_global_task(&home, "lead work");
    claim_task_for(&home, &owned, &parent);
    let child_owned = create_global_task(&home, "child work");
    claim_task_for(&home, &child_owned, &child);
    let lone_owned = create_global_task(&home, "lone work");
    claim_task_for(&home, &lone_owned, &loner);

    // the lead's claim moves to the successor and its child is adopted; the
    // adopted child keeps its own claim because it survives.
    let output = agent_stop(&home, &["--successor", &successor, &parent]);
    let text = combined(&output);
    assert!(
        output.status.success(),
        "--successor stop must proceed: {text}"
    );
    assert!(
        text.contains("to successor"),
        "transfer must be reported: {text}"
    );
    assert_eq!(
        task_holder(&home, &owned).as_deref(),
        Some(successor.as_str())
    );
    assert_eq!(
        task_holder(&home, &child_owned).as_deref(),
        Some(child.as_str()),
        "the adopted child keeps its own claim"
    );
    assert_eq!(
        session_parent(&home, &child).as_deref(),
        Some(successor.as_str())
    );
    assert_live(&home, &child);
    assert_stopped(&home, &parent);

    // a childless task owner transfers claims alone.
    let output = agent_stop(&home, &["--successor", &heir, &loner]);
    assert!(
        output.status.success(),
        "claims-only --successor stop must proceed: {}",
        combined(&output)
    );
    assert_eq!(
        task_holder(&home, &lone_owned).as_deref(),
        Some(heir.as_str())
    );
    assert_stopped(&home, &loner);

    // explicit orphan intent stops anyway.
    let output = agent_stop(&home, &["--orphan-ok", &child]);
    assert!(
        output.status.success(),
        "--orphan-ok stop must proceed: {}",
        combined(&output)
    );
    assert_stopped(&home, &child);

    // cleanup: deliberate person stops, never refused.
    for id in [&successor, &heir] {
        let output = run_tm(&home, &["stop", id]);
        assert!(
            output.status.success(),
            "cleanup stop of {id}: {}",
            combined(&output)
        );
    }
}
