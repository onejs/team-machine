use std::fs;
use std::path::Path;

/// Isolated daemon fixtures have no sampler from the parallel load-signal
/// change; give lifecycle tests a stable, fresh capacity sample.
#[allow(dead_code)]
pub const TEST_MACHINE_LOAD_JSON: &str = r#"{"load_1m":1.0,"load_5m":1.0,"load_15m":1.0,"cores":8,"cpu_idle_percent":50.0,"live_sessions":0,"memory_pressure":"normal"}"#;

/// Bind the machine's daemon-client service principal to the launcher
/// permission set.
///
/// A tokenless loopback caller authenticates as this service principal rather
/// than as the local CLI one, so a test driving the daemon over HTTP has to
/// seed it. The daemon mints the machine id on boot, so this can only run once
/// it is up.
pub fn install_daemon_client_authority(home: &Path) {
    let machine: serde_json::Value = serde_json::from_slice(
        &fs::read(home.join("machine.json")).expect("Team Machine machine identity"),
    )
    .expect("parse Team Machine machine identity");
    let machine_id = machine["id"].as_str().expect("machine id");
    fs::create_dir_all(home.join("config/principals")).expect("daemon principal directory");
    fs::write(
        home.join("config/principals/daemon-client.yaml"),
        format!(
            "schema: 1\nkind: service\nsubject: daemon-client@{machine_id}\npermissions: global:launcher\n"
        ),
    )
    .expect("daemon client principal");
}
