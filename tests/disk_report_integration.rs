//! native report controls use disposable home and never scan for sizes.

use std::fs;
use std::process::{Command, Output};

fn report(home: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tm"))
        .args(["machine", "disk", "report", "--json"])
        .env("HOME", home)
        .env("TM_HOME", home.join(".team-machine"))
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .current_dir(home)
        .output()
        .unwrap()
}

#[test]
fn interrupted_inventory_exposes_progress_without_promoting_partial_sizes() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".team-machine");
    fs::create_dir(&state).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let cached = serde_json::json!({
        "generated_at_ms": now, "volume_free_bytes": null,
        "rows": [{"path": "/interrupted-worktree", "observed_at_ms": now - 1,
                  "visited_at_ms": now, "bytes": 4096, "partial_bytes": 65536,
                  "status": "incomplete", "owner": "s-owner", "owner_live": false}]
    });
    let path = state.join("disk-report.json");
    let encoded = serde_json::to_vec(&cached).unwrap();
    fs::write(&path, &encoded).unwrap();
    let output = report(home.path());
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["rows"][0]["bytes"], 4096);
    assert_eq!(value["rows"][0]["partial_bytes"], 65536);
    assert_eq!(value["rows"][0]["owner"], "s-owner");
    assert_eq!(value["rows"][0]["owner_live"], false);
    assert_eq!(value["rows"][0]["status"], "incomplete");
    assert!(value["rows"][0]["delta_bytes"].is_null());
    assert_eq!(fs::read(&path).unwrap(), encoded);
    assert!(!state.join("disk-report.lock").exists());
}

#[test]
fn waited_refresh_advances_a_fresh_cache_and_reports_a_busy_producer() {
    use std::os::fd::AsRawFd;

    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".team-machine");
    let scratch = home.path().join("scratch");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&scratch).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let generated = now - 1000;
    let cache = state.join("disk-report.json");
    fs::write(
        &cache,
        serde_json::to_vec(&serde_json::json!({
            "generated_at_ms": generated, "volume_free_bytes": null, "rows": []
        }))
        .unwrap(),
    )
    .unwrap();
    let refresh = || {
        Command::new(env!("CARGO_BIN_EXE_tm"))
            .args(["machine", "disk", "refresh", "--wait"])
            .env("HOME", home.path())
            .env("TM_HOME", &state)
            .env("TMPDIR", &scratch)
            .env_remove("TM_SESSION")
            .env_remove("TM_TOKEN")
            .current_dir(home.path())
            .output()
            .unwrap()
    };
    let output = refresh();
    assert!(output.status.success(), "{output:?}");
    let after = fs::read(&cache).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&after).unwrap();
    assert!(report["generated_at_ms"].as_u64().unwrap() > generated);
    assert_eq!(report["previous_generated_at_ms"], generated);

    // an explicit request that lost the producer lock did not refresh anything.
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("disk-report.lock"))
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let output = refresh();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("disk inventory already running"),
        "{output:?}"
    );
    assert_eq!(fs::read(&cache).unwrap(), after);
}
