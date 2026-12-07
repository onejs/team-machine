use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn load(home: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(tm_exe());
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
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
    command.args(["machine", "load"]).args(args);
    command.output().expect("run tm machine load")
}

#[test]
fn load_local_does_not_claim_daemon_offline() {
    let home = tempfile::tempdir().expect("temporary Team Machine home");

    // --local deliberately skips daemon contact, so its status must read as
    // unqueried: "offline" here once misreported a healthy daemon as down.
    let json = load(home.path(), &["--local", "--json"]);
    assert!(json.status.success(), "JSON local load failed");
    let json: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("parse JSON load output");
    assert_eq!(
        json["daemon"].as_str(),
        Some("unqueried"),
        "local-only load asserted a daemon state it never checked: {json}"
    );

    let human = load(home.path(), &["--local"]);
    assert!(human.status.success(), "human local load failed");
    let human = String::from_utf8(human.stdout).expect("human load utf8");
    assert!(
        human.contains("unqueried"),
        "missing unqueried state: {human}"
    );
    assert!(
        !human.contains("offline"),
        "local-only load became a false offline claim: {human}"
    );
}
