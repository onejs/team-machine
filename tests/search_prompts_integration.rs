use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tm_exe() -> PathBuf {
    fs::canonicalize(env!("CARGO_BIN_EXE_tm")).expect("tm exe path")
}

fn write_external_codex(codex_home: &Path, cwd: &Path) {
    let dir = codex_home
        .join("sessions")
        .join("2026")
        .join("06")
        .join("12");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rollout-2026-06-12T18-05-00-019external.jsonl");
    let rows = [
        serde_json::json!({
            "timestamp": "2026-06-12T18:05:00Z",
            "type": "session_meta",
            "payload": {
                "id": "019external",
                "cwd": cwd.display().to_string()
            }
        }),
        serde_json::json!({
            "timestamp": "2026-06-12T18:06:00Z",
            "type": "turn_context",
            "payload": {
                "model": "gpt-test",
                "turn_id": "turn-1"
            }
        }),
        serde_json::json!({
            "timestamp": "2026-06-12T18:07:00Z",
            "type": "event_msg",
            "payload": {
                "type": "user_message",
                "message": "external liquid glass tuning"
            }
        }),
        serde_json::json!({
            "timestamp": "2026-06-12T18:08:00Z",
            "type": "event_msg",
            "payload": {
                "type": "agent_message",
                "message": "Tuned the native Codex smoke layer."
            }
        }),
        serde_json::json!({
            "timestamp": "2026-06-12T18:08:01Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": "Tuned the native Codex smoke layer."
            }
        }),
        serde_json::json!({
            "timestamp": "2026-06-12T18:09:00Z",
            "type": "event_msg",
            "payload": {
                "type": "agent_message",
                "message": "Finished the bounded native summary."
            }
        }),
    ]
    .into_iter()
    .map(|v| serde_json::to_string(&v).unwrap())
    .collect::<Vec<_>>()
    .join("\n");
    fs::write(path, format!("{rows}\n")).unwrap();
}

fn run_json(home: &Path, codex_home: &Path, args: &[&str]) -> serde_json::Value {
    let output = Command::new(tm_exe())
        .args(args)
        .env("TM_HOME", home)
        .env("CODEX_HOME", codex_home)
        .output()
        .expect("run team-machine");
    assert!(
        output.status.success(),
        "command {:?} failed\nstdout:\n{}\nstderr:\n{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("json output")
}

#[test]
fn external_codex_logs_are_searchable_and_summaries_advance_the_cursor() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("state");
    let codex_home = tmp.path().join("codex");
    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::create_dir_all(&home).unwrap();
    write_external_codex(&codex_home, &cwd);

    let found = run_json(
        &home,
        &codex_home,
        &["search", "liquid glass", "--local", "--all", "--json"],
    );
    let hits = found["hits"].as_array().unwrap();
    assert!(
        hits.iter().any(|hit| hit["session_id"] == "cx-019external"),
        "{found}"
    );

    let history = run_json(
        &home,
        &codex_home,
        &[
            "list",
            "--history",
            "--scope",
            cwd.file_name().unwrap().to_str().unwrap(),
            "--limit",
            "0",
            "--json",
        ],
    );
    assert!(
        history["sessions"].as_array().unwrap().iter().any(|entry| {
            entry["session_id"] == "cx-019external" && entry["source"] == "codex_native"
        }),
        "{history}"
    );

    let args = [
        "show",
        "summary",
        "cx-019external",
        "--consumer",
        "fixture",
        "--json",
    ];
    let mut advance = args.to_vec();
    advance.push("--advance");
    let first = run_json(&home, &codex_home, &advance);
    let chunks = first["chunks"].as_array().unwrap();
    assert!(
        chunks.iter().any(|chunk| {
            chunk["body"]
                .as_str()
                .is_some_and(|body| body.contains("Tuned the native Codex smoke layer."))
        }),
        "{first}"
    );
    let second = run_json(&home, &codex_home, &args);
    assert_eq!(second["since_seq"], first["next_seq"]);
    assert!(second["chunks"].as_array().unwrap().is_empty(), "{second}");
}
