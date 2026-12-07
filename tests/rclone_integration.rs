//! Real rclone smoke tests for artifact sync destinations.
//!
//! These tests are ignored and gated by `TM_RCLONE_INTEGRATION=1`
//! because they write to configured remotes.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_R2_REMOTE: &str = "lightstrike-r2:team-machine-integration-tests";
const DEFAULT_GDRIVE_REMOTE: &str = "g-lightstrikelabs:team-machine-integration-tests";

#[test]
#[ignore = "writes marker files to configured rclone remotes"]
fn rclone_destinations_accept_marker_writes() {
    if std::env::var("TM_RCLONE_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipping; set TM_RCLONE_INTEGRATION=1 to run rclone smoke tests");
        return;
    }

    let rclone = std::env::var("TM_RCLONE_BIN").unwrap_or_else(|_| "rclone".to_string());
    let prefix =
        std::env::var("TM_RCLONE_SMOKE_PREFIX").unwrap_or_else(|_| "smoke/integration".to_string());
    let marker = marker_file();

    let destinations = [
        remote_from_env("TM_RCLONE_R2_REMOTE", DEFAULT_R2_REMOTE),
        remote_from_env("TM_RCLONE_GDRIVE_REMOTE", DEFAULT_GDRIVE_REMOTE),
    ];

    for remote in destinations {
        let object = join_remote(&remote, &prefix, &marker.name);
        copy_marker(&rclone, marker.path.as_path(), &object);
        assert_remote_lists_marker(&rclone, &remote, &prefix, &marker.name);
    }
}

struct MarkerFile {
    name: String,
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn marker_file() -> MarkerFile {
    let dir = tempfile::tempdir().expect("marker tempdir");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("marker-{}-{nonce}.txt", std::process::id());
    let path = dir.path().join(&name);
    fs::write(&path, format!("team-machine rclone smoke {nonce}\n")).expect("write marker");
    MarkerFile {
        name,
        path,
        _dir: dir,
    }
}

fn remote_from_env(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn join_remote(remote: &str, prefix: &str, file_name: &str) -> String {
    let remote = remote.trim_end_matches('/');
    let prefix = prefix.trim_matches('/');
    if prefix.is_empty() {
        format!("{remote}/{file_name}")
    } else {
        format!("{remote}/{prefix}/{file_name}")
    }
}

fn copy_marker(rclone: &str, local: &Path, remote_object: &str) {
    let output = Command::new(rclone)
        .arg("copyto")
        .arg(local)
        .arg(remote_object)
        .output()
        .unwrap_or_else(|error| panic!("run {rclone} copyto: {error}"));
    assert!(
        output.status.success(),
        "rclone copyto failed for {remote_object}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_remote_lists_marker(rclone: &str, remote: &str, prefix: &str, file_name: &str) {
    let remote_dir = join_remote(remote, prefix, "");
    let output = Command::new(rclone)
        .arg("lsf")
        .arg(&remote_dir)
        .output()
        .unwrap_or_else(|error| panic!("run {rclone} lsf: {error}"));
    assert!(
        output.status.success(),
        "rclone lsf failed for {remote_dir}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let listing = String::from_utf8_lossy(&output.stdout);
    assert!(
        listing.lines().any(|line| line == file_name),
        "{remote_dir} did not list {file_name}; listing:\n{listing}"
    );
}
