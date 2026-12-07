//! The daemon's process-hygiene tick against real processes: what a session
//! leaves behind ends, and nothing without proof of session ownership is
//! touched (src/process_hygiene.rs).

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

use std::fs;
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
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"))
        .env("TM_PROCESS_HYGIENE", "1")
        .env("TM_PROCESS_HYGIENE_TICK_MS", "1000")
        .env("TM_PROCESS_HYGIENE_ENDED_GRACE_MS", "1000");
    for key in [
        "TM_SESSION",
        "TM_MACHINE_ID",
        "TM_TOKEN",
        "TM_AGENT",
        "TM_ROLE",
        "TM_CAPABILITIES",
        "TM_LAUNCH_ACCOUNT_JSON",
        "TM_LAUNCH_RECEIPT",
        "TM_RUNNER_SCHEMA",
        "TM_PROCESS_LIFETIME",
    ] {
        command.env_remove(key);
    }
    command
}

struct Daemon(Child);

impl Daemon {
    fn spawn_with_command(home: &Path, mut command: Command) -> Self {
        support::install_local_spawn_authority(home, "hygiene");
        let child = command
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
            .stderr(fs::File::create(home.join("daemon.log")).expect("daemon log"))
            .spawn()
            .expect("start isolated daemon");
        wait_for(Duration::from_secs(10), "isolated daemon ready", || {
            tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
                .unwrap()
                .exists()
        });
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

#[test]
fn isolated_hygiene_completes_ticks_without_simulator_tooling() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::Builder::new()
        .prefix("tm-hygiene-completion-")
        .tempdir()
        .unwrap();
    let home = tmp.path().join("home");
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let calls = home.join("simctl-calls");
    let xcrun = bin.join("xcrun");
    fs::write(
        &xcrun,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$TM_SIM_TEST_CALLS\"\nprintf '{\"devices\":{}}\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&xcrun, fs::Permissions::from_mode(0o700)).unwrap();

    // prove the recorder accepts the real enumeration command before testing
    // that a completed isolated pass never calls it.
    let output = Command::new(&xcrun)
        .args(["simctl", "list", "devices", "--json"])
        .env("TM_SIM_TEST_CALLS", &calls)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "simctl list devices --json\n"
    );
    fs::remove_file(&calls).unwrap();

    // the kernel executable name is the precondition of the simulator pass.
    // this fixture parks without booting or claiming a device.
    let simulator = bin.join("launchd_sim");
    support::copy_fixture_executable(&std::env::current_exe().unwrap(), &simulator);
    let child = Command::new(&simulator)
        .args(["--ignored", "--exact", "park_simulator_fixture"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let fixture_pid = child.id();
    let mut cleanup = Cleanup(vec![child]);
    wait_for(Duration::from_secs(10), "simulator fixture scan", || {
        let output = Command::new("/bin/ps")
            .args(["-p", &fixture_pid.to_string(), "-o", "comm="])
            .output()
            .unwrap();
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .trim()
                .rsplit('/')
                .next()
                == Some("launchd_sim")
    });
    let mut command = isolated_tm_command(&home);
    command
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("TM_SIM_TEST_CALLS", &calls);
    let _daemon = Daemon::spawn_with_command(&home, command);
    let state = home.join("state/process-hygiene/process-hygiene.json");
    let mut first = None;
    wait_for(
        Duration::from_secs(20),
        "first completed hygiene tick",
        || {
            first = fs::metadata(&state).ok().and_then(|m| m.modified().ok());
            first.is_some()
        },
    );
    wait_for(
        Duration::from_secs(20),
        "second completed hygiene tick",
        || {
            fs::metadata(&state)
                .ok()
                .and_then(|m| m.modified().ok())
                .is_some_and(|at| Some(at) > first)
        },
    );
    let value: serde_json::Value = serde_json::from_slice(&fs::read(state).unwrap()).unwrap();
    assert!(value["lineage"].is_array());
    assert!(cleanup.0[0].try_wait().unwrap().is_none());
    assert!(
        !calls.exists(),
        "isolated hygiene invoked host simulator tooling: {}",
        fs::read_to_string(&calls).unwrap_or_default()
    );
}

#[test]
#[ignore]
fn park_simulator_fixture() {
    loop {
        std::thread::park();
    }
}

fn wait_for(timeout: Duration, what: &str, mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Cleanup(Vec<Child>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// a test that deletes its temp home without stopping its sessions used to
/// leave them running for days: unreachable, since the socket went with the
/// home. the session notices its state home is gone and ends itself.
#[test]
fn a_session_ends_when_its_state_home_is_removed() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("home");
    fs::create_dir_all(&home).expect("create team-machine home");
    support::install_local_spawn_authority(&home, "hygiene");
    let wrapper = isolated_tm_command(&home)
        .args([
            "_session",
            "--cwd",
            sandbox.path().to_str().unwrap(),
            "--config-cwd",
            sandbox.path().to_str().unwrap(),
            "--harness",
            "other",
            "--permissions",
            "global:hygiene",
            "--no-summarizer",
            "--slug",
            "hygiene-orphan-home",
            "--",
            "sleep",
            "120",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start wrapped session");
    let mut cleanup = Cleanup(vec![wrapper]);
    wait_for(Duration::from_secs(10), "session socket", || {
        fs::read_dir(home.join("sessions")).is_ok_and(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "sock"))
        })
    });
    assert!(cleanup.0[0].try_wait().unwrap().is_none());

    fs::remove_dir_all(&home).expect("remove state home");
    wait_for(Duration::from_secs(10), "session exit", || {
        cleanup.0[0].try_wait().unwrap().is_some()
    });
}
