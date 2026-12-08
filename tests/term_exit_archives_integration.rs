//! A wrapper whose agent is TERMed ends its session: the record is archived as
//! exited, never left live for boot recovery. Only a proven, exact-session
//! shutdown cause may ever change that.

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn live_worker(home: &Path) -> Option<Value> {
    fs::read_dir(home.join("sessions"))
        .ok()?
        .flatten()
        .filter(|entry| entry.path().extension().and_then(|v| v.to_str()) == Some("json"))
        .filter_map(|entry| serde_json::from_slice::<Value>(&fs::read(entry.path()).ok()?).ok())
        .find(|record| record["kind"].as_str().unwrap_or("worker") == "worker")
}

fn archived_worker(home: &Path) -> Option<Value> {
    fs::read_dir(home.join("scopes"))
        .ok()?
        .flatten()
        .filter_map(|scope| fs::read_dir(scope.path().join("sessions")).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|entry| entry.path().extension().and_then(|v| v.to_str()) == Some("json"))
        .filter_map(|entry| serde_json::from_slice::<Value>(&fs::read(entry.path()).ok()?).ok())
        .find(|record| record["kind"].as_str().unwrap_or("worker") == "worker")
}

/// Runs a worker, TERMs its wrapper, and returns the home once the wrapper has
/// exited, with the sandbox that removes the copied binaries when dropped.
fn term_wrapper() -> (tempfile::TempDir, PathBuf) {
    let sandbox = tempfile::Builder::new()
        .prefix("ab-osdown-")
        .tempdir_in("/tmp")
        .unwrap();
    let tmp = sandbox.path().to_path_buf();
    let home = tmp.join("home");
    let repo = tmp.join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    support::install_fixture_executables(&tm_exe(), &home);
    support::install_fixture_contract(&home.join("bin/tm"), &home);
    support::install_local_spawn_authority(&home, "osdown");
    fs::create_dir_all(home.join("config/runners")).unwrap();
    fs::write(
        home.join("config/runners/osdown-pi.yaml"),
        "schema: 1\nadapter: pi\ncommand: [pi]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Pi\n",
    )
    .unwrap();
    support::tree_fixture::convert(&home.join("config"));
    let script = tmp.join("agent.sh");
    fs::write(&script, "#!/bin/sh\nwhile :; do sleep 1; done\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut wrapper = Command::new(home.join("bin/tm"));
    wrapper
        .args([
            "_session",
            "--cwd",
            repo.to_str().unwrap(),
            "--config-cwd",
            repo.to_str().unwrap(),
            "--permissions",
            "global:osdown",
            "--harness",
            "pi",
            "bash",
            script.to_str().unwrap(),
        ])
        .current_dir(&repo)
        .env("TM_HOME", &home)
        .env("HOME", &home)
        .env("CODEX_HOME", home.join("codex-empty"))
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(tmp.join("wrapper.err")).unwrap());
    let mut wrapper = wrapper.spawn().expect("spawn wrapper");

    let deadline = Instant::now() + Duration::from_secs(10);
    while live_worker(&home).is_none() {
        assert!(
            Instant::now() < deadline,
            "worker record never appeared: {}",
            fs::read_to_string(tmp.join("wrapper.err"))
                .unwrap_or_default()
                .lines()
                .rev()
                .take(15)
                .collect::<Vec<_>>()
                .join("\n")
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // the signal handlers install after the record publishes
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(unsafe { libc::kill(wrapper.id() as i32, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(30);
    while wrapper.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = wrapper.kill();
            panic!("wrapper did not exit after TERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    (sandbox, home)
}

#[test]
fn term_ends_and_archives_the_session() {
    let (_sandbox, home) = term_wrapper();
    assert!(live_worker(&home).is_none());
    let archived = archived_worker(&home).expect("archived");
    assert!(archived["exited_at_ms"].is_u64(), "{archived}");
}

#[test]
fn term_receipt_names_the_wrapper_sigterm_sender() {
    let (_sandbox, home) = term_wrapper();
    let events = walk_files(&home, ".events.jsonl")
        .into_iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect::<String>();
    let receipt: Value = events
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["action"] == "unattributed_end")
        .unwrap_or_else(|| panic!("no unattributed_end receipt in {events}"));
    let sender = &receipt["detail"]["wrapper_sigterm"];
    assert_eq!(sender["sender_pid"], std::process::id(), "{receipt}");
    assert_eq!(sender["sender_uid"], unsafe { libc::getuid() }, "{receipt}");
}

fn walk_files(root: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                found.push(path);
            }
        }
    }
    found
}
