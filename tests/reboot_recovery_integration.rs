//! Daemon boot after a machine reboot resumes every session that was running
//! under its exact Team Machine id with native context, with no manual
//! `tm session respawn`. The fixture models a reboot by killing a live wrapper and
//! restarting the daemon: sockets dead, leader dead, durable record intact.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

#[path = "support/daemon.rs"]
#[allow(dead_code)]
mod daemon_support;
mod support;

/// Provider-native thread the "running" session had joined before the reboot.
const NATIVE_ID: &str = "pi-reboot-native-1";

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn install_recovery_fixture(home: &Path, fake_pi: &Path) {
    fs::create_dir_all(home.join("config/agents/reboot")).expect("agent directory");
    fs::create_dir_all(home.join("config/principals")).expect("principal directory");
    let grants = [
        "session.spawn",
        "session.control",
        "session.send",
        "session.stop",
        "fleet.observe",
    ]
    .map(|action| serde_json::json!({"action": action, "scope": "network"}));
    let fleet = serde_json::json!({
        "providers": {"reboot-pi": {
            "adapter": "pi", "command": [fake_pi], "mode": "control",
            "capture_provider_raw": false, "presentation": {"label": "Reboot"}
        }},
        "permissions": {"reboot": {"grants": []}, "launcher": {"grants": grants}}
    });
    fs::write(
        home.join("config/fleet.ts"),
        format!(
            "import {{ defineFleet }} from 'team-machine'\nexport default defineFleet({fleet})\n"
        ),
    )
    .expect("fixture fleet");
    fs::write(
        home.join("config/agents/reboot/agent.ts"),
        "import { defineAgent } from 'team-machine'\nexport default defineAgent({ model: 'reboot-pi', permissions: 'reboot', sidecars: false, reap: true })\n",
    )
    .expect("reboot agent definition");
    fs::write(
        home.join("config/principals/local.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
    )
    .expect("local CLI principal");
    support::install_fixture_contract(&tm_exe(), home);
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

struct Daemon {
    child: Child,
    pid: u32,
}

impl Daemon {
    fn spawn_with_path(home: &Path, path: Option<&str>, os_boot_ms: Option<u64>) -> Self {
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
            .env(
                "TM_TEST_MACHINE_LOAD_JSON",
                daemon_support::TEST_MACHINE_LOAD_JSON,
            )
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                fs::File::create(home.join("daemon-stdout.log")).expect("daemon log file"),
            ))
            .stderr(Stdio::from(
                fs::File::create(home.join("daemon-stderr.log")).expect("daemon log file"),
            ));
        if let Some(path) = path {
            command.env("PATH", path);
        }
        // simulated OS boot clock: the fixture cannot reboot the machine, so
        // a genuine reboot loss is a session that started before this mark.
        // must not postdate the daemon invocation that reads it.
        if let Some(boot_ms) = os_boot_ms {
            command.env("TM_TEST_RECOVERY_OS_BOOT_MS", boot_ms.to_string());
        }
        let prior_pid =
            fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap())
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|info| info["pid"].as_u64());
        let child = command.spawn().expect("start isolated daemon");
        // wait for a FRESH serve.info: the previous boot's file lingers, so
        // presence alone cannot prove this daemon came up (a pidfile refusal
        // would look ready while nothing resumed).
        let started = Instant::now();
        let pid = loop {
            if let Some(pid) =
                fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap())
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .and_then(|info| info["pid"].as_u64())
                && Some(pid) != prior_pid
            {
                break pid as u32;
            }
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "isolated daemon never became ready"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        daemon_support::install_daemon_client_authority(home);
        Self { child, pid }
    }

    fn kill_preserving_info(&mut self) {
        self.child.kill().expect("kill isolated daemon");
        self.child.wait().expect("reap isolated daemon");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for_worker(home: &Path) -> Value {
    wait_for_worker_slug(home, "reboot-original")
}

fn wait_for_worker_slug(home: &Path, slug: &str) -> Value {
    // wait for OUR worker by slug: the daemon can also run a coordinator
    // worker in this home, and grabbing the first worker record would patch
    // (and kill-watch) the wrong session.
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
                    && record["kind"] == "worker"
                    && record["slug"].as_str() == Some(slug)
                {
                    return record;
                }
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "worker record never appeared"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Find a session record by id wherever the daemon left it: the live dir or
/// any scope archive. A refused recovery launches nothing, and the normal
/// reconcile may relocate (never rewrite) the record.
fn find_record(home: &Path, id: &str) -> Value {
    let live = home.join("sessions").join(format!("{id}.json"));
    if let Some(record) = fs::read(&live)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    {
        return record;
    }
    if let Ok(scopes) = fs::read_dir(home.join("scopes")) {
        for scope in scopes.flatten() {
            let archived = scope.path().join(format!("sessions/{id}.json"));
            if let Some(record) = fs::read(&archived)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            {
                return record;
            }
        }
    }
    panic!("record {id} found neither live nor archived");
}

/// The harness-native resume argv a recovered pi session relaunches with.
fn pi_resume_argv(fake_pi: &Path) -> Value {
    serde_json::json!([fake_pi.to_str().unwrap(), "--session", NATIVE_ID])
}

/// Assert a session was NOT recovered: its command is not the native resume
/// argv and it has no live control socket. Polls so a slow buggy resume has
/// time to betray itself; a refused recovery stays refused the whole window.
fn assert_not_resumed(home: &Path, id: &str, resume_argv: &Value, what: &str) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        let record = find_record(home, id);
        assert_ne!(
            record["command"], *resume_argv,
            "{what}: session {id} was relaunched through the native resume argv"
        );
        assert!(
            !record["socket_path"].as_str().is_some_and(socket_live),
            "{what}: session {id} has a live control socket after boot"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn socket_live(path: &str) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// SIGKILL the session's whole process tree: the recorded agent pid, the
/// recorded wrapper pid, and every descendant of either (an orphaned wrapper
/// finalizes the record with an exit code when its agent dies, which would
/// archive the record before the next boot ever sees it). Only the pids in
/// this session's tree are signalled, never a broad kill.
fn murder_session_tree(record: &Value) {
    let mut roots = Vec::new();
    if let Some(pid) = record["pid"].as_u64() {
        roots.push(pid as u32);
    }
    if let Some(pid) = record["wrapper_pid"].as_u64() {
        roots.push(pid as u32);
    }
    assert!(!roots.is_empty(), "reboot record names session processes");
    assert!(
        roots.iter().all(|pid| *pid > 1),
        "reboot record has real pids"
    );
    // descendants via the ppid table, read-only.
    let tree = process_tree_under(&roots);
    murder_pids(&tree);
}

/// All pids at or below `roots` in the ppid table.
fn process_tree_under(roots: &[u32]) -> Vec<u32> {
    let table = std::process::Command::new("ps")
        .args(["-eo", "pid,ppid"])
        .output()
        .expect("ps pid table");
    let rows = String::from_utf8_lossy(&table.stdout);
    let mut tree: Vec<u32> = roots.to_vec();
    let mut grew = true;
    while grew {
        grew = false;
        for line in rows.lines().skip(1) {
            let mut parts = line.split_whitespace();
            let (Some(pid), Some(ppid)) = (parts.next(), parts.next()) else {
                continue;
            };
            let (Ok(pid), Ok(ppid)) = (pid.parse::<u32>(), ppid.parse::<u32>()) else {
                continue;
            };
            if tree.contains(&ppid) && !tree.contains(&pid) {
                tree.push(pid);
                grew = true;
            }
        }
    }
    tree
}

/// SIGKILL every process still holding the fixture home in its argv (a reboot
/// kills the coordinators, fanouts, and tails from the previous boot too, not
/// just the rebooted session's tree). Only the pids ps names are signalled,
/// never the test itself and never pid 1.
fn murder_home_processes(home: &std::path::Path) {
    let home_mark = home.to_string_lossy().into_owned();
    let table = std::process::Command::new("ps")
        .args(["-eo", "pid,args"])
        .output()
        .expect("ps args table");
    let mut tree = Vec::new();
    for line in String::from_utf8_lossy(&table.stdout).lines() {
        let mut parts = line.split_whitespace();
        if let Some(pid) = parts.next()
            && let Ok(pid) = pid.parse::<u32>()
            && line.contains(&home_mark)
        {
            tree.push(pid);
        }
    }
    murder_pids(&tree);
}

/// SIGKILL exactly `tree` (specific pids only, never us, never pid 1), then
/// wait until every entry is gone or defunct.
fn murder_pids(tree: &[u32]) {
    fn pid_live(pid: u32) -> bool {
        (unsafe { libc::kill(pid as i32, 0) }) == 0
    }
    let me = std::process::id();
    for pid in tree {
        if *pid != me && *pid > 1 && pid_live(*pid) {
            unsafe {
                libc::kill(*pid as i32, libc::SIGKILL);
            };
        }
    }
    let murdered = Instant::now();
    loop {
        // a murdered child of the still-alive CLI reads as a zombie until
        // the CLI is reaped below: gone or defunct both mean it can never
        // finalize the record again.
        let table = std::process::Command::new("ps")
            .args(["-eo", "pid,stat"])
            .output()
            .expect("ps stat table");
        let rows = String::from_utf8_lossy(&table.stdout);
        let mut states = std::collections::HashMap::new();
        for line in rows.lines().skip(1) {
            let mut parts = line.split_whitespace();
            if let (Some(pid), Some(stat)) = (parts.next(), parts.next())
                && let Ok(pid) = pid.parse::<u32>()
            {
                states.insert(pid, stat.to_string());
            }
        }
        if tree
            .iter()
            .all(|pid| states.get(pid).is_none_or(|stat| stat.starts_with('Z')))
        {
            break;
        }
        assert!(
            murdered.elapsed() < Duration::from_secs(10),
            "murdered session tree never died: {tree:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn tail_daemon_log(home: &Path) -> String {
    // tracing goes to stdout, `[tm serve]` markers to stderr; the second boot
    // truncates both, so the lines below are the rebooted daemon's own story.
    // recovery runs once at boot, so its lines scroll far above any tail:
    // surface every recovery line plus the closing tail.
    let mut text =
        String::from_utf8_lossy(&fs::read(home.join("daemon-stdout.log")).unwrap_or_default())
            .into_owned();
    text.push_str(&String::from_utf8_lossy(
        &fs::read(home.join("daemon-stderr.log")).unwrap_or_default(),
    ));
    // tracing decorates with ANSI colors; strip them for readable output.
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        if char == '\u{1b}' {
            for char in chars.by_ref() {
                if char == 'm' {
                    break;
                }
            }
        } else {
            clean.push(char);
        }
    }
    let mut out = Vec::new();
    for line in clean.lines() {
        let lower = line.to_lowercase();
        if lower.contains("startup recovery")
            || lower.contains("startup-recovery-debug")
            || lower.contains("resumed session")
            || lower.contains("resume failed")
            || lower.contains("respawn")
            || lower.contains("adopt")
        {
            out.push(line.to_string());
        }
    }
    let lines: Vec<&str> = clean.lines().collect();
    let start = lines.len().saturating_sub(10);
    out.push("--- tail ---".to_string());
    out.extend(lines[start..].iter().map(|line| line.to_string()));
    out.push("--- log files ---".to_string());
    if let Ok(entries) = fs::read_dir(home) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("daemon-"))
            {
                out.push(format!(
                    "log: {} {} bytes",
                    path.display(),
                    fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0)
                ));
            }
        }
    }
    out.push("--- recovery ---".to_string());
    let stdout = fs::read(home.join("daemon-stdout.log")).unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout);
    for line in stdout.lines() {
        if line.contains("startup recovery") {
            out.push(line.to_string());
        }
    }
    let stderr = fs::read(home.join("daemon-stderr.log")).unwrap_or_default();
    for line in String::from_utf8_lossy(&stderr).lines() {
        if line.contains("startup recovery") {
            out.push(line.to_string());
        }
    }
    out.push("--- archives ---".to_string());
    if let Ok(scopes) = fs::read_dir(home.join("scopes")) {
        for scope in scopes.flatten() {
            let dir = scope.path().join("sessions");
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let summary = fs::read(entry.path())
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                        .map(|record| {
                            format!(
                                "id={} agent={} harness={} runner={} native={} state={} exited={} finished={} reason={} command={}",
                                record["id"], record["agent"], record["harness"], record["runner"], record["harness_session_id"], record["state"], record["exited_at_ms"], record["finished_at_ms"], record["exit_reason"], record["command"],
                            )
                        })
                        .unwrap_or_else(|| "unreadable".to_string());
                    out.push(format!("archive: {} {summary}", entry.path().display()));
                }
            }
        }
    }
    out.join("\n")
}

/// Wait for the rebooted session to come back: same Team Machine id, relaunched
/// through the harness-native resume argv, with a live control socket.
fn wait_for_resumed(
    home: &Path,
    id: &str,
    argv: &Value,
    daemon1_pid: u32,
    daemon2_pid: u32,
) -> Value {
    let started = Instant::now();
    loop {
        let path = home.join("sessions").join(format!("{id}.json"));
        if let Some(record) = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            && record["command"] == *argv
            && record["socket_path"].as_str().is_some_and(socket_live)
        {
            return record;
        }
        if started.elapsed() >= Duration::from_secs(60) {
            panic!(
                "rebooted session never resumed under its exact id with native context\ndaemon1={daemon1_pid} daemon2={daemon2_pid}\nsessions: {:?}\nlog tail:\n{}",
                fs::read_dir(home.join("sessions"))
                    .map(|entries| entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect::<Vec<_>>())
                    .unwrap_or_default(),
                tail_daemon_log(home),
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn reboot_recovery_resumes_a_running_session_under_its_exact_id() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    let bin = sandbox.path().join("bin");
    fs::create_dir_all(&home).expect("create Team Machine home");
    fs::create_dir_all(&bin).expect("create bin");
    let fake_pi = bin.join("pi");
    fs::write(&fake_pi, "#!/bin/sh\necho fake-pi-ready\nsleep 600\n").expect("write fake pi");
    let mut permissions = fs::metadata(&fake_pi)
        .expect("fake pi metadata")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&fake_pi, permissions).expect("make fake pi executable");
    install_recovery_fixture(&home, &fake_pi);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let mut daemon = Some(Daemon::spawn_with_path(&home, Some(&path), None));
    let daemon1_pid = daemon.as_ref().expect("daemon1").pid;
    let mut original = isolated_tm_command(&home)
        .args([
            "_session",
            "--harness",
            "other",
            "--profile",
            "global:reboot",
            "--no-summarizer",
            "--slug",
            "reboot-original",
            "--",
            fake_pi.to_str().unwrap(),
        ])
        .env("TM_RUNNER", "reboot-pi")
        .env("TM_RUNNER_MODE", "control")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start original worker");
    let record = wait_for_worker(&home);
    let id = record["id"].as_str().expect("original id").to_string();
    assert_eq!(record["runner"].as_str(), Some("reboot-pi"));
    let socket = record["socket_path"]
        .as_str()
        .expect("original socket")
        .to_string();
    let started = Instant::now();
    while !socket_live(&socket) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "original worker socket never became ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // the reboot: the daemon dies first and fully (its ticks stop with it,
    // so nothing observes what follows), then every surviving process dies
    // unobserved, the way a reboot murders them with no daemon around to
    // archive. killing the wrapper first instead would let the live daemon
    // archive the record before the reboot, which is not a reboot at all.
    daemon.take().expect("daemon1").kill_preserving_info();
    // a reboot murders every session process with no daemon around to watch:
    // the agent, the wrapper (which would otherwise finalize the record with
    // an exit code the moment the agent dies), and any orphaned descendants.
    // murdering only the agent lets the surviving wrapper archive the record
    // before the next boot, which is not a reboot at all.
    murder_session_tree(&record);
    // the viewport CLI may own session processes the record does not name
    // (a foreground wrapper): murder its whole subtree first, then reap it.
    let cli_tree: Vec<u32> = process_tree_under(&[original.id()])
        .into_iter()
        .filter(|pid| *pid != original.id())
        .collect();
    murder_pids(&cli_tree);
    original.kill().expect("kill original wrapper");
    original.wait().expect("reap original wrapper");
    // everything else from the previous boot (coordinators, fanouts, tails)
    // dies in the reboot too: an orphaned coordinator reconciling direct
    // from disk would archive the record before the next boot sees it. match
    // the sandbox root, since argv carries the bin path, not the home path.
    murder_home_processes(sandbox.path());
    let mut stored: Value = serde_json::from_slice(
        &fs::read(home.join("sessions").join(format!("{id}.json"))).expect("original record"),
    )
    .expect("parse original record");
    assert_eq!(stored["state"].as_str(), Some("running"));
    stored["harness"] = Value::String("pi".to_string());
    stored["harness_session_id"] = Value::String(NATIVE_ID.to_string());
    stored["launch_account"] = Value::Null;
    fs::write(
        home.join("sessions").join(format!("{id}.json")),
        serde_json::to_vec_pretty(&stored).expect("serialize reboot record"),
    )
    .expect("write reboot record");

    // prove the reboot record is on disk before the next boot reads it.
    let reboot_path = home.join("sessions").join(format!("{id}.json"));
    let reboot_bytes = fs::read(&reboot_path).expect("reboot record present");
    // watch the live dir from a background thread until the rebooted daemon
    // reports: this pins the exact millisecond the record disappears, if it
    // disappears before recovery can read it.
    // fast inode-level poll: catches a delete+recreate flap (different ino)
    // that a 50ms presence check would miss, and timestamps the archive's
    // appearance against the live file's disappearance.
    let poll_home = home.to_path_buf();
    let poll_id = id.clone();
    let poller = std::thread::spawn(move || {
        use std::os::unix::fs::MetadataExt;
        let start = Instant::now();
        let mut last = String::new();
        while start.elapsed() < Duration::from_secs(20) {
            let live_path = poll_home.join("sessions").join(format!("{poll_id}.json"));
            let live = fs::metadata(&live_path)
                .map(|meta| format!("ino={} size={}", meta.ino(), meta.len()))
                .unwrap_or_else(|_| "absent".to_string());
            let archived_any = fs::read_dir(poll_home.join("scopes"))
                .ok()
                .and_then(|scopes| {
                    scopes.flatten().find_map(|scope| {
                        let candidate = scope.path().join(format!("sessions/{poll_id}.json"));
                        fs::metadata(&candidate)
                            .ok()
                            .map(|meta| format!("ino={} size={}", meta.ino(), meta.len()))
                    })
                })
                .unwrap_or_else(|| "absent".to_string());
            let state = format!("live[{live}] archived[{archived_any}]");
            if state != last {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_millis();
                eprintln!("poll {poll_id} at={ms}ms {state}");
                last = state;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    assert!(
        reboot_bytes.len() > 100,
        "reboot record has substance: {} bytes",
        reboot_bytes.len()
    );
    assert!(
        String::from_utf8_lossy(&reboot_bytes).contains(NATIVE_ID),
        "reboot record carries the native thread id"
    );

    // no manual `tm session respawn`: the next boot resumes it by itself.
    // the fixture cannot reboot the machine, so the simulated OS boot is
    // sampled now: strictly after the session started, at or before the next
    // daemon's dispatch clock read. a genuine previous-boot loss.
    let session_started_ms = stored["started_at_ms"].as_u64().expect("session start");
    let simulated_boot_ms = test_now_ms();
    assert!(
        session_started_ms < simulated_boot_ms,
        "simulated boot {simulated_boot_ms} must postdate session start {session_started_ms}"
    );
    let waits = home.join("waits");
    fs::create_dir_all(&waits).unwrap();
    for (wait, recovery, command) in [
        (
            "w-reboot-watcher",
            serde_json::json!({"watch": {"armer": id}}),
            format!("test \"$TM_SESSION\" = '{id}' && touch w-reboot-watcher && exit 37; exit 99"),
        ),
        (
            "w-reboot-command",
            Value::Null,
            "touch w-reboot-command; exit 37".to_owned(),
        ),
    ] {
        fs::write(
            waits.join(format!("{wait}.json")),
            serde_json::to_vec(&serde_json::json!({
                "id": wait, "cwd": home, "command": command,
                "started_at_ms": simulated_boot_ms - 60_000,
                "timeout_ms": 120_000, "state": "running", "recovery": recovery,
                "session": id, "wake_pending": true,
            }))
            .unwrap(),
        )
        .unwrap();
    }
    fs::write(
        waits.join("w-reboot-watcher.delegate"),
        format!("fixture-secret\n{id}\n"),
    )
    .unwrap();
    daemon = Some(Daemon::spawn_with_path(
        &home,
        Some(&path),
        Some(simulated_boot_ms),
    ));
    let daemon2_pid = daemon.as_ref().expect("daemon2").pid;
    assert_ne!(
        daemon1_pid, daemon2_pid,
        "second boot runs a fresh daemon (pidfile refusal would reuse the old one)"
    );
    let expected = pi_resume_argv(&fake_pi);
    let resumed = wait_for_resumed(&home, &id, &expected, daemon1_pid, daemon2_pid);
    assert_eq!(resumed["id"].as_str(), Some(id.as_str()));
    assert_eq!(resumed["command"], expected);
    assert_eq!(
        resumed["harness"].as_str(),
        Some("pi"),
        "resumed under the recorded harness"
    );
    assert_eq!(
        resumed["runner"].as_str(),
        Some("reboot-pi"),
        "resumed under the recorded runner, never rotated"
    );

    let until = Instant::now() + Duration::from_secs(5);
    let read_wait = |id| -> Value {
        serde_json::from_slice(&fs::read(waits.join(format!("{id}.json"))).unwrap()).unwrap()
    };
    loop {
        let restarted = read_wait("w-reboot-watcher");
        let interrupted = read_wait("w-reboot-command");
        if restarted["state"] == "finished" && interrupted["state"] == "failed" {
            assert_eq!(restarted["exit_code"], 37);
            assert_eq!(restarted["started_at_ms"], simulated_boot_ms - 60_000);
            assert_eq!(restarted["timeout_ms"], 120_000);
            assert!(restarted["supervisor_armed_at_ms"].as_u64().unwrap() >= simulated_boot_ms);
            break;
        }
        assert!(
            Instant::now() < until,
            "wait recovery: {restarted} / {interrupted}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(home.join("w-reboot-watcher").exists());
    assert!(!home.join("w-reboot-command").exists());

    let stop = isolated_tm_command(&home)
        .args(["stop", &id])
        .output()
        .expect("stop resumed worker");
    assert!(
        stop.status.success(),
        "{}",
        String::from_utf8_lossy(&stop.stderr)
    );
    daemon.take().expect("daemon2").kill_preserving_info();
    let _ = poller.join();
}

/// A second provider-native thread, distinct from [`NATIVE_ID`].
const NATIVE_ID_SAME_BOOT: &str = "pi-reboot-native-same-boot";

fn pi_resume_argv_for(fake_pi: &Path, native_id: &str) -> Value {
    serde_json::json!([fake_pi.to_str().unwrap(), "--session", native_id])
}

fn test_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64
}

/// Isolated home with the reboot fixture installed. The sandbox tempdir is
/// retained so every borrowed path stays alive for the test.
struct RefusalFixture {
    _sandbox: tempfile::TempDir,
    home: PathBuf,
    fake_pi: PathBuf,
    path_env: String,
}

fn setup_refusal_fixture() -> RefusalFixture {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    let bin = sandbox.path().join("bin");
    fs::create_dir_all(&home).expect("create Team Machine home");
    fs::create_dir_all(&bin).expect("create bin");
    let fake_pi = bin.join("pi");
    fs::write(&fake_pi, "#!/bin/sh\necho fake-pi-ready\nsleep 600\n").expect("write fake pi");
    let mut permissions = fs::metadata(&fake_pi)
        .expect("fake pi metadata")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&fake_pi, permissions).expect("make fake pi executable");
    install_recovery_fixture(&home, &fake_pi);
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    RefusalFixture {
        _sandbox: sandbox,
        home,
        fake_pi,
        path_env,
    }
}

fn spawn_fixture_worker(fx: &RefusalFixture, slug: &str) -> Child {
    isolated_tm_command(&fx.home)
        .args([
            "_session",
            "--harness",
            "other",
            "--profile",
            "global:reboot",
            "--no-summarizer",
            "--slug",
            slug,
            "--",
            fx.fake_pi.to_str().unwrap(),
        ])
        .env("TM_RUNNER", "reboot-pi")
        .env("TM_RUNNER_MODE", "control")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start fixture worker")
}

fn wait_for_socket_ready(record: &Value) {
    let socket = record["socket_path"]
        .as_str()
        .expect("worker socket")
        .to_string();
    let started = Instant::now();
    while !socket_live(&socket) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "fixture worker socket never became ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Murder one session's tree the way a reboot does, with no daemon around
/// to observe: agent, wrapper, viewport CLI subtree, then everything else
/// from the previous boot holding this sandbox in its argv.
fn murder_rebooted_session(fx: &RefusalFixture, original: &mut Child, record: &Value) {
    murder_session_tree(record);
    let cli_tree: Vec<u32> = process_tree_under(&[original.id()])
        .into_iter()
        .filter(|pid| *pid != original.id())
        .collect();
    murder_pids(&cli_tree);
    original.kill().expect("kill fixture wrapper");
    original.wait().expect("reap fixture wrapper");
    murder_home_processes(fx._sandbox.path());
}

/// Rewrite a murdered worker's record as a reboot loss: dead socket/leader,
/// durable pi native thread, no launch account. Returns the stored record.
fn patch_reboot_record(home: &Path, id: &str, native_id: &str) -> Value {
    let path = home.join("sessions").join(format!("{id}.json"));
    let mut stored: Value =
        serde_json::from_slice(&fs::read(&path).expect("fixture record")).expect("parse record");
    assert_eq!(stored["state"].as_str(), Some("running"));
    stored["harness"] = Value::String("pi".to_string());
    stored["harness_session_id"] = Value::String(native_id.to_string());
    stored["model"] = Value::String("fixture-model".to_string());
    stored["launch_account"] = Value::Null;
    fs::write(
        &path,
        serde_json::to_vec_pretty(&stored).expect("serialize"),
    )
    .expect("write reboot record");
    stored
}

fn patch_record_started(home: &Path, id: &str, started_at_ms: u64) {
    let path = home.join("sessions").join(format!("{id}.json"));
    let mut stored: Value =
        serde_json::from_slice(&fs::read(&path).expect("fixture record")).expect("parse record");
    stored["started_at_ms"] = Value::from(started_at_ms);
    fs::write(
        &path,
        serde_json::to_vec_pretty(&stored).expect("serialize"),
    )
    .expect("write reboot record");
}

fn local_machine_id(home: &Path) -> String {
    serde_json::from_slice::<Value>(&fs::read(home.join("machine.json")).expect("machine identity"))
        .expect("parse machine identity")["id"]
        .as_str()
        .expect("machine id")
        .to_string()
}

fn write_desired_stop(home: &Path, machine: &str, agent: &str) {
    let file = serde_json::json!({
        "schema": 1,
        "entries": {
            machine: {
                agent: {"desired": "stopped", "updated_at_ms": test_now_ms()}
            }
        }
    });
    fs::write(
        home.join("agent-desired-state.json"),
        serde_json::to_vec_pretty(&file).expect("serialize stop"),
    )
    .expect("write desired stop");
}

#[test]
fn reboot_recovery_restores_an_archived_shutdown_session() {
    let fx = setup_refusal_fixture();
    let mut daemon = Some(Daemon::spawn_with_path(&fx.home, Some(&fx.path_env), None));
    let daemon1_pid = daemon.as_ref().unwrap().pid;
    let mut cli = spawn_fixture_worker(&fx, "reboot-archived");
    let worker = wait_for_worker_slug(&fx.home, "reboot-archived");
    wait_for_socket_ready(&worker);
    let id = worker["id"].as_str().unwrap().to_owned();
    daemon.take().unwrap().kill_preserving_info();
    murder_rebooted_session(&fx, &mut cli, &worker);
    let socket = worker["socket_path"].as_str().unwrap();
    assert!(Path::new(socket).exists());
    assert!(!socket_live(socket));
    let mut stored = patch_reboot_record(&fx.home, &id, NATIVE_ID);
    let boot = test_now_ms();
    assert!(stored["started_at_ms"].as_u64().unwrap() < boot - 1);
    stored["state"] = Value::String("exited".into());
    stored["exit_code"] = Value::from(143);
    stored["exited_at_ms"] = Value::from(boot - 1);
    stored["machine_id"] = Value::String(local_machine_id(&fx.home));
    let scope = stored["scope"].as_str().unwrap();
    let archive = fx.home.join("scopes").join(scope).join("sessions");
    fs::create_dir_all(&archive).unwrap();
    fs::write(
        archive.join(format!("{id}.json")),
        serde_json::to_vec(&stored).unwrap(),
    )
    .unwrap();
    fs::remove_file(fx.home.join("sessions").join(format!("{id}.json"))).unwrap();
    let snapshot = serde_json::json!({
        "os_boot_ms": boot,
        "shutdown": {
            "shutdown_ts_ms": boot - 1,
            "alive_ids": [id],
            "alive_sessions": [{
                "id": id,
                "state": "running",
                "last_state_change_ms": stored["last_state_change_ms"],
                "awaiting_answer": false
            }]
        }
    });
    fs::write(
        fx.home.join("reboot-shutdown.json"),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    // the first daemon's repair passes left their own ledger, which the next
    // boot would retain over this inventory.
    let _ = fs::remove_file(fx.home.join("shutdown-live.json"));
    daemon = Some(Daemon::spawn_with_path(
        &fx.home,
        Some(&fx.path_env),
        Some(boot),
    ));
    let daemon2_pid = daemon.as_ref().unwrap().pid;
    let resumed = wait_for_resumed(
        &fx.home,
        &id,
        &pi_resume_argv(&fx.fake_pi),
        daemon1_pid,
        daemon2_pid,
    );
    assert_eq!(resumed["id"], id);
    assert_eq!(resumed["harness"], "pi");
    let stop = isolated_tm_command(&fx.home)
        .args(["stop", &id])
        .output()
        .unwrap();
    assert!(
        stop.status.success(),
        "{}",
        String::from_utf8_lossy(&stop.stderr)
    );
    daemon.take().unwrap().kill_preserving_info();
}

#[test]
fn recovery_leaves_finished_and_desired_stopped_sessions_alone() {
    let fx = setup_refusal_fixture();
    let mut daemon = Some(Daemon::spawn_with_path(&fx.home, Some(&fx.path_env), None));
    let mut finished_cli = spawn_fixture_worker(&fx, "reboot-finished");
    let finished = wait_for_worker_slug(&fx.home, "reboot-finished");
    wait_for_socket_ready(&finished);
    let finished_id = finished["id"].as_str().expect("finished id").to_string();
    let mut stopped_cli = spawn_fixture_worker(&fx, "reboot-stopped");
    let stopped = wait_for_worker_slug(&fx.home, "reboot-stopped");
    wait_for_socket_ready(&stopped);
    let stopped_id = stopped["id"].as_str().expect("stopped id").to_string();

    daemon.take().expect("daemon1").kill_preserving_info();
    murder_rebooted_session(&fx, &mut finished_cli, &finished);
    murder_rebooted_session(&fx, &mut stopped_cli, &stopped);
    let finished_record = patch_reboot_record(&fx.home, &finished_id, NATIVE_ID);
    patch_reboot_record(&fx.home, &stopped_id, NATIVE_ID);
    // a finish backstop closes the lane before the next boot.
    let finish_ms = test_now_ms();
    let path = fx.home.join("sessions").join(format!("{finished_id}.json"));
    let mut stored: Value =
        serde_json::from_slice(&fs::read(&path).expect("record")).expect("parse record");
    stored["finished_at_ms"] = Value::from(finish_ms);
    fs::write(
        &path,
        serde_json::to_vec_pretty(&stored).expect("serialize"),
    )
    .expect("write finish");
    // an explicit stop lands before the next boot.
    let agent = stopped["agent"].as_str().expect("record agent").to_string();
    write_desired_stop(&fx.home, &local_machine_id(&fx.home), &agent);

    // both sessions predate the simulated boot: without the lifecycle proofs
    // this daemon would resume both under their exact ids.
    let finished_started = finished_record["started_at_ms"].as_u64().expect("start");
    let stopped_started = stopped["started_at_ms"].as_u64().expect("start");
    let boot_ms = test_now_ms();
    assert!(
        finished_started < boot_ms && stopped_started < boot_ms,
        "simulated boot {boot_ms} must postdate session starts {finished_started}/{stopped_started}"
    );
    daemon = Some(Daemon::spawn_with_path(
        &fx.home,
        Some(&fx.path_env),
        Some(boot_ms),
    ));
    let expected = pi_resume_argv(&fx.fake_pi);
    assert_not_resumed(&fx.home, &finished_id, &expected, "finished lane");
    assert_not_resumed(&fx.home, &stopped_id, &expected, "desired-stopped lane");
    // markers preserved: the finish survives and neither lane relaunched.
    let current = find_record(&fx.home, &finished_id);
    assert_eq!(
        current["finished_at_ms"].as_u64(),
        Some(finish_ms),
        "finish marker preserved"
    );
    assert_ne!(current["command"], expected);
    daemon.take().expect("daemon2").kill_preserving_info();
    murder_home_processes(fx._sandbox.path());
}

#[test]
fn recovery_rejects_same_boot_death_but_resumes_prior_boot_loss() {
    let fx = setup_refusal_fixture();
    let mut daemon = Some(Daemon::spawn_with_path(&fx.home, Some(&fx.path_env), None));
    let daemon1_pid = daemon.as_ref().expect("daemon1").pid;
    let mut same_cli = spawn_fixture_worker(&fx, "reboot-sameboot");
    let same = wait_for_worker_slug(&fx.home, "reboot-sameboot");
    wait_for_socket_ready(&same);
    let same_id = same["id"].as_str().expect("same-boot id").to_string();
    let mut prior_cli = spawn_fixture_worker(&fx, "reboot-priorboot");
    let prior = wait_for_worker_slug(&fx.home, "reboot-priorboot");
    wait_for_socket_ready(&prior);
    let prior_id = prior["id"].as_str().expect("prior-boot id").to_string();

    daemon.take().expect("daemon1").kill_preserving_info();
    murder_rebooted_session(&fx, &mut same_cli, &same);
    murder_rebooted_session(&fx, &mut prior_cli, &prior);
    patch_reboot_record(&fx.home, &same_id, NATIVE_ID_SAME_BOOT);
    patch_reboot_record(&fx.home, &prior_id, NATIVE_ID);
    // the simulated boot falls between the two deaths: the same-boot record
    // died unobserved under a live machine, the prior-boot record in reboot.
    let boot_ms = test_now_ms() - 30_000;
    patch_record_started(&fx.home, &same_id, boot_ms + 10_000);
    patch_record_started(&fx.home, &prior_id, boot_ms - 3_600_000);

    daemon = Some(Daemon::spawn_with_path(
        &fx.home,
        Some(&fx.path_env),
        Some(boot_ms),
    ));
    let daemon2_pid = daemon.as_ref().expect("daemon2").pid;
    // genuine previous-boot loss resumes under its exact id with native context.
    let prior_expected = pi_resume_argv(&fx.fake_pi);
    let resumed = wait_for_resumed(
        &fx.home,
        &prior_id,
        &prior_expected,
        daemon1_pid,
        daemon2_pid,
    );
    assert_eq!(resumed["id"].as_str(), Some(prior_id.as_str()));
    assert_eq!(resumed["runner"].as_str(), Some("reboot-pi"));
    // same-boot unobserved death is never relaunched.
    let same_expected = pi_resume_argv_for(&fx.fake_pi, NATIVE_ID_SAME_BOOT);
    assert_not_resumed(&fx.home, &same_id, &same_expected, "same-boot death");

    let stop = isolated_tm_command(&fx.home)
        .args(["stop", &prior_id])
        .output()
        .expect("stop resumed worker");
    assert!(
        stop.status.success(),
        "{}",
        String::from_utf8_lossy(&stop.stderr)
    );
    daemon.take().expect("daemon2").kill_preserving_info();
    murder_home_processes(fx._sandbox.path());
}
