// these stand the real engine up on a temp directory and drive it through the
// seam the daemon will use. nothing here inspects source text.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use super::schema::ZERO_SCHEMA_JSON;
use super::*;
use crate::sync::mutation::DaemonMutation;
use tempfile::TempDir;

fn open(dir: &TempDir) -> SyncEngine {
    SyncEngine::open(dir.path().to_path_buf()).expect("engine opens")
}

fn zero_schema() -> Value {
    serde_json::from_str(ZERO_SCHEMA_JSON).expect("committed schema parses")
}

fn column_names(rows: &[Value]) -> BTreeSet<String> {
    rows.iter()
        .filter_map(|row| row.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn sync_session_projection_preserves_authoritative_rows_and_protocol_identity() {
    {
        let dir = TempDir::new().unwrap();
        let engine = open(&dir);
        let schema = zero_schema();
        let tables = schema["tables"].as_object().expect("tables object");
        assert!(!tables.is_empty());

        for (table, spec) in tables {
            let rows = engine
                .sql(
                    NAMESPACE,
                    "SELECT name FROM pragma_table_info(?)",
                    &[SqlValue::Text(table.clone())],
                )
                .await
                .expect("pragma reads");
            let declared: BTreeSet<String> = spec["columns"]
                .as_object()
                .expect("columns object")
                .keys()
                .cloned()
                .collect();
            assert_eq!(column_names(&rows), declared, "columns of `{table}`");
        }
    }

    {
        let dir = TempDir::new().unwrap();
        let engine = open(&dir);

        let mut batch = SyncBatch::default();
        batch
            .push("INSERT INTO session (id) VALUES ('kept')", &[])
            .unwrap();
        batch
            .push(
                "INSERT INTO message (id, session_id, kind, ts_ms) VALUES ('m1', 'kept', 'text', 7)",
                &[],
            )
            .unwrap();
        engine.commit(NAMESPACE, batch).await.expect("commit");

        let mut batch = SyncBatch::default();
        batch
            .push("INSERT INTO session (id) VALUES ('dropped')", &[])
            .unwrap();
        batch
            .push("DELETE FROM message WHERE id = 'm1'", &[])
            .unwrap();
        batch
            .push("INSERT INTO session (id) VALUES ('kept')", &[])
            .unwrap();
        let failed = engine.commit(NAMESPACE, batch).await.unwrap_err();
        assert!(
            matches!(
                failed,
                SyncError::Engine {
                    statement: Some(2),
                    ..
                }
            ),
            "{failed}"
        );

        let sessions = engine
            .sql(NAMESPACE, "SELECT id FROM session ORDER BY id", &[])
            .await
            .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], json!("kept"));
        let messages = engine
            .sql(NAMESPACE, "SELECT id FROM message", &[])
            .await
            .unwrap();
        assert_eq!(messages.len(), 1, "the rolled back delete did not land");
    }
}

/// The daemon authenticates `/zero` in `serve::auth_middleware` before this
/// router is reached, so the engine takes the request as already vetted. The
/// case that matters is a browser: it stamps `Origin` on every POST, and the
/// engine's own origin gate can only hold exact origins — it refused every
/// browser while the daemon was answering on loopback, a LAN address, a tailnet
/// address and a tunnel hostname at once.

pub(super) fn open_with_capture(dir: &TempDir) -> (SyncEngine, Arc<Mutex<Vec<DaemonMutation>>>) {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    let engine = SyncEngine::open_with_trigger(
        dir.path().to_path_buf(),
        Arc::new(move |_actor, mutation| {
            sink.lock().unwrap().push(mutation);
            Ok(())
        }),
    )
    .unwrap();
    (engine, captured)
}

fn sync_test_actor() -> crate::authorization::Actor {
    crate::authorization::Actor {
        reply_source_session: None,
        claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
        permission_profile: None,
        large_model: false,
        kind: crate::authorization::ActorKind::HumanDevice,
        id: "sync-test-device".to_string(),
        grants: Vec::new(),
        issued_at_ms: 1,
        expires_at_ms: u64::MAX,
        machine_id: Some("machine-a".to_string()),
        project_id: None,
        parent_id: None,
        team_run_id: None,
    }
}

fn with_sync_test_actor(mut request: Request<Body>) -> Request<Body> {
    request.extensions_mut().insert(sync_test_actor());
    request
}

pub(super) fn push_request(id: u64, name: &str, input: Value) -> Request<Body> {
    with_sync_test_actor(
        Request::builder()
            .method("POST")
            .uri("/push")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({
                    "clientGroupID": "team-machine-tests",
                    "mutations": [{
                        "id": id,
                        "name": name,
                        "args": [input],
                        "clientID": "client-a",
                        "type": "custom",
                    }],
                    "pushVersion": 1,
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
}

fn pull_request(
    client: &str,
    group: &str,
    cookie: Value,
    register_query: bool,
    gzip: bool,
) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri("/pull")
        .header("content-type", "application/json");
    if gzip {
        request = request.header("accept-encoding", "gzip");
    }
    let mut body = json!({
        "clientID": client,
        "clientGroupID": group,
        "cookie": cookie,
    });
    if register_query {
        body["queries"] = query_registration(
            "team-machine-test-all-sessions-v1",
            json!({ "table": "session" }),
        );
    }
    with_sync_test_actor(
        request
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap(),
    )
}

pub(super) async fn json_response(router: Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_RESPONSE_BYTES)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn health_reads_through_the_public_sync_router_and_fails_when_it_breaks() {
    {
        let dir = TempDir::new().unwrap();
        let mut engine = open(&dir);
        engine
            .sql(
                NAMESPACE,
                "INSERT INTO session (id, cwd) VALUES ('health-visible', '/tmp/health-visible')",
                &[],
            )
            .await
            .expect("insert user-visible health row");
        assert!(engine.health().await.is_ok());
        let health = engine.health_payload().expect("schema health payload");
        assert_eq!(health["ok"], true);
        assert!(
            health["schema"]["fingerprint"]
                .as_str()
                .is_some_and(|value| value.starts_with("zsf1-"))
        );
        assert_eq!(
            health["schema"]["publication"]["compatible"],
            serde_json::Value::Bool(true)
        );
        assert!(
            engine.health().await.is_ok(),
            "a caught-up health reader must accept the unchanged response"
        );

        engine.public_router = Router::new();
        let error = engine
            .health()
            .await
            .expect_err("health must fail when the client read router is broken");
        assert!(
            error.to_string().contains("public sync pull"),
            "wrong health failure: {error}"
        );

        let admin = Request::builder()
            .uri("/admin/health")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            engine.router().oneshot(admin).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let unknown = Request::builder()
            .uri("/anything")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            engine.router().oneshot(unknown).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }

    {
        let dir = TempDir::new().unwrap();
        let (engine, captured) = open_with_capture(&dir);
        let cases = [
            (
                "message|send",
                json!({"id":"local-1","sessionId":"s1","text":"hello","tsMs":1}),
            ),
            ("session|stop", json!({"id":"s1"})),
            ("session|answer", json!({"id":"s1","text":"yes"})),
            ("session|command", json!({"id":"s1","text":"/status"})),
            ("inbox_item|read", json!({"ids":["i1"],"read":true})),
            ("inbox_item|answer", json!({"id":"i1","text":"yes"})),
            ("inbox_item|mute", json!({"threadKey":"s1","muted":true})),
            ("task|create", json!({"title":"ship it"})),
            ("task|update", json!({"id":"t1","status":"in_progress"})),
            ("task|setStatus", json!({"id":"t1","status":"done"})),
            ("task|assign", json!({"id":"t1","assignee":"p1"})),
            ("task|link", json!({"id":"t1","session":"p1"})),
        ];
        for (index, (name, input)) in cases.into_iter().enumerate() {
            let (status, response) =
                json_response(engine.router(), push_request(index as u64 + 1, name, input)).await;
            assert_eq!(status, StatusCode::OK, "{name}: {response}");
        }

        let captured = captured.lock().unwrap();
        assert_eq!(captured.len(), 12);
        assert!(matches!(captured[0], DaemonMutation::SessionSend(_)));
        assert!(matches!(captured[1], DaemonMutation::SessionStop(_)));
        assert!(matches!(captured[2], DaemonMutation::SessionAnswer(_)));
        assert!(matches!(captured[3], DaemonMutation::SessionCommand(_)));
        assert!(matches!(captured[4], DaemonMutation::InboxRead(_)));
        assert!(matches!(captured[5], DaemonMutation::InboxAnswer(_)));
        assert!(matches!(captured[6], DaemonMutation::InboxMute(_)));
        assert!(matches!(captured[7], DaemonMutation::TaskCreate(_)));
        assert!(matches!(captured[8], DaemonMutation::TaskUpdate(_)));
        assert!(matches!(captured[9], DaemonMutation::TaskUpdate(_)));
        assert!(matches!(captured[10], DaemonMutation::TaskUpdate(_)));
        assert!(matches!(captured[11], DaemonMutation::TaskLink(_)));
        drop(captured);

        assert_eq!(
            engine
                .sql(NAMESPACE, "SELECT count(*) AS n FROM task", &[])
                .await
                .unwrap()[0]["n"],
            json!(0),
            "a task mutation writes no task row before the daemon projects its file"
        );
    }
}

#[tokio::test]
async fn sync_push_requires_and_preserves_the_authenticated_request_actor() {
    {
        let dir = TempDir::new().unwrap();
        let actors = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&actors);
        let engine = SyncEngine::open_with_trigger(
            dir.path().to_path_buf(),
            Arc::new(move |actor, _mutation| {
                captured.lock().unwrap().push(actor);
                Ok(())
            }),
        )
        .unwrap();

        let mut missing_actor = push_request(1, "task|create", json!({"title":"denied"}));
        missing_actor
            .extensions_mut()
            .remove::<crate::authorization::Actor>();
        assert_eq!(
            engine
                .router()
                .oneshot(missing_actor)
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        let (status, response) = json_response(
            engine.router(),
            push_request(
                1,
                "task|create",
                json!({
                    "title":"authorized",
                    (MUTATION_ACTOR_NONCE_FIELD): "caller-controlled"
                }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let captured = actors.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].id, "sync-test-device");
        assert_eq!(
            captured[0].kind,
            crate::authorization::ActorKind::HumanDevice
        );
    }

    {
        let dir = TempDir::new().unwrap();
        let (engine, captured) = open_with_capture(&dir);
        let input = json!({
            "id":"local-1",
            "sessionId":"s1",
            "text":"hello",
            "tsMs":1,
            (MUTATION_ACTOR_NONCE_FIELD): "caller-controlled"
        });

        let (first_status, _) = json_response(
            engine.router(),
            push_request(1, "message|send", input.clone()),
        )
        .await;
        assert_eq!(first_status, StatusCode::OK);
        let (second_status, second) =
            json_response(engine.router(), push_request(1, "message|send", input)).await;
        assert_eq!(second_status, StatusCode::OK);
        assert_eq!(
            second["pushResponse"]["mutations"][0]["result"],
            json!({}),
            "the client sees a recovered replay as acknowledged"
        );
        assert_eq!(
            captured.lock().unwrap().len(),
            2,
            "the replay must deliver the send again because the first trigger may have died after lmid commit"
        );
    }
}

#[tokio::test]
async fn cold_pull_is_compressed_and_a_resume_carries_only_the_new_change() {
    let dir = TempDir::new().unwrap();
    let engine = open(&dir);
    let large = "x".repeat(2048);
    for index in 0..100 {
        engine
            .sql(
                NAMESPACE,
                "INSERT INTO session (id, cwd) VALUES (?, ?)",
                &[
                    SqlValue::Text(format!("s{index}")),
                    SqlValue::Text(large.clone()),
                ],
            )
            .await
            .unwrap();
    }

    let compressed = engine
        .router()
        .oneshot(pull_request(
            "compressed-client",
            "compressed",
            Value::Null,
            true,
            true,
        ))
        .await
        .unwrap();
    assert_eq!(compressed.status(), StatusCode::OK);
    assert_eq!(
        compressed
            .headers()
            .get("content-encoding")
            .and_then(|value| value.to_str().ok()),
        Some("gzip")
    );
    let compressed_bytes = axum::body::to_bytes(compressed.into_body(), MAX_RESPONSE_BYTES)
        .await
        .unwrap();
    let compressed_json: Value =
        serde_json::from_reader(flate2::read::GzDecoder::new(compressed_bytes.as_ref())).unwrap();

    let cold = engine
        .router()
        .oneshot(pull_request(
            "resume-client",
            "resume",
            Value::Null,
            true,
            false,
        ))
        .await
        .unwrap();
    let cold_bytes = axum::body::to_bytes(cold.into_body(), MAX_RESPONSE_BYTES)
        .await
        .unwrap();
    let cold_json: Value = serde_json::from_slice(&cold_bytes).unwrap();
    assert_eq!(compressed_json["rowsPatch"], cold_json["rowsPatch"]);
    let cookie = cold_json["cookie"].clone();
    engine
        .sql(
            NAMESPACE,
            "UPDATE session SET state = 'idle' WHERE id = 's1'",
            &[],
        )
        .await
        .unwrap();

    let resumed = engine
        .router()
        .oneshot(pull_request(
            "resume-client",
            "resume",
            cookie,
            false,
            false,
        ))
        .await
        .unwrap();
    let resumed_bytes = axum::body::to_bytes(resumed.into_body(), MAX_RESPONSE_BYTES)
        .await
        .unwrap();
    assert!(
        resumed_bytes.len() * 20 < cold_bytes.len(),
        "resume {} bytes should be much smaller than cold {} bytes",
        resumed_bytes.len(),
        cold_bytes.len()
    );
}

#[tokio::test]
async fn resumed_readers_cross_an_engine_restart_without_lost_or_duplicated_rows() {
    let dir = TempDir::new().unwrap();
    let engine = open(&dir);
    engine
        .sql(
            NAMESPACE,
            "INSERT INTO session (id, state) VALUES ('s1', 'live')",
            &[],
        )
        .await
        .unwrap();
    let (status, cold) = json_response(
        engine.router(),
        pull_request("reader-a", "restart-readers", Value::Null, true, false),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cookie = cold["cookie"].clone();
    assert!(
        cookie.is_number() || cookie.is_string(),
        "a cold pull must return a resumable cookie: {cold}"
    );
    drop(engine);

    let engine = open(&dir);
    engine
        .sql(
            NAMESPACE,
            "UPDATE session SET state = 'idle' WHERE id = 's1'",
            &[],
        )
        .await
        .unwrap();
    engine
        .sql(
            NAMESPACE,
            "INSERT INTO session (id, state) VALUES ('s2', 'live')",
            &[],
        )
        .await
        .unwrap();

    let router = engine.router();
    let ((status_a, resumed_a), (status_b, resumed_b)) = tokio::join!(
        json_response(
            router.clone(),
            pull_request("reader-a", "restart-readers", cookie.clone(), false, false),
        ),
        json_response(
            router,
            pull_request("reader-b", "restart-readers", cookie, true, false),
        ),
    );
    assert_eq!(status_a, StatusCode::OK, "{resumed_a}");
    assert_eq!(status_b, StatusCode::OK, "{resumed_b}");
    assert_eq!(resumed_a["cookie"], resumed_b["cookie"]);

    for response in [&resumed_a, &resumed_b] {
        let patch = response["rowsPatch"]
            .as_array()
            .expect("a resumed pull carries a row patch");
        assert!(
            patch.iter().all(|row| row["op"].as_str() != Some("clear")),
            "a restart inside the retention window must resume from the old cookie"
        );
        let mut ids: Vec<&str> = patch
            .iter()
            .filter(|row| {
                row["op"].as_str() == Some("put") && row["tableName"].as_str() == Some("session")
            })
            .filter_map(|row| row["value"]["id"].as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            ["s1", "s2"],
            "each reader receives every post-cookie row exactly once"
        );
    }

    let resumed_cookie = resumed_a["cookie"].clone();
    let (status, caught_up) = json_response(
        engine.router(),
        pull_request("reader-a", "restart-readers", resumed_cookie, false, false),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        caught_up["unchanged"],
        json!(true),
        "the same rows are not delivered again after their cookie is accepted"
    );
}
