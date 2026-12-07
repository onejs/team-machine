use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

/// The worker these tests launch and relaunch. Respawn rebuilds a session from
/// its runner, so the runner definition and the original launch have to name
/// the same command for `command` to survive the round trip.
const WORKER_SCRIPT: &str = "import os,signal,time; signal.signal(signal.SIGHUP, signal.SIG_IGN); print('TM_TEST_LAUNCH_CONTEXT=' + os.environ.get('TM_TEST_LAUNCH_CONTEXT', 'missing'), flush=True); time.sleep(60)";
// exec through sh: a bare `python3` is an unknown harness, which the login
// home's runner.blocked_models policy refuses. the runner and the original
// launch share this argv so a respawn replays exactly what was recorded.
const WORKER_ARGV: [&str; 6] = [
    "/bin/sh",
    "-c",
    "exec \"$0\" \"$@\"",
    "python3",
    "-c",
    WORKER_SCRIPT,
];

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

/// Give the isolated home the permission set these sessions launch under, plus
/// the local CLI principal that lets this test drive spawn and respawn. There
/// are no built-in permission sets, so an unseeded home cannot launch anything.
fn install_respawn_permissions(home: &Path) {
    install_respawn_config(home);
    support::install_fixture_contract(&tm_exe(), home);
    fs::copy(
        home.join(".claude/CLAUDE.md"),
        home.join("recorded-claude-home/CLAUDE.md"),
    )
    .expect("fixture contract for the recorded account");
}

fn install_respawn_config(home: &Path) {
    fs::create_dir_all(home.join("config/permissions")).expect("permission directory");
    fs::create_dir_all(home.join("config/principals")).expect("principal directory");
    fs::write(
        home.join("config/permissions/respawn.yaml"),
        "schema: 1\ngrants: []\n",
    )
    .expect("session permission set");
    fs::write(
        home.join("config/permissions/launcher.yaml"),
        "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n  - action: session.control\n    scope: network\n  - action: session.send\n    scope: network\n  - action: session.stop\n    scope: network\n  - action: fleet.observe\n    scope: network\n",
    )
    .expect("launcher permission set");
    fs::write(
        home.join("config/principals/local.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
    )
    .expect("local CLI principal");
    // respawn relaunches a session from its canonical binding, so the original
    // has to carry one. every agent must name a runner, and the tests drive an
    // explicit inline command through it.
    fs::create_dir_all(home.join("config/runners")).expect("runner directory");
    // account_provider is what makes the runner support account routing, which
    // respawn checks because these sessions record a launch account. only a
    // provider adapter may declare one, so this is `claude` rather than `shell`
    // even though the launched command is the test's python.
    write_runner(
        home,
        "respawn-shell",
        "claude",
        &WORKER_ARGV,
        Some("claude"),
    );
    // a `--resume` respawn rebuilds the harness-native command, so the adapter
    // that resumes a record has to match the harness that recorded it. the
    // pi-harness test points its record at this runner for that reason.
    write_runner(home, "respawn-pi", "pi", &["pi"], None);
    // native resume fixtures replace these commands with absolute fake paths
    // before launch; login tools must never select a real provider executable.
    write_runner(home, "respawn-muse", "muse", &["muse"], None);
    write_runner(
        home,
        "respawn-claude",
        "claude",
        &["claude"],
        Some("claude"),
    );
    fs::create_dir_all(home.join("config/profiles/respawn")).expect("agent directory");
    fs::write(
        home.join("config/profiles/respawn/profile.md"),
        // every runner is exposed because an agent may only relaunch through a
        // runner it declares, and each harness resume test records its own one.
        "---\nschema: 1\npermissions: global:respawn\nrunners:\n  - respawn-shell\n  - respawn-pi\n  - respawn-muse\n  - respawn-claude\nsummarizer: false\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: project\n  restart: never\n  auto_reap: true\n  project_activity: true\nworkspace:\n  kind: project\npresentation:\n  label: Respawn\n---\n\nRespawn integration fixture.\n",
    )
    .expect("respawn agent definition");
    fs::create_dir_all(home.join("recorded-claude-home")).expect("create recorded account home");
    // the recorded launch account has to resolve on relaunch, so the provider
    // the runner names carries the `oss` account these sessions record.
    fs::write(
        home.join("config/engine.yaml"),
        format!(
            "schema: 1\naccounts:\n  providers:\n    claude:\n      accounts:\n        oss:\n          home: {}\n",
            home.join("recorded-claude-home").display()
        ),
    )
    .expect("engine accounts config");
}

/// Write one runner definition.
///
/// `command` is what a relaunch actually execs: respawn rebuilds the launch
/// from the runner rather than replaying the recorded argv, so a test that
/// needs the replacement launch to fail rewrites this file instead of the
/// session record.
fn write_runner(
    home: &Path,
    name: &str,
    adapter: &str,
    command: &[&str],
    account_provider: Option<&str>,
) {
    let mut yaml = format!("schema: 1\nadapter: {adapter}\ncommand:\n");
    for part in command {
        // json strings are valid yaml double-quoted scalars, so quotes in an
        // argv part survive.
        yaml.push_str(&format!(
            "  - {}\n",
            serde_json::to_string(part).expect("quote runner argv")
        ));
    }
    yaml.push_str("mode: control\ncapture_provider_raw: false\n");
    if let Some(provider) = account_provider {
        yaml.push_str(&format!("account_provider: {provider}\n"));
    }
    yaml.push_str("presentation:\n  label: Respawn\n");
    fs::write(
        home.join("config/runners").join(format!("{name}.yaml")),
        yaml,
    )
    .expect("write runner");
}

fn isolated_tm_command(home: &Path) -> Command {
    // run the fixture's own executable pair: the daemon spawns its `_session`
    // wrappers from the tm binary beside it, and a raw Cargo tm has no
    // signed tm-agent sibling, so the first worker never starts. installing
    // the pair up front keeps the fixture independent of leftover build
    // outputs, same as the exec/governor fixtures.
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
    // the test's own launch context must not leak into the fixture: `_session`
    // records TM_RUNNER_OPTIONS and friends into the session record, and a
    // polluted record fails respawn validation against the fixture runners.
    // (this only bites when the suite itself runs inside a wrapped session.)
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
        // the outer session's config-home overrides and compact setting must
        // not redirect the fixture's contract paths or leak into records.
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
        Self::spawn_with_path(home, None)
    }

    fn spawn_with_path(home: &Path, path: Option<&str>) -> Self {
        Self::spawn_with_load(home, path, daemon_support::TEST_MACHINE_LOAD_JSON)
    }

    fn spawn_with_load(home: &Path, path: Option<&str>, load: &str) -> Self {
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
            .env("TM_TEST_LAUNCH_CONTEXT", "daemon")
            .env("TM_TEST_MACHINE_LOAD_JSON", load)
            .stdin(Stdio::null())
            .stdout(
                diagnostic
                    .try_clone()
                    .expect("clone daemon diagnostic file"),
            )
            .stderr(diagnostic);
        if let Some(path) = path {
            command.env("PATH", path);
        }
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
            // a progressing boot is healthy; bound silence rather than total time.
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
                    "isolated daemon stopped making readiness progress (pid {}, progress {}): {}",
                    daemon.0.id(),
                    fs::read_to_string(
                        tm_machine::paths::daemon_runtime_path_at(&home, "startup.progress")
                            .unwrap()
                    )
                    .unwrap_or_default(),
                    fs::read_to_string(&diagnostic_path).unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // a tokenless loopback caller authenticates as this machine's service
        // principal, so respawn's stop and relaunch are authorized through it
        // rather than through the local CLI principal. the daemon mints the
        // machine id on boot, so this can only be written once it is up.
        daemon_support::install_daemon_client_authority(home);
        daemon
    }

    fn kill_preserving_info(&mut self) {
        self.0.kill().expect("kill isolated daemon");
        self.0.wait().expect("reap isolated daemon");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for_record(home: &Path, excluded_id: Option<&str>) -> Value {
    let mut last_progress = Instant::now();
    let mut last_state = (0usize, 0u64);
    let silence_limit = Duration::from_secs(15);
    loop {
        if let Ok(entries) = fs::read_dir(home.join("sessions")) {
            let entries: Vec<_> = entries.flatten().collect();
            let total_len: u64 = entries
                .iter()
                .map(|e| e.metadata().map_or(0, |m| m.len()))
                .sum();
            let current_state = (entries.len(), total_len);
            if current_state != last_state {
                last_state = current_state;
                last_progress = Instant::now();
            }
            for entry in entries {
                if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                    continue;
                }
                let record: Value = match fs::read(entry.path())
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                {
                    Some(v) => v,
                    None => continue,
                };
                if record["id"].as_str() != excluded_id && record["kind"] == "worker" {
                    return record;
                }
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "session record never appeared"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_socket(path: &Path) {
    let mut last_progress = Instant::now();
    let mut last_len = 0;
    let silence_limit = Duration::from_secs(10);
    loop {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return;
        }
        if let Ok(meta) = fs::metadata(path) {
            if meta.len() > last_len {
                last_len = meta.len();
                last_progress = Instant::now();
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "worker control socket never became ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn worker_ids(home: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    if let Ok(entries) = fs::read_dir(home.join("sessions")) {
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let record: Value =
                serde_json::from_slice(&fs::read(entry.path()).expect("read session record"))
                    .expect("parse session record");
            if record["kind"] == "worker" {
                ids.push(record["id"].as_str().expect("worker id").to_string());
            }
        }
    }
    ids.sort();
    ids
}

fn stop_worker(home: &Path, id: &str) {
    let stop = isolated_tm_command(home)
        .args(["stop", id])
        .output()
        .expect("stop worker");
    assert!(
        stop.status.success(),
        "{}",
        String::from_utf8_lossy(&stop.stderr)
    );
}

fn finish_worker(home: &Path, id: &str) {
    let output = isolated_tm_command(home)
        .args([
            "finish",
            id,
            "-m",
            "disposable respawn fixture",
            "--grace",
            "0s",
        ])
        .output()
        .expect("finish disposable worker");
    assert!(output.status.success(), "{output:?}");
    stop_worker(home, id);
}

#[test]
fn fresh_respawn_of_finished_worker_creates_a_successor() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).unwrap();
    install_respawn_permissions(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_original(&home);
    let id = record["id"].as_str().unwrap();
    finish_worker(&home, id);
    original.wait().unwrap();
    let handoff = home.join("handoff.md");
    fs::write(&handoff, "continue the disposable fixture").unwrap();
    let output = isolated_tm_command(&home)
        .args([
            "session",
            "respawn",
            id,
            "--handoff",
            handoff.to_str().unwrap(),
            "--idle",
            "--quiet",
        ])
        .output()
        .expect("respawn finished worker");
    assert!(output.status.success(), "{output:?}");
    let successor = String::from_utf8(output.stdout).unwrap();
    let successor = successor.trim();
    assert!(
        !successor.is_empty(),
        "successful respawn must identify its successor"
    );
    assert_ne!(successor, id);
    let record = read_record(&home, successor);
    assert!(record["finished_at_ms"].is_null());
    wait_for_socket(Path::new(record["socket_path"].as_str().unwrap()));
    stop_worker(&home, successor);
}

#[test]
fn resume_respawn_of_finished_worker_revives_the_native_thread() {
    let fixture = relocate_fixture();
    let home = &fixture.home;
    let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
    let (mut original, record) =
        start_claude_in(&fixture, &fixture.repo, "finished-resume", "sleep 60");
    let id = record["id"].as_str().unwrap();
    finish_worker(home, id);
    original.wait().unwrap();
    let output = isolated_tm_command(home)
        .args(["session", "respawn", id, "--resume", "--quiet"])
        .env("PATH", &fixture.path)
        .output()
        .expect("resume finished worker");
    assert!(
        output.status.success(),
        "{output:?}\ndaemon: {}\nevents: {}",
        fs::read_to_string(home.join("test-daemon.log")).unwrap_or_default(),
        fs::read_to_string(record["events_path"].as_str().unwrap()).unwrap_or_default()
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), id);
    let revived = read_record(home, id);
    assert!(revived["finished_at_ms"].is_null());
    assert!(revived["started_at_ms"].as_u64() > record["started_at_ms"].as_u64());
    wait_for_socket(Path::new(revived["socket_path"].as_str().unwrap()));
    stop_worker(home, id);
}

#[test]
fn a_finished_ex_holder_cannot_resume_beside_its_replacement() {
    let fixture = relocate_fixture();
    let home = &fixture.home;
    let directory = home.join("config/profiles/standing-holder");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("profile.md"),
        "---\nschema: 1\npermissions: global:respawn\nrunners: [respawn-claude]\nsummarizer: false\nspawn_parenting: independent\nlifecycle:\n  activation: always\n  placement: machine\n  restart: never\n  auto_reap: false\n  project_activity: false\n  start: on-demand\nworkspace:\n  kind: state\npresentation:\n  label: holder fixture\n---\n\nStand.\n",
    )
    .unwrap();
    let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
    // the old incarnation: parented and unmanaged, so only the agent binding
    // says it ever held the identity.
    let (mut lead, lead_record) = start_claude_in(&fixture, &fixture.repo, "lead", "sleep 60");
    let (mut old, mut old_record) =
        start_claude_in(&fixture, &fixture.repo, "old-holder", "sleep 60");
    let old_id = old_record["id"].as_str().unwrap().to_string();
    old_record["agent"] = "global:standing-holder".into();
    old_record["parent_id"] = lead_record["id"].clone();
    fs::write(
        home.join("sessions").join(format!("{old_id}.json")),
        serde_json::to_vec_pretty(&old_record).unwrap(),
    )
    .unwrap();
    finish_worker(home, &old_id);
    old.wait().unwrap();

    let start = isolated_tm_command(home)
        .args(["profile", "start", "standing-holder"])
        .env("PATH", &fixture.path)
        .output()
        .expect("start the managed holder");
    assert!(start.status.success(), "{start:?}");
    let holder = wait_for_record_where(home, |record| {
        record["agent"] == "global:standing-holder"
            && record["id"] != old_id.as_str()
            && record["finished_at_ms"].is_null()
    });

    let resume = isolated_tm_command(home)
        .args(["session", "respawn", &old_id, "--resume", "--quiet"])
        .env("PATH", &fixture.path)
        .output()
        .expect("resume the old holder");
    refused_with(&resume, holder["id"].as_str().unwrap());

    stop_worker(home, holder["id"].as_str().unwrap());
    stop_worker(home, lead_record["id"].as_str().unwrap());
    lead.wait().unwrap();
}

#[test]
fn resume_respawn_of_finished_worker_refuses_a_missing_conversation() {
    let fixture = relocate_fixture();
    let home = &fixture.home;
    let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
    let (mut original, record) = start_claude_in(
        &fixture,
        &fixture.repo,
        "missing-finished-resume",
        "sleep 60",
    );
    let id = record["id"].as_str().unwrap();
    finish_worker(home, id);
    original.wait().unwrap();
    let key: String = record["cwd"]
        .as_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    fs::remove_file(
        fixture
            .claude_home
            .join("projects")
            .join(key)
            .join(format!("{RELOCATE_NATIVE}.jsonl")),
    )
    .unwrap();
    let output = isolated_tm_command(home)
        .args(["session", "respawn", id, "--resume", "--quiet"])
        .env("PATH", &fixture.path)
        .output()
        .expect("refuse missing conversation");
    refused_with(&output, "resume state");
    assert!(
        output.stdout.is_empty(),
        "a refused respawn must not announce success"
    );
    let shown = isolated_tm_command(home)
        .args(["show", "record", id])
        .output()
        .expect("read refused predecessor");
    assert!(shown.status.success(), "{shown:?}");
    let after: Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(after["started_at_ms"], record["started_at_ms"]);
    assert!(after["finished_at_ms"].is_number());
    // the refusal settled as a terminal outcome, so a fresh respawn of the
    // same session is not blocked by its unresolved receipt.
    let fresh = isolated_tm_command(home)
        .args(["session", "respawn", id, "--quiet"])
        .env("PATH", &fixture.path)
        .output()
        .expect("fresh respawn after a refused resume");
    assert!(fresh.status.success(), "{fresh:?}");
    let successor = String::from_utf8(fresh.stdout).unwrap();
    stop_worker(home, successor.trim());
}

#[test]
fn resume_respawn_of_finished_worker_does_not_reuse_old_readiness() {
    let fixture = relocate_fixture();
    let home = &fixture.home;
    let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
    let (mut original, record) =
        start_claude_in(&fixture, &fixture.repo, "old-readiness", "sleep 60");
    let id = record["id"].as_str().unwrap();
    finish_worker(home, id);
    original.wait().unwrap();
    let events_path = Path::new(record["events_path"].as_str().unwrap());
    let mut events = fs::read_to_string(events_path).unwrap();
    events.push_str(&format!("{{\"kind\":\"state\",\"ts_ms\":{},\"state\":\"idle\",\"awaiting_answer\":false,\"question\":null}}\n", record["started_at_ms"].as_u64().unwrap() + 1));
    fs::write(events_path, events).unwrap();
    let fake = Path::new(fixture.path.split(':').next().unwrap()).join("claude");
    fs::write(
        &fake,
        "#!/bin/sh\nsleep 1\necho 'No conversation found with session ID: fixture'\nexit 1\n",
    )
    .unwrap();
    let output = isolated_tm_command(home)
        .args(["session", "respawn", id, "--resume", "--quiet"])
        .env("PATH", &fixture.path)
        .output()
        .expect("reject failed successor");
    assert!(
        !output.status.success(),
        "stale readiness acknowledged a failed resume: {output:?}"
    );
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("exited before its first turn")
            || error.contains("exited before it became ready for input"),
        "{error}"
    );
    assert!(
        error.contains("No conversation found with session ID: fixture"),
        "{error}"
    );
}

fn start_original(home: &Path) -> (Child, Value) {
    start_original_in(home, home, serde_json::json!({}))
}

fn start_original_in(home: &Path, cwd: &Path, options: Value) -> (Child, Value) {
    fs::create_dir_all(home.join("recorded-claude-home")).expect("create recorded account home");
    let account = serde_json::json!({
        "provider": "claude",
        "requested": "active",
        "strategy": "round_robin",
        "pool": ["oss"],
        "name": "oss",
        "home": home.join("recorded-claude-home"),
        "status_at_start": "active"
    });
    let child = isolated_tm_command(home)
        .current_dir(cwd)
        .args([
            "_session",
            "--harness",
            "other",
            "--profile",
            "global:respawn",
            "--no-summarizer",
            "--slug",
            "respawn-launch-context",
            "--",
        ])
        .args(WORKER_ARGV)
        .env("TM_TEST_LAUNCH_CONTEXT", "original")
        // respawn relaunches from the runner captured at launch. `tm run`
        // and `tm run` states it through these; the internal session under test
        // here states it the same way so the record carries a full binding.
        .env("TM_RUNNER", "respawn-shell")
        .env("TM_RUNNER_MODE", "control")
        .env("TM_RUNNER_OPTIONS", options.to_string())
        .env("TM_LAUNCH_ACCOUNT_JSON", account.to_string())
        .env("CLAUDE_CONFIG_DIR", home.join("recorded-claude-home"))
        .env("ANTHROPIC_BASE_URL", "https://recorded.example.invalid")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start original worker");
    let record = wait_for_record(home, None);
    wait_for_socket(Path::new(
        record["socket_path"].as_str().expect("socket path"),
    ));
    (child, record)
}

#[test]
fn implicit_handoff_retains_the_current_model_of_an_exhausted_lead() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path();
    install_respawn_permissions(home);
    let spare = home.join("spare-claude-home");
    fs::create_dir(&spare).unwrap();
    let engine = home.join("config/engine.yaml");
    let config = fs::read_to_string(&engine)
        .unwrap()
        .replace("    claude:\n", "    claude:\n      default_account: oss\n");
    fs::write(
        engine,
        format!(
            "{config}        spare:
          home: {}
lane_profile: global:respawn
runner_groups:
  lead:
    who: [respawn-shell]
",
            spare.display()
        ),
    )
    .unwrap();
    let profile = home.join("config/profiles/respawn/profile.md");
    let config = fs::read_to_string(&profile).unwrap();
    fs::write(
        profile,
        config.replace(
            "runners:
  - respawn-shell
  - respawn-pi
  - respawn-muse
  - respawn-claude",
            "group: lead",
        ),
    )
    .unwrap();
    let mut worker = WORKER_ARGV;
    worker[5] = "import signal, sys; signal.alarm(60); sys.stdin.read()";
    write_runner(home, "respawn-shell", "claude", &worker, Some("claude"));
    let runner = home.join("config/runners/respawn-shell.yaml");
    let config = fs::read_to_string(&runner).unwrap();
    fs::write(
        runner,
        format!(
            "{config}options:
  model:
    type: enum
    label: Model
    values:
      - {{value: claude-fable-5-2, label: Fable}}
      - {{value: claude-opus-5-5, label: Opus}}
defaults:
  model: claude-fable-5-2
"
        ),
    )
    .unwrap();
    fs::create_dir_all(home.join("config")).unwrap();
    fs::write(
        home.join("config/hooks.yaml"),
        "runner:
  group_exclusions:
    - name: fable-groups
      model_regex: fable
      reason: fable runners are excluded from group launches
",
    )
    .unwrap();

    let _daemon = Daemon::spawn(home);
    let (mut original, fable) =
        start_original_in(home, home, serde_json::json!({"model": "claude-fable-5-2"}));
    let fable_id = fable["id"].as_str().unwrap();
    assert_eq!(fable["runner_options"]["model"], "claude-fable-5-2");
    let (status, body) = http_respawn(
        home,
        fable_id,
        serde_json::json!({
            "runner": "respawn-shell",
            "options": {"model": "claude-opus-5-5"},
            "handoff": "Continue on Opus.",
            "idle": true,
        }),
    );
    if !status.is_success() {
        stop_worker(home, fable_id);
    }
    original.wait().unwrap();
    assert!(status.is_success(), "{status}: {body}");
    let opus_id = serde_json::from_str::<Value>(&body).unwrap()["new_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let opus = wait_for_record(home, Some(fable_id));
    assert_eq!(opus["id"], opus_id);
    assert_eq!(opus["agent"], "global:respawn");
    assert_eq!(opus["runner_options"]["model"], "claude-opus-5-5");
    assert_eq!(opus["launch_account"]["name"], "oss");

    fs::create_dir_all(home.join("accounts")).unwrap();
    fs::write(
        home.join("accounts/state.json"),
        r#"{"statuses":{"claude:oss":{"provider":"claude","account":"oss","status":"paused","source":"manual"}}}"#,
    )
    .unwrap();
    let (status, body) = http_respawn(
        home,
        &opus_id,
        serde_json::json!({
            "request_id": "model-less-lead-handoff",
            "resume": false,
            "handoff": "Continue the assigned work.",
        }),
    );
    if !status.is_success() {
        stop_worker(home, &opus_id);
    }
    assert!(status.is_success(), "{status}: {body}");
    let successor_id = serde_json::from_str::<Value>(&body).unwrap()["new_id"]
        .as_str()
        .unwrap()
        .to_owned();
    stop_worker(home, &successor_id);
    let successor: Value = serde_json::from_slice(
        &fs::read(home.join("sessions").join(format!("{successor_id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(successor["runner"], "respawn-shell");
    assert_eq!(successor["runner_options"]["model"], "claude-opus-5-5");
    assert_eq!(successor["launch_account"]["name"], "spare");
}

#[test]
fn human_handoff_launches_fresh_on_target_and_keeps_source_on_refusal() {
    let sandbox = tempfile::tempdir().unwrap();
    let target = sandbox.path().join("target");
    let source = sandbox.path().join("source");
    for home in [&source, &target] {
        install_respawn_config(home);
        let permissions = home.join("config/permissions/launcher.yaml");
        let mut config = fs::read_to_string(&permissions).unwrap();
        config.push_str("  - action: network.admin\n    scope: network\n");
        fs::write(permissions, config).unwrap();
    }
    write_runner(
        &target,
        "respawn-unlisted",
        "claude",
        &WORKER_ARGV,
        Some("claude"),
    );
    let runner_config = target.join("config/runners/respawn-unlisted.yaml");
    let mut runner = fs::read_to_string(&runner_config).unwrap();
    runner.push_str("options:\n  model:\n    type: enum\n    label: Model\n    values: [{value: fixture-model, label: Fixture}]\n  effort:\n    type: enum\n    label: Effort\n    values: [{value: max, label: Max}]\n");
    fs::write(runner_config, runner).unwrap();
    let policy = target.join("decide.sh");
    fs::write(
        &policy,
        r#"input=$(cat)
case "$input" in
  *'"operation":"respawn_policy"'*)
    printf '%s\n' '{"decision":"allow","reason":"fixture handoff"}'
    ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    let engine = target.join("config/engine.yaml");
    let config = fs::read_to_string(&engine).unwrap();
    fs::write(
        &engine,
        format!(
            "{config}launch:\n  decide_command: [/bin/sh, {:?}]\n",
            policy.to_str().unwrap()
        ),
    )
    .unwrap();
    fs::create_dir(target.join("accounts")).unwrap();
    fs::write(
        target.join("accounts/state.json"),
        r#"{"statuses":{"claude:oss":{"provider":"claude","account":"oss","status":"paused","source":"manual"}}}"#,
    ).unwrap();

    let _target = Daemon::spawn_with_load(
        &target,
        None,
        r#"{"load_1m":80.0,"load_5m":80.0,"load_15m":80.0,"cores":8,"cpu_idle_percent":0.0,"windows":{"heavy_held":0,"heavy_waiting":0,"quiet":true}}"#,
    );
    fs::create_dir(source.join("bin")).unwrap();
    fs::hard_link(target.join("bin/tm"), source.join("bin/tm")).unwrap();
    #[cfg(target_os = "macos")]
    fs::hard_link(target.join("bin/tm-agent"), source.join("bin/tm-agent")).unwrap();

    let invite = isolated_tm_command(&target)
        .args([
            "machine",
            "network",
            "invite",
            "--label",
            "handoff-source",
            "--no-qr",
        ])
        .output()
        .unwrap();
    assert!(invite.status.success(), "{invite:?}");
    let invite = String::from_utf8(invite.stdout).unwrap();
    let url = invite
        .lines()
        .find_map(|line| line.trim().strip_prefix("tm machine network join "))
        .unwrap();
    let joined = isolated_tm_command(&source)
        .args(["machine", "network", "join", url])
        .output()
        .unwrap();
    assert!(
        joined.status.success(),
        "{}",
        String::from_utf8_lossy(&joined.stderr)
    );

    let target_id = machine_id(&target);
    let source_id = machine_id(&source);
    fs::write(
        target.join("config/principals/peer.yaml"),
        format!("schema: 1\nkind: service\nsubject: {source_id}\npermissions: global:launcher\n"),
    )
    .unwrap();
    let _source = Daemon::spawn(&source);

    let predecessor_workspace = source.join("predecessor-workspace");
    fs::create_dir(&predecessor_workspace).unwrap();
    let (mut original, record) =
        start_original_in(&source, &predecessor_workspace, serde_json::json!({}));
    let id = record["id"].as_str().unwrap();
    let mut request = serde_json::json!({
        "runner": "missing-runner",
        "options": {"model": "fixture-model", "effort": "max"},
        "account": "oss",
        "target_machine": target_id,
        "handoff": "Continue the assigned work.",
        "idle": true,
    });
    let (status, refused) = http_respawn(&source, id, request.clone());
    assert!(
        status.is_client_error() && refused.contains("missing-runner"),
        "{status}: {refused}"
    );
    assert!(
        std::os::unix::net::UnixStream::connect(record["socket_path"].as_str().unwrap()).is_ok()
    );
    assert!(worker_ids(&target).is_empty());

    fs::rename(
        &predecessor_workspace,
        source.join("detached-predecessor-workspace"),
    )
    .unwrap();
    let replacement_workspace = target.join("replacement-workspace");
    fs::create_dir(&replacement_workspace).unwrap();
    let replacement_workspace = replacement_workspace.canonicalize().unwrap();
    request["cwd"] = serde_json::json!(replacement_workspace);
    request["runner"] = serde_json::json!("respawn-unlisted");
    request["request_id"] = serde_json::json!("cross-machine-handoff-fixture");
    let (status, body) = http_respawn(&source, id, request.clone());
    assert!(status.is_success(), "{status}: {body}");
    let successor = wait_for_record(&target, None);
    original.wait().unwrap();
    let (replay_status, replay) = http_respawn(&source, id, request);
    assert!(replay_status.is_success(), "{replay_status}: {replay}");
    assert_eq!(
        serde_json::from_str::<Value>(&replay).unwrap()["new_id"],
        successor["id"]
    );
    assert_eq!(worker_ids(&target), vec![successor["id"].as_str().unwrap()]);
    stop_worker(&target, successor["id"].as_str().unwrap());
    assert_eq!(successor["machine_id"], target_id);
    assert_eq!(successor["cwd"], replacement_workspace.to_str().unwrap());
    assert_eq!(successor["agent"], record["agent"]);
    assert_eq!(successor["runner"], "respawn-unlisted");
    assert_eq!(successor["runner_options"]["model"], "fixture-model");
    assert_eq!(successor["runner_options"]["effort"], "max");
    assert_eq!(successor["launch_account"]["name"], "oss");
    assert_eq!(successor["launch_account"]["status_at_start"], "paused");
}

fn machine_id(home: &Path) -> String {
    let identity: Value =
        serde_json::from_slice(&fs::read(home.join("machine.json")).unwrap()).unwrap();
    identity["id"].as_str().unwrap().to_string()
}

#[test]
fn respawn_uses_daemon_context_and_preserves_recorded_launch() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    let _daemon = Daemon::spawn(&home);

    let (mut original, original_record) = start_original(&home);
    let original_id = original_record["id"].as_str().expect("original id");

    let output = isolated_tm_command(&home)
        .args(["session", "respawn", original_id])
        .env("TM_TEST_LAUNCH_CONTEXT", "ssh")
        .output()
        .expect("respawn worker");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    original.wait().expect("reap original worker");

    let resumed = wait_for_record(&home, Some(original_id));
    let resumed_id = resumed["id"].as_str().expect("resumed id");
    for field in [
        "command",
        "cwd",
        "agent",
        "permissions",
        "parent_id",
        "summarizer_disabled",
        "provider_env",
    ] {
        assert_eq!(
            resumed[field], original_record[field],
            "recorded field `{field}` changed during respawn"
        );
    }
    // respawn lands on the same account, but it gets there by pinning the
    // recorded account name as an explicit choice rather than round-robinning
    // the pool again. so the account's identity carries across while the
    // routing provenance honestly describes this launch, not the first one.
    let original_account = &original_record["launch_account"];
    let resumed_account = &resumed["launch_account"];
    for field in ["provider", "name", "pool"] {
        assert_eq!(
            resumed_account[field], original_account[field],
            "launch account `{field}` changed during respawn"
        );
    }
    assert_eq!(
        fs::canonicalize(
            resumed_account["home"]
                .as_str()
                .expect("resumed account home")
        )
        .expect("canonicalize resumed account home"),
        fs::canonicalize(
            original_account["home"]
                .as_str()
                .expect("original account home")
        )
        .expect("canonicalize original account home"),
    );
    assert_eq!(resumed_account["requested"], "explicit");
    assert_eq!(resumed_account["strategy"], "fixed");
    let original_config_dir = fs::canonicalize(
        original_record["claude_config_dir"]
            .as_str()
            .expect("original Claude config dir"),
    )
    .expect("canonicalize original Claude config dir");
    let resumed_config_dir = fs::canonicalize(
        resumed["claude_config_dir"]
            .as_str()
            .expect("resumed Claude config dir"),
    )
    .expect("canonicalize resumed Claude config dir");
    assert_eq!(resumed_config_dir, original_config_dir);
    let log = PathBuf::from(resumed["pty_log_path"].as_str().expect("pty log path"));
    let mut last_progress = Instant::now();
    let mut last_len = 0;
    let silence_limit = Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(&log) {
            if text.len() > last_len {
                last_len = text.len();
                last_progress = Instant::now();
            }
            if let Some(value) = text
                .lines()
                .find_map(|line| line.strip_prefix("TM_TEST_LAUNCH_CONTEXT="))
            {
                assert_eq!(value.trim(), "daemon");
                break;
            }
        }
        assert!(
            last_progress.elapsed() < silence_limit,
            "respawned worker never printed its launch context"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    stop_worker(&home, resumed_id);
}

fn start_respawn_child(home: &Path, parent: &str) -> (Child, Value) {
    let child = isolated_tm_command(home)
        .args([
            "_session",
            "--harness",
            "other",
            "--profile",
            "global:respawn",
            "--no-summarizer",
            "--slug",
            "respawn-child",
            "--parent-id",
            parent,
            "--",
        ])
        .args(WORKER_ARGV)
        .env("TM_RUNNER", "respawn-shell")
        .env("TM_RUNNER_MODE", "control")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start child worker");
    let record = wait_for_slug(home, "respawn-child");
    wait_for_socket(Path::new(
        record["socket_path"].as_str().expect("child socket"),
    ));
    (child, record)
}

#[test]
fn managed_runner_change_moves_live_children_to_the_successor() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir(&home).unwrap();
    install_respawn_permissions(&home);
    write_runner(&home, "standing-first", "shell", &WORKER_ARGV, None);
    write_runner(&home, "standing-next", "shell", &WORKER_ARGV, None);
    let agent_dir = home.join("config/profiles/standing");
    fs::create_dir_all(&agent_dir).unwrap();
    let definition = agent_dir.join("profile.md");
    let config = "---\nschema: 1\npermissions: global:respawn\nrunner: standing-first\nsummarizer: false\nspawn_parenting: independent\nlifecycle:\n  activation: always\n  placement: machine\n  restart: never\n  auto_reap: false\n  project_activity: false\n  start: on-demand\nworkspace:\n  kind: state\npresentation:\n  label: Standing fixture\n---\n\nStanding handoff fixture.\n";
    fs::write(&definition, config).unwrap();
    let _daemon = Daemon::spawn(&home);

    let started = isolated_tm_command(&home)
        .args(["profile", "start", "standing"])
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let original = wait_for_slug(&home, "standing");
    let original_id = original["id"].as_str().unwrap();
    assert_eq!(original["runner"], "standing-first");
    assert_eq!(original["lifecycle_managed"], true);
    let (mut child, child_record) = start_respawn_child(&home, original_id);
    let child_id = child_record["id"].as_str().unwrap();
    fs::write(
        &definition,
        config.replace("standing-first", "standing-next"),
    )
    .unwrap();

    let successor = wait_for_record_where(&home, |record| {
        record["agent"] == "global:standing"
            && record["runner"] == "standing-next"
            && !home.join(format!("sessions/{original_id}.json")).exists()
    });
    let successor_id = successor["id"].as_str().unwrap();
    assert_eq!(successor["lifecycle_managed"], true);
    assert_eq!(read_record(&home, child_id)["parent_id"], successor_id);
    assert!(child.try_wait().unwrap().is_none());
    let stopped = isolated_tm_command(&home)
        .args(["profile", "stop", "standing"])
        .output()
        .unwrap();
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    child.wait().unwrap();
}

fn read_record(home: &Path, id: &str) -> Value {
    serde_json::from_slice(
        &fs::read(home.join("sessions").join(format!("{id}.json"))).expect("record"),
    )
    .expect("parse record")
}

fn wait_for_slug(home: &Path, slug: &str) -> Value {
    wait_for_record_where(home, |record| record["slug"].as_str() == Some(slug))
}

fn wait_for_record_where(home: &Path, matches: impl Fn(&Value) -> bool) -> Value {
    let started = Instant::now();
    loop {
        if let Ok(entries) = fs::read_dir(home.join("sessions")) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                    continue;
                }
                if let Some(record) = fs::read(entry.path())
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    && matches(&record)
                {
                    return record;
                }
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "matching session record never appeared\n{}",
            fs::read_to_string(home.join("test-daemon.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn respawn_with_unreachable_daemon_fails_before_stopping_original() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    let mut daemon = Daemon::spawn(&home);
    let (mut original, record) = start_original(&home);
    let id = record["id"].as_str().expect("original id");
    let socket = PathBuf::from(record["socket_path"].as_str().expect("socket path"));
    daemon.kill_preserving_info();
    assert!(
        tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
            .unwrap()
            .exists(),
        "stale daemon discovery missing"
    );

    let output = isolated_tm_command(&home)
        .args(["session", "respawn", id])
        .env("TM_TEST_LAUNCH_CONTEXT", "ssh")
        .output()
        .expect("respawn with unreachable daemon");
    assert!(!output.status.success());
    wait_for_socket(&socket);
    assert_eq!(worker_ids(&home), vec![id.to_string()]);

    assert_eq!(
        unsafe { libc::kill(original.id() as i32, libc::SIGTERM) },
        0
    );
    original.wait().expect("reap original worker");
}

#[test]
fn failed_replacement_leaves_original_running() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_original(&home);
    let id = record["id"].as_str().expect("original id").to_string();
    let socket = PathBuf::from(record["socket_path"].as_str().expect("socket path"));
    // break the launch where respawn actually reads it. the runner is what a
    // relaunch execs, so pointing it at a missing binary is what makes the
    // replacement fail; the recorded argv is rebuilt from here and editing it
    // would change nothing.
    write_runner(
        &home,
        "respawn-shell",
        "claude",
        &[&home.join("missing-command").to_string_lossy()],
        Some("claude"),
    );

    let output = isolated_tm_command(&home)
        .args(["session", "respawn", &id])
        .env("TM_TEST_LAUNCH_CONTEXT", "ssh")
        .output()
        .expect("respawn with broken recorded command");
    assert!(!output.status.success());
    wait_for_socket(&socket);
    assert!(worker_ids(&home).contains(&id));

    stop_worker(&home, &id);
    original.wait().expect("reap original worker");
}

#[test]
fn refused_respawn_records_terminal_receipts() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_original(&home);
    let id = record["id"].as_str().expect("original id").to_string();
    let socket = PathBuf::from(record["socket_path"].as_str().expect("socket path"));
    // fail at record publication, before the wrapper can announce or stamp
    // its launch token. a missing executable can fail after that publication.
    let manifests = home
        .join("scopes")
        .join(record["scope"].as_str().unwrap())
        .join("artifacts/manifests");
    let saved_manifests = home.join("saved-manifests");
    fs::rename(&manifests, &saved_manifests).unwrap();
    fs::write(&manifests, b"refuse manifest directory creation").unwrap();

    let output = isolated_tm_command(&home)
        .args(["session", "respawn", &id])
        .env("TM_TEST_LAUNCH_CONTEXT", "ssh")
        .output()
        .expect("respawn with refused record publication");
    fs::remove_file(&manifests).unwrap();
    fs::rename(&saved_manifests, &manifests).unwrap();
    assert!(!output.status.success());
    wait_for_socket(&socket);
    assert!(worker_ids(&home).contains(&id));

    stop_worker(&home, &id);
    original.wait().expect("reap original worker");

    let receipt = fs::read_dir(home.join("respawn-operations"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .expect("respawn operation receipt");
    let operation: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    let request_id = operation["request_id"].as_str().unwrap();
    let child_token = format!("respawn-{}", receipt.file_stem().unwrap().to_str().unwrap());
    for token in [request_id, &child_token] {
        let output = isolated_tm_command(&home)
            .args(["show", "launch-token", token])
            .output()
            .unwrap();
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(status["status"], "absent", "{status}");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(status["receipt"], "failed", "{status}");
        assert!(
            status["error"]
                .as_str()
                .unwrap()
                .contains("replacement failed")
        );
    }

    let addr: Value = serde_json::from_slice(
        &fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap()).unwrap(),
    )
    .unwrap();
    let lookup: Value = reqwest::blocking::Client::new()
        .get(format!(
            "http://{}/api/fleet/launch-lookup",
            addr["addr"].as_str().unwrap()
        ))
        .bearer_auth(addr["token"].as_str().expect("fixture daemon token"))
        .query(&[("launch_token", request_id)])
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(lookup["found"], false, "{lookup}");
    assert_ne!(lookup["pending"], true, "{lookup}");
    assert!(
        lookup["failed"]
            .as_str()
            .unwrap()
            .contains("replacement failed")
    );

    // old error receipts lack proof that a late wrapper cannot publish.
    let attempt = home
        .join("launch-attempts")
        .join(format!("{child_token}.json"));
    let preserved = home.join("preserved-attempt.json");
    fs::rename(&attempt, &preserved).unwrap();
    for phase in [Some("may_launch"), None] {
        let mut legacy = operation.clone();
        if let Some(phase) = phase {
            legacy["launch_phase"] = phase.into();
        } else {
            legacy.as_object_mut().unwrap().remove("launch_phase");
        }
        fs::write(&receipt, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let output = isolated_tm_command(&home)
            .args(["show", "launch-token", request_id])
            .output()
            .unwrap();
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(status["status"], "pending", "{status}");
        assert_eq!(status["receipt"], "unknown", "{status}");
        assert!(!attempt.exists(), "inspection must not create a receipt");
    }
    fs::write(&receipt, serde_json::to_vec(&operation).unwrap()).unwrap();
    fs::rename(&preserved, &attempt).unwrap();

    write_runner(
        &home,
        "respawn-shell",
        "claude",
        &WORKER_ARGV,
        Some("claude"),
    );
    let (status, text) = http_respawn(
        &home,
        &id,
        serde_json::json!({"request_id": request_id, "keep_original": true}),
    );
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("previous respawn failed"), "{text}");
    let (status, text) = http_respawn(
        &home,
        &id,
        serde_json::json!({"request_id": "fresh-after-refusal", "keep_original": true}),
    );
    assert_eq!(status, reqwest::StatusCode::OK, "{text}");
    let result: Value = serde_json::from_str(&text).unwrap();
    stop_worker(&home, result["new_id"].as_str().unwrap());
}

#[test]
fn resume_respawn_preserves_the_harness_native_thread() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    let bin = sandbox.path().join("bin");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    fs::create_dir_all(&bin).expect("create bin");
    let pi = bin.join("pi");
    fs::write(
        &pi,
        "#!/bin/sh\necho \"TM_TEST_LAUNCH_CONTEXT=$TM_TEST_LAUNCH_CONTEXT\"\nsleep 60\n",
    )
    .expect("write fake pi");
    let mut permissions = fs::metadata(&pi).expect("fake pi metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    fs::set_permissions(&pi, permissions).expect("make fake pi executable");
    write_runner(&home, "respawn-pi", "pi", &[pi.to_str().unwrap()], None);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let _daemon = Daemon::spawn_with_path(&home, Some(&path));
    let (mut original, mut record) = start_original(&home);
    let id = record["id"].as_str().expect("original id").to_string();
    record["harness"] = Value::String("pi".to_string());
    record["harness_session_id"] = Value::String("pi-native-respawn".to_string());
    // the adapter that resumes has to match the harness that recorded, and the
    // adapter comes from the runner. a record claiming the pi harness has to
    // name the pi runner too, or respawn refuses the resume.
    record["runner"] = Value::String("respawn-pi".to_string());
    // account routing is a claude/codex adapter capability, so a pi session
    // never carries a launch account. leaving the fixture's one in place would
    // ask the pi runner to route an account it cannot.
    record["launch_account"] = Value::Null;
    fs::write(
        home.join("sessions").join(format!("{id}.json")),
        serde_json::to_vec_pretty(&record).expect("serialize modified record"),
    )
    .expect("write modified record");

    let armed = isolated_tm_command(&home)
        .args([
            "wait",
            "--exec",
            "sleep 60",
            "--timeout",
            "1m",
            "--session",
            &id,
            "--json",
        ])
        .output()
        .expect("arm wait before native resume");
    assert!(armed.status.success(), "{armed:?}");
    let wait: Value = serde_json::from_slice(&armed.stdout).unwrap();
    let wait_path = home
        .join("waits")
        .join(format!("{}.json", wait["id"].as_str().unwrap()));

    let output = isolated_tm_command(&home)
        .args(["session", "respawn", &id, "--resume"])
        .env("TM_TEST_LAUNCH_CONTEXT", "ssh")
        .output()
        .expect("native resume respawn");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    original.wait().expect("reap original worker");
    // native resume replaces the wrapper under the same Team Machine id.
    // the successful CLI reply already waited for this replacement's readiness.
    let resumed: Value = serde_json::from_slice(
        &fs::read(home.join("sessions").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(resumed["id"], id);
    assert!(resumed["started_at_ms"].as_u64().unwrap() > record["started_at_ms"].as_u64().unwrap());
    assert_eq!(
        resumed["command"],
        serde_json::json!([pi, "--session", "pi-native-respawn"])
    );
    let preserved: Value = serde_json::from_slice(&fs::read(&wait_path).unwrap()).unwrap();
    assert_eq!(preserved["state"], "running");
    assert_eq!(preserved["session"], id);
    assert_eq!(preserved["started_at_ms"], wait["started_at_ms"]);
    assert_eq!(preserved["timeout_ms"], wait["timeout_ms"]);
    assert_eq!(preserved["supervisor_pid"], wait["supervisor_pid"]);
    assert!(preserved["wake_pending"].as_bool().unwrap());
    assert!(
        Command::new("/bin/kill")
            .args(["-0", &preserved["pid"].as_u64().unwrap().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let resumed_id = resumed["id"].as_str().expect("resumed id");
    stop_worker(&home, resumed_id);
    let cancelled: Value = serde_json::from_slice(&fs::read(&wait_path).unwrap()).unwrap();
    assert_eq!(cancelled["state"], "cancelled");
}

#[test]
fn local_run_without_daemon_fails_instead_of_using_caller_context() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);

    let output = isolated_tm_command(&home)
        .args([
            "run",
            "--quiet",
            "--permissions",
            "global:respawn",
            "--inline-mode",
            "terminal",
            "--inline-capture-provider-raw",
            "false",
            "--",
            "python3",
            "-c",
            "import os; print(os.environ.get('TM_TEST_LAUNCH_CONTEXT'))",
        ])
        .env("TM_TEST_LAUNCH_CONTEXT", "ssh")
        .output()
        .expect("spawn without daemon");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no running daemon found"), "{stderr}");
    assert!(worker_ids(&home).is_empty());
}

fn pending_context_file(home: &Path, id: &str) -> PathBuf {
    home.join("sessions").join(format!("{id}.pending-context"))
}

fn session_send_rows(record: &Value) -> Vec<Value> {
    let path = record["events_path"].as_str().expect("events path");
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["kind"] == "send")
        .collect()
}

#[test]
fn idle_respawn_queued_mail_nudge_carries_pending_context() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_original(&home);
    let id = record["id"].as_str().expect("original id").to_string();
    fs::write(
        home.join("sessions").join(format!("{id}.brief")),
        "IDLE-NUDGE-BRIEF-MARKER-3f9a: keep the widget report current",
    )
    .expect("recorded launch brief");

    let output = isolated_tm_command(&home)
        .args(["session", "respawn", &id, "--idle", "--quiet"])
        .output()
        .expect("idle respawn");
    assert!(
        output.status.success(),
        "idle respawn failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    original.wait().expect("reap original worker");
    let replacement = wait_for_record(&home, Some(&id));
    let new_id = replacement["id"].as_str().expect("replacement id");
    assert!(
        session_send_rows(&replacement).is_empty(),
        "idle replacement injected a first prompt"
    );
    let pending = pending_context_file(&home, new_id);
    assert!(
        fs::read_to_string(&pending)
            .expect("pending context staged")
            .contains("IDLE-NUDGE-BRIEF-MARKER-3f9a"),
        "pending context holds the brief"
    );

    // queue mail with no direct send: a passive handoff lands in the durable
    // store only, so the ticker's idle nudge is the replacement's first input.
    // start_original returns the first worker record, which is the idle
    // replacement now, so resolve the new source worker by exclusion.
    let (mut source, _) = start_original(&home);
    let source_record = wait_for_record_where(&home, |record| {
        record["kind"] == "worker"
            && record["id"].as_str() != Some(id.as_str())
            && record["id"].as_str() != Some(new_id)
    });
    let source_id = source_record["id"].as_str().expect("source id").to_string();
    wait_for_socket(Path::new(
        source_record["socket_path"].as_str().expect("socket path"),
    ));
    let handoff = isolated_tm_command(&home)
        .args([
            "session",
            "handoff",
            new_id,
            "--from",
            &source_id,
            "--passive",
            "-m",
            "QUEUED-MAIL-MARKER-7e2b: review the queued widget request",
        ])
        .output()
        .expect("passive handoff");
    assert!(
        handoff.status.success(),
        "passive handoff failed: {}",
        String::from_utf8_lossy(&handoff.stderr)
    );

    let pty_log = PathBuf::from(replacement["pty_log_path"].as_str().expect("pty log path"));
    let surfaced = wait_for_pty_marker(&pty_log, "QUEUED-MAIL-MARKER-7e2b", 45);
    let bytes = fs::read_to_string(&pty_log).unwrap_or_default();
    assert!(
        surfaced,
        "ticker nudge never surfaced the queued mail; pty tail: {:?}",
        bytes.chars().rev().take(600).collect::<String>()
    );
    assert!(
        bytes
            .find("IDLE-NUDGE-BRIEF-MARKER-3f9a")
            .is_some_and(|brief| bytes
                .find("QUEUED-MAIL-MARKER-7e2b")
                .is_some_and(|mail| brief < mail)),
        "first nudge carries context above the mail"
    );
    assert!(!pending.exists(), "first nudge consumes pending context");
    stop_worker(&home, new_id);
    stop_worker(&home, &source_id);
    source.wait().expect("reap source worker");
}

fn wait_for_pty_marker(path: &Path, marker: &str, timeout_secs: u64) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(timeout_secs) {
        if fs::read_to_string(path)
            .unwrap_or_default()
            .contains(marker)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

#[test]
fn idle_respawn_with_resume_is_refused_before_stopping_original() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_original(&home);
    let id = record["id"].as_str().expect("original id").to_string();

    let output = isolated_tm_command(&home)
        .args(["session", "respawn", &id, "--idle", "--resume", "--quiet"])
        .output()
        .expect("refused idle resume respawn");
    assert!(!output.status.success(), "resume with idle was accepted");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("drop --idle"),
        "refusal names the fix: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(worker_ids(&home), vec![id.clone()]);
    stop_worker(&home, &id);
    original.wait().expect("reap original worker");
}

/// Tier fixture worker: the shared worker plus publishing its own session
/// bearer, so tier tests can call respawn as the agent session itself.
const TIER_WORKER_SCRIPT: &str = r#"
import os, signal, time
signal.signal(signal.SIGHUP, signal.SIG_IGN)
token_file = os.environ.get("TM_TEST_ACTOR_TOKEN_FILE")
if token_file:
    partial = token_file + ".partial"
    with open(partial, "w") as handle:
        handle.write(os.environ.get("TM_TOKEN", ""))
    os.replace(partial, token_file)
print("TM_TEST_LAUNCH_CONTEXT=" + os.environ.get("TM_TEST_LAUNCH_CONTEXT", "missing"), flush=True)
time.sleep(60)
"#;
const TIER_WORKER_ARGV: [&str; 6] = [
    "/bin/sh",
    "-c",
    "exec \"$0\" \"$@\"",
    "python3",
    "-c",
    TIER_WORKER_SCRIPT,
];

/// Tier admission fixture: a codex runner whose model/effort options encode
/// like production, while the launched command stays the fixture worker.
fn write_tier_runner(home: &Path) {
    let mut yaml = String::from("schema: 1\nadapter: codex\ncommand:\n");
    for part in TIER_WORKER_ARGV {
        yaml.push_str(&format!(
            "  - {}\n",
            serde_json::to_string(part).expect("quote runner argv")
        ));
    }
    yaml.push_str(
        "mode: control\ncapture_provider_raw: false\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n      - value: gpt-6.1-sol\n        label: Sol\n      - value: gpt-6.1-terra\n        label: Terra\n      - value: claude-fable-5-2\n        label: Fable\n  effort:\n    type: enum\n    label: Effort\n    values:\n      - value: low\n        label: Low\n      - value: medium\n        label: Medium\n      - value: high\n        label: High\n      - value: xhigh\n        label: XHigh\n      - value: max\n        label: Max\ndefaults:\n  model: gpt-6.1-sol\n  effort: high\npresentation:\n  label: Tier\n",
    );
    fs::write(home.join("config/runners/tier-codex.yaml"), yaml).expect("write tier runner");
}

/// The grants a tier fixture session needs to respawn itself: stop itself
/// and spawn its replacement on this machine. Nothing broader.
fn write_tier_actor_permissions(home: &Path) {
    fs::create_dir_all(home.join("config/permissions")).expect("permission directory");
    fs::write(
        home.join("config/permissions/tier-agent.yaml"),
        "schema: 1\ngrants:\n  - action: session.stop\n    scope: self\n  - action: session.spawn\n    scope: machine\n",
    )
    .expect("tier actor permission set");
}

fn write_tier_agents(home: &Path) {
    write_tier_actor_permissions(home);
    for (name, binding, label) in [
        ("tier-xl", "runners:\n  - tier-codex", "Tier XL"),
        ("tier-grouped", "group: tier-lg", "Tier Grouped"),
    ] {
        let dir = home.join("config/profiles").join(name);
        fs::create_dir_all(&dir).expect("agent directory");
        fs::write(
            dir.join("profile.md"),
            format!(
                "---\nschema: 1\npermissions: global:tier-agent\n{binding}\nsummarizer: false\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: project\n  restart: never\n  auto_reap: true\n  project_activity: true\nworkspace:\n  kind: project\npresentation:\n  label: {label}\n---\n\nTier integration fixture.\n"
            ),
        )
        .expect("tier agent definition");
    }
    let engine = home.join("config/engine.yaml");
    let mut body = fs::read_to_string(&engine).expect("read engine config");
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body.push_str("runner_groups:\n  tier-lg: [tier-codex]\n");
    fs::write(&engine, body).expect("extend engine groups");
}

/// The xl gate these tests exercise is configured policy, not an engine
/// default: install the synthetic sol rule in the fixture home. The tests
/// call the endpoint as the agent session itself, with its own bearer,
/// exactly like `tm session respawn` from inside the session. Named-agent recipes
/// still bypass the tier rule.
fn write_tier_policy(home: &Path) {
    fs::write(
        home.join("policy.toml"),
        "[[runner.tier_rules]]\nname = \"sol-xhigh-max\"\nmodel_regex = \"(?i)sol\"\neffort_regex = \"^(xhigh|max|ultra)$\"\nuse_instead = \"--group lg\"\nreason = \"sol xhigh/max is xl-tier\"\nexcept_human = true\nallow_named_agent = true\nallow_documented_authority = true\n",
    )
    .expect("tier policy");
}

fn start_tier_original(home: &Path, agent: &str, effort: &str) -> (Child, Value) {
    start_tier_original_with_model(home, agent, effort, "gpt-6.1-sol")
}

fn start_tier_original_with_model(
    home: &Path,
    agent: &str,
    effort: &str,
    model: &str,
) -> (Child, Value) {
    let child = isolated_tm_command(home)
        .args([
            "_session",
            "--harness",
            "other",
            "--profile",
            agent,
            "--no-summarizer",
            "--slug",
            "tier-original",
            "--",
        ])
        .args(TIER_WORKER_ARGV)
        .env("TM_TEST_LAUNCH_CONTEXT", "tier-original")
        .env("TM_TEST_ACTOR_TOKEN_FILE", home.join("tier-actor-token"))
        .env("TM_RUNNER", "tier-codex")
        .env("TM_RUNNER_MODE", "control")
        .env(
            "TM_RUNNER_OPTIONS",
            serde_json::json!({"model": model, "effort": effort}).to_string(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start tier worker");
    let record = wait_for_record(home, None);
    assert_eq!(
        record["runner_options"]["effort"], effort,
        "fixture must record the requested effort: {record}"
    );
    wait_for_socket(Path::new(
        record["socket_path"].as_str().expect("socket path"),
    ));
    (child, record)
}

fn http_respawn(home: &Path, id: &str, body: Value) -> (reqwest::StatusCode, String) {
    let info: Value = serde_json::from_slice(
        &fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap()).unwrap(),
    )
    .unwrap();
    let addr = info["addr"].as_str().unwrap();
    let mut request = reqwest::blocking::Client::new()
        .post(format!("http://{addr}/api/sessions/{id}/respawn"))
        .timeout(Duration::from_secs(120))
        .json(&body);
    if let Some(token) = info["token"].as_str() {
        request = request.bearer_auth(token);
    }
    let response = request.send().expect("respawn request");
    let status = response.status();
    let text = response.text().expect("respawn body");
    (status, text)
}

/// Respawn as the original agent session itself. The worker publishes the
/// bearer the wrapper minted for it; presenting that id and token is the
/// same credential `tm session respawn` sends from inside the session.
fn http_respawn_as_agent(
    home: &Path,
    record: &Value,
    body: Value,
) -> (reqwest::StatusCode, String) {
    let actor_id = record["id"].as_str().expect("original id");
    let token_path = home.join("tier-actor-token");
    let started = Instant::now();
    let actor_token = loop {
        if let Ok(token) = fs::read_to_string(&token_path)
            && !token.is_empty()
        {
            break token;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "tier worker did not publish its actor token"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let info: Value = serde_json::from_slice(
        &fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap()).unwrap(),
    )
    .unwrap();
    let addr = info["addr"].as_str().unwrap();
    let mut request = reqwest::blocking::Client::new()
        .post(format!("http://{addr}/api/sessions/{actor_id}/respawn"))
        .timeout(Duration::from_secs(120))
        .header("x-team-machine-actor-id", actor_id)
        .header("x-team-machine-actor-token", actor_token)
        .json(&body);
    if let Some(token) = info["token"].as_str() {
        request = request.bearer_auth(token);
    }
    let response = request.send().expect("agent respawn request");
    let status = response.status();
    let text = response.text().expect("agent respawn body");
    (status, text)
}

fn assert_original_live(home: &Path, record: &Value) {
    let id = record["id"].as_str().expect("original id");
    assert!(
        std::os::unix::net::UnixStream::connect(record["socket_path"].as_str().unwrap()).is_ok(),
        "refused respawn stopped its original {id}"
    );
    assert_eq!(worker_ids(home), vec![id.to_string()]);
}

#[test]
fn standing_handoff_transfers_the_fixed_slug_and_profile_binding() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir(&home).unwrap();
    install_respawn_permissions(&home);
    let launcher = home.join("config/permissions/launcher.yaml");
    let permissions = fs::read_to_string(&launcher).unwrap();
    fs::write(
        launcher,
        format!("{permissions}  - action: session.permission.write\n    scope: network\n"),
    )
    .unwrap();
    write_tier_runner(&home);
    fs::rename(
        home.join("config/runners/tier-codex.yaml"),
        home.join("config/runners/codex.yaml"),
    )
    .unwrap();
    write_runner(&home, "standing-shell", "shell", &WORKER_ARGV, None);
    let engine = home.join("config/engine.yaml");
    let config = fs::read_to_string(&engine).unwrap();
    fs::write(
        engine,
        format!("{config}\nrunner_groups:\n  handoff-group: [standing-shell]\ncoordinator:\n  profile: global:coordinator\n  workspace: coordinator\n"),
    )
    .unwrap();
    let standing = home.join("config/profiles/coordinator");
    fs::create_dir(&standing).unwrap();
    fs::write(
        standing.join("profile.md"),
        "---\nschema: 1\npermissions: global:respawn\nrunners: [standing-shell, codex]\nsummarizer: false\nspawn_parenting: independent\nlifecycle:\n  activation: always\n  placement: machine\n  restart: never\n  auto_reap: false\n  project_activity: false\n  start: on-demand\nworkspace:\n  kind: state\npresentation:\n  label: Standing fixture\n---\n\nStanding handoff fixture.\n",
    )
    .unwrap();
    let handoff = home.join("handoff.md");
    fs::write(&handoff, "Continue the standing agent's work.").unwrap();
    let _daemon = Daemon::spawn(&home);
    struct StopWorkers<'a>(&'a Path);
    impl Drop for StopWorkers<'_> {
        fn drop(&mut self) {
            let _ = isolated_tm_command(self.0)
                .args(["profile", "stop", "coordinator"])
                .output();
            for id in worker_ids(self.0) {
                let _ = isolated_tm_command(self.0).args(["stop", &id]).output();
            }
        }
    }
    let _workers = StopWorkers(&home);
    let run = |args: &[&str]| {
        let output = isolated_tm_command(&home).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["profile", "start", "coordinator"]);
    let original = wait_for_slug(&home, "coordinator");
    assert_eq!(original["agent"], "global:coordinator");
    assert_eq!(original["lifecycle_managed"], true);
    let mut predecessor = original["id"].as_str().unwrap().to_string();

    for (selector, target, agent, runner) in [
        ("--who", "model:terra", "coordinator", "codex"),
        ("--group", "handoff-group", "coordinator", "standing-shell"),
        ("--profile", "global:respawn", "respawn", "respawn-shell"),
    ] {
        let successor = run(&[
            "session",
            "respawn",
            &predecessor,
            "--handoff",
            handoff.to_str().unwrap(),
            "--idle",
            "--quiet",
            selector,
            target,
        ]);
        let successor = successor.trim();
        assert_ne!(successor, predecessor);
        let record: Value = serde_json::from_slice(
            &fs::read(home.join(format!("sessions/{successor}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            record["agent"],
            format!("global:{agent}"),
            "{selector} {target}"
        );
        assert_eq!(record["runner"], runner, "{selector} {target}");
        assert_eq!(record["lifecycle_managed"], true);
        assert_eq!(record["slug"], "coordinator");
        assert_eq!(record["slug_pinned"], true);
        if runner == "codex" {
            assert_eq!(record["runner_options"]["model"], "gpt-6.1-terra");
        }
        let status: Value = serde_json::from_str(&run(&["profile", "status", agent, "--json"]))
            .expect("agent status JSON");
        assert_eq!(status["running"], true);
        assert_eq!(status["desired_machine_id"], record["machine_id"]);
        assert_eq!(status["session_ids"], serde_json::json!([successor]));
        predecessor = successor.to_owned();
    }
}

/// An explicit caller escalation into xl-tier refuses through the real
/// respawn path, before resolution finishes and before any stop: the
/// original stays live and no replacement exists.
#[test]
fn tier_respawn_refuses_explicit_escalation_and_keeps_original_live() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    write_tier_runner(&home);
    write_tier_agents(&home);
    write_tier_policy(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_tier_original(&home, "global:tier-xl", "high");
    let id = record["id"].as_str().expect("original id").to_string();

    let (status, text) = http_respawn_as_agent(
        &home,
        &record,
        serde_json::json!({"options": {"effort": "xhigh"}}),
    );
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{text}");
    assert!(
        text.contains("sol-xhigh-max"),
        "refusal names the tier rule: {text}"
    );
    assert_original_live(&home, &record);
    stop_worker(&home, &id);
    original.wait().expect("reap original worker");
}

/// An approved named-agent recipe keeps its inherited xl-tier through the
/// real respawn path: no caller escalation, no normalization.
#[test]
fn tier_respawn_keeps_approved_inheritance() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    write_tier_runner(&home);
    write_tier_agents(&home);
    write_tier_policy(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_tier_original(&home, "global:tier-xl", "xhigh");
    let id = record["id"].as_str().expect("original id").to_string();

    let (status, text) = http_respawn_as_agent(&home, &record, serde_json::json!({}));
    assert_eq!(status, reqwest::StatusCode::OK, "{text}");
    let body: Value = serde_json::from_str(&text).expect("respawn result json");
    assert_eq!(body["resumed"], false);
    original.wait().expect("reap original worker");

    let replacement = wait_for_record(&home, Some(&id));
    let replacement_id = replacement["id"].as_str().expect("replacement id");
    assert_eq!(
        replacement["runner_options"]["effort"], "xhigh",
        "approved inheritance must keep its effort: {replacement}"
    );
    stop_worker(&home, replacement_id);
}

/// Coordinator tier fixture: the coordinator agent exposes the tier runner
/// explicitly, so a caller effort override escalates exactly like an
/// approved-recipe override on an ordinary session.
fn write_tier_coordinator_agent(home: &Path) {
    write_tier_actor_permissions(home);
    let dir = home.join("config/profiles/coordinator");
    fs::create_dir_all(&dir).expect("coordinator agent directory");
    fs::write(
        dir.join("profile.md"),
        "---\nschema: 1\npermissions: global:tier-agent\nrunners:\n  - tier-codex\nsummarizer: false\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: project\n  restart: never\n  auto_reap: true\n  project_activity: true\nworkspace:\n  kind: project\npresentation:\n  label: Tier Coordinator\n---\n\nTier coordinator fixture.\n",
    )
    .expect("coordinator agent definition");
}

fn start_tier_coordinator_original(home: &Path) -> (Child, Value) {
    let child = isolated_tm_command(home)
        .args([
            "_session",
            "--harness",
            "other",
            "--profile",
            "global:coordinator",
            "--no-summarizer",
            "--slug",
            "tier-coordinator-original",
            "--",
        ])
        .args(TIER_WORKER_ARGV)
        .env("TM_TEST_LAUNCH_CONTEXT", "tier-coordinator-original")
        .env("TM_TEST_ACTOR_TOKEN_FILE", home.join("tier-actor-token"))
        .env("TM_RUNNER", "tier-codex")
        .env("TM_RUNNER_MODE", "control")
        .env(
            "TM_RUNNER_OPTIONS",
            serde_json::json!({"model": "gpt-6.1-sol", "effort": "high"}).to_string(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start tier coordinator worker");
    let record = wait_for_record(home, None);
    assert_eq!(
        record["agent"], "global:coordinator",
        "fixture must record the coordinator binding: {record}"
    );
    assert_eq!(
        record["runner_options"]["effort"], "high",
        "fixture must record the requested effort: {record}"
    );
    wait_for_socket(Path::new(
        record["socket_path"].as_str().expect("socket path"),
    ));
    (child, record)
}

/// A non-human coordinator respawn carrying an explicit xl-tier effort
/// override must refuse through the real daemon path before any stop: the
/// coordinator keeps its authenticated caller's authority, never a
/// synthesized human principal.
#[test]
fn tier_coordinator_respawn_refuses_explicit_escalation_and_keeps_original_live() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create Team Machine home");
    install_respawn_permissions(&home);
    write_tier_runner(&home);
    write_tier_coordinator_agent(&home);
    write_tier_policy(&home);
    let _daemon = Daemon::spawn(&home);
    let (mut original, record) = start_tier_coordinator_original(&home);
    let id = record["id"].as_str().expect("original id").to_string();

    let (status, text) = http_respawn_as_agent(
        &home,
        &record,
        serde_json::json!({"options": {"effort": "xhigh"}}),
    );
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{text}");
    assert!(
        text.contains("sol-xhigh-max"),
        "refusal names the tier rule: {text}"
    );
    assert_original_live(&home, &record);
    stop_worker(&home, &id);
    original.wait().expect("reap original worker");
}

// ---- workspace relocation (`tm session respawn --resume --cwd`) ----

const RELOCATE_NATIVE: &str = "claude-native-relocate";

/// A claude stand-in that resumes by working directory like the real one: it
/// reads its thread from `projects/<cwd key>/<native>.jsonl` under its config
/// home, and reports the directory it runs in and whether it found the thread.
const FAKE_CLAUDE_RELOCATE: &str = r#"#!/bin/sh
native=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--resume" ]; then native="$2"; fi
  shift
done
here=$(pwd -P)
key=$(printf '%s' "$here" | sed 's/[^A-Za-z0-9]/-/g')
thread="$CLAUDE_CONFIG_DIR/projects/$key/$native.jsonl"
echo "RELOCATE_CWD=$here"
if [ -f "$thread" ]; then echo "RELOCATE_THREAD=$(cat "$thread")"; else echo "RELOCATE_THREAD=missing"; fi
echo "❯ ready"
sleep 60
"#;

fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(path: &Path, seed: &str) {
    fs::create_dir_all(path).expect("repo dir");
    git_in(path, &["init", "-q", "-b", "main"]);
    fs::write(path.join("tracked.txt"), format!("{seed}\n")).expect("tracked file");
    git_in(path, &["add", "tracked.txt"]);
    git_in(path, &["commit", "-qm", seed]);
}

/// A tree prepared the supported way, as the operator does before relocating.
fn managed_tree(home: &Path, repo: &Path, slug: &str) -> PathBuf {
    let output = isolated_tm_command(home)
        .current_dir(repo)
        .args([
            "worktree",
            "add",
            slug,
            "--project",
            repo.to_str().unwrap(),
            "--base",
            "HEAD",
            "--detach",
            "--no-hydrate",
            "--json",
        ])
        .output()
        .expect("prepare managed tree");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).expect("worktree json");
    fs::canonicalize(value["path"].as_str().expect("worktree path")).expect("canonical tree")
}

struct RelocateFixture {
    _sandbox: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    claude_home: PathBuf,
    path: String,
}

fn relocate_fixture() -> RelocateFixture {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    let bin = sandbox.path().join("bin");
    fs::create_dir_all(&home).expect("create Team Machine home");
    fs::create_dir_all(&bin).expect("create bin");
    install_respawn_permissions(&home);
    let claude = bin.join("claude");
    fs::write(&claude, FAKE_CLAUDE_RELOCATE).expect("write fake claude");
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut fs::metadata(&claude).unwrap().permissions(),
        0o755,
    );
    fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("make fake claude executable");
    write_runner(
        &home,
        "respawn-claude",
        "claude",
        &[claude.to_str().unwrap()],
        Some("claude"),
    );
    // this stand-in emits a terminal prompt, not the provider control protocol.
    let runner_path = home.join("config/runners/respawn-claude.yaml");
    let mut runner: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&runner_path).unwrap()).unwrap();
    runner["mode"] = serde_yaml::Value::String("terminal".into());
    fs::write(runner_path, serde_yaml::to_string(&runner).unwrap()).unwrap();
    let repo = fs::canonicalize(sandbox.path())
        .expect("canonical sandbox")
        .join("repo");
    init_repo(&repo, "seed");
    let claude_home = home.join("recorded-claude-home");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    RelocateFixture {
        _sandbox: sandbox,
        home,
        repo,
        claude_home,
        path,
    }
}

/// A claude-harness session running in `cwd` whose native thread lives where
/// claude keeps it for that directory.
fn start_claude_in(
    fixture: &RelocateFixture,
    cwd: &Path,
    slug: &str,
    script: &str,
) -> (Child, Value) {
    let home = &fixture.home;
    let account = serde_json::json!({
        "provider": "claude", "requested": "active", "strategy": "round_robin",
        "pool": ["oss"], "name": "oss", "home": fixture.claude_home,
        "status_at_start": "active"
    });
    let child = isolated_tm_command(home)
        .current_dir(cwd)
        .args([
            "_session",
            "--config-cwd",
            fixture.repo.to_str().unwrap(),
            "--harness",
            "other",
            "--profile",
            "global:respawn",
            "--no-summarizer",
            "--slug",
            slug,
            "--",
            "/bin/sh",
            "-c",
            script,
        ])
        .env("TM_RUNNER", "respawn-claude")
        .env("TM_RUNNER_MODE", "terminal")
        .env("TM_LAUNCH_ACCOUNT_JSON", account.to_string())
        .env("CLAUDE_CONFIG_DIR", &fixture.claude_home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start source session");
    let mut record = wait_for_slug(home, slug);
    wait_for_socket(Path::new(record["socket_path"].as_str().expect("socket")));
    let id = record["id"].as_str().unwrap().to_string();
    record["harness"] = Value::String("claude".into());
    record["harness_session_id"] = Value::String(RELOCATE_NATIVE.into());
    record["runner"] = Value::String("respawn-claude".into());
    fs::write(
        home.join("sessions").join(format!("{id}.json")),
        serde_json::to_vec_pretty(&record).unwrap(),
    )
    .expect("record claude thread identity");
    let key: String = record["cwd"]
        .as_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let project = fixture.claude_home.join("projects").join(key);
    fs::create_dir_all(&project).expect("source project dir");
    fs::write(
        project.join(format!("{RELOCATE_NATIVE}.jsonl")),
        "thread-turn-one\n",
    )
    .expect("native thread");
    (child, record)
}

fn wait_until_idle(home: &Path, id: &str) {
    let started = Instant::now();
    while read_record(home, id)["state"] != "idle" {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "session never went idle: {}",
            read_record(home, id)["state"]
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn relocate(fixture: &RelocateFixture, id: &str, target: &Path) -> std::process::Output {
    isolated_tm_command(&fixture.home)
        .args([
            "session",
            "respawn",
            id,
            "--resume",
            "--cwd",
            target.to_str().unwrap(),
            "--quiet",
        ])
        .env("PATH", &fixture.path)
        .output()
        .expect("relocate")
}

fn refused_with(output: &std::process::Output, needle: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "relocation was accepted: {stderr}"
    );
    assert!(stderr.contains(needle), "wanted `{needle}` in: {stderr}");
}

fn assert_untouched(fixture: &RelocateFixture, before: &Value) {
    let id = before["id"].as_str().unwrap();
    assert_original_live(&fixture.home, before);
    let after = read_record(&fixture.home, id);
    assert_eq!(after["pid"], before["pid"], "refusal restarted the session");
    assert_eq!(after["cwd"], before["cwd"]);
}

#[test]
fn relocation_continues_the_same_thread_in_a_prepared_internal_tree() {
    let fixture = relocate_fixture();
    let home = &fixture.home;
    let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
    let source = managed_tree(home, &fixture.repo, "relocate-source");
    let target = managed_tree(home, &fixture.repo, "relocate-target");
    // the source holds work only it has: a changed tracked file, an untracked
    // file, and a detached head. relocation must leave all three alone.
    fs::write(source.join("tracked.txt"), "edited in the source\n").unwrap();
    fs::write(source.join("untracked.txt"), "only here\n").unwrap();
    let source_head = git_in(&source, &["rev-parse", "HEAD"]);

    let busy_forever = "while :; do sleep 1; done";
    let (mut original, record) = start_claude_in(&fixture, &source, "relocate-me", busy_forever);
    let id = record["id"].as_str().unwrap().to_string();
    let mut child = isolated_tm_command(home)
        .current_dir(&source)
        .args([
            "_session",
            "--harness",
            "other",
            "--profile",
            "global:respawn",
            "--no-summarizer",
            "--slug",
            "relocate-child",
            "--parent-id",
            &id,
            "--",
            "/bin/sh",
            "-c",
            busy_forever,
        ])
        .env("TM_RUNNER", "respawn-shell")
        .env("TM_RUNNER_MODE", "control")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start child");
    let child_record = wait_for_slug(home, "relocate-child");
    let child_id = child_record["id"].as_str().unwrap().to_string();
    wait_for_socket(Path::new(child_record["socket_path"].as_str().unwrap()));
    wait_until_idle(home, &id);

    let output = relocate(&fixture, &id, &target);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    original.wait().expect("reap source wrapper");
    assert_eq!(std::str::from_utf8(&output.stdout).unwrap().trim(), id);

    let moved = read_record(home, &id);
    assert_eq!(moved["cwd"].as_str(), target.to_str(), "record: {moved}");
    // the record learns its native id from the harness's own capture, which
    // this stand-in does not produce; the replacement was launched on it.
    assert!(
        moved["command"]
            .to_string()
            .contains(&format!("--resume\",\"{RELOCATE_NATIVE}")),
        "replacement did not resume the recorded thread: {}",
        moved["command"]
    );
    for field in ["slug", "parent_id", "runner"] {
        assert_eq!(moved[field], record[field], "{field} changed");
    }
    // the account is the same one, re-resolved the way every resume does.
    assert_eq!(
        moved["launch_account"]["name"],
        record["launch_account"]["name"]
    );
    assert_eq!(
        moved["launch_account"]["home"]
            .as_str()
            .map(|h| h.trim_start_matches("/private")),
        record["launch_account"]["home"]
            .as_str()
            .map(|h| h.trim_start_matches("/private"))
    );
    wait_for_socket(Path::new(moved["socket_path"].as_str().unwrap()));
    let log = PathBuf::from(moved["pty_log_path"].as_str().unwrap());
    let started = Instant::now();
    let transcript = loop {
        let text = fs::read_to_string(&log).unwrap_or_default();
        if text.contains("RELOCATE_THREAD=") {
            break text;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "no resume output: {text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        transcript.contains(&format!("RELOCATE_CWD={}", target.display())),
        "the replacement did not run in the internal tree: {transcript}"
    );
    assert!(
        transcript.contains("RELOCATE_THREAD=thread-turn-one"),
        "the replacement did not find its own thread: {transcript}"
    );

    // the source tree and its thread are exactly as they were.
    assert_eq!(
        fs::read_to_string(source.join("tracked.txt")).unwrap(),
        "edited in the source\n"
    );
    assert_eq!(
        fs::read_to_string(source.join("untracked.txt")).unwrap(),
        "only here\n"
    );
    assert_eq!(git_in(&source, &["rev-parse", "HEAD"]), source_head);
    assert!(
        git_in(&source, &["status", "--porcelain"]).contains("untracked.txt"),
        "source lost its untracked file"
    );
    let original_thread = fixture
        .claude_home
        .join("projects")
        .join(
            record["cwd"]
                .as_str()
                .unwrap()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
        )
        .join(format!("{RELOCATE_NATIVE}.jsonl"));
    assert_eq!(
        fs::read_to_string(original_thread).unwrap(),
        "thread-turn-one\n"
    );

    // the detached child followed the id and kept running.
    assert_eq!(
        read_record(home, &child_id)["parent_id"].as_str(),
        Some(id.as_str())
    );
    assert!(
        child.try_wait().expect("poll child").is_none(),
        "child was stopped"
    );

    // the new tree is held by the session like any launch into a managed tree.
    let porcelain = git_in(&target, &["worktree", "list", "--porcelain"]);
    assert!(
        porcelain.contains(&format!("locked team-machine:{id}")),
        "target not attached to the session: {porcelain}"
    );
    stop_worker(home, &id);
    let _ = child.wait();
}

#[test]
fn relocation_refuses_a_session_with_work_in_flight() {
    let fixture = relocate_fixture();
    let home = &fixture.home;
    let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
    let source = managed_tree(home, &fixture.repo, "busy-source");
    let target = managed_tree(home, &fixture.repo, "busy-target");
    // output that never settles keeps the session working.
    let (mut original, record) = start_claude_in(
        &fixture,
        &source,
        "busy-me",
        "while :; do echo working; sleep 0.1; done",
    );
    let id = record["id"].as_str().unwrap().to_string();
    let started = Instant::now();
    while read_record(home, &id)["state"] == "idle" {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "session never started working"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    refused_with(&relocate(&fixture, &id, &target), "once it is idle");
    assert_untouched(&fixture, &record);
    stop_worker(home, &id);
    original.wait().expect("reap source wrapper");
}

#[test]
fn relocation_never_resumes_a_stale_copy_of_the_thread_at_the_target() {
    let fixture = relocate_fixture();
    let home = &fixture.home;
    let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
    let source = managed_tree(home, &fixture.repo, "stale-source");
    let target = managed_tree(home, &fixture.repo, "stale-target");
    let (mut original, record) =
        start_claude_in(&fixture, &source, "stale-me", "while :; do sleep 1; done");
    let id = record["id"].as_str().unwrap().to_string();
    wait_until_idle(home, &id);

    // an earlier move left an older copy of the same native id under the
    // target's key, and the source has taken turns since.
    let project = |cwd: &str| {
        fixture
            .claude_home
            .join("projects")
            .join(cwd.replace(|c: char| !c.is_ascii_alphanumeric(), "-"))
            .join(format!("{RELOCATE_NATIVE}.jsonl"))
    };
    let source_thread = project(record["cwd"].as_str().unwrap());
    let target_thread = project(target.to_str().unwrap());
    let current = "thread-turn-one\nthread-turn-two\n";
    fs::write(&source_thread, current).unwrap();
    fs::create_dir_all(target_thread.parent().unwrap()).unwrap();
    fs::write(&target_thread, "stale-divergent-history\n").unwrap();

    // divergent history is refused before the stop and kept as it was.
    refused_with(&relocate(&fixture, &id, &target), "different copy");
    assert_untouched(&fixture, &record);
    assert_eq!(
        fs::read_to_string(&target_thread).unwrap(),
        "stale-divergent-history\n"
    );
    assert_eq!(fs::read_to_string(&source_thread).unwrap(), current);

    // an identical copy at the target is the same file, so the move proceeds.
    fs::write(&target_thread, current).unwrap();
    let output = relocate(&fixture, &id, &target);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    original.wait().expect("reap source wrapper");
    let moved = read_record(home, &id);
    let log = PathBuf::from(moved["pty_log_path"].as_str().unwrap());
    let started = Instant::now();
    let transcript = loop {
        let text = fs::read_to_string(&log).unwrap_or_default();
        if text.contains("RELOCATE_THREAD=") && text.contains("thread-turn-two") {
            break text;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "no resume output: {text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(transcript.contains(&format!("RELOCATE_CWD={}", target.display())));
    stop_worker(home, &id);
}

#[test]
fn missing_cwd_continues_the_native_claude_thread_in_the_project() {
    for verb in ["resume", "respawn"] {
        let fixture = relocate_fixture();
        let home = &fixture.home;
        let _daemon = Daemon::spawn_with_path(home, Some(&fixture.path));
        let source = fixture.repo.join("removed-directory");
        fs::create_dir(&source).unwrap();
        let (mut original, record) = start_claude_in(&fixture, &source, "missing-cwd", "sleep 60");
        let id = record["id"].as_str().unwrap();
        finish_worker(home, id);
        original.wait().unwrap();
        fs::remove_dir(&source).unwrap();
        let mut command = isolated_tm_command(home);
        command
            .current_dir(&fixture.repo)
            .env("PATH", &fixture.path)
            .args(["session", verb, id]);
        if verb == "respawn" {
            command.args(["--resume", "--quiet"]);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{verb}: {output:?}\ndaemon: {}",
            fs::read_to_string(home.join("test-daemon.log")).unwrap_or_default()
        );
        let resumed = read_record(home, id);
        stop_worker(home, id);
        assert_eq!(resumed["cwd"], fixture.repo.to_str().unwrap());
        assert!(resumed["command"].to_string().contains(RELOCATE_NATIVE));
        assert_eq!(resumed["parent_id"], record["parent_id"]);
        let thread = |cwd: &str| {
            fixture
                .claude_home
                .join("projects")
                .join(cwd.replace(|c: char| !c.is_ascii_alphanumeric(), "-"))
                .join(format!("{RELOCATE_NATIVE}.jsonl"))
        };
        assert_eq!(
            fs::read_to_string(thread(source.to_str().unwrap())).unwrap(),
            "thread-turn-one\n"
        );
        assert_eq!(
            fs::read_to_string(thread(fixture.repo.to_str().unwrap())).unwrap(),
            "thread-turn-one\n"
        );
    }
}
