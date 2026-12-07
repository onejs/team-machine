//! public machine identity output must leave durable signing and encryption keys private.
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn show(home: &Path, json: bool) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", home)
        .env("TM_HOME", home)
        .current_dir(home)
        .args(["machine", "show"]);
    if json {
        command.arg("--json");
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "identity command failed");
    output
}

fn verify_public_identity(enrolled: bool) {
    let home = tempfile::tempdir().unwrap();
    show(home.path(), false);
    let path = home.path().join("machine.json");
    let mut machine: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    if enrolled {
        // fixed disposable X25519 material, never a real device key.
        machine["encryption_keypair"] = json!({
            "version": 1,
            "algorithm": "X25519",
            "public_key": "hSDwCYkwp1R0i33ctD73Wg2_Og0mOBr066SpjqqbTmo",
            "private_key": "dwdtCnMYpX08FsFyUbJmRd9ML4frwJkqsXd7pR25LCo",
        });
        fs::write(&path, serde_json::to_vec_pretty(&machine).unwrap()).unwrap();
    }
    let before = fs::read(&path).unwrap();
    let output = show(home.path(), true);
    let identity: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(identity["keypair"].get("private").is_none());
    assert!(identity["encryption_keypair"].get("private_key").is_none());
    for field in ["id", "label", "session_prefix", "hostname", "created_at_ms"] {
        assert_eq!(identity[field], machine[field]);
    }
    assert_eq!(identity["keypair"]["public"], machine["keypair"]["public"]);
    if enrolled {
        for field in ["version", "algorithm", "public_key"] {
            assert_eq!(
                identity["encryption_keypair"][field],
                machine["encryption_keypair"][field]
            );
        }
    } else {
        assert!(identity.get("encryption_keypair").is_none());
    }
    let human = show(home.path(), false);
    for private in [
        machine["keypair"]["private"].as_str(),
        machine["encryption_keypair"]["private_key"].as_str(),
    ]
    .into_iter()
    .flatten()
    {
        assert!(!String::from_utf8_lossy(&output.stdout).contains(private));
        assert!(!String::from_utf8_lossy(&human.stdout).contains(private));
    }
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "display rewrote durable identity"
    );
}

#[test]
fn unenrolled_machine_identity_is_public_only() {
    verify_public_identity(false);
}

#[test]
fn enrolled_machine_identity_is_public_only() {
    verify_public_identity(true);
}
