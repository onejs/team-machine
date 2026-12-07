//! exact remote resume reads owner authority without depending on machine history.
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use axum::{Router, body::Bytes, extract::State, http::Uri, response::IntoResponse};
use serde_json::{Value, json};

type Requests = Arc<Mutex<Vec<(String, Value)>>>;

fn authority() -> Value {
    json!({"id":"r105375","pid":1,"command":["claude"],"cwd":"/remote/project",
        "scope":"project","harness":"claude","runner":"claude",
        "runner_options":{"model":"fixture-model"},"harness_session_id":"native-fixture",
        "permissions":"global:fixture","throttle_interval_ms":2700000,
        "started_at_ms":1,"state":"exited","socket_path":"/remote/socket",
        "pty_log_path":"/remote/pty","events_path":"/remote/events","summary_path":"/remote/summary",
        "machine_id":"mc-fixture-owner","live":false,
        "liveness":{"source":"local_socket","state":"dead","observed_at_ms":1,
            "age_ms":0,"interval_ms":null,"projection_complete":true}})
}

fn invoke(view: Value, status: u16, cached: bool, args: &[&str]) -> (Output, Vec<(String, Value)>) {
    let home = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(
        tm_machine::paths::daemon_runtime_path_at(&home.path(), "serve.info").unwrap(),
        json!({
            "pid":std::process::id(),"addr":listener.local_addr().unwrap().to_string(),
            "token":"fixture-transport"
        })
        .to_string(),
    )
    .unwrap();
    if cached {
        std::fs::create_dir_all(home.path().join("sessions")).unwrap();
        std::fs::write(
            home.path().join("sessions/r105375.json"),
            authority().to_string(),
        )
        .unwrap();
    }
    let requests: Requests = Arc::default();
    let captured = requests.clone();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = std::thread::spawn(move || {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async move {
                let app = Router::new()
                    .fallback(
                        |State((requests, view, status)): State<(Requests, Value, u16)>,
                         uri: Uri,
                         body: Bytes| async move {
                            if uri.path() == "/health" {
                                return (
                                    [(
                                        "x-team-machine-daemon",
                                        format!("team-machine/fixture pid={}", std::process::id()),
                                    )],
                                    "{}",
                                )
                                    .into_response();
                            }
                            requests.lock().unwrap().push((
                                uri.to_string(),
                                serde_json::from_slice(&body).unwrap_or(Value::Null),
                            ));
                            let (code, response) = if uri.path() == "/api/sessions/r105375" {
                                (status, view)
                            } else if uri.path() == "/api/sessions/r105375/resume" {
                                (403, json!({"error":"fixture owner refused resume"}))
                            } else {
                                (502, json!({"error":"fixture machine history refused"}))
                            };
                            (
                                axum::http::StatusCode::from_u16(code).unwrap(),
                                axum::Json(response),
                            )
                                .into_response()
                        },
                    )
                    .with_state((captured, view, status));
                axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app)
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await
                    .unwrap();
            });
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    command
        .args(["session", "resume", "r105375"])
        .args(args)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("TM_HOME", home.path())
        .env("CODEX_HOME", home.path().join("codex-empty"));
    for key in [
        "TM_SESSION",
        "TM_TOKEN",
        "TM_AGENT",
        "TM_PERMISSIONS",
        "TM_CONFIG",
        "TM_CONFIG_CONTEXT",
        "TM_CLOUD_CONFIG",
        "TM_LAUNCH_RECEIPT",
        "TM_LAUNCH_ACCOUNT_JSON",
    ] {
        command.env_remove(key);
    }
    let output = command.output().unwrap();
    stop.send(()).unwrap();
    server.join().unwrap();
    let requests = requests.lock().unwrap().clone();
    (output, requests)
}

#[test]
fn exact_remote_resume_reaches_owner_when_history_refuses() {
    for cached in [false, true] {
        let (output, requests) =
            invoke(authority(), 200, cached, &["--account", "fixture-account"]);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("fixture owner refused resume"),
            "{error}; {requests:?}"
        );
        let (_, resume) = requests
            .iter()
            .find(|(path, _)| path == "/api/sessions/r105375/resume")
            .expect("resume request to the owner");
        assert_eq!(resume["account"], "fixture-account");
        assert_eq!(resume["resume"], true);
        assert!(
            requests
                .iter()
                .all(|(path, _)| !path.contains("/sessions?")),
            "{requests:?}"
        );
    }
}

#[test]
fn exact_remote_resume_refuses_unproven_owner_or_liveness() {
    let mut cases = Vec::new();
    for (key, value) in [
        ("id", json!("r105376")),
        ("machine_id", json!("mc-other")),
        ("machine_id", Value::Null),
        ("live", Value::Null),
        ("live", json!(true)),
        ("liveness", Value::Null),
    ] {
        let mut view = authority();
        view[key] = value;
        cases.push(view);
    }
    for (key, value) in [
        ("source", json!("cloud_lease")),
        ("state", json!("fresh")),
        ("state", json!("unknown")),
        ("projection_complete", json!(false)),
        ("observed_at_ms", Value::Null),
    ] {
        let mut view = authority();
        view["liveness"][key] = value;
        cases.push(view);
    }
    let mut live = authority();
    live["live"] = json!(true);
    live["liveness"]["state"] = json!("live");
    cases.push(live);
    let mut incomplete = authority();
    incomplete.as_object_mut().unwrap().remove("cwd");
    cases.push(incomplete);
    for view in cases {
        let (output, requests) = invoke(view.clone(), 200, true, &[]);
        assert!(!output.status.success(), "accepted {view}");
        assert!(
            requests
                .iter()
                .all(|(path, _)| path == "/api/sessions/r105375"),
            "unproven authority reached another route: {view}; {requests:?}"
        );
    }
}

#[test]
fn exact_remote_resume_preserves_authority_errors_without_history_fallback() {
    for cached in [false, true] {
        let (output, requests) = invoke(
            json!({"version":1,"error":{"code":"deadline_exceeded",
            "message":"fixture owner unavailable","data":{"command_id":"fixture-command"}}}),
            504,
            cached,
            &[],
        );
        assert_eq!(
            output.status.code(),
            Some(35),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("fixture owner unavailable"));
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(requests[0].0, "/api/sessions/r105375");
    }
}
