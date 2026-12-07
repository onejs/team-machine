//! timing admission samples the host without requiring a daemon placement cache.
use std::fs;
use std::process::{Command, Stdio};

#[test]
fn quiet_waits_for_foreign_cpu_without_a_placement_cache() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state");
    fs::create_dir(&state).unwrap();
    let sentinel = home.path().join("must-not-start");
    // this sibling has no grant in the disposable state. even --min-idle 0
    // must not turn an empty registry into evidence that its host is quiet.
    let mut foreign = Command::new("/bin/sh")
        .args(["-c", "while :; do :; done"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") || key == "LINUX_BUILD_SCOPE" {
            command.env_remove(key);
        }
    }
    let output = command
        .env("HOME", home.path())
        .env("TM_HOME", &state)
        .current_dir(home.path())
        .stdin(Stdio::null())
        .args([
            "run",
            "--window",
            "quiet",
            "--param",
            "min_idle=0",
            "--wait-timeout",
            "4s",
            "--max",
            "2s",
            "--",
            "/usr/bin/touch",
        ])
        .arg(&sentinel)
        .output();
    let _ = foreign.kill();
    foreign.wait().unwrap();
    let output = output.unwrap();
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    assert!(
        !sentinel.exists(),
        "foreign work must drain before command start"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("outside-tree processes using over"),
        "the host sample must name its blocker: {output:?}"
    );
    assert!(!state.join("placement_cache.json").exists());
    let windows: serde_json::Value =
        serde_json::from_slice(&fs::read(state.join("windows/state.json")).unwrap()).unwrap();
    assert_eq!(windows["grants"], serde_json::json!([]));
    assert_eq!(windows["pending"], serde_json::json!([]));
}

#[test]
fn window_run_resolves_pinned_tool_under_project_cwd_across_admission_modes() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state");
    fs::create_dir(&state).unwrap();

    let project = home.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join(".tool-pinned-version"), "v24.16.0\n").unwrap();

    // Mock mise shim in $HOME/.local/share/mise/shims
    let shims_dir = home.path().join(".local/share/mise/shims");
    fs::create_dir_all(&shims_dir).unwrap();
    let shim = shims_dir.join("pinned-node");
    fs::write(
        &shim,
        r#"#!/bin/sh
if [ -f "$PWD/.tool-pinned-version" ]; then
    cat "$PWD/.tool-pinned-version"
    exit 0
fi
echo "v-default"
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&shim).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&shim, perms).unwrap();

    // Competing wrong-version executable in another directory placed on PATH
    let competing_dir = home.path().join("competing-bin");
    fs::create_dir_all(&competing_dir).unwrap();
    let competing = competing_dir.join("pinned-node");
    fs::write(
        &competing,
        r#"#!/bin/sh
echo "v25.9.0"
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&competing).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&competing, perms).unwrap();

    let base_path = format!("{}:/usr/bin:/bin", competing_dir.display());

    // 1. Negative control: running pinned-node with base_path directly resolves the wrong version
    let neg = Command::new(&competing).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&neg.stdout).trim(), "v25.9.0");

    // 2. an admitted heavy child uses the same pinned-tool environment as quiet.
    let mut cmd_child = Command::new(env!("CARGO_BIN_EXE_tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") || key == "LINUX_BUILD_SCOPE" {
            cmd_child.env_remove(key);
        }
    }
    let child_out = cmd_child
        .env("HOME", home.path())
        .env("TM_HOME", &state)
        .env("PATH", &base_path)
        .current_dir(&project)
        .stdin(Stdio::null())
        .args([
            "run",
            "--window",
            "heavy",
            "--here",
            "--wait-timeout",
            "2s",
            "--max",
            "2s",
            "--",
            "pinned-node",
        ])
        .output()
        .unwrap();
    assert!(
        child_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&child_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&child_out.stdout).trim(),
        "v24.16.0",
        "admitted child path should resolve pinned tool via mise shims over competing PATH"
    );

    // 3. a real live ancestor grant authorizes the inherited exec path.
    let mut cmd_exec = Command::new(env!("CARGO_BIN_EXE_tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") || key == "LINUX_BUILD_SCOPE" {
            cmd_exec.env_remove(key);
        }
    }
    let exec_out = cmd_exec
        .env("HOME", home.path())
        .env("TM_HOME", &state)
        .env("PATH", &base_path)
        .current_dir(&project)
        .stdin(Stdio::null())
        .args([
            "run",
            "--window",
            "heavy",
            "--here",
            "--wait-timeout",
            "2s",
            "--max",
            "2s",
            "--",
            env!("CARGO_BIN_EXE_tm"),
            "run",
            "--window",
            "heavy",
            "--here",
            "--",
            "pinned-node",
        ])
        .output()
        .unwrap();
    assert!(
        exec_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout).trim(),
        "v24.16.0",
        "inherited admission exec path should resolve pinned tool via mise shims over competing PATH"
    );
}
