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

fn isolated_tm_command(home: &Path) -> Command {
    isolated_tm_command_with_binary(home, &home.join("bin/tm"))
}

fn isolated_tm_command_with_binary(home: &Path, binary: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("TM_TMP_DIR", home.join("tmp-builds"))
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
    command
}

struct Daemon(Child);

impl Daemon {
    fn spawn(home: &Path) -> Self {
        support::install_fixture_executables(&tm_exe(), home);
        support::install_local_spawn_authority(home, "stop-session");
        fs::write(
            home.join("config/permissions/launcher.yaml"),
            "schema: 1\ngrants:\n  - action: fleet.observe\n    scope: network\n  - action: session.content.read\n    scope: network\n  - action: session.spawn\n    scope: network\n  - action: session.stop\n    scope: network\n  - action: session.interrupt\n    scope: network\n",
        )
        .expect("stop integration launcher permissions");
        let child = isolated_tm_command(home)
            .args([
                "daemon",
                "serve",
                "--isolated",
                "--bind",
                "127.0.0.1",
                "--port",
                "0",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start isolated daemon");
        let started = Instant::now();
        while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
            .unwrap()
            .exists()
        {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "isolated daemon never became ready"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon_support::install_daemon_client_authority(home);
        Self(child)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_agent(home: &Path, slug: &str, parent_id: Option<&str>) -> Child {
    // the fixture ignores HUP and INT so only an explicit stop (TERM) or a
    // direct kill ends it, and prints `ready` once its handlers are installed:
    // an interrupt's Ctrl-C byte landing during interpreter startup (before
    // the handlers exist) kills with the default disposition instead, which
    // raced the stop below against the wrapper's teardown and made it report
    // "already stopped" instead of stopping.
    start_agent_cmd(
        home,
        slug,
        parent_id,
        &[
            "python3",
            "-c",
            "import signal,time; signal.signal(signal.SIGHUP, signal.SIG_IGN); signal.signal(signal.SIGINT, signal.SIG_IGN); print('ready', flush=True); time.sleep(60)",
        ],
    )
}

fn wait_for_child_ready(home: &Path, id: &str) {
    // the child prints `ready` after installing its signal handlers; wait for
    // it in the PTY log (bounded by silence) so an interrupt cannot land
    // during interpreter startup and kill the fixture before the test drives
    // it.
    let mut last_len = 0;
    let mut last_progress = Instant::now();
    let silence_limit = Duration::from_secs(10);
    loop {
        let record = find_record(home, id);
        if let Some(log) = record["pty_log_path"].as_str()
            && let Ok(text) = fs::read_to_string(log)
        {
            if text.len() > last_len {
                last_len = text.len();
                last_progress = Instant::now();
            }
            if text.contains("ready") {
                return;
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "child of {id} never printed ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn start_agent_cmd(home: &Path, slug: &str, parent_id: Option<&str>, cmd: &[&str]) -> Child {
    start_agent_cmd_with_binary(home, slug, parent_id, cmd, &home.join("bin/tm"))
}

fn start_agent_cmd_with_binary(
    home: &Path,
    slug: &str,
    parent_id: Option<&str>,
    cmd: &[&str],
    binary: &Path,
) -> Child {
    let mut command = isolated_tm_command_with_binary(home, binary);
    command.args([
        "_session",
        "--cwd",
        home.to_str().unwrap(),
        "--config-cwd",
        home.to_str().unwrap(),
        "--harness",
        "other",
        "--permissions",
        "global:stop-session",
        "--no-summarizer",
        "--slug",
        slug,
    ]);
    if let Some(parent_id) = parent_id {
        command.args(["--parent-id", parent_id]);
    }
    // exec through sh: a bare `python3` is an unknown harness, which the login
    // home's runner.blocked_models policy refuses; exec keeps the same pid.
    command
        .arg("--")
        .args(["/bin/sh", "-c", "exec \"$0\" \"$@\""])
        .args(cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            fs::File::create(home.join(format!("{slug}.launch.log"))).expect("wrapper launch log"),
        ))
        .spawn()
        .expect("start wrapped agent")
}

fn find_record(home: &Path, id: &str) -> Value {
    // live records sit flat in sessions/; finalize archives them to
    // scopes/<scope>/sessions/, so look in both.
    let live = home.join("sessions").join(format!("{id}.json"));
    if let Ok(body) = fs::read(&live) {
        return serde_json::from_slice(&body).expect("parse session record");
    }
    if let Ok(scopes) = fs::read_dir(home.join("scopes")) {
        for scope in scopes.flatten() {
            let archived = scope.path().join("sessions").join(format!("{id}.json"));
            if let Ok(body) = fs::read(&archived) {
                return serde_json::from_slice(&body).expect("parse archived record");
            }
        }
    }
    panic!("session record {id} found neither live nor archived");
}

fn session_events(home: &Path, id: &str) -> Vec<Value> {
    let record = find_record(home, id);
    let events_path = record["events_path"].as_str().expect("events path");
    fs::read_to_string(events_path)
        .expect("read events log")
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn show_record(home: &Path, target: &str) -> Value {
    let output = isolated_tm_command(home)
        .args(["show", "record", target])
        .output()
        .expect("run show record");
    assert!(
        output.status.success(),
        "show record {target}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("parse show record")
}

fn wait_for_condition(timeout: Duration, what: &str, mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn session_build_dir(home: &Path, name: &str) -> PathBuf {
    let path = home.join("tmp-builds").join(name);
    fs::create_dir_all(&path).expect("create isolated session build dir");
    fs::copy("/bin/sh", path.join("compiled-output")).expect("copy compiled build artifact");
    path
}

fn wait_for_live_record(home: &Path, id: &str) -> Value {
    // poll `show record` until the session reads live: one probe can miss
    // under load and self-heal on the next read (past the 250ms liveness
    // cache), while a session that really ended never converges.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let view = show_record(home, id);
        if view["live"] == true {
            return view;
        }
        assert!(
            Instant::now() < deadline,
            "session {id} never read live: {view}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "macos")]
fn wait_for_exited(home: &Path, id: &str) {
    // the live record file is removed at finalize, so poll `show record`
    // (which resolves archived records) until the session reads as exited.
    wait_for_condition(Duration::from_secs(15), &format!("{id} to exit"), || {
        show_record(home, id)["live"] == false
    });
}

fn wait_for_record(home: &Path, slug: &str) -> String {
    let mut last_progress = Instant::now();
    let mut last_count = 0;
    let silence_limit = Duration::from_secs(10);
    loop {
        if let Ok(entries) = fs::read_dir(home.join("sessions")) {
            let entries: Vec<_> = entries.flatten().collect();
            if entries.len() > last_count {
                last_count = entries.len();
                last_progress = Instant::now();
            }
            for entry in entries {
                if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                    continue;
                }
                let value: Value = serde_json::from_slice(
                    &fs::read(entry.path()).expect("read live session record"),
                )
                .expect("parse live session record");
                if value["slug"] == slug {
                    return value["id"].as_str().expect("session id").to_string();
                }
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "session record never appeared for {slug}: {}",
            fs::read_to_string(home.join(format!("{slug}.launch.log"))).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop(home: &Path, target: &str) -> (Duration, Output) {
    let started = Instant::now();
    let output = isolated_tm_command(home)
        .args(["stop", target])
        .output()
        .expect("run stop");
    (started.elapsed(), output)
}

fn assert_prompt_stop(home: &Path, target: &str, expected_id: &str) {
    let (elapsed, output) = stop(home, target);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(&format!("stopped {expected_id}")),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "stop of {target} took {elapsed:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn stop_terminates_an_idle_shell_owned_by_an_aliased_wrapper() {
    let sandbox = tempfile::Builder::new()
        .prefix("stop-alias-")
        .tempdir_in("/tmp")
        .unwrap();
    let home = sandbox.path();
    let _daemon = Daemon::spawn(home);
    let alias = home.join("bin/tm-agent");
    let mut agent = start_agent_cmd_with_binary(
        home,
        "aliased-idle-shell",
        None,
        &[
            "/usr/bin/env",
            "-u",
            "TM_SESSION",
            "-u",
            "TM_MACHINE_ID",
            "/bin/zsh",
            "-f",
            "-i",
            "-c",
            "print ready; read -r",
        ],
        &alias,
    );
    let id = wait_for_record(home, "aliased-idle-shell");
    wait_for_child_ready(home, &id);
    let record = wait_for_live_record(home, &id);
    let leader = record["pid"].as_u64().unwrap() as i32;
    assert_eq!(record["wrapper_pid"].as_u64(), Some(agent.id() as u64));
    let (_, output) = stop(home, &id);
    if !output.status.success() {
        // only the fixture's still-owned leader is cleaned up on the red path.
        if agent.try_wait().unwrap().is_none() {
            unsafe {
                libc::kill(leader, libc::SIGKILL);
            }
        }
        let _ = agent.kill();
        let _ = agent.wait();
    }
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_exited(home, &id);
    agent.wait().expect("reap aliased shell wrapper");
    let (_, second) = stop(home, &id);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
}

#[test]
fn stop_cancels_wait_and_scheduled_wake_for_target() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create team-machine home");
    let _daemon = Daemon::spawn(&home);
    let mut agent = start_agent(&home, "stop-waits", None);
    let id = wait_for_record(&home, "stop-waits");
    wait_for_child_ready(&home, &id);

    let arm = |args: &[&str]| -> Value {
        let output = isolated_tm_command(&home)
            .args(args)
            .output()
            .expect("arm wait");
        assert!(
            output.status.success(),
            "arming {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("wait JSON")
    };
    let wait = arm(&["wait", "--exec", "sleep 120", "--session", &id, "--json"]);
    let wake = arm(&[
        "session", "wake", &id, "--in", "2m", "-m", "later", "--json",
    ]);
    let (_, stopped) = stop(&home, &id);
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    for job in [&wait, &wake] {
        let job_id = job["id"].as_str().expect("wait id");
        let result = isolated_tm_command(&home)
            .args(["wait", job_id, "--json"])
            .output()
            .expect("read wait");
        let row: Value = serde_json::from_slice(&result.stdout).expect("wait status");
        assert_eq!(row["state"], "cancelled", "targeted job {job_id}: {row}");
        assert!(
            String::from_utf8_lossy(&stopped.stdout).contains(job_id),
            "stop did not report {job_id}: {}",
            String::from_utf8_lossy(&stopped.stdout)
        );
    }
    agent.wait().expect("reap agent");
}

#[test]
fn exact_slug_and_id_stops_return_promptly_and_are_idempotent() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create team-machine home");
    let _daemon = Daemon::spawn(&home);

    let slug = "stop-integration-slug";
    let mut slug_agent = start_agent(&home, slug, None);
    let slug_id = wait_for_record(&home, slug);
    let cleanup_log = PathBuf::from(
        find_record(&home, &slug_id)["events_path"]
            .as_str()
            .expect("events path"),
    )
    .with_extension("cleanup.log");
    let tmp_name = format!("generated-{slug_id}");
    let tmp_dir = session_build_dir(&home, &tmp_name);
    assert_prompt_stop(&home, slug, &slug_id);
    wait_for_condition(Duration::from_secs(15), "stop resource cleanup", || {
        !tmp_dir.exists()
            && fs::read_to_string(&cleanup_log)
                .is_ok_and(|log| log.contains(&format!("removed temp build dir /tmp/{tmp_name}")))
    });
    slug_agent.wait().expect("reap slug agent wrapper");
    let stale_name = format!("generated-{slug_id}-late");
    let stale_dir = session_build_dir(&home, &stale_name);
    let stale_cleanup = isolated_tm_command(&home)
        .args(["_cleanup-session", &slug_id])
        .output()
        .expect("run detached cleanup entrypoint");
    assert!(
        stale_cleanup.status.success(),
        "{}",
        String::from_utf8_lossy(&stale_cleanup.stderr)
    );
    assert!(!stale_dir.exists(), "late build dir should be removed");
    assert!(
        fs::read_to_string(&cleanup_log)
            .expect("cleanup log")
            .contains(&format!("removed temp build dir /tmp/{stale_name}")),
        "late cleanup should be logged"
    );
    // re-stopping an exited session stays idempotent: it succeeds promptly
    // reporting the session already stopped instead of killing again.
    let (elapsed, output) = stop(&home, slug);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains(&format!("session {slug_id} is already stopped")),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "re-stop of {slug} took {elapsed:?}"
    );

    let id_slug = "stop-integration-id";
    let mut id_agent = start_agent(&home, id_slug, None);
    let id = wait_for_record(&home, id_slug);
    assert_prompt_stop(&home, &id, &id);
    id_agent.wait().expect("reap id agent wrapper");
}

#[test]
fn stop_after_leader_death_returns_promptly_and_cleans_up() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create team-machine home");
    let _daemon = Daemon::spawn(&home);

    let mut agent = start_agent(&home, "stop-dead-leader-slug", None);
    let id = wait_for_record(&home, "stop-dead-leader-slug");
    let cleanup_log = PathBuf::from(
        find_record(&home, &id)["events_path"]
            .as_str()
            .expect("events path"),
    )
    .with_extension("cleanup.log");
    let tmp_name = format!("generated-{id}");
    let tmp_dir = session_build_dir(&home, &tmp_name);

    // the detached entrypoint refuses a record that still reads live, so a
    // hand invocation cannot strip a running session's resources.
    let live_cleanup = isolated_tm_command(&home)
        .args(["_cleanup-session", &id])
        .output()
        .expect("run detached cleanup entrypoint on live record");
    assert!(
        !live_cleanup.status.success(),
        "live cleanup should be refused"
    );
    assert!(
        String::from_utf8_lossy(&live_cleanup.stderr).contains("still reads live"),
        "{}",
        String::from_utf8_lossy(&live_cleanup.stderr)
    );
    assert!(tmp_dir.exists(), "live resources must survive refusal");

    // kill the leader directly instead of via tm: the wrapper is left
    // mid-teardown with no owned processes, so `stop` must take the wrapper
    // leg and still return promptly, handing cleanup to the detached path.
    let leader_pid = find_record(&home, &id)["pid"]
        .as_u64()
        .expect("leader pid")
        .to_string();
    let kill = std::process::Command::new("kill")
        .args(["-TERM", &leader_pid])
        .output()
        .expect("signal leader");
    assert!(kill.status.success(), "kill leader");
    wait_for_condition(Duration::from_secs(5), "leader death", || {
        std::process::Command::new("kill")
            .args(["-0", &leader_pid])
            .output()
            .is_ok_and(|output| !output.status.success())
    });

    assert_prompt_stop(&home, &id, &id);
    wait_for_condition(Duration::from_secs(15), "stop resource cleanup", || {
        !tmp_dir.exists()
            && fs::read_to_string(&cleanup_log)
                .is_ok_and(|log| log.contains(&format!("removed temp build dir /tmp/{tmp_name}")))
    });
    agent.wait().expect("reap agent wrapper");
}

#[test]
fn stop_cascades_over_a_transitive_parent_cycle_at_process_level() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create team-machine home");
    let _daemon = Daemon::spawn(&home);

    let mut root = start_agent(&home, "stop-tree-root", None);
    let root_id = wait_for_record(&home, "stop-tree-root");
    let mut child = start_agent(&home, "stop-tree-child", Some(&root_id));
    let child_id = wait_for_record(&home, "stop-tree-child");
    let mut grandchild = start_agent(&home, "stop-tree-grandchild", Some(&child_id));
    let grandchild_id = wait_for_record(&home, "stop-tree-grandchild");

    // Close the graph into root -> child -> grandchild -> root. Real spawn
    // records should never do this, but durable records can be repaired or
    // corrupted independently. Stop must still terminate the full reachable
    // process set once each and return promptly.
    let root_path = home.join("sessions").join(format!("{root_id}.json"));
    let mut root_record: Value =
        serde_json::from_slice(&fs::read(&root_path).expect("read root record"))
            .expect("parse root record");
    root_record["parent_id"] = Value::String(grandchild_id.clone());
    fs::write(
        &root_path,
        serde_json::to_vec_pretty(&root_record).expect("serialize cyclic root record"),
    )
    .expect("write cyclic root record");

    let (elapsed, output) = stop(&home, &root_id);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for id in [&root_id, &child_id, &grandchild_id] {
        assert!(stdout.contains(&format!("stopped {id}")), "{stdout}");
    }
    assert!(stdout.contains("stopped 3 agent(s)"), "{stdout}");
    assert!(
        elapsed < Duration::from_secs(2),
        "cyclic transitive stop took {elapsed:?}"
    );

    root.wait().expect("reap root wrapper");
    child.wait().expect("reap child wrapper");
    grandchild.wait().expect("reap grandchild wrapper");
}

#[test]
fn interrupt_records_receipt_visible_on_the_live_record() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create team-machine home");
    let _daemon = Daemon::spawn(&home);

    let mut agent = start_agent(&home, "interrupt-receipt-slug", None);
    let id = wait_for_record(&home, "interrupt-receipt-slug");
    // gate on the child's readiness (handlers installed) before injecting
    // the interrupt's Ctrl-C byte; see `start_agent`.
    wait_for_child_ready(&home, &id);

    let output = isolated_tm_command(&home)
        .args(["session", "interrupt", &id])
        .output()
        .expect("run interrupt");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    wait_for_condition(Duration::from_secs(5), "interrupt receipt", || {
        session_events(&home, &id)
            .iter()
            .any(|event| event["kind"] == "action" && event["action"] == "interrupt")
    });
    let events = session_events(&home, &id);
    let interrupt = events
        .iter()
        .find(|event| event["kind"] == "action" && event["action"] == "interrupt")
        .expect("interrupt receipt");
    assert_eq!(interrupt["actor"]["kind"], "principal");
    assert_eq!(interrupt["cause"]["reason"], "cli interrupt");

    // the session stays live, so the receipt surfaces as last_interrupt. a
    // control-socket probe can miss once under load, so wait for the live
    // view instead of asserting a single read; a session that really died
    // never converges and still fails, as does the stop below.
    let view = wait_for_live_record(&home, &id);
    assert_eq!(view["live"], true);
    assert!(view.get("termination").is_none());
    assert_eq!(view["last_interrupt"]["action"], "interrupt");
    assert_eq!(view["last_interrupt"]["cause"]["reason"], "cli interrupt");

    assert_prompt_stop(&home, &id, &id);
    agent.wait().expect("reap agent wrapper");
}
