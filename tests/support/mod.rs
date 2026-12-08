// every test binary that includes this module compiles all of it, so a helper
// only some of them call is not dead.
#![allow(dead_code)]

pub mod tree_fixture;

use std::fs;
use std::path::Path;
use std::process::Command;

pub fn install_fixture_executables(tm_exe: &Path, home: &Path) {
    let bin = home.join("bin");
    fs::create_dir_all(&bin).expect("fixture executable directory");
    #[cfg(target_os = "linux")]
    // a parallel spawn can inherit the copy's writable fd until exec.
    std::os::unix::fs::symlink(tm_exe, bin.join("tm")).expect("fixture CLI executable");
    #[cfg(not(target_os = "linux"))]
    fs::copy(tm_exe, bin.join("tm")).expect("fixture CLI executable");
    #[cfg(target_os = "macos")]
    {
        let agent = bin.join("tm-agent");
        fs::copy(tm_exe, &agent).expect("fixture agent executable");
        let result = Command::new("bun")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/deploy/codesign-stable.ts"))
            .arg(&agent)
            .arg("dev.team-machine.agent")
            .output()
            .expect("sign fixture agent executable");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

// keep the writable fd in the copy process when the fixture needs its own inode.
pub fn copy_fixture_executable(source: &Path, path: &Path) {
    let output = Command::new("cp")
        .args([source, path])
        .output()
        .expect("copy fixture executable");
    assert!(output.status.success(), "{output:?}");
}

/// every action a permission set may grant. a missing action surfaces as a 403 in a test driving the
/// whole REST surface, so keeping this list exhaustive is worth the drift.
const ALL_ACTIONS: &[&str] = &[
    "fleet.observe",
    "account.read",
    "account.write",
    "cloud.read",
    "cloud.admin",
    "machine.admin",
    "network.admin",
    "inbox.read",
    "inbox.write",
    "notification.send",
    "service.register",
    "speech.transcribe",
    "task.read",
    "task.write",
    "workspace.read",
    "workspace.write",
    "session.content.read",
    "session.summary.read",
    "session.send",
    "session.send.urgent",
    "session.human_input.bypass",
    "session.control",
    "session.interrupt",
    "session.spawn",
    "session.stop",
    "session.permission.write",
    "policy.write",
];

/// seed an isolated home with the permission set its sessions run under and a local CLI principal
/// holding `actions` at network scope. nothing is granted by default.
fn install_local_authority(home: &Path, session_permissions: &str, actions: &[&str]) {
    fs::create_dir_all(home.join("config/permissions")).expect("Team Machine permissions");
    fs::create_dir_all(home.join("config/principals")).expect("Team Machine principals");
    fs::write(
        home.join(format!("config/permissions/{session_permissions}.yaml")),
        "schema: 1\ngrants: []\n",
    )
    .expect("session permission set");
    let mut launcher = String::from("schema: 1\ngrants:\n");
    for action in actions {
        launcher.push_str(&format!("  - action: {action}\n    scope: network\n"));
    }
    fs::write(home.join("config/permissions/launcher.yaml"), launcher)
        .expect("launcher permission set");
    fs::write(
        home.join("config/principals/local.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
    )
    .expect("local CLI principal");
    tree_fixture::convert(&home.join("config"));
}

pub fn install_local_spawn_authority(home: &Path, session_permissions: &str) {
    install_local_authority(home, session_permissions, &["session.spawn"]);
}

pub fn install_local_operator_authority(home: &Path, session_permissions: &str) {
    install_local_authority(home, session_permissions, ALL_ACTIONS);
}

pub fn clear_tm_environment(command: &mut Command) {
    for key in tm_machine::machine::tm_environment_keys() {
        command.env_remove(key);
    }
}

/// build a `tm` command rooted in an isolated home with none of the outer launch context. only for
/// fixture setup (`context apply`).
fn fixture_tm_command(tm_exe: &Path, home: &Path) -> Command {
    let mut command = Command::new(tm_exe);
    clear_tm_environment(&mut command);
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"));
    for key in [
        // native contract paths derive from these; an outer session's
        // XDG_CONFIG_HOME would otherwise redirect the fixture apply.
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

/// apply a disposable global contract to an isolated home so `_session` launches under a
/// conversational harness pass the startup gate. idempotent: a restart test reuses its home.
pub fn install_fixture_contract(tm_exe: &Path, home: &Path) {
    if fs::read_to_string(home.join(".pi/agent/AGENTS.md"))
        .is_ok_and(|bytes| bytes == "# fixture global contract\n")
    {
        return;
    }
    let repo = home.join("context");
    fs::create_dir_all(&repo).expect("context fixture directory");
    fs::write(repo.join("instructions.md"), "# fixture global contract\n")
        .expect("fixture contract");
    let mut manifest = String::from("version=1\n");
    for harness in ["pi", "muse", "claude"] {
        manifest.push_str(&format!(
            "[[targets]]\nid=\"{harness}-global\"\nharness=\"{harness}\"\nrequired=true\n"
        ));
    }
    fs::write(repo.join("context.toml"), manifest).expect("fixture manifest");
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.name", "fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
        vec!["add", "context.toml", "instructions.md"],
        vec!["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"],
    ] {
        let output = Command::new("git")
            // context setup must not run the caller's hooks in the fixture repo.
            .args(["-c", "core.hooksPath=/dev/null"])
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .expect("initialize disposable context repo");
        assert!(output.status.success(), "{output:?}");
    }
    let applied = fixture_tm_command(tm_exe, home)
        .args(["context", "apply"])
        .output()
        .expect("apply disposable context");
    assert!(applied.status.success(), "{applied:?}");
    assert_eq!(
        fs::read_to_string(home.join(".pi/agent/AGENTS.md")).expect("pi contract"),
        "# fixture global contract\n"
    );
    assert_eq!(
        fs::read_to_string(home.join(".config/muse/AGENTS.md")).expect("muse contract"),
        "# fixture global contract\n"
    );
}
