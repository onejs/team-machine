use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

fn explain(state: &Path, key: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_tm"))
        .args(["context", "explain", "--json", key])
        .current_dir(state)
        .env("TM_HOME", state)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn engine_overlays_merge_nested_mappings_and_remove_explicit_keys() {
    let state = tempfile::tempdir().unwrap();
    let config = state.path().join("config");
    let overlays = config.join("engine.d");
    fs::create_dir_all(&overlays).unwrap();
    fs::write(
        config.join("engine.yaml"),
        "\
schema: 1
windows:
  quiet_max_ms: 60000
  profiles:
    census: { window: quiet, max_ms: 180000 }
    utility: { nice: 15, max_ms: 30000 }
presentation:
  runners: [claude, codex]
",
    )
    .unwrap();
    let timing = overlays.join("10-timing.yaml");
    fs::write(
        &timing,
        "\
windows:
  profiles:
    utility: { max_ms: 15000 }
",
    )
    .unwrap();
    fs::write(
        overlays.join("20-host.yaml"),
        "\
windows:
  profiles:
    census: null
presentation:
  runners: [codex]
",
    )
    .unwrap();

    let engine = explain(state.path(), "engine");
    let windows = &engine["value"]["windows"];
    assert_eq!(windows["quiet_max_ms"], json!(60000));
    assert_eq!(windows["profiles"]["utility"]["nice"], json!(15));
    assert_eq!(windows["profiles"]["utility"]["max_ms"], json!(15000));
    assert!(windows["profiles"].get("census").is_none());
    assert_eq!(engine["value"]["presentation"]["runners"], json!(["codex"]));

    let setting = explain(state.path(), "engine/windows/profiles/utility/max_ms");
    assert_eq!(setting["value"], json!(15000));
    assert_eq!(
        setting["origins"].as_array().unwrap().last().unwrap()["path"],
        json!(timing)
    );
}
