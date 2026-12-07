mod support;

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

#[test]
fn pty_child_does_not_inherit_wrapper_independent_lifetime() {
    let root = tempfile::tempdir().expect("temp dir");
    let team_machine_home = root.path().join("home");
    fs::create_dir_all(&team_machine_home).expect("Team Machine home");

    let tm = Path::new(env!("CARGO_BIN_EXE_tm"));
    support::install_local_spawn_authority(&team_machine_home, "harness-fixture");
    let mut command = Command::new(tm);
    support::clear_tm_environment(&mut command);
    let output = command
        .current_dir(&team_machine_home)
        .env("HOME", &team_machine_home)
        .args([
            "_session",
            "--permissions",
            "global:harness-fixture",
            "--harness",
            "shell",
            "sh",
            "-c",
            "printf 'lifetime=%s\\n' \"${TM_PROCESS_LIFETIME-unset}\"",
        ])
        .env("TM_HOME", &team_machine_home)
        .env("TM_PROCESS_LIFETIME", "independent")
        .stdin(Stdio::null())
        .output()
        .expect("run lifetime probe");

    assert!(
        output.status.success(),
        "lifetime probe failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).replace('\r', "");
    assert!(
        stdout.contains("lifetime=unset"),
        "the PTY child inherited the wrapper lifetime contract: {stdout:?}"
    );
}
